//! 联网对局与内嵌房主（LAN；本地完美化期间冻结，仅做兼容性维护）。

use std::io::Write;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ratatui::crossterm::event::KeyCode;
use tokio::net::TcpListener;

use weiqi_client::app_core::{App, Effect, Event, Key};
use weiqi_client::app_online::OnlineApp;
use weiqi_client::net::{self, NetworkHandle};
use weiqi_client::ui;
use weiqi_identity::DeviceIdentity;
use weiqi_protocol::TimeControlDto;
use weiqi_session::{Admission, DEFAULT_RESUME_GRACE, HostControl, PendingJoin};

use crate::run::{TerminalGuard, map_key, new_terminal, read_key, read_key_code};

/// 执行联网对局的副作用；返回是否退出。
pub(crate) fn drain_online(effects: Vec<Effect>, handle: &NetworkHandle) -> bool {
    for effect in effects {
        match effect {
            Effect::Quit => return true,
            Effect::Send(message) => handle.send(message),
            // 联网模式不请求引擎；忽略本地持久化副作用，防止接口扩展后静默卡死。
            Effect::Engine(_)
            | Effect::SaveSgf { .. }
            | Effect::SaveSgfTree { .. }
            | Effect::Autosave(_)
            | Effect::LocalFinished(_)
            | Effect::ReviewRequest { .. } => {}
        }
    }
    false
}

/// 内嵌 host 时按键读取的超时，保证待确认请求能被及时显示与响应。
pub(crate) const HOST_KEY_POLL: Duration = Duration::from_millis(100);

/// 内嵌 host 的按键读取：存在待确认请求时先处理 `y` 放行 / `n` 拒绝。
pub(crate) fn read_host_key(
    host: &HostControl,
    app: &mut OnlineApp,
    join_request: &mut Option<PendingJoin>,
) -> Result<Option<Key>> {
    let Some((code, modifiers)) = read_key_code(HOST_KEY_POLL)? else {
        return Ok(None);
    };
    if matches!(code, KeyCode::Char('y') | KeyCode::Char('n')) {
        if let Some(join) = join_request.take() {
            let accept = code == KeyCode::Char('y');
            let changed = if accept {
                host.accept(join.id)
            } else {
                host.decline(join.id)
            };
            let notice = match (accept, changed) {
                (true, true) => format!("accepted {}", join.display_name),
                (false, true) => format!("declined {}", join.display_name),
                _ => format!("{} is no longer waiting", join.display_name),
            };
            app.set_host_notice(Some(notice));
            return Ok(None);
        }
    }
    Ok(map_key(code, modifiers))
}

pub(crate) fn run_online(
    server: String,
    name: Option<String>,
    size: u8,
    komi: f32,
    time_control: TimeControlDto,
    host: Option<HostControl>,
) -> Result<()> {
    let identity = DeviceIdentity::load_or_create().context("failed to load device identity")?;
    let display_name = name.unwrap_or_else(|| identity.display_name().to_string());
    let mut app = OnlineApp::new(identity, display_name, size, komi, time_control);

    let handle = net::spawn(server);

    let _guard = TerminalGuard::enter()?;
    let mut terminal = new_terminal()?;

    let mut join_request: Option<PendingJoin> = None;

    loop {
        // 内嵌 host：非阻塞收取待确认请求并显示在状态栏。
        if let Some(host) = host.as_ref() {
            if join_request.is_none() {
                if let Some(join) = host.try_recv() {
                    app.set_host_notice(Some(format!(
                        "join request from {} — y accept / n decline",
                        join.display_name
                    )));
                    join_request = Some(join);
                }
            }
        }

        let mut quit = false;
        for event in handle.incoming.try_iter() {
            let effects = app.update(Event::Net(event));
            quit |= drain_online(effects, &handle);
        }
        let effects = app.update(Event::Tick(Instant::now()));
        quit |= drain_online(effects, &handle);

        terminal.draw(|frame| ui::render(frame, &app.view()))?;
        if quit {
            break;
        }

        let key = match host.as_ref() {
            Some(host) => read_host_key(host, &mut app, &mut join_request)?,
            None => read_key()?,
        };
        let Some(key) = key else {
            continue;
        };
        let effects = app.update(Event::Key(key));
        if drain_online(effects, &handle) {
            break;
        }
    }
    Ok(())
}

