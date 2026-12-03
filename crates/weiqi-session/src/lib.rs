//! 可嵌入的权威会话与对局状态机。
//!
//! 提供 `GET /health` 健康检查与 `GET /ws` WebSocket 入口，按
//! `Hello（版本协商）→ 认证 → 入队 → 开局 → 对局 →（断线宽限 / 恢复）→ 结束`
//! 驱动会话状态机。
//!
//! 协议为 v3：每条对局消息携带 `game_id` 与 `seq`，开局与恢复携带完整历史
//! `moves`，增量状态不再携带整盘棋子。会话写通道有界（[`WRITER_QUEUE`]），
//! 慢消费者会被主动断开，避免无界内存增长。
//!
//! 会话、匹配队列与对局表统一由 [`std::sync::Mutex`] 保护的 [`Inner`] 持有；
//! 所有锁内逻辑都是同步的，消息在释放锁之后再投递，避免持锁 `.await`。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use rand_core::{OsRng, RngCore};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{Sender, error::TrySendError};

use weiqi_core::{
    ClockEvent, Color, GameClock, GameConfig, GameState, PlayerClockView, TimeControl, TimeSystem,
};
use weiqi_identity::{NonceStore, PlayerId, auth_message, verify_signature};
use weiqi_protocol::{
    CAPABILITY_HISTORY, CAPABILITY_RESUME, CapturesDto, ClientMessage, ClockStateDto, EndReasonDto,
    ErrorCode, GameConfigDto, GameResultDto, MAX_FRAME_BYTES, MIN_SUPPORTED_VERSION,
    PROTOCOL_VERSION, PlayerClockDto, Ruleset, ServerMessage, StateDto, TimeControlDto, WireColor,
    WireMove, max_moves_for_size, negotiate_version, sanitize_display_name,
};

pub mod convert;

/// 挑战 nonce 的有效期。
const NONCE_TTL: Duration = Duration::from_secs(60);
/// 贴目允许的最小值。
const MIN_KOMI: f32 = 0.0;
/// 贴目允许的最大值。
const MAX_KOMI: f32 = 100.0;
/// 每次读秒允许的最大秒数。
const MAX_BYOYOMI_SECS: u32 = 3600;
/// 允许的最大读秒次数。
const MAX_PERIODS: u32 = 10;
/// 计时任务的推进间隔。
const CLOCK_TICK: Duration = Duration::from_secs(1);
/// 默认断线恢复宽限。
pub const DEFAULT_RESUME_GRACE: Duration = Duration::from_secs(30);
/// 默认监听地址（仅本机回环）。
pub const DEFAULT_BIND: &str = "127.0.0.1:8080";
/// 每个会话写通道的容量。
const WRITER_QUEUE: usize = 64;
/// 关闭连接时等待写任务清空队列的上限。
const WRITER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

type SessionId = u64;

/// 入队准入策略。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Admission {
    /// 自动匹配：入队即参与撮合（独立服务端与测试使用）。
    #[default]
    Auto,
    /// 房主确认：非房主的入队请求先转为待确认事件，由内嵌 host 放行。
    Confirm { host_player_id: String },
}

/// 一条待房主确认的入队请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingJoin {
    /// 本次待确认请求的标识；重复入队会分配新 id。
    pub id: u64,
    /// 请求方的已认证 `PlayerId`。
    pub player_id: String,
    /// 请求方的显示名（可能为空）。
    pub display_name: String,
}

/// 内嵌 host 的控制端：接收待确认请求并放行或拒绝。
pub struct HostControl {
    state: AppState,
    pending: std::sync::mpsc::Receiver<PendingJoin>,
}

impl HostControl {
    /// 非阻塞取出下一条待确认请求。
    #[must_use]
    pub fn try_recv(&self) -> Option<PendingJoin> {
        self.pending.try_recv().ok()
    }

    /// 放行一条待确认请求并进入匹配。
    ///
    /// 未知、已过期或已断开的会话返回 `false`，不会误放行。
    pub fn accept(&self, id: u64) -> bool {
        let outgoing = {
            let mut inner = self.state.lock_inner();
            let Some(entry) = inner.pending.remove(&id) else {
                return false;
            };
            let admissible = inner
                .sessions
                .get(&entry.session)
                .is_some_and(|session| session.player_id.is_some() && session.game_id.is_none());
            if !admissible {
                return false;
            }
            enqueue_and_match(
                &self.state,
                &mut inner,
                entry.session,
                entry.board_size,
                entry.ruleset,
                entry.komi,
                entry.time_control,
            )
        };
        dispatch(outgoing);
        true
    }

    /// 拒绝一条待确认请求：回 `Busy`/`host declined` 并结束入队状态，不断开连接。
    ///
    /// 未知或已断开的会话返回 `false`。
    pub fn decline(&self, id: u64) -> bool {
        let outgoing = {
            let mut inner = self.state.lock_inner();
            let Some(entry) = inner.pending.remove(&id) else {
                return false;
            };
            // 拒绝后绝不能残留队列条目，否则后续会被“幽灵”请求撮合。
            inner.queue.retain(|queued| queued.session != entry.session);
            if !inner.sessions.contains_key(&entry.session) {
                return false;
            }
            let mut outgoing = Vec::new();
            push_message(
                &inner,
                &mut outgoing,
                entry.session,
                error(ErrorCode::Busy, "host declined"),
            );
            outgoing
        };
        dispatch(outgoing);
        true
    }
}

/// 一次待确认的入队参数。
struct PendingQueue {
    session: SessionId,
    board_size: u8,
    ruleset: Ruleset,
    komi: f32,
    time_control: TimeControlDto,
}

/// 一个会话的投递端：有界写通道与慢消费者关闭信号。
#[derive(Clone)]
struct Outbound {
    sender: Sender<ServerMessage>,
    close: Arc<tokio::sync::Notify>,
}

/// 待投递的一条消息。
type Outgoing = (Outbound, ServerMessage);

/// 一个已建立的 WebSocket 会话。
struct Session {
    outbound: Outbound,
    version: u16,
    display_name: String,
    pending_public_key: Option<String>,
    pending_nonce: Option<String>,
    player_id: Option<String>,
    game_id: Option<String>,
    color: Option<Color>,
}

/// 匹配队列中的一项。
struct QueueEntry {
    session: SessionId,
    board_size: u8,
    ruleset: Ruleset,
    komi_bits: u32,
    time_control: TimeControlDto,
}

/// 一局进行中的对局。
struct Game {
    state: GameState,
    clock: GameClock,
    config: GameConfigDto,
    black: Option<SessionId>,
    white: Option<SessionId>,
    /// 座位所属的已认证 PlayerId；恢复时必须与之一致。
    black_player: String,
    white_player: String,
    black_token: String,
    white_token: String,
    moves: Vec<WireMove>,
    last_move: Option<WireMove>,
    /// 已断线、仍在宽限期的玩家。
    disconnected: HashMap<Color, Instant>,
}

