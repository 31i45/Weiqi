//! Stage 2 场景闭环：保存→复盘、人机对局、联网再战。
//!
//! 与 `e2e.rs` 互补：这里验证产品场景，而不是单个状态机方法。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::net::TcpListener;

use weiqi_ai::{AiConfig, AiLevel, HeuristicEngine};
use weiqi_client::app_core::{App, Effect, EngineEvent, EngineRequest, EngineResponse, Event, Key};
use weiqi_client::app_local::LocalApp;
use weiqi_client::app_online::{OnlineApp, Phase};
use weiqi_client::app_review::ReviewApp;
use weiqi_client::net::{self, NetEvent, NetworkHandle};
use weiqi_core::{GameConfig, TimeControl};
use weiqi_engine::Engine;
use weiqi_identity::DeviceIdentity;
use weiqi_protocol::{ClientMessage, TimeControlDto};

fn temp_path(tag: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "weiqi-scenario-{}-{tag}-{:?}.sgf",
        std::process::id(),
        std::thread::current().id()
    ));
    path
}

fn press_local(app: &mut LocalApp, key: Key) {
    app.update(Event::Key(key));
}

/// 执行 `Save`（Enter 确认）副作用并写出 SGF。
fn save_local(app: &mut LocalApp, path: &Path) {
    app.set_save_path(Some(path.to_path_buf()));
    let _ = app.update(Event::Key(Key::Save));
    let effect = app
        .update(Event::Key(Key::Enter))
        .into_iter()
        .next()
        .expect("save must emit an effect");
    let Effect::SaveSgf {
        path: emitted,
        record,
        metadata,
    } = effect
    else {
        panic!("expected SaveSgf");
    };
    assert_eq!(emitted, path);
    std::fs::write(
        emitted,
        weiqi_core::sgf::write_with_metadata(&record, &metadata),
    )
    .expect("write sgf");
}

fn engine_request(effects: Vec<Effect>) -> EngineRequest {
    effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Engine(request) => Some(request),
            _ => None,
        })
        .expect("expected an engine request")
}

fn run_hard_engine(request: &EngineRequest) -> EngineEvent {
    let mut engine = HeuristicEngine::new(AiConfig {
        level: AiLevel::Hard,
        seed: 2026,
    });
    EngineEvent {
        id: request.id,
        result: engine
            .genmove(&request.states[0], request.budget)
            .map(EngineResponse::Move),
    }
}

/// 场景 1：本地对局 → 保存 SGF → 复盘逐步查看。
#[test]
fn local_game_saves_and_reviews() {
    let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
    app.move_cursor(-4, -4);
    press_local(&mut app, Key::Enter);
    app.move_cursor(2, 0);
    press_local(&mut app, Key::Enter);
    app.move_cursor(0, 2);
    press_local(&mut app, Key::Enter);
    press_local(&mut app, Key::Pass);
    press_local(&mut app, Key::Enter);

    let path = temp_path("local-review");
    save_local(&mut app, &path);
    let text = std::fs::read_to_string(&path).expect("read sgf");
    std::fs::remove_file(&path).expect("remove sgf");

    let mut review = ReviewApp::load(&text).expect("load sgf");
    review.set_language(weiqi_client::app_core::Language::En);
    assert_eq!(review.index(), 0);
    assert_eq!(review.total(), 4);
    assert_eq!(review.current_state().move_number(), 0);

    while !review.is_end() {
        review.step_forward();
    }
    assert_eq!(review.index(), 4);
    assert_eq!(
        review.current_state().move_number(),
        app.game().move_number()
    );
    assert_eq!(review.current_state().captures(), app.game().captures());
    assert_eq!(review.current_state().to_move(), app.game().to_move());
    let status = review.status_line();
    let (position, _) = status.split_once(" | ").expect("status parts");
    assert!(
        position.starts_with("move 4/4"),
        "unexpected status: {position}"
    );

    review.step_forward();
    assert_eq!(review.index(), 4, "越界钳制");
    review.to_start();
    assert_eq!(review.index(), 0);
}