/// `weiqi host` 打印给对手与本机的连接信息。
pub(crate) struct HostEndpoints {
    /// 对手应使用的 WebSocket 地址。
    ws_url: String,
    /// 对手可直接执行的连接命令。
    connect_hint: String,
    /// 通配监听时供本机调试的回环地址。
    loopback: Option<String>,
    /// 未能探测局域网 IP 时的提示。
    warning: Option<String>,
}

/// 根据实际监听地址与探测到的局域网 IP 生成连接提示。
///
/// 具体 IP 直接使用；`0.0.0.0`/`[::]` 等通配地址优先使用探测到的局域网 IP，
/// 探测失败时退回 `127.0.0.1` 并给出显式警告。
pub(crate) fn host_endpoints(addr: SocketAddr, lan_ip: Option<IpAddr>) -> HostEndpoints {
    let port = addr.port();
    if !addr.ip().is_unspecified() {
        let host = url_host(addr.ip());
        return HostEndpoints {
            ws_url: format!("ws://{host}:{port}/ws"),
            connect_hint: format!("weiqi connect --server {host}:{port}"),
            loopback: None,
            warning: None,
        };
    }
    match lan_ip {
        Some(ip) => {
            let host = url_host(ip);
            HostEndpoints {
                ws_url: format!("ws://{host}:{port}/ws"),
                connect_hint: format!("weiqi connect --server {host}:{port}"),
                loopback: Some(format!("127.0.0.1:{port}")),
                warning: None,
            }
        }
        None => HostEndpoints {
            ws_url: format!("ws://127.0.0.1:{port}/ws"),
            connect_hint: format!("weiqi connect --server 127.0.0.1:{port}"),
            loopback: None,
            warning: Some(String::from("未能自动探测局域网 IP，请手动使用本机 IP")),
        },
    }
}

/// 把 IP 格式化为 URL host（IPv6 需要方括号）。
pub(crate) fn url_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    }
}

/// 用无流量的 UDP `connect` 探测本机在默认路由上的 IPv4 地址。
pub(crate) fn detect_lan_ipv4() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// 把连接提示写到终端后立即刷新，确保进入备用屏幕前用户已看到。
pub(crate) fn print_host_endpoints(endpoints: &HostEndpoints) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "weiqi host: 对局服务已启动");
    let _ = writeln!(out, "  对手连接地址: {}", endpoints.ws_url);
    let _ = writeln!(out, "  对手命令: {}", endpoints.connect_hint);
    if let Some(loopback) = &endpoints.loopback {
        let _ = writeln!(out, "  本机调试: ws://{loopback}/ws");
    }
    if let Some(warning) = &endpoints.warning {
        let _ = writeln!(out, "warning: {warning}");
    }
    let _ = out.flush();
}