impl Game {
    fn token_mut(&mut self, color: Color) -> &mut String {
        match color {
            Color::Black => &mut self.black_token,
            Color::White => &mut self.white_token,
        }
    }

    fn session(&self, color: Color) -> Option<SessionId> {
        match color {
            Color::Black => self.black,
            Color::White => self.white,
        }
    }

    fn player(&self, color: Color) -> &str {
        match color {
            Color::Black => &self.black_player,
            Color::White => &self.white_player,
        }
    }

    fn set_session(&mut self, color: Color, session: Option<SessionId>) {
        match color {
            Color::Black => self.black = session,
            Color::White => self.white = session,
        }
    }

    fn players(&self) -> impl Iterator<Item = SessionId> + '_ {
        [self.black, self.white].into_iter().flatten()
    }
}

/// 受互斥锁保护的全部可变服务端状态。
#[derive(Default)]
struct Inner {
    next_session_id: SessionId,
    next_game_serial: u64,
    next_admission_id: u64,
    sessions: HashMap<SessionId, Session>,
    queue: Vec<QueueEntry>,
    pending: HashMap<u64, PendingQueue>,
    games: HashMap<String, Game>,
}

/// 服务端共享状态。
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Mutex<Inner>>,
    nonces: Arc<NonceStore>,
    resume_grace: Duration,
    admission: Admission,
    pending_sender: Option<std::sync::mpsc::Sender<PendingJoin>>,
}

impl AppState {
    /// 获取内部状态锁；锁中毒时继续使用内部数据而不是 panic。
    fn lock_inner(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 创建初始服务端状态（断线宽限为 [`DEFAULT_RESUME_GRACE`]）。
#[must_use]
pub fn new_state() -> AppState {
    new_state_with_grace(DEFAULT_RESUME_GRACE)
}

/// 以指定断线宽限创建初始状态，便于测试快速触发判负。
#[must_use]
pub fn new_state_with_grace(resume_grace: Duration) -> AppState {
    AppState {
        inner: Arc::new(Mutex::new(Inner::default())),
        nonces: Arc::new(NonceStore::new(NONCE_TTL)),
        resume_grace,
        admission: Admission::Auto,
        pending_sender: None,
    }
}

/// 以指定准入策略创建状态，并返回内嵌 host 的控制端。
///
/// `Admission::Auto` 与 [`new_state_with_grace`] 行为一致。
#[must_use]
pub fn new_host_state(admission: Admission, grace: Duration) -> (AppState, HostControl) {
    let (pending_sender, pending) = std::sync::mpsc::channel();
    let state = AppState {
        inner: Arc::new(Mutex::new(Inner::default())),
        nonces: Arc::new(NonceStore::new(NONCE_TTL)),
        resume_grace: grace,
        admission,
        pending_sender: Some(pending_sender),
    };
    let control = HostControl {
        state: state.clone(),
        pending,
    };
    (state, control)
}

/// 构建路由，供 `serve` 与集成测试使用。
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ws", get(ws_upgrade))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}

/// 从命令行参数解析 `--bind <addr>` 或 `--bind=<addr>`。
///
/// 未提供时返回 `Ok(None)`；未知参数返回可读错误，避免拼写错误静默回退到回环地址。
///
/// # Errors
///
/// `--bind` 缺少地址、地址为空或出现未知参数时返回错误说明。
pub fn bind_from_args<I>(args: I) -> Result<Option<String>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut bind = None;
    while let Some(arg) = args.next() {
        if bind.is_some() {
            return Err(format!("unexpected argument: {arg}"));
        }
        if arg == "--bind" {
            bind =
                Some(args.next().ok_or_else(|| {
                    String::from("--bind requires an address, e.g. 0.0.0.0:8080")
                })?);
            continue;
        }
        if let Some(value) = arg.strip_prefix("--bind=") {
            if value.is_empty() {
                return Err(String::from(
                    "--bind requires an address, e.g. 0.0.0.0:8080",
                ));
            }
            bind = Some(value.to_string());
            continue;
        }
        return Err(format!("unknown argument: {arg}"));
    }
    Ok(bind)
}

/// 解析监听地址，优先级：命令行 → `WEIQI_BIND` → [`DEFAULT_BIND`]。
#[must_use]
pub fn resolve_bind(cli: Option<String>, env: Option<String>) -> String {
    [cli, env]
        .into_iter()
        .flatten()
        .map(|value| value.trim().to_string())
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| String::from(DEFAULT_BIND))
}

/// 在给定监听器上运行 HTTP/WebSocket 服务，`shutdown` 完成时优雅关闭。
///
/// 供嵌入式宿主（如客户端内嵌 host）用自定义信号关闭监听；等待中的连接会在
/// 关闭时完成收尾。
///
/// # Errors
///
/// 底层 HTTP 服务出错时返回对应的 [`std::io::Error`]。
pub async fn serve_with_shutdown<F>(
    listener: TcpListener,
    state: AppState,
    shutdown: F,
) -> std::io::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await
}

/// 在给定监听器上运行 HTTP/WebSocket 服务，收到 Ctrl-C 后优雅关闭。
///
/// # Errors
///
/// 底层 HTTP 服务出错时返回对应的 [`std::io::Error`]。
pub async fn serve(listener: TcpListener, state: AppState) -> std::io::Result<()> {
    serve_with_shutdown(listener, state, shutdown_signal()).await
}

