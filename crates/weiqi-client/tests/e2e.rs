//! 端到端测试（协议 v3）：两个真实 [`OnlineApp`] 通过真实 WebSocket 与真实服务端完成对局，
//! 并覆盖断线宽限期内的恢复。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::net::TcpListener;
use weiqi_core::Move;

use weiqi_client::app_core::{App, Effect, Event, Key};
use weiqi_client::app_online::{OnlineApp, Phase};
use weiqi_client::net::{self, NetEvent, NetworkHandle};
use weiqi_identity::DeviceIdentity;
use weiqi_protocol::{ClientMessage, TimeControlDto};

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("weiqi-e2e-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn identity(tag: &str) -> DeviceIdentity {
    DeviceIdentity::load_or_create_in(&temp_dir(tag)).expect("create identity")
}

/// 处理一个客户端的网络事件，并在轮到自己时按脚本走一手。
///
/// 脚本依据当前手数：
/// - 0：黑方在中心落子；
/// - 1：白方右移一格落子；
/// - 2、3：双方各 Pass 一次，触发双 Pass 终局。
fn pump(app: &mut OnlineApp, handle: &NetworkHandle, last_acted: &mut Option<u32>) -> bool {
    let mut progressed = pump_messages(app, handle);

    if app.phase() != Phase::Playing || !app.is_my_turn() {
        return progressed;
    }
    let mov = app.mov_number();
    if *last_acted == Some(mov) {
        return progressed;
    }
    *last_acted = Some(mov);

    let key = match mov {
        0 => Some(Key::Enter),
        1 => {
            let _ = press(app, Key::Right);
            Some(Key::Enter)
        }
        2 | 3 => Some(Key::Pass),
        _ => None,
    };
    if let Some(key) = key {
        if let Some(message) = press(app, key) {
            handle.send(message);
        }
        progressed = true;
    }
    progressed
}

/// 发送一个按键，返回需要发给服务端的消息。
fn press(app: &mut OnlineApp, key: Key) -> Option<ClientMessage> {
    app.update(Event::Key(key))
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Send(message) => Some(message),
            _ => None,
        })
}

/// 只处理网络事件、不走子；连接成功时重新发送 `Hello`（含断线恢复意图）。
fn pump_messages(app: &mut OnlineApp, handle: &NetworkHandle) -> bool {
    let mut progressed = false;
    while let Ok(event) = handle.incoming.try_recv() {
        match event {
            NetEvent::Connected => {
                handle.send(app.on_connected());
            }
            NetEvent::Message(message) => {
                for reply in app.on_server_message(message) {
                    handle.send(reply);
                }
            }
            NetEvent::Disconnected(status) => panic!("network error: {status}"),
        }
        progressed = true;
    }
    progressed
}

/// 只处理消息，遇到断线不 panic（用于主动制造的断线场景）。
fn pump_quiet(app: &mut OnlineApp, handle: &NetworkHandle) -> bool {
    let mut progressed = false;
    while let Ok(event) = handle.incoming.try_recv() {
        match event {
            NetEvent::Connected => {
                handle.send(app.on_connected());
            }
            NetEvent::Message(message) => {
                for reply in app.on_server_message(message) {
                    handle.send(reply);
                }
            }
            NetEvent::Disconnected(_) => {}
        }
        progressed = true;
    }
    progressed
}

/// 反复泵消息直到满足条件或超时。
fn wait_until(
    app: &mut OnlineApp,
    handle: &NetworkHandle,
    predicate: impl Fn(&OnlineApp) -> bool,
    limit: Duration,
    quiet: bool,
) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        let progressed = if quiet {
            pump_quiet(app, handle)
        } else {
            pump_messages(app, handle)
        };
        if predicate(app) {
            return true;
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    predicate(app)
}

/// 启动真实服务端，返回**裸** `host:port`，以覆盖局域网手动输入 IP 的路径
/// （`OnlineApp` 底层的 `normalize_server_url` 会补 `ws://` 与 `/ws`）。
async fn spawn_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = weiqi_session::serve(listener, weiqi_session::new_state()).await;
    });
    address.to_string()
}

/// 以自定义 shutdown 启动“内嵌 host”，返回 `(地址, 关闭句柄, 服务任务)`。
async fn spawn_embedded_host() -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("local addr");
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        weiqi_session::serve_with_shutdown(listener, weiqi_session::new_state(), async {
            let _ = shutdown_rx.await;
        })
        .await
    });
    (address.to_string(), shutdown, task)
}