/// `weiqi host`：后台 runtime 内嵌权威会话，本机作为玩家通过回环地址进入同一对局。
pub(crate) fn run_host(
    bind: String,
    name: Option<String>,
    size: u8,
    komi: f32,
    time_control: TimeControlDto,
) -> Result<()> {
    // 房主身份必须与服务端会话里看到的 PlayerId 一致，才能自动放行自己的入队。
    let identity = DeviceIdentity::load_or_create().context("failed to load device identity")?;
    let host_player_id = identity.player_id().to_string();

    let (ready_tx, ready_rx) = mpsc::channel::<std::io::Result<(SocketAddr, HostControl)>>();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let display_bind = bind.clone();

    // 监听与会话运行在独立线程的 runtime 中，TUI 渲染循环不被阻塞。
    let server = std::thread::Builder::new()
        .name(String::from("weiqi-host"))
        .spawn(move || -> Result<()> {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return Ok(());
                }
            };
            runtime.block_on(async move {
                let listener = match TcpListener::bind(&bind).await {
                    Ok(listener) => listener,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return Ok(());
                    }
                };
                let address = match listener.local_addr() {
                    Ok(address) => address,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return Ok(());
                    }
                };
                let (state, control) = weiqi_session::new_host_state(
                    Admission::Confirm { host_player_id },
                    DEFAULT_RESUME_GRACE,
                );
                if ready_tx.send(Ok((address, control))).is_err() {
                    // 主线程已放弃等待（例如提前退出），无需启动服务。
                    return Ok(());
                }
                weiqi_session::serve_with_shutdown(listener, state, async {
                    let _ = shutdown_rx.await;
                })
                .await
                .context("host serve failed")
            })
        })
        .context("failed to spawn host thread")?;

    // 端口为 0 时以 `local_addr()` 回传的实际端口为准。
    let (address, host) = match ready_rx.recv() {
        Ok(Ok(reachable)) => reachable,
        Ok(Err(err)) => {
            let _ = server.join();
            return Err(err).with_context(|| format!("failed to bind host on {display_bind}"));
        }
        Err(_) => {
            let _ = server.join();
            bail!("host server exited before reporting its address");
        }
    };

    let lan_ip = if address.ip().is_unspecified() {
        detect_lan_ipv4()
    } else {
        None
    };
    print_host_endpoints(&host_endpoints(address, lan_ip));

    let result = run_online(
        format!("127.0.0.1:{}", address.port()),
        name,
        size,
        komi,
        time_control,
        Some(host),
    );

    // 无论对局是否出错都先关闭监听并回收后台线程，避免任务泄漏。
    let _ = shutdown_tx.send(());
    let server_result = match server.join() {
        Ok(result) => result,
        Err(_) => bail!("host server thread panicked"),
    };
    result?;
    server_result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_endpoints_use_concrete_ip() {
        let addr: SocketAddr = "192.168.1.5:8080".parse().expect("addr");
        let endpoints = host_endpoints(addr, Some(IpAddr::from([10, 0, 0, 1])));
        assert_eq!(endpoints.ws_url, "ws://192.168.1.5:8080/ws");
        assert_eq!(
            endpoints.connect_hint,
            "weiqi connect --server 192.168.1.5:8080"
        );
        assert!(endpoints.loopback.is_none());
        assert!(endpoints.warning.is_none());
    }

    #[test]
    fn host_endpoints_prefer_detected_lan_ip_for_wildcard() {
        let addr: SocketAddr = "0.0.0.0:8080".parse().expect("addr");
        let endpoints = host_endpoints(addr, Some(IpAddr::from([192, 168, 1, 7])));
        assert_eq!(endpoints.ws_url, "ws://192.168.1.7:8080/ws");
        assert_eq!(
            endpoints.connect_hint,
            "weiqi connect --server 192.168.1.7:8080"
        );
        assert_eq!(endpoints.loopback.as_deref(), Some("127.0.0.1:8080"));
        assert!(endpoints.warning.is_none());

        let v6: SocketAddr = "[::]:9000".parse().expect("addr");
        let endpoints = host_endpoints(v6, Some(IpAddr::from([192, 168, 1, 7])));
        assert_eq!(endpoints.ws_url, "ws://192.168.1.7:9000/ws");
    }

    #[test]
    fn host_endpoints_warn_when_lan_probe_fails() {
        let addr: SocketAddr = "0.0.0.0:8080".parse().expect("addr");
        let endpoints = host_endpoints(addr, None);
        assert_eq!(endpoints.ws_url, "ws://127.0.0.1:8080/ws");
        assert_eq!(
            endpoints.connect_hint,
            "weiqi connect --server 127.0.0.1:8080"
        );
        assert!(endpoints.loopback.is_none());
        assert!(
            endpoints
                .warning
                .as_deref()
                .is_some_and(|warning| warning.contains("未能自动探测局域网 IP")),
            "warning should explain the failed probe: {:?}",
            endpoints.warning
        );
    }
}
