//! WebSocket 网络层：独立线程 + tokio Runtime，主线程通过通道收发。
//!
//! 主线程（TUI）只需要发送 [`ClientMessage`]，并从 [`NetworkHandle::incoming`]
//! 非阻塞地收取 [`NetEvent`]，无需感知异步运行时。连接断开后后台线程会自动重连，
//! 每次连上都会先发 [`NetEvent::Connected`]，由应用层重新握手并按需恢复对局。

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc::{Receiver as TokioReceiver, Sender as TokioSender, channel};
use tokio_tungstenite::tungstenite::Message;

use weiqi_protocol::{ClientMessage, ServerMessage};

/// 发送队列容量；满时丢弃新消息，避免阻塞界面线程。
const OUTGOING_CAPACITY: usize = 64;

/// 断线重连间隔。
const RECONNECT_DELAY: Duration = Duration::from_millis(500);
/// 收包静默上限：应用层 10s 空闲 + 5s 心跳超时 + 5s 余量。
/// 超过后主动断开半开连接，交给外层循环重连；早于服务端 30s 宽限期。
const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// 后台网络线程回传主线程的事件。
#[derive(Debug)]
pub enum NetEvent {
    /// 收到一条服务端消息。
    Message(ServerMessage),
    /// 连接已建立（首次连接与重连都会发送）。
    Connected,
    /// 连接断开或连接失败；后台线程会在短暂等待后自动重连。
    Disconnected(String),
}

/// 已启动的网络连接：发送端与事件接收端。
pub struct NetworkHandle {
    /// 发往服务端的消息（有界，满时丢弃）。
    pub outgoing: TokioSender<ClientMessage>,
    /// 服务端事件（非阻塞 `try_recv`）。
    pub incoming: Receiver<NetEvent>,
}

impl NetworkHandle {
    /// 非阻塞地发送一条消息；队列满或连接已关闭时丢弃。
    pub fn send(&self, message: ClientMessage) {
        if let Err(err) = self.outgoing.try_send(message) {
            eprintln!("dropped outgoing message: {err:?}");
        }
    }
}

/// 在后台线程连接服务端；连接失败与断开通过 [`NetEvent`] 回报并自动重试。
#[must_use]
pub fn spawn(server: String) -> NetworkHandle {
    let (out_tx, out_rx) = channel::<ClientMessage>(OUTGOING_CAPACITY);
    let (in_tx, in_rx) = std::sync::mpsc::channel::<NetEvent>();
    let server = normalize_server_url(&server);

    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let _ = in_tx.send(NetEvent::Disconnected(format!(
                    "failed to start network runtime: {err}"
                )));
                return;
            }
        };
        runtime.block_on(run_network(server, out_rx, in_tx));
    });

    NetworkHandle {
        outgoing: out_tx,
        incoming: in_rx,
    }
}