/// 等待 Ctrl-C；若无法注册信号监听则保持服务运行。
async fn shutdown_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// `GET /health`。
async fn health() -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// `GET /ws` 升级入口。
async fn ws_upgrade(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// 单个 WebSocket 连接的读写循环。
async fn handle_socket(socket: WebSocket, state: AppState) {
    let (mut sink, mut stream) = socket.split();
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<ServerMessage>(WRITER_QUEUE);
    let close = Arc::new(tokio::sync::Notify::new());

    // 独立写任务：读循环只需把消息推进有界通道。
    let mut writer = tokio::spawn(async move {
        while let Some(message) = receiver.recv().await {
            let Ok(text) = serde_json::to_string(&message) else {
                continue;
            };
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let session_id = {
        let mut inner = state.lock_inner();
        let id = inner.next_session_id;
        inner.next_session_id += 1;
        inner.sessions.insert(
            id,
            Session {
                outbound: Outbound {
                    sender,
                    close: close.clone(),
                },
                version: PROTOCOL_VERSION,
                display_name: String::new(),
                pending_public_key: None,
                pending_nonce: None,
                player_id: None,
                game_id: None,
                color: None,
            },
        );
        id
    };
    tracing::info!(session = session_id, "websocket connected");

    loop {
        tokio::select! {
            () = close.notified() => {
                tracing::warn!(session = session_id, "closing slow consumer");
                break;
            }
            frame = stream.next() => {
                let Some(frame) = frame else { break };
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(err) => {
                        tracing::debug!(session = session_id, %err, "websocket read error");
                        break;
                    }
                };
                let text = match frame {
                    Message::Text(text) => text,
                    // Ping/Pong 由底层协议栈处理，Close 结束读循环。
                    Message::Ping(_) | Message::Pong(_) => continue,
                    Message::Close(_) => break,
                    Message::Binary(_) => continue,
                };
                if text.len() > MAX_FRAME_BYTES {
                    tracing::warn!(session = session_id, bytes = text.len(), "frame too large");
                    send_to_session(
                        &state,
                        session_id,
                        error(
                            ErrorCode::InvalidRequest,
                            format!("frame exceeds {MAX_FRAME_BYTES} bytes"),
                        ),
                    );
                    break;
                }
                let client_message = match serde_json::from_str::<ClientMessage>(&text) {
                    Ok(message) => message,
                    Err(err) => {
                        tracing::debug!(session = session_id, %err, "invalid client message");
                        send_to_session(
                            &state,
                            session_id,
                            error(
                                ErrorCode::InvalidRequest,
                                format!("invalid message: {err}"),
                            ),
                        );
                        continue;
                    }
                };
                let (outgoing, close_now) = handle_message(&state, session_id, client_message);
                dispatch(outgoing);
                if close_now {
                    break;
                }
            }
        }
    }

    let (outgoing, forfeits) = {
        let mut inner = state.lock_inner();
        cleanup_session(&mut inner, session_id)
    };
    dispatch(outgoing);
    for (game_id, color) in forfeits {
        spawn_forfeit_task(state.clone(), game_id, color);
    }

    if tokio::time::timeout(WRITER_DRAIN_TIMEOUT, &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
    tracing::info!(session = session_id, "websocket closed");
}

/// 把消息交给对应的写任务；通道满时标记慢消费者关闭连接。
fn dispatch(outgoing: Vec<Outgoing>) {
    for (outbound, message) in outgoing {
        match outbound.sender.try_send(message) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                tracing::warn!("session writer full, closing slow consumer");
                outbound.close.notify_one();
            }
            Err(TrySendError::Closed(_)) => {}
        }
    }
}

/// 向单个会话投递消息（锁内只取投递端，锁释放后再发送）。
fn send_to_session(state: &AppState, session_id: SessionId, message: ServerMessage) {
    let outbound = state
        .lock_inner()
        .sessions
        .get(&session_id)
        .map(|session| session.outbound.clone());
    if let Some(outbound) = outbound {
        if let Err(TrySendError::Full(_)) = outbound.sender.try_send(message) {
            outbound.close.notify_one();
        }
    }
}

/// 构造一条错误消息。
fn error(code: ErrorCode, message: impl Into<String>) -> ServerMessage {
    ServerMessage::Error {
        code,
        message: message.into(),
        game_id: None,
        request_id: None,
    }
}

/// 把消息加入待投递列表；会话不存在时忽略。
fn push_message(
    inner: &Inner,
    outgoing: &mut Vec<Outgoing>,
    session_id: SessionId,
    message: ServerMessage,
) {
    if let Some(session) = inner.sessions.get(&session_id) {
        outgoing.push((session.outbound.clone(), message));
    }
}

/// 服务端支持的能力。
fn server_capabilities() -> Vec<String> {
    vec![
        String::from(CAPABILITY_RESUME),
        String::from(CAPABILITY_HISTORY),
    ]
}

/// 当前 Unix 毫秒时间戳；系统时间早于纪元时返回 0。
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// 生成 128-bit 十六进制恢复令牌。
fn new_token() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    let mut token = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(token, "{byte:02x}");
    }
    token
}

/// `Hello` 的字段集合。
struct HelloInfo {
    min_version: u16,
    max_version: u16,
    public_key: String,
    display_name: String,
}

/// 处理一条已解析的客户端消息。
///
/// 返回待投递消息与是否需要关闭连接。函数内部全程同步，不持有跨 `.await` 的锁。
fn handle_message(
    state: &AppState,
    session_id: SessionId,
    message: ClientMessage,
) -> (Vec<Outgoing>, bool) {
    let mut inner = state.lock_inner();
    match message {
        ClientMessage::Hello {
            min_version,
            max_version,
            public_key,
            machine_code_hash: _,
            display_name,
            client_name: _,
            client_version: _,
            capabilities: _,
        } => handle_hello(
            state,
            &mut inner,
            session_id,
            HelloInfo {
                min_version,
                max_version,
                public_key,
                display_name,
            },
        ),
        ClientMessage::AuthResponse { signature } => {
            handle_auth(state, &mut inner, session_id, &signature)
        }
        ClientMessage::QueueJoin {
            board_size,
            ruleset,
            komi,
            time_control,
        } => (
            handle_queue_join(
                state,
                &mut inner,
                session_id,
                board_size,
                ruleset,
                komi,
                time_control,
            ),
            false,
        ),
        ClientMessage::LeaveQueue => (handle_leave_queue(&mut inner, session_id), false),
        ClientMessage::Play { game_id, seq, mov } => (
            handle_play(&mut inner, session_id, &game_id, seq, &mov),
            false,
        ),
        ClientMessage::Resume {
            game_id,
            resume_token,
            last_seq,
        } => (
            handle_resume(
                state,
                &mut inner,
                session_id,
                &game_id,
                &resume_token,
                last_seq,
            ),
            false,
        ),
        ClientMessage::Ping { nonce } => {
            let mut outgoing = Vec::new();
            push_message(
                &inner,
                &mut outgoing,
                session_id,
                ServerMessage::Pong { nonce },
            );
            (outgoing, false)
        }
    }
}

/// 处理 `Hello`：协商版本；无共同版本时下发 `VersionMismatch` 并关闭连接。
fn handle_hello(
    state: &AppState,
    inner: &mut Inner,
    session_id: SessionId,
    hello: HelloInfo,
) -> (Vec<Outgoing>, bool) {
    let mut outgoing = Vec::new();
    let Some(version) = negotiate_version(hello.min_version, hello.max_version) else {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::VersionMismatch,
                format!(
                    "no common protocol version between [{}..={}] and server {} (min supported {MIN_SUPPORTED_VERSION})",
                    hello.min_version, hello.max_version, PROTOCOL_VERSION
                ),
            ),
        );
        return (outgoing, true);
    };

    let nonce = state.nonces.issue();
    if let Some(session) = inner.sessions.get_mut(&session_id) {
        session.version = version;
        session.pending_public_key = Some(hello.public_key);
        session.pending_nonce = Some(nonce.clone());
        session.display_name = sanitize_display_name(&hello.display_name);
        session.player_id = None;
    }
    push_message(
        inner,
        &mut outgoing,
        session_id,
        ServerMessage::HelloAck {
            version,
            server_time_ms: now_ms(),
            challenge_nonce: nonce,
            capabilities: server_capabilities(),
        },
    );
    (outgoing, false)
}