/// 完整走一遍“开局 → 落子 → 一方断线 → 对手继续落子 → 断线方在宽限内恢复”的脚本。
///
/// 只依赖服务端地址，因此既能跑独立服务端，也能跑内嵌 host。
fn reconnect_and_resume(url: &str, tag: &str) {
    let black_dir = format!("{tag}-black");
    let white_dir = format!("{tag}-white");
    let mut black = OnlineApp::new(
        identity(&black_dir),
        String::from("black"),
        9,
        7.5,
        TimeControlDto::default(),
    );
    let mut white = OnlineApp::new(
        identity(&white_dir),
        String::from("white"),
        9,
        7.5,
        TimeControlDto::default(),
    );
    let mut black_handle = net::spawn(url.to_string());
    // 先把黑方推进到已认证，确保它的 QueueJoin 先到达服务端（FIFO 匹配 → 执黑）。
    assert!(
        wait_until(
            &mut black,
            &black_handle,
            |app| app.phase() == Phase::Authenticating,
            Duration::from_secs(5),
            false
        ),
        "black must authenticate"
    );
    std::thread::sleep(Duration::from_millis(150));
    let white_handle = net::spawn(url.to_string());

    // 1) 双方进入对局（匹配需要两端都入队，必须同时泵消息）。
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let black_progressed = pump_messages(&mut black, &black_handle);
        let white_progressed = pump_messages(&mut white, &white_handle);
        if black.phase() == Phase::Playing && white.phase() == Phase::Playing {
            break;
        }
        if !black_progressed && !white_progressed {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(black.phase(), Phase::Playing, "black must start playing");
    assert_eq!(white.phase(), Phase::Playing, "white must start playing");

    // 2) 黑方在中心落第一手，双方手数同步到 1。
    let play = press(&mut black, Key::Enter).expect("black must produce a play");
    black_handle.send(play);
    assert!(wait_until(
        &mut black,
        &black_handle,
        |app| app.mov_number() == 1,
        Duration::from_secs(10),
        false
    ));
    assert!(wait_until(
        &mut white,
        &white_handle,
        |app| app.mov_number() == 1,
        Duration::from_secs(10),
        false
    ));

    // 3) 黑方断线（丢弃网络句柄，连接随之关闭）。
    drop(black_handle);
    std::thread::sleep(Duration::from_millis(300));

    // 4) 白方在黑方缺席时继续落子（右移一格避免与中心重提）。
    let _ = press(&mut white, Key::Right);
    let play = press(&mut white, Key::Enter).expect("white must produce a play");
    white_handle.send(play);
    assert!(
        wait_until(
            &mut white,
            &white_handle,
            |app| app.mov_number() == 2,
            Duration::from_secs(10),
            false
        ),
        "white must play while black is away"
    );

    // 5) 黑方重连：Connected → Hello → AuthResponse + Resume。
    black_handle = net::spawn(url.to_string());
    assert!(
        wait_until(
            &mut black,
            &black_handle,
            |app| app.phase() == Phase::Playing && app.mov_number() == 2,
            Duration::from_secs(10),
            true
        ),
        "black must resume into the game"
    );
    assert_eq!(black.history().len(), 2, "resume delivers the full history");
    assert_eq!(white.history().len(), 2, "white keeps the same history");
    assert_eq!(
        black.stones(),
        white.stones(),
        "both clients agree on the board after resume"
    );
    assert_eq!(black.stones().len(), 2, "two stones on the board");
    assert!(
        matches!(black.history()[0], Move::Play(_)),
        "history is replayable"
    );

    // 6) 恢复后继续对局：黑方仍持有座位与行棋权。
    // 白方第二手在中心右侧，黑方连移两格避开已有棋子。
    let _ = press(&mut black, Key::Right);
    let _ = press(&mut black, Key::Right);
    let play = press(&mut black, Key::Enter).expect("black must produce a play");
    black_handle.send(play);
    assert!(
        wait_until(
            &mut black,
            &black_handle,
            |app| app.mov_number() == 3,
            Duration::from_secs(10),
            false
        ),
        "black must keep playing after resume"
    );
    assert!(
        wait_until(
            &mut white,
            &white_handle,
            |app| app.mov_number() == 3,
            Duration::from_secs(10),
            false
        ),
        "white must observe the resumed player's move"
    );
    assert_eq!(
        black.stones(),
        white.stones(),
        "both clients agree after resuming play"
    );

    let _ = std::fs::remove_dir_all(temp_dir(&black_dir));
    let _ = std::fs::remove_dir_all(temp_dir(&white_dir));
}

#[test]
fn two_online_clients_play_a_game_over_websocket() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let url = runtime.block_on(spawn_server());

    let mut black = OnlineApp::new(
        identity("black"),
        String::from("black"),
        9,
        7.5,
        TimeControlDto::default(),
    );
    let mut white = OnlineApp::new(
        identity("white"),
        String::from("white"),
        9,
        7.5,
        TimeControlDto::default(),
    );
    let black_handle = net::spawn(url.clone());
    let white_handle = net::spawn(url);

    let mut black_last = None;
    let mut white_last = None;
    let deadline = Instant::now() + Duration::from_secs(20);

    while Instant::now() < deadline {
        let mut progressed = pump(&mut black, &black_handle, &mut black_last);
        progressed |= pump(&mut white, &white_handle, &mut white_last);

        if black.phase() == Phase::Finished && white.phase() == Phase::Finished {
            break;
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    assert_eq!(black.phase(), Phase::Finished, "black must finish");
    assert_eq!(white.phase(), Phase::Finished, "white must finish");
    let black_result = black.result_text().expect("black has result");
    let white_result = white.result_text().expect("white has result");
    assert_eq!(black_result, white_result, "both clients agree on result");
    assert_eq!(
        black.stones(),
        white.stones(),
        "both clients agree on the board"
    );
    assert_eq!(black.stones().len(), 2, "two stones were played");
    assert_eq!(black.history().len(), 4, "history includes both passes");
    assert_eq!(white.history().len(), 4, "history includes both passes");

    let _ = std::fs::remove_dir_all(temp_dir("black"));
    let _ = std::fs::remove_dir_all(temp_dir("white"));
}

#[test]
fn embedded_host_plays_a_game_and_shuts_down() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let (url, shutdown, serve_task) = runtime.block_on(spawn_embedded_host());

    // 房主（本机）与远程客户端使用同一套参数，先入队者执黑。
    let mut owner = OnlineApp::new(
        identity("host-owner"),
        String::from("owner"),
        9,
        7.5,
        TimeControlDto::default(),
    );
    let mut guest = OnlineApp::new(
        identity("host-guest"),
        String::from("guest"),
        9,
        7.5,
        TimeControlDto::default(),
    );
    let owner_handle = net::spawn(url.clone());
    let guest_handle = net::spawn(url);

    let mut owner_last = None;
    let mut guest_last = None;
    let deadline = Instant::now() + Duration::from_secs(20);

    while Instant::now() < deadline {
        let mut progressed = pump(&mut owner, &owner_handle, &mut owner_last);
        progressed |= pump(&mut guest, &guest_handle, &mut guest_last);

        if owner.phase() == Phase::Finished && guest.phase() == Phase::Finished {
            break;
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    assert_eq!(owner.phase(), Phase::Finished, "host must finish");
    assert_eq!(guest.phase(), Phase::Finished, "guest must finish");
    let owner_result = owner.result_text().expect("host has result");
    let guest_result = guest.result_text().expect("guest has result");
    assert_eq!(owner_result, guest_result, "both clients agree on result");
    assert_eq!(owner.stones(), guest.stones(), "both agree on the board");
    assert_eq!(owner.history().len(), 4, "history includes both passes");

    // 关闭句柄触发优雅关闭：serve 任务必须在超时内结束。
    shutdown.send(()).expect("shutdown receiver alive");
    let exited =
        runtime.block_on(async { tokio::time::timeout(Duration::from_secs(5), serve_task).await });
    let serve_result = exited
        .expect("embedded host must shut down within timeout")
        .expect("serve task must not be cancelled");
    serve_result.expect("serve exits without error");

    let _ = std::fs::remove_dir_all(temp_dir("host-owner"));
    let _ = std::fs::remove_dir_all(temp_dir("host-guest"));
}

#[test]
fn timed_game_times_out_over_websocket() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let url = runtime.block_on(spawn_server());

    let control = TimeControlDto {
        main_secs: 2,
        byoyomi_secs: 0,
        periods: 0,
    };
    let mut black = OnlineApp::new(
        identity("timeout-black"),
        String::from("black"),
        9,
        7.5,
        control,
    );
    let mut white = OnlineApp::new(
        identity("timeout-white"),
        String::from("white"),
        9,
        7.5,
        control,
    );
    let black_handle = net::spawn(url.clone());
    let white_handle = net::spawn(url);

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        // 不用 `||`：两端都必须处理消息；`|=` 会同时求值。
        let mut progressed = pump_messages(&mut black, &black_handle);
        progressed |= pump_messages(&mut white, &white_handle);

        if black.phase() == Phase::Finished && white.phase() == Phase::Finished {
            break;
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    assert_eq!(black.phase(), Phase::Finished, "black must time out");
    assert_eq!(white.phase(), Phase::Finished, "white must time out");
    let black_result = black.result_text().expect("black has result");
    let white_result = white.result_text().expect("white has result");
    assert_eq!(black_result, white_result, "both clients agree on result");
    assert!(
        black_result.to_lowercase().contains("timeout"),
        "result must mention timeout: {black_result}"
    );

    let _ = std::fs::remove_dir_all(temp_dir("timeout-black"));
    let _ = std::fs::remove_dir_all(temp_dir("timeout-white"));
}

#[test]
fn disconnected_client_resumes_within_grace() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let url = runtime.block_on(spawn_server());

    reconnect_and_resume(&url, "resume");
}

#[test]
fn embedded_host_client_resumes_within_grace_and_shuts_down() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    let (url, shutdown, serve_task) = runtime.block_on(spawn_embedded_host());

    reconnect_and_resume(&url, "embedded-resume");

    // 关闭句柄触发优雅关闭：内嵌 host 必须在超时内结束。
    shutdown.send(()).expect("shutdown receiver alive");
    let exited =
        runtime.block_on(async { tokio::time::timeout(Duration::from_secs(5), serve_task).await });
    let serve_result = exited
        .expect("embedded host must shut down within timeout")
        .expect("serve task must not be cancelled");
    serve_result.expect("serve exits without error");
}