/// 连接 → 收发 → 断开 → 等待 → 重连；发送端关闭（TUI 退出）时结束。
async fn run_network(
    server: String,
    mut out_rx: TokioReceiver<ClientMessage>,
    in_tx: Sender<NetEvent>,
) {
    loop {
        match tokio_tungstenite::connect_async(&server).await {
            Ok((stream, _response)) => {
                if in_tx.send(NetEvent::Connected).is_err() {
                    return;
                }
                let (mut sink, mut incoming) = stream.split();
                let idle = tokio::time::sleep(READ_IDLE_TIMEOUT);
                tokio::pin!(idle);
                loop {
                    tokio::select! {
                        outgoing = out_rx.recv() => {
                            let Some(message) = outgoing else {
                                return;
                            };
                            let encoded = match serde_json::to_string(&message) {
                                Ok(encoded) => encoded,
                                Err(err) => {
                                    let _ = in_tx.send(NetEvent::Disconnected(format!(
                                        "failed to encode message: {err}"
                                    )));
                                    break;
                                }
                            };
                            if let Err(err) = sink.send(Message::Text(encoded.into())).await {
                                let _ = in_tx.send(NetEvent::Disconnected(format!(
                                    "connection lost while sending: {err}"
                                )));
                                break;
                            }
                        }
                        item = incoming.next() => {
                            idle.as_mut().reset(tokio::time::Instant::now() + READ_IDLE_TIMEOUT);
                            match item {
                                Some(Ok(Message::Text(text))) => {
                                    match serde_json::from_str::<ServerMessage>(&text) {
                                        Ok(message) => {
                                            if in_tx.send(NetEvent::Message(message)).is_err() {
                                                return;
                                            }
                                        }
                                        Err(err) => {
                                            eprintln!("ignored malformed server message: {err}");
                                        }
                                    }
                                }
                                Some(Ok(Message::Close(_))) => {
                                    let _ = in_tx.send(NetEvent::Disconnected(String::from(
                                        "server closed the connection",
                                    )));
                                    break;
                                }
                                Some(Ok(_)) => {}
                                Some(Err(err)) => {
                                    let _ = in_tx.send(NetEvent::Disconnected(format!(
                                        "connection lost: {err}"
                                    )));
                                    break;
                                }
                                None => {
                                    let _ = in_tx.send(NetEvent::Disconnected(String::from(
                                        "connection closed",
                                    )));
                                    break;
                                }
                            }
                        }
                        () = &mut idle => {
                            let _ = in_tx.send(NetEvent::Disconnected(String::from(
                                "connection idle timeout",
                            )));
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                if in_tx
                    .send(NetEvent::Disconnected(format!("connection failed: {err}")))
                    .is_err()
                {
                    return;
                }
            }
        }

        // 等待重连；发送端关闭时立即结束，避免 TUI 退出后空转。
        tokio::select! {
            () = tokio::time::sleep(RECONNECT_DELAY) => {}
            outgoing = out_rx.recv() => {
                if outgoing.is_none() {
                    return;
                }
            }
        }
    }
}

/// 把 `host:port`、`ws://host:port` 或带结尾斜杠的地址规范化为 WebSocket 端点 `/ws`。
///
/// 未写协议时默认补 `ws://`，方便局域网手动输入裸 IP；用户已经在地址里写了路径
/// （如 `ws://host/custom`）时保持原样。
#[must_use]
pub fn normalize_server_url(server: &str) -> String {
    let trimmed = server.trim().trim_end_matches('/');
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("ws://{trimmed}")
    };
    let rest = with_scheme
        .split_once("://")
        .map_or(with_scheme.as_str(), |(_scheme, rest)| rest);
    if rest.contains('/') {
        with_scheme
    } else {
        format!("{with_scheme}/ws")
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_server_url;

    #[test]
    fn appends_ws_path_to_bare_host() {
        assert_eq!(
            normalize_server_url("ws://127.0.0.1:8080"),
            "ws://127.0.0.1:8080/ws"
        );
        assert_eq!(
            normalize_server_url("ws://127.0.0.1:8080/"),
            "ws://127.0.0.1:8080/ws"
        );
        assert_eq!(
            normalize_server_url("ws://127.0.0.1:8080/ws"),
            "ws://127.0.0.1:8080/ws"
        );
        assert_eq!(
            normalize_server_url("ws://example.com/custom"),
            "ws://example.com/custom"
        );
    }

    #[test]
    fn defaults_bare_host_port_to_ws_scheme() {
        assert_eq!(
            normalize_server_url("192.168.1.5:8080"),
            "ws://192.168.1.5:8080/ws"
        );
        assert_eq!(
            normalize_server_url("192.168.1.5:8080/"),
            "ws://192.168.1.5:8080/ws"
        );
        assert_eq!(
            normalize_server_url("localhost:8080"),
            "ws://localhost:8080/ws"
        );
        assert_eq!(
            normalize_server_url("  192.168.1.5:8080  "),
            "ws://192.168.1.5:8080/ws"
        );
        assert_eq!(normalize_server_url("[::1]:8080"), "ws://[::1]:8080/ws");
    }

    #[test]
    fn keeps_existing_scheme_and_path() {
        assert_eq!(
            normalize_server_url("wss://example.com/ws"),
            "wss://example.com/ws"
        );
        assert_eq!(
            normalize_server_url("wss://example.com"),
            "wss://example.com/ws"
        );
    }
}