/// 处理 `AuthResponse`：消费 nonce、验签并建立已认证会话。
fn handle_auth(
    state: &AppState,
    inner: &mut Inner,
    session_id: SessionId,
    signature: &str,
) -> (Vec<Outgoing>, bool) {
    let mut outgoing = Vec::new();
    match authenticate(state, inner, session_id, signature) {
        Ok(player_id) => {
            if let Some(session) = inner.sessions.get_mut(&session_id) {
                if session.display_name.trim().is_empty() {
                    session.display_name = format!("player-{player_id}");
                }
                session.player_id = Some(player_id.clone());
            }
            tracing::info!(session = session_id, player = %player_id, "authentication succeeded");
            (outgoing, false)
        }
        Err(reason) => {
            tracing::info!(session = session_id, %reason, "authentication failed");
            push_message(
                inner,
                &mut outgoing,
                session_id,
                error(
                    ErrorCode::AuthFailed,
                    format!("authentication failed: {reason}"),
                ),
            );
            (outgoing, true)
        }
    }
}

/// 校验挑战应答签名并返回派生的 PlayerId。
fn authenticate(
    state: &AppState,
    inner: &mut Inner,
    session_id: SessionId,
    signature: &str,
) -> Result<String, String> {
    let (nonce, public_key, version) = match inner.sessions.get_mut(&session_id) {
        Some(session) => {
            match (
                session.pending_nonce.take(),
                session.pending_public_key.take(),
            ) {
                (Some(nonce), Some(public_key)) => (nonce, public_key, session.version),
                _ => return Err(String::from("no pending challenge")),
            }
        }
        None => return Err(String::from("unknown session")),
    };

    if !state.nonces.consume(&nonce) {
        return Err(String::from("challenge expired or already used"));
    }

    let message = auth_message(&nonce, &version.to_string());
    verify_signature(&public_key, &message, signature)
        .map_err(|err| format!("signature check failed: {err}"))?;

    let raw = BASE64_STANDARD
        .decode(public_key.as_bytes())
        .map_err(|_| String::from("public key is not valid base64"))?;
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| String::from("public key must be 32 bytes"))?;

    Ok(PlayerId::from_public_key(&bytes).to_string())
}

/// 处理 `LeaveQueue`：移出匹配队列与待确认请求。
fn handle_leave_queue(inner: &mut Inner, session_id: SessionId) -> Vec<Outgoing> {
    inner.queue.retain(|entry| entry.session != session_id);
    inner.pending.retain(|_, entry| entry.session != session_id);
    Vec::new()
}

/// 处理 `QueueJoin`：校验参数、入队并在凑满两人时创建对局。
fn handle_queue_join(
    state: &AppState,
    inner: &mut Inner,
    session_id: SessionId,
    board_size: u8,
    ruleset: Ruleset,
    komi: f32,
    time_control: TimeControlDto,
) -> Vec<Outgoing> {
    let mut outgoing = Vec::new();

    let (authenticated, in_game) = match inner.sessions.get(&session_id) {
        Some(session) => (session.player_id.is_some(), session.game_id.is_some()),
        None => (false, false),
    };
    if !authenticated {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::AuthFailed,
                "authenticate before joining the queue",
            ),
        );
        return outgoing;
    }
    if in_game {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(ErrorCode::InvalidRequest, "already in a game"),
        );
        return outgoing;
    }
    if !matches!(board_size, 9 | 13 | 19) {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::InvalidRequest,
                format!("unsupported board size {board_size}"),
            ),
        );
        return outgoing;
    }
    if !komi.is_finite() || !(MIN_KOMI..=MAX_KOMI).contains(&komi) {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::InvalidRequest,
                "komi must be finite and between 0 and 100",
            ),
        );
        return outgoing;
    }
    if time_control.byoyomi_secs > MAX_BYOYOMI_SECS || time_control.periods > MAX_PERIODS {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::InvalidRequest,
                format!(
                    "byoyomi_secs must be at most {MAX_BYOYOMI_SECS} and periods at most {MAX_PERIODS}"
                ),
            ),
        );
        return outgoing;
    }

    // 准入策略：Auto 直接入队；Confirm 下房主本人直接入队，其余先转为待确认请求。
    if let Admission::Confirm { host_player_id } = &state.admission {
        if player_id_of(inner, session_id) != *host_player_id {
            // 同一会话重复入队以最后一次参数为准，先清掉旧请求。
            inner.pending.retain(|_, entry| entry.session != session_id);
            inner.next_admission_id += 1;
            let id = inner.next_admission_id;
            let request = PendingJoin {
                id,
                player_id: player_id_of(inner, session_id),
                display_name: display_name_of(inner, session_id),
            };
            inner.pending.insert(
                id,
                PendingQueue {
                    session: session_id,
                    board_size,
                    ruleset,
                    komi,
                    time_control,
                },
            );
            if let Some(sender) = &state.pending_sender {
                // 接收端已丢弃（host 已退出）时保留记录，交由断线清理回收。
                let _ = sender.send(request);
            }
            return outgoing;
        }
    }

    enqueue_and_match(
        state,
        inner,
        session_id,
        board_size,
        ruleset,
        komi,
        time_control,
    )
}