/// 场景 2：人机对局 → AI 应手 → 保存 → 可复盘。
#[test]
fn human_vs_ai_game_progresses_and_saves() {
    let mut app = LocalApp::with_ai(
        GameConfig::with_komi(9, 7.5).expect("config"),
        TimeControl::unlimited(),
        Some(AiConfig {
            level: AiLevel::Hard,
            seed: 2026,
        }),
        weiqi_core::Color::Black,
    );

    app.move_cursor(-4, -4);
    let request = engine_request(app.update(Event::Key(Key::Enter)));
    app.update(Event::Engine(run_hard_engine(&request)));
    assert_eq!(app.game().move_number(), 2);
    assert_eq!(app.game().to_move(), weiqi_core::Color::Black);

    press_local(&mut app, Key::Pass);
    let request = engine_request(app.update(Event::Key(Key::Enter)));
    app.update(Event::Engine(run_hard_engine(&request)));
    assert_eq!(app.game().move_number(), 4);

    let path = temp_path("ai-save");
    save_local(&mut app, &path);
    let text = std::fs::read_to_string(&path).expect("read sgf");
    std::fs::remove_file(&path).expect("remove sgf");

    let review = ReviewApp::load(&text).expect("ai game must be reviewable");
    assert_eq!(review.total(), 4);
}

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("weiqi-req-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn identity(tag: &str) -> DeviceIdentity {
    DeviceIdentity::load_or_create_in(&temp_dir(tag)).expect("create identity")
}

/// 处理网络事件；如轮到本端，按脚本走一手（0 中心、1 右移落子、其余 Pass）。
fn pump_scripted(app: &mut OnlineApp, handle: &NetworkHandle, last_acted: &mut Option<u32>) {
    while let Ok(event) = handle.incoming.try_recv() {
        match event {
            NetEvent::Connected => handle.send(app.on_connected()),
            NetEvent::Message(message) => {
                for reply in app.on_server_message(message) {
                    handle.send(reply);
                }
            }
            NetEvent::Disconnected(status) => panic!("network error: {status}"),
        }
    }

    if app.phase() != Phase::Playing || !app.is_my_turn() {
        return;
    }
    let mov = app.mov_number();
    if *last_acted == Some(mov) {
        return;
    }
    *last_acted = Some(mov);

    let key = match mov {
        0 => Some(Key::Enter),
        1 => {
            let _ = press_online(app, Key::Right);
            Some(Key::Enter)
        }
        _ => Some(Key::Pass),
    };
    if let Some(key) = key {
        if let Some(message) = press_online(app, key) {
            handle.send(message);
        }
    }
}

fn press_online(app: &mut OnlineApp, key: Key) -> Option<ClientMessage> {
    app.update(Event::Key(key))
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Send(message) => Some(message),
            _ => None,
        })
}

/// 只转发网络消息，不落子。
fn pump_messages(app: &mut OnlineApp, handle: &NetworkHandle) {
    while let Ok(event) = handle.incoming.try_recv() {
        match event {
            NetEvent::Connected => handle.send(app.on_connected()),
            NetEvent::Message(message) => {
                for reply in app.on_server_message(message) {
                    handle.send(reply);
                }
            }
            NetEvent::Disconnected(status) => panic!("network error: {status}"),
        }
    }
}

/// 场景 3：联网终局 → `n` 再战 → 新对局开始。
#[test]
fn online_rematch_starts_a_new_game() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build runtime");

    let address = runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = weiqi_session::serve(listener, weiqi_session::new_state()).await;
        });
        address
    });
    let url = format!("ws://{address}");

    let mut black = OnlineApp::new(
        identity("rematch-black"),
        String::from("black"),
        9,
        7.5,
        TimeControlDto::default(),
    );
    let mut white = OnlineApp::new(
        identity("rematch-white"),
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
        pump_scripted(&mut black, &black_handle, &mut black_last);
        pump_scripted(&mut white, &white_handle, &mut white_last);
        if black.phase() == Phase::Finished && white.phase() == Phase::Finished {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(black.phase(), Phase::Finished, "first game must finish");
    assert_eq!(white.phase(), Phase::Finished, "first game must finish");

    // 双方按 `n` 再战。
    for (app, handle) in [(&mut black, &black_handle), (&mut white, &white_handle)] {
        let message = press_online(app, Key::Requeue).expect("requeue must produce QueueJoin");
        handle.send(message);
    }
    assert_eq!(black.phase(), Phase::Queued);
    assert_eq!(white.phase(), Phase::Queued);
    assert!(black.stones().is_empty(), "old board must be cleared");

    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        pump_messages(&mut black, &black_handle);
        pump_messages(&mut white, &white_handle);
        if black.phase() == Phase::Playing && white.phase() == Phase::Playing {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(black.phase(), Phase::Playing, "rematch must start");
    assert_eq!(white.phase(), Phase::Playing, "rematch must start");
    for app in [&black, &white] {
        assert_eq!(app.mov_number(), 0, "new game starts from move 0");
        assert!(
            app.stones().is_empty(),
            "new game starts from an empty board"
        );
        assert!(
            app.result_text().is_none(),
            "previous result must be cleared"
        );
    }

    let _ = std::fs::remove_dir_all(temp_dir("rematch-black"));
    let _ = std::fs::remove_dir_all(temp_dir("rematch-white"));
}