/// 进入匹配队列并在凑满两人时创建对局；`HostControl::accept` 复用同一路径。
fn enqueue_and_match(
    state: &AppState,
    inner: &mut Inner,
    session_id: SessionId,
    board_size: u8,
    ruleset: Ruleset,
    komi: f32,
    time_control: TimeControlDto,
) -> Vec<Outgoing> {
    let mut outgoing = Vec::new();
    let control = TimeControl {
        main: Duration::from_secs(u64::from(time_control.main_secs)),
        byoyomi: Duration::from_secs(u64::from(time_control.byoyomi_secs)),
        periods: time_control.periods,
        system: TimeSystem::Byoyomi,
    }
    .normalized();

    // 重复入队时以最后一次参数为准；匹配成功后绝不能残留本会话条目，
    // 否则下一轮会被“幽灵”队列项提前撮合或错误撮合。
    inner.queue.retain(|entry| entry.session != session_id);
    let komi_bits = komi.to_bits();
    let opponent_index = inner.queue.iter().position(|entry| {
        entry.board_size == board_size
            && entry.ruleset == ruleset
            && entry.komi_bits == komi_bits
            && entry.time_control == time_control
    });
    let Some(opponent_index) = opponent_index else {
        inner.queue.push(QueueEntry {
            session: session_id,
            board_size,
            ruleset,
            komi_bits,
            time_control,
        });
        return outgoing;
    };
    let opponent_entry = inner.queue.remove(opponent_index);
    let black = opponent_entry.session;
    let white = session_id;

    let game_config = match GameConfig::with_komi(board_size, komi) {
        Ok(config) => config,
        Err(err) => {
            push_message(
                inner,
                &mut outgoing,
                session_id,
                error(ErrorCode::InvalidRequest, err.to_string()),
            );
            return outgoing;
        }
    };

    inner.next_game_serial += 1;
    let game_id = format!("g{}", inner.next_game_serial);
    let dto = GameConfigDto {
        board_size,
        komi,
        ruleset,
        time_control,
    };
    inner.games.insert(
        game_id.clone(),
        Game {
            state: GameState::new(game_config),
            clock: GameClock::new(control),
            config: dto,
            black: Some(black),
            white: Some(white),
            black_player: player_id_of(inner, black),
            white_player: player_id_of(inner, white),
            black_token: new_token(),
            white_token: new_token(),
            moves: Vec::new(),
            last_move: None,
            disconnected: HashMap::new(),
        },
    );
    for (sid, color) in [(black, Color::Black), (white, Color::White)] {
        if let Some(session) = inner.sessions.get_mut(&sid) {
            session.game_id = Some(game_id.clone());
            session.color = Some(color);
        }
    }

    let black_name = display_name_of(inner, black);
    let white_name = display_name_of(inner, white);
    push_match(inner, &mut outgoing, black, &game_id, &white_name);
    push_match(inner, &mut outgoing, white, &game_id, &black_name);

    if let Some(game) = inner.games.get(&game_id) {
        push_game_start(
            inner,
            &mut outgoing,
            game,
            &game_id,
            black,
            WireColor::Black,
        );
        push_game_start(
            inner,
            &mut outgoing,
            game,
            &game_id,
            white,
            WireColor::White,
        );
    }

    // 只有限时对局才需要后台计时；不限时对局绝不推送 `Clock`。
    if time_control.main_secs > 0 {
        spawn_clock_task(state.clone(), game_id.clone());
    }

    tracing::info!(game = %game_id, black, white, "match created");
    outgoing
}

/// 向一个会话下发 `MatchFound`。
fn push_match(
    inner: &Inner,
    outgoing: &mut Vec<Outgoing>,
    session_id: SessionId,
    game_id: &str,
    opponent: &str,
) {
    push_message(
        inner,
        outgoing,
        session_id,
        ServerMessage::MatchFound {
            game_id: game_id.to_string(),
            opponent: opponent.to_string(),
        },
    );
}

/// 向一个会话下发带完整历史与恢复令牌的 `GameStart`。
fn push_game_start(
    inner: &Inner,
    outgoing: &mut Vec<Outgoing>,
    game: &Game,
    game_id: &str,
    session_id: SessionId,
    your_color: WireColor,
) {
    let color = convert::color_from_wire(your_color);
    push_message(
        inner,
        outgoing,
        session_id,
        ServerMessage::GameStart {
            game_id: game_id.to_string(),
            config: game.config,
            your_color,
            moves: game.moves.clone(),
            state: state_dto(game),
            resume_token: Some(game.token_for(color).to_string()),
        },
    );
}

impl Game {
    fn token_for(&self, color: Color) -> &str {
        match color {
            Color::Black => &self.black_token,
            Color::White => &self.white_token,
        }
    }
}

/// 读取会话显示名。
fn display_name_of(inner: &Inner, session_id: SessionId) -> String {
    inner
        .sessions
        .get(&session_id)
        .map(|session| session.display_name.clone())
        .unwrap_or_default()
}

/// 读取会话已认证的 PlayerId。
fn player_id_of(inner: &Inner, session_id: SessionId) -> String {
    inner
        .sessions
        .get(&session_id)
        .and_then(|session| session.player_id.clone())
        .unwrap_or_default()
}

/// 处理 `Play`：权威校验、执行走子并向双方广播状态。
fn handle_play(
    inner: &mut Inner,
    session_id: SessionId,
    game_id: &str,
    seq: u64,
    mov: &WireMove,
) -> Vec<Outgoing> {
    let mut outgoing = Vec::new();

    let (authenticated, color, belongs) = {
        match inner.sessions.get(&session_id) {
            Some(session) => (
                session.player_id.is_some(),
                session.color,
                session.game_id.as_deref() == Some(game_id),
            ),
            None => (false, None, false),
        }
    };
    if !authenticated {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::AuthFailed,
                "authenticate before submitting moves",
            ),
        );
        return outgoing;
    }
    if !belongs {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(ErrorCode::GameNotFound, format!("game {game_id} not found")),
        );
        return outgoing;
    }

    let (black, white, new_seq, state_message, finished) = {
        let Some(game) = inner.games.get_mut(game_id) else {
            push_message(
                inner,
                &mut outgoing,
                session_id,
                error(ErrorCode::GameNotFound, format!("game {game_id} not found")),
            );
            return outgoing;
        };
        if game.session(Color::Black) != Some(session_id)
            && game.session(Color::White) != Some(session_id)
        {
            push_message(
                inner,
                &mut outgoing,
                session_id,
                error(ErrorCode::GameNotFound, format!("game {game_id} not found")),
            );
            return outgoing;
        }

        let current = game.state.move_number();
        if seq != u64::from(current) {
            push_message(
                inner,
                &mut outgoing,
                session_id,
                error(
                    ErrorCode::InvalidRequest,
                    format!("expected seq {current}, got {seq}"),
                ),
            );
            return outgoing;
        }
        if Some(game.state.to_move()) != color {
            let to_move = convert::color_to_wire(game.state.to_move());
            push_message(
                inner,
                &mut outgoing,
                session_id,
                error(
                    ErrorCode::NotYourTurn,
                    format!("not your turn: {to_move:?} to move"),
                ),
            );
            return outgoing;
        }
        if u64::from(current) >= u64::from(max_moves_for_size(game.config.board_size)) {
            push_message(
                inner,
                &mut outgoing,
                session_id,
                error(ErrorCode::InvalidRequest, "move limit reached"),
            );
            return outgoing;
        }

        let (black, white) = (game.black, game.white);
        match game.state.play(convert::wire_move_to_core(mov)) {
            Ok(_) => {
                // 落子后重置当前方读秒并把计时权交给对手。
                game.clock.apply_move();
                game.moves.push(mov.clone());
                game.last_move = Some(mov.clone());
                let message = state_message(game_id, game);
                let finished = game.state.result().map(convert::game_result_to_dto);
                (black, white, game.state.move_number(), message, finished)
            }
            Err(err) => {
                push_message(
                    inner,
                    &mut outgoing,
                    session_id,
                    error(ErrorCode::IllegalMove, format!("illegal move: {err}")),
                );
                return outgoing;
            }
        }
    };

    for player in [black, white].into_iter().flatten() {
        push_message(inner, &mut outgoing, player, state_message.clone());
    }
    let opponent = if color == Some(Color::Black) {
        white
    } else {
        black
    };
    if let Some(opponent) = opponent {
        push_message(
            inner,
            &mut outgoing,
            opponent,
            ServerMessage::MoveAccepted {
                game_id: game_id.to_string(),
                seq: u64::from(new_seq),
            },
        );
    }
    tracing::info!(game = game_id, session = session_id, seq, "move accepted");

    if let Some(result) = finished {
        tracing::info!(game = game_id, "game over");
        finish_game(inner, &mut outgoing, game_id, u64::from(new_seq), result);
    }

    outgoing
}

/// 处理 `Resume`：校验令牌、重新绑定会话并下发全量快照。
fn handle_resume(
    state: &AppState,
    inner: &mut Inner,
    session_id: SessionId,
    game_id: &str,
    resume_token: &str,
    _last_seq: u64,
) -> Vec<Outgoing> {
    let mut outgoing = Vec::new();

    let Some(session_player) = inner
        .sessions
        .get(&session_id)
        .and_then(|session| session.player_id.clone())
    else {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(ErrorCode::AuthFailed, "authenticate before resuming"),
        );
        return outgoing;
    };

    let Some(session) = inner.sessions.get(&session_id) else {
        return outgoing;
    };
    if session.game_id.is_some() {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(ErrorCode::InvalidRequest, "already in a game"),
        );
        return outgoing;
    }

    let grace = state.resume_grace;
    let Some(game) = inner.games.get_mut(game_id) else {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(ErrorCode::GameNotFound, format!("game {game_id} not found")),
        );
        return outgoing;
    };

    let color = if resume_token == game.black_token {
        Color::Black
    } else if resume_token == game.white_token {
        Color::White
    } else {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::GameNotFound,
                "resume token does not match any seat",
            ),
        );
        return outgoing;
    };

    // 令牌与身份双重校验：令牌泄漏也无法被其他设备用来接管对局。
    if game.player(color) != session_player.as_str() {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::GameNotFound,
                "resume token does not match any seat",
            ),
        );
        return outgoing;
    }

    if game.session(color).is_some() {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(
                ErrorCode::InvalidRequest,
                "seat is already connected; resume is only for disconnected players",
            ),
        );
        return outgoing;
    }
    if game
        .disconnected
        .get(&color)
        .is_some_and(|since| since.elapsed() >= grace)
    {
        push_message(
            inner,
            &mut outgoing,
            session_id,
            error(ErrorCode::GameNotFound, "resume grace period expired"),
        );
        return outgoing;
    }

    let your_color = convert::color_to_wire(color);
    let new_token = new_token();
    game.set_session(color, Some(session_id));
    game.disconnected.remove(&color);
    *game.token_mut(color) = new_token.clone();

    let message = ServerMessage::Resumed {
        game_id: game_id.to_string(),
        config: game.config,
        your_color,
        moves: game.moves.clone(),
        state: state_dto(game),
        resume_token: Some(new_token),
    };
    push_message(inner, &mut outgoing, session_id, message);

    if let Some(session) = inner.sessions.get_mut(&session_id) {
        session.game_id = Some(game_id.to_string());
        session.color = Some(color);
    }
    tracing::info!(game = game_id, session = session_id, ?color, "game resumed");
    outgoing
}

/// 结束一局并向双方广播 `GameOver`（若对手仍在连接）。
fn finish_game(
    inner: &mut Inner,
    outgoing: &mut Vec<Outgoing>,
    game_id: &str,
    seq: u64,
    result: GameResultDto,
) {
    let Some(game) = inner.games.remove(game_id) else {
        return;
    };
    for player in game.players() {
        push_message(
            inner,
            outgoing,
            player,
            ServerMessage::GameOver {
                game_id: game_id.to_string(),
                seq,
                result: result.clone(),
            },
        );
        if let Some(session) = inner.sessions.get_mut(&player) {
            session.game_id = None;
            session.color = None;
        }
    }
}

/// 按对局当前状态生成 `State` 消息。
fn state_message(game_id: &str, game: &Game) -> ServerMessage {
    let (black, white) = game.state.captures();
    ServerMessage::State {
        game_id: game_id.to_string(),
        seq: u64::from(game.state.move_number()),
        mov_number: game.state.move_number(),
        to_move: convert::color_to_wire(game.state.to_move()),
        last_move: game.last_move.clone(),
        captures: CapturesDto { black, white },
        clocks: clock_state(&game.clock),
    }
}

/// 按对局当前状态生成嵌套 `StateDto`。
fn state_dto(game: &Game) -> StateDto {
    let (black, white) = game.state.captures();
    StateDto {
        seq: u64::from(game.state.move_number()),
        mov_number: game.state.move_number(),
        to_move: convert::color_to_wire(game.state.to_move()),
        last_move: game.last_move.clone(),
        captures: CapturesDto { black, white },
        clocks: clock_state(&game.clock),
    }
}

/// 把游戏时钟映射为线路时钟状态。
fn clock_state(clock: &GameClock) -> ClockStateDto {
    ClockStateDto {
        black: player_clock(clock.remaining(Color::Black)),
        white: player_clock(clock.remaining(Color::White)),
        to_move: convert::color_to_wire(clock.to_move()),
        unlimited: clock.control().main.is_zero(),
    }
}

/// 把单方时钟快照映射为线路类型；秒数超出 `u32` 时饱和。
fn player_clock(view: PlayerClockView) -> PlayerClockDto {
    PlayerClockDto {
        main_left_secs: u32::try_from(view.main_left.as_secs()).unwrap_or(u32::MAX),
        byoyomi_left_secs: u32::try_from(view.byoyomi_left.as_secs()).unwrap_or(u32::MAX),
        periods_left: view.periods_left,
        in_byoyomi: view.in_byoyomi,
    }
}

/// 为限时对局启动每秒推进一次的计时任务；对局被移除后自动结束。
fn spawn_clock_task(state: AppState, game_id: String) {
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + CLOCK_TICK, CLOCK_TICK);
        loop {
            ticker.tick().await;
            let (outgoing, still_active) = {
                let mut inner = state.lock_inner();
                tick_game(&mut inner, &game_id)
            };
            dispatch(outgoing);
            if !still_active {
                break;
            }
        }
    });
}

/// 推进一局时钟一秒，返回待投递消息与计时任务是否应继续。
fn tick_game(inner: &mut Inner, game_id: &str) -> (Vec<Outgoing>, bool) {
    let Some(game) = inner.games.get_mut(game_id) else {
        return (Vec::new(), false);
    };
    let event = game.clock.tick(CLOCK_TICK);
    let players: Vec<SessionId> = game.players().collect();
    let seq = u64::from(game.state.move_number());

    match event {
        ClockEvent::Timeout { color } => {
            let score = game.state.score();
            let result = GameResultDto {
                winner: Some(convert::color_to_wire(color.opposite())),
                reason: EndReasonDto::Timeout,
                black_score: score.black,
                white_score: score.white,
            };
            let mut outgoing = Vec::new();
            finish_game(inner, &mut outgoing, game_id, seq, result);
            tracing::info!(game = game_id, "game over by timeout");
            (outgoing, false)
        }
        _ => {
            let clocks = clock_state(&game.clock);
            let message = ServerMessage::Clock {
                game_id: game_id.to_string(),
                seq,
                clocks,
            };
            let mut outgoing = Vec::new();
            for player in players {
                push_message(inner, &mut outgoing, player, message.clone());
            }
            (outgoing, true)
        }
    }
}

/// 断线清理：移出队列与待确认请求、移除会话；若正在对局则进入宽限期。
///
/// 返回待投递消息，以及需要在宽限结束后判负的 `(game_id, color)`。
fn cleanup_session(
    inner: &mut Inner,
    session_id: SessionId,
) -> (Vec<Outgoing>, Vec<(String, Color)>) {
    let outgoing = Vec::new();
    inner.queue.retain(|entry| entry.session != session_id);
    // 待确认请求随会话一起失效，避免房主放行已断开的会话。
    inner.pending.retain(|_, entry| entry.session != session_id);

    let Some(session) = inner.sessions.remove(&session_id) else {
        return (outgoing, Vec::new());
    };
    let (Some(game_id), Some(color)) = (session.game_id, session.color) else {
        return (outgoing, Vec::new());
    };
    let Some(game) = inner.games.get_mut(&game_id) else {
        return (outgoing, Vec::new());
    };

    game.set_session(color, None);
    game.disconnected.insert(color, Instant::now());
    tracing::info!(
        game = %game_id,
        session = session_id,
        ?color,
        "player disconnected, grace period started"
    );
    (outgoing, vec![(game_id, color)])
}

/// 宽限期结束后若玩家仍未恢复，则判其认输。
fn spawn_forfeit_task(state: AppState, game_id: String, color: Color) {
    tokio::spawn(async move {
        tokio::time::sleep(state.resume_grace).await;
        let outgoing = {
            let mut inner = state.lock_inner();
            forfeit_if_disconnected(&mut inner, &game_id, color)
        };
        dispatch(outgoing);
    });
}

/// 若 `color` 仍处于断线状态，则对手获胜并移除对局。
fn forfeit_if_disconnected(inner: &mut Inner, game_id: &str, color: Color) -> Vec<Outgoing> {
    let mut outgoing = Vec::new();
    let Some(game) = inner.games.get(game_id) else {
        return outgoing;
    };
    if !game.disconnected.contains_key(&color) {
        return outgoing;
    }
    let seq = u64::from(game.state.move_number());
    let score = game.state.score();
    let result = GameResultDto {
        winner: Some(convert::color_to_wire(color.opposite())),
        reason: EndReasonDto::Resign,
        black_score: score.black,
        white_score: score.white,
    };
    finish_game(inner, &mut outgoing, game_id, seq, result);
    tracing::info!(
        game = game_id,
        ?color,
        "resume grace expired, player forfeits"
    );
    outgoing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn full_writer_channel_closes_slow_consumer() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel::<ServerMessage>(1);
        let close = Arc::new(tokio::sync::Notify::new());
        let outbound = Outbound {
            sender,
            close: close.clone(),
        };

        dispatch(vec![(
            outbound.clone(),
            ServerMessage::Pong {
                nonce: String::from("1"),
            },
        )]);
        // 通道已满：再次投递必须触发关闭信号，而不是阻塞或无界堆积。
        dispatch(vec![(
            outbound,
            ServerMessage::Pong {
                nonce: String::from("2"),
            },
        )]);
        tokio::time::timeout(Duration::from_millis(200), close.notified())
            .await
            .expect("slow consumer should be notified");
        assert!(receiver.recv().await.is_some());
    }

    #[test]
    fn bind_from_args_accepts_flag_and_equals_form() {
        assert_eq!(
            bind_from_args([String::from("--bind"), String::from("0.0.0.0:9000")])
                .expect("flag with value"),
            Some(String::from("0.0.0.0:9000"))
        );
        assert_eq!(
            bind_from_args([String::from("--bind=0.0.0.0:9000")]).expect("equals form"),
            Some(String::from("0.0.0.0:9000"))
        );
        assert_eq!(bind_from_args(Vec::<String>::new()).expect("no args"), None);
    }

    #[test]
    fn bind_from_args_rejects_missing_value_and_unknown_flags() {
        assert!(bind_from_args([String::from("--bind")]).is_err());
        assert!(bind_from_args([String::from("--bind=")]).is_err());
        assert!(bind_from_args([String::from("--bogus")]).is_err());
        assert!(
            bind_from_args([
                String::from("--bind=0.0.0.0:9000"),
                String::from("--bind=0.0.0.0:9001")
            ])
            .is_err()
        );
    }

    #[test]
    fn resolve_bind_prefers_cli_then_env_then_default() {
        assert_eq!(
            resolve_bind(
                Some(String::from("0.0.0.0:9000")),
                Some(String::from("127.0.0.1:7000"))
            ),
            "0.0.0.0:9000"
        );
        assert_eq!(
            resolve_bind(None, Some(String::from("127.0.0.1:7000"))),
            "127.0.0.1:7000"
        );
        assert_eq!(resolve_bind(None, None), DEFAULT_BIND);
        assert_eq!(
            resolve_bind(
                Some(String::from("   ")),
                Some(String::from("0.0.0.0:7000"))
            ),
            "0.0.0.0:7000"
        );
    }

    fn add_session(
        state: &AppState,
        player_id: &str,
        display_name: &str,
    ) -> (SessionId, tokio::sync::mpsc::Receiver<ServerMessage>) {
        let (sender, receiver) = tokio::sync::mpsc::channel::<ServerMessage>(8);
        let close = Arc::new(tokio::sync::Notify::new());
        let mut inner = state.lock_inner();
        let id = inner.next_session_id;
        inner.next_session_id += 1;
        inner.sessions.insert(
            id,
            Session {
                outbound: Outbound { sender, close },
                version: PROTOCOL_VERSION,
                display_name: display_name.to_string(),
                pending_public_key: None,
                pending_nonce: None,
                player_id: Some(player_id.to_string()),
                game_id: None,
                color: None,
            },
        );
        (id, receiver)
    }

    fn join(state: &AppState, session_id: SessionId) -> Vec<Outgoing> {
        let mut inner = state.lock_inner();
        handle_queue_join(
            state,
            &mut inner,
            session_id,
            9,
            Ruleset::Chinese,
            7.5,
            TimeControlDto::default(),
        )
    }

    fn queue_len(state: &AppState) -> usize {
        state.lock_inner().queue.len()
    }

    fn pending_len(state: &AppState) -> usize {
        state.lock_inner().pending.len()
    }

    /// 取走当前已投递的全部消息，便于断言顺序与数量。
    fn drain(receiver: &mut tokio::sync::mpsc::Receiver<ServerMessage>) -> Vec<ServerMessage> {
        let mut messages = Vec::new();
        while let Ok(message) = receiver.try_recv() {
            messages.push(message);
        }
        messages
    }

    fn confirm_state(host_player_id: &str) -> (AppState, HostControl) {
        new_host_state(
            Admission::Confirm {
                host_player_id: host_player_id.to_string(),
            },
            DEFAULT_RESUME_GRACE,
        )
    }

    #[test]
    fn confirm_mode_holds_join_until_accepted() {
        let (state, control) = confirm_state("host");
        let (guest, _rx) = add_session(&state, "guest", "bob");

        assert!(join(&state, guest).is_empty());
        assert_eq!(pending_len(&state), 1);
        assert_eq!(queue_len(&state), 0);

        let request = control.try_recv().expect("pending join");
        assert_eq!(request.player_id, "guest");
        assert_eq!(request.display_name, "bob");
        assert!(control.try_recv().is_none());

        assert!(control.accept(request.id));
        assert_eq!(pending_len(&state), 0);
        assert_eq!(queue_len(&state), 1);
        assert_eq!(state.lock_inner().queue[0].session, guest);
    }

    #[test]
    fn confirm_mode_matches_two_accepted_guests() {
        let (state, control) = confirm_state("host");
        let (first, mut first_rx) = add_session(&state, "guest-1", "bob");
        let (second, mut second_rx) = add_session(&state, "guest-2", "carol");

        assert!(join(&state, first).is_empty());
        assert!(join(&state, second).is_empty());
        assert_eq!(pending_len(&state), 2);
        assert_eq!(queue_len(&state), 0);

        let first_request = control.try_recv().expect("first pending join");
        let second_request = control.try_recv().expect("second pending join");
        assert_eq!(first_request.player_id, "guest-1");
        assert_eq!(second_request.player_id, "guest-2");

        // 只放行一人时仍在等待对手，不应提前开局。
        assert!(control.accept(first_request.id));
        assert_eq!(pending_len(&state), 1);
        assert_eq!(queue_len(&state), 1);
        assert!(drain(&mut first_rx).is_empty());
        assert!(drain(&mut second_rx).is_empty());

        // 放行第二人后撮合成功，双方都收到 MatchFound 与 GameStart。
        assert!(control.accept(second_request.id));
        assert_eq!(pending_len(&state), 0);
        assert_eq!(queue_len(&state), 0);
        let mut game_id = None;
        for receiver in [&mut first_rx, &mut second_rx] {
            let messages = drain(receiver);
            assert_eq!(messages.len(), 2, "expected MatchFound then GameStart");
            match &messages[0] {
                ServerMessage::MatchFound { game_id: found, .. } => game_id = Some(found.clone()),
                other => panic!("expected MatchFound, got {other:?}"),
            }
            assert!(
                matches!(messages[1], ServerMessage::GameStart { .. }),
                "expected GameStart after MatchFound"
            );
        }

        // 已消费的 pending 不能再次放行，也不会重复触发对局消息。
        assert!(!control.accept(first_request.id));
        assert!(!control.accept(second_request.id));
        assert!(drain(&mut first_rx).is_empty());
        assert!(drain(&mut second_rx).is_empty());
        let inner = state.lock_inner();
        assert_eq!(inner.games.len(), 1);
        assert!(
            inner
                .games
                .contains_key(game_id.as_deref().expect("game id"))
        );
    }

    #[test]
    fn decline_sends_busy_and_keeps_queue_empty() {
        let (state, control) = confirm_state("host");
        let (guest, mut receiver) = add_session(&state, "guest", "bob");

        join(&state, guest);
        let request = control.try_recv().expect("pending join");
        assert!(control.decline(request.id));

        assert_eq!(pending_len(&state), 0);
        assert_eq!(queue_len(&state), 0);
        match receiver.try_recv().expect("decline message") {
            ServerMessage::Error { code, message, .. } => {
                assert_eq!(code, ErrorCode::Busy);
                assert!(message.contains("host declined"), "{message}");
            }
            other => panic!("expected Busy error, got {other:?}"),
        }
        // 拒绝只结束入队状态，不断开连接。
        assert!(state.lock_inner().sessions.contains_key(&guest));
    }

    #[test]
    fn host_own_join_skips_confirmation() {
        let (state, control) = confirm_state("host");
        let (host, _rx) = add_session(&state, "host", "alice");

        assert!(join(&state, host).is_empty());
        assert_eq!(queue_len(&state), 1);
        assert_eq!(pending_len(&state), 0);
        assert!(control.try_recv().is_none());
    }

    #[test]
    fn unknown_admission_ids_are_rejected() {
        let (_state, control) = confirm_state("host");
        assert!(!control.accept(424_242));
        assert!(!control.decline(424_242));
    }

    #[test]
    fn cleanup_invalidates_pending_join() {
        let (state, control) = confirm_state("host");
        let (guest, _rx) = add_session(&state, "guest", "bob");
        join(&state, guest);
        let request = control.try_recv().expect("pending join");

        {
            let mut inner = state.lock_inner();
            cleanup_session(&mut inner, guest);
        }

        assert_eq!(pending_len(&state), 0);
        assert!(!control.accept(request.id));
        assert!(!control.decline(request.id));
    }

    #[test]
    fn auto_mode_never_creates_pending_requests() {
        let state = new_state();
        let (guest, _rx) = add_session(&state, "guest", "bob");
        assert!(join(&state, guest).is_empty());
        assert_eq!(queue_len(&state), 1);
        assert_eq!(pending_len(&state), 0);

        let (host_state, control) = new_host_state(Admission::Auto, DEFAULT_RESUME_GRACE);
        let (guest, _rx) = add_session(&host_state, "guest", "bob");
        join(&host_state, guest);
        assert_eq!(queue_len(&host_state), 1);
        assert!(control.try_recv().is_none());
    }

    #[test]
    fn session_still_restricts_board_sizes_to_9_13_19() {
        let state = new_state();
        let (session, mut receiver) = add_session(&state, "guest", "bob");
        let outgoing = {
            let mut inner = state.lock_inner();
            handle_queue_join(
                &state,
                &mut inner,
                session,
                5,
                Ruleset::Chinese,
                7.5,
                TimeControlDto::default(),
            )
        };
        dispatch(outgoing);
        let messages = drain(&mut receiver);
        assert!(
            matches!(
                messages.as_slice(),
                [ServerMessage::Error {
                    code: ErrorCode::InvalidRequest,
                    ..
                }]
            ),
            "expected InvalidRequest, got {messages:?}"
        );
        assert_eq!(queue_len(&state), 0);
    }
}
