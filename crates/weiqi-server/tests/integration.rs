//! `weiqi-server` 集成测试（协议 v3）：真实 TCP 监听 + 真实 WebSocket 客户端。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;

use weiqi_identity::{DeviceIdentity, auth_message};
use weiqi_protocol::{
    CAPABILITY_HISTORY, CAPABILITY_RESUME, CapturesDto, ClientMessage, EndReasonDto, ErrorCode,
    MIN_SUPPORTED_VERSION, PROTOCOL_VERSION, Ruleset, ServerMessage, StateDto, TimeControlDto,
    WireColor, WireMove,
};
use weiqi_server::{DEFAULT_RESUME_GRACE, new_state, new_state_with_grace, router, serve};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 收消息的统一超时。
const RECV_TIMEOUT: Duration = Duration::from_secs(5);
/// 两次入队之间留给服务端处理的间隔，保证先入队者执黑。
const QUEUE_GAP: Duration = Duration::from_millis(100);

const BOARD_SIZE: u8 = 9;
const KOMI: f32 = 7.5;

/// 进程内启动一个真实的 TCP 服务端。
struct TestServer {
    address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start() -> Self {
        Self::start_with_grace(DEFAULT_RESUME_GRACE).await
    }

    async fn start_with_grace(grace: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let address = listener.local_addr().expect("listener local address");
        let task = tokio::spawn(async move {
            let _ = serve(listener, new_state_with_grace(grace)).await;
        });
        Self { address, task }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 测试用临时身份目录，析构时清理。
struct IdentityDir(PathBuf);

impl IdentityDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "weiqi-server-test-{}-{}-{tag}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create identity dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for IdentityDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 一局已就绪的对局夹具。
struct Match {
    server: TestServer,
    black: Ws,
    white: Ws,
    black_identity: DeviceIdentity,
    #[allow(dead_code)]
    white_identity: DeviceIdentity,
    game_id: String,
    black_token: String,
    #[allow(dead_code)]
    white_token: String,
}

async fn connect(address: SocketAddr) -> Ws {
    let (stream, _) = connect_async(format!("ws://{address}/ws"))
        .await
        .expect("connect websocket");
    stream
}

async fn send(ws: &mut Ws, message: &ClientMessage) {
    let text = serde_json::to_string(message).expect("serialize client message");
    ws.send(Message::text(text)).await.expect("send message");
}

async fn recv(ws: &mut Ws) -> ServerMessage {
    loop {
        let frame = timeout(RECV_TIMEOUT, ws.next())
            .await
            .expect("timed out waiting for server message")
            .expect("websocket closed unexpectedly")
            .expect("websocket error");
        match frame {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str()).expect("parse server message");
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => panic!("unexpected close frame"),
            Message::Binary(_) | Message::Frame(_) => continue,
        }
    }
}

async fn recv_until(
    ws: &mut Ws,
    mut predicate: impl FnMut(&ServerMessage) -> bool,
) -> ServerMessage {
    loop {
        let message = recv(ws).await;
        if predicate(&message) {
            return message;
        }
    }
}

fn assert_error(message: &ServerMessage, expected: ErrorCode) {
    match message {
        ServerMessage::Error { code, .. } => assert_eq!(*code, expected),
        other => panic!("expected {expected:?} error, got {other:?}"),
    }
}

fn assert_state(
    message: &ServerMessage,
    game_id: &str,
    seq: u64,
    to_move: WireColor,
    last_move: Option<WireMove>,
    captures: CapturesDto,
) {
    match message {
        ServerMessage::State {
            game_id: id,
            seq: actual_seq,
            mov_number,
            to_move: actual_to_move,
            last_move: actual_last,
            captures: actual_captures,
            ..
        } => {
            assert_eq!(id, game_id);
            assert_eq!(*actual_seq, seq);
            assert_eq!(u64::from(*mov_number), seq);
            assert_eq!(*actual_to_move, to_move);
            assert_eq!(*actual_last, last_move);
            assert_eq!(*actual_captures, captures);
        }
        other => panic!("expected State, got {other:?}"),
    }
}

fn assert_state_dto(state: &StateDto, seq: u64, to_move: WireColor) {
    assert_eq!(state.seq, seq);
    assert_eq!(u64::from(state.mov_number), seq);
    assert_eq!(state.to_move, to_move);
}

/// 完成 Hello / AuthResponse 挑战应答，返回协商版本。
async fn handshake(ws: &mut Ws, identity: &DeviceIdentity) -> u16 {
    send(
        ws,
        &ClientMessage::Hello {
            min_version: MIN_SUPPORTED_VERSION,
            max_version: PROTOCOL_VERSION,
            public_key: identity.public_key_base64(),
            machine_code_hash: identity.machine_code_hash().to_string(),
            display_name: identity.display_name().to_string(),
            client_name: String::from("weiqi-test"),
            client_version: String::from("0.0.0"),
            capabilities: vec![
                String::from(CAPABILITY_RESUME),
                String::from(CAPABILITY_HISTORY),
            ],
        },
    )
    .await;

    let (version, challenge_nonce) = match recv(ws).await {
        ServerMessage::HelloAck {
            version,
            challenge_nonce,
            capabilities,
            ..
        } => {
            assert!(capabilities.contains(&String::from(CAPABILITY_RESUME)));
            (version, challenge_nonce)
        }
        other => panic!("expected HelloAck, got {other:?}"),
    };

    let message = auth_message(&challenge_nonce, &version.to_string());
    send(
        ws,
        &ClientMessage::AuthResponse {
            signature: identity.signature_base64(&message),
        },
    )
    .await;
    version
}

/// 以指定时间制入队；默认值为不限时。
async fn queue_join(ws: &mut Ws, time_control: TimeControlDto) {
    send(
        ws,
        &ClientMessage::QueueJoin {
            board_size: BOARD_SIZE,
            ruleset: Ruleset::Chinese,
            komi: KOMI,
            time_control,
        },
    )
    .await;
}

/// 启动服务端、连接两个设备、完成认证与匹配，并读出双方的 GameStart。
async fn start_match_with(time_control: TimeControlDto, grace: Duration) -> Match {
    let server = TestServer::start_with_grace(grace).await;
    let black_dir = IdentityDir::new("black");
    let white_dir = IdentityDir::new("white");
    let black_identity =
        DeviceIdentity::load_or_create_in(black_dir.path()).expect("black identity");
    let white_identity =
        DeviceIdentity::load_or_create_in(white_dir.path()).expect("white identity");

    let mut black = connect(server.address).await;
    let mut white = connect(server.address).await;
    handshake(&mut black, &black_identity).await;
    handshake(&mut white, &white_identity).await;

    // 先入队者执黑。
    queue_join(&mut black, time_control).await;
    sleep(QUEUE_GAP).await;
    queue_join(&mut white, time_control).await;

    let game_id = match recv(&mut black).await {
        ServerMessage::MatchFound { game_id, opponent } => {
            assert_eq!(opponent, white_identity.display_name());
            game_id
        }
        other => panic!("expected MatchFound for black, got {other:?}"),
    };
    let black_token = match recv(&mut black).await {
        ServerMessage::GameStart {
            game_id: id,
            config,
            your_color,
            moves,
            state,
            resume_token,
        } => {
            assert_eq!(id, game_id);
            assert_eq!(your_color, WireColor::Black);
            assert_eq!(config.board_size, BOARD_SIZE);
            assert_eq!(config.ruleset, Ruleset::Chinese);
            assert_eq!(config.time_control, time_control);
            assert!((config.komi - KOMI).abs() < f32::EPSILON);
            assert!(moves.is_empty(), "开局历史必须为空");
            assert_state_dto(&state, 0, WireColor::Black);
            resume_token.expect("black must receive a resume token")
        }
        other => panic!("expected GameStart for black, got {other:?}"),
    };
    match recv(&mut white).await {
        ServerMessage::MatchFound {
            game_id: id,
            opponent,
        } => {
            assert_eq!(id, game_id);
            assert_eq!(opponent, black_identity.display_name());
        }
        other => panic!("expected MatchFound for white, got {other:?}"),
    }
    let white_token = match recv(&mut white).await {
        ServerMessage::GameStart {
            your_color,
            moves,
            state,
            resume_token,
            ..
        } => {
            assert_eq!(your_color, WireColor::White);
            assert!(moves.is_empty());
            assert_state_dto(&state, 0, WireColor::Black);
            resume_token.expect("white must receive a resume token")
        }
        other => panic!("expected GameStart for white, got {other:?}"),
    };

    Match {
        server,
        black,
        white,
        black_identity,
        white_identity,
        game_id,
        black_token,
        white_token,
    }
}

async fn start_match() -> Match {
    start_match_with(TimeControlDto::default(), DEFAULT_RESUME_GRACE).await
}

#[tokio::test]
async fn health_endpoint_reports_ok() {
    let app = router(new_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .expect("build request"),
        )
        .await
        .expect("health response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("read health body")
        .to_bytes();
    let text = String::from_utf8(body.to_vec()).expect("utf8 health body");
    assert!(
        text.contains("\"status\":\"ok\""),
        "unexpected body: {text}"
    );
    assert!(
        text.contains(env!("CARGO_PKG_VERSION")),
        "missing version: {text}"
    );
}

#[tokio::test]
async fn handshake_rejections() {
    let server = TestServer::start().await;

    // 无共同版本：回 VersionMismatch。
    let mut bad_version = connect(server.address).await;
    send(
        &mut bad_version,
        &ClientMessage::Hello {
            min_version: PROTOCOL_VERSION + 1,
            max_version: PROTOCOL_VERSION + 2,
            public_key: String::from("ignored"),
            machine_code_hash: String::new(),
            display_name: String::from("bad-version"),
            client_name: String::from("weiqi-test"),
            client_version: String::from("0.0.0"),
            capabilities: Vec::new(),
        },
    )
    .await;
    assert_error(&recv(&mut bad_version).await, ErrorCode::VersionMismatch);

    // 签名错误：回 AuthFailed。
    let dir = IdentityDir::new("bad-signature");
    let identity = DeviceIdentity::load_or_create_in(dir.path()).expect("identity");
    let mut bad_signature = connect(server.address).await;
    send(
        &mut bad_signature,
        &ClientMessage::Hello {
            min_version: MIN_SUPPORTED_VERSION,
            max_version: PROTOCOL_VERSION,
            public_key: identity.public_key_base64(),
            machine_code_hash: identity.machine_code_hash().to_string(),
            display_name: identity.display_name().to_string(),
            client_name: String::from("weiqi-test"),
            client_version: String::from("0.0.0"),
            capabilities: Vec::new(),
        },
    )
    .await;
    match recv(&mut bad_signature).await {
        ServerMessage::HelloAck { version, .. } => assert_eq!(version, PROTOCOL_VERSION),
        other => panic!("expected HelloAck, got {other:?}"),
    }
    send(
        &mut bad_signature,
        &ClientMessage::AuthResponse {
            signature: String::from("not-a-valid-signature"),
        },
    )
    .await;
    assert_error(&recv(&mut bad_signature).await, ErrorCode::AuthFailed);
}

#[tokio::test]
async fn match_and_legal_play_broadcasts_state() {
    let mut game = start_match().await;
    let game_id = game.game_id.clone();

    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 0,
            mov: WireMove::Play { x: 3, y: 3 },
        },
    )
    .await;

    assert_state(
        &recv(&mut game.black).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Play { x: 3, y: 3 }),
        CapturesDto { black: 0, white: 0 },
    );
    assert_state(
        &recv(&mut game.white).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Play { x: 3, y: 3 }),
        CapturesDto { black: 0, white: 0 },
    );
    match recv(&mut game.white).await {
        ServerMessage::MoveAccepted { game_id: id, seq } => {
            assert_eq!(id, game_id);
            assert_eq!(seq, 1, "accepted seq 是落子后的权威手数");
        }
        other => panic!("expected MoveAccepted, got {other:?}"),
    }
}

#[tokio::test]
async fn illegal_unauthorized_and_duplicate_seq_are_rejected() {
    let mut game = start_match().await;
    let game_id = game.game_id.clone();

    // 白方在黑方行棋前落子 → NotYourTurn。
    send(
        &mut game.white,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 0,
            mov: WireMove::Play { x: 4, y: 4 },
        },
    )
    .await;
    assert_error(&recv(&mut game.white).await, ErrorCode::NotYourTurn);

    // 错误的 seq → InvalidRequest。
    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 5,
            mov: WireMove::Play { x: 4, y: 4 },
        },
    )
    .await;
    assert_error(&recv(&mut game.black).await, ErrorCode::InvalidRequest);

    // 不存在的 game_id → GameNotFound。
    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: String::from("g-unknown"),
            seq: 0,
            mov: WireMove::Play { x: 4, y: 4 },
        },
    )
    .await;
    assert_error(&recv(&mut game.black).await, ErrorCode::GameNotFound);

    // 合法落子。
    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 0,
            mov: WireMove::Play { x: 3, y: 3 },
        },
    )
    .await;
    assert_state(
        &recv(&mut game.black).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Play { x: 3, y: 3 }),
        CapturesDto { black: 0, white: 0 },
    );
    assert_state(
        &recv(&mut game.white).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Play { x: 3, y: 3 }),
        CapturesDto { black: 0, white: 0 },
    );
    assert!(matches!(
        recv(&mut game.white).await,
        ServerMessage::MoveAccepted { seq: 1, .. }
    ));

    // 重复提交同一 seq → InvalidRequest（幂等去重由服务端权威手数保证）。
    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 0,
            mov: WireMove::Play { x: 4, y: 4 },
        },
    )
    .await;
    assert_error(&recv(&mut game.black).await, ErrorCode::InvalidRequest);

    // 白方重复落在已占点 → IllegalMove。
    send(
        &mut game.white,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 1,
            mov: WireMove::Play { x: 3, y: 3 },
        },
    )
    .await;
    match recv(&mut game.white).await {
        ServerMessage::Error { code, message, .. } => {
            assert_eq!(code, ErrorCode::IllegalMove);
            assert!(
                message.contains("occupied"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected IllegalMove error, got {other:?}"),
    }
}

#[tokio::test]
async fn double_pass_ends_game() {
    let mut game = start_match().await;
    let game_id = game.game_id.clone();

    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 0,
            mov: WireMove::Pass,
        },
    )
    .await;
    assert_state(
        &recv(&mut game.black).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    assert_state(
        &recv(&mut game.white).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    assert!(matches!(
        recv(&mut game.white).await,
        ServerMessage::MoveAccepted { seq: 1, .. }
    ));

    send(
        &mut game.white,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 1,
            mov: WireMove::Pass,
        },
    )
    .await;

    // 黑方：State → MoveAccepted → GameOver。
    assert_state(
        &recv(&mut game.black).await,
        &game_id,
        2,
        WireColor::Black,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    assert!(matches!(
        recv(&mut game.black).await,
        ServerMessage::MoveAccepted { seq: 2, .. }
    ));
    match recv(&mut game.black).await {
        ServerMessage::GameOver {
            game_id: id,
            seq,
            result,
        } => {
            assert_eq!(id, game_id);
            assert_eq!(seq, 2);
            assert_eq!(result.reason, EndReasonDto::DoublePass);
            assert_eq!(result.winner, Some(WireColor::White));
            assert!((result.black_score - 0.0).abs() < f32::EPSILON);
            assert!((result.white_score - KOMI).abs() < f32::EPSILON);
        }
        other => panic!("expected GameOver for black, got {other:?}"),
    }

    // 白方：State → GameOver。
    assert_state(
        &recv(&mut game.white).await,
        &game_id,
        2,
        WireColor::Black,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    match recv(&mut game.white).await {
        ServerMessage::GameOver { seq, result, .. } => {
            assert_eq!(seq, 2);
            assert_eq!(result.reason, EndReasonDto::DoublePass);
            assert_eq!(result.winner, Some(WireColor::White));
        }
        other => panic!("expected GameOver for white, got {other:?}"),
    }
}

#[tokio::test]
async fn disconnect_after_grace_gives_opponent_the_win() {
    let mut game = start_match_with(TimeControlDto::default(), Duration::from_millis(200)).await;

    // 黑方断线且未恢复 → 宽限结束后白方按对手认输获胜。
    drop(game.black);

    let message = recv_until(&mut game.white, |message| {
        matches!(message, ServerMessage::GameOver { .. })
    })
    .await;
    match message {
        ServerMessage::GameOver { result, .. } => {
            assert_eq!(result.reason, EndReasonDto::Resign);
            assert_eq!(result.winner, Some(WireColor::White));
        }
        other => panic!("expected GameOver, got {other:?}"),
    }
}

#[tokio::test]
async fn resume_within_grace_restores_full_history() {
    let grace = Duration::from_secs(5);
    let mut game = start_match_with(TimeControlDto::default(), grace).await;
    let game_id = game.game_id.clone();
    let black_token = game.black_token.clone();

    // 黑方落子后断线。
    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 0,
            mov: WireMove::Play { x: 3, y: 3 },
        },
    )
    .await;
    assert_state(
        &recv(&mut game.black).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Play { x: 3, y: 3 }),
        CapturesDto { black: 0, white: 0 },
    );
    assert_state(
        &recv(&mut game.white).await,
        &game_id,
        1,
        WireColor::White,
        Some(WireMove::Play { x: 3, y: 3 }),
        CapturesDto { black: 0, white: 0 },
    );
    assert!(matches!(
        recv(&mut game.white).await,
        ServerMessage::MoveAccepted { seq: 1, .. }
    ));
    drop(game.black);

    // 白方在黑方断线期间继续落子。
    send(
        &mut game.white,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 1,
            mov: WireMove::Play { x: 4, y: 4 },
        },
    )
    .await;
    assert_state(
        &recv(&mut game.white).await,
        &game_id,
        2,
        WireColor::Black,
        Some(WireMove::Play { x: 4, y: 4 }),
        CapturesDto { black: 0, white: 0 },
    );

    // 黑方用原令牌 + 原身份重连并恢复：拿到完整历史与新令牌。
    // 恢复要求令牌与已认证身份同时匹配，防止令牌泄漏后被其他设备接管。
    let mut resumed = connect(game.server.address).await;
    handshake(&mut resumed, &game.black_identity).await;
    send(
        &mut resumed,
        &ClientMessage::Resume {
            game_id: game_id.clone(),
            resume_token: black_token.clone(),
            last_seq: 1,
        },
    )
    .await;

    let new_token = match recv(&mut resumed).await {
        ServerMessage::Resumed {
            game_id: id,
            config,
            your_color,
            moves,
            state,
            resume_token,
        } => {
            assert_eq!(id, game_id);
            assert_eq!(your_color, WireColor::Black);
            assert_eq!(config.board_size, BOARD_SIZE);
            assert_eq!(moves.len(), 2, "恢复必须携带完整历史");
            assert_eq!(moves[0], WireMove::Play { x: 3, y: 3 });
            assert_eq!(moves[1], WireMove::Play { x: 4, y: 4 });
            assert_state_dto(&state, 2, WireColor::Black);
            resume_token.expect("resume must rotate the token")
        }
        other => panic!("expected Resumed, got {other:?}"),
    };
    assert_ne!(new_token, black_token, "恢复成功后令牌必须轮换");

    // 恢复后黑方可以继续行棋。
    send(
        &mut resumed,
        &ClientMessage::Play {
            game_id: game_id.clone(),
            seq: 2,
            mov: WireMove::Play { x: 5, y: 5 },
        },
    )
    .await;
    assert_state(
        &recv(&mut resumed).await,
        &game_id,
        3,
        WireColor::White,
        Some(WireMove::Play { x: 5, y: 5 }),
        CapturesDto { black: 0, white: 0 },
    );
}

#[tokio::test]
async fn resume_with_wrong_token_is_rejected() {
    let grace = Duration::from_secs(5);
    let game = start_match_with(TimeControlDto::default(), grace).await;
    let game_id = game.game_id.clone();

    drop(game.black);

    let mut resumed = connect(game.server.address).await;
    let dir = IdentityDir::new("wrong-token");
    let identity = DeviceIdentity::load_or_create_in(dir.path()).expect("identity");
    handshake(&mut resumed, &identity).await;
    send(
        &mut resumed,
        &ClientMessage::Resume {
            game_id: game_id.clone(),
            resume_token: String::from("deadbeef"),
            last_seq: 0,
        },
    )
    .await;
    assert_error(&recv(&mut resumed).await, ErrorCode::GameNotFound);
}

#[tokio::test]
async fn resume_with_valid_token_from_other_identity_is_rejected() {
    let grace = Duration::from_secs(5);
    let game = start_match_with(TimeControlDto::default(), grace).await;
    let game_id = game.game_id.clone();
    let black_token = game.black_token.clone();

    drop(game.black);

    // 令牌正确但身份不同：拒绝接管，避免令牌泄漏导致对局被劫持。
    let mut intruder = connect(game.server.address).await;
    let dir = IdentityDir::new("resume-other-identity");
    let identity = DeviceIdentity::load_or_create_in(dir.path()).expect("identity");
    handshake(&mut intruder, &identity).await;
    send(
        &mut intruder,
        &ClientMessage::Resume {
            game_id,
            resume_token: black_token,
            last_seq: 0,
        },
    )
    .await;
    assert_error(&recv(&mut intruder).await, ErrorCode::GameNotFound);
}

#[tokio::test]
async fn queue_does_not_retain_matched_entries() {
    let mut game = start_match().await;
    let first_game = game.game_id.clone();

    // 双方连续 Pass 结束第一局。
    send(
        &mut game.black,
        &ClientMessage::Play {
            game_id: first_game.clone(),
            seq: 0,
            mov: WireMove::Pass,
        },
    )
    .await;
    assert_state(
        &recv(&mut game.black).await,
        &first_game,
        1,
        WireColor::White,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    assert_state(
        &recv(&mut game.white).await,
        &first_game,
        1,
        WireColor::White,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    assert!(matches!(
        recv(&mut game.white).await,
        ServerMessage::MoveAccepted { seq: 1, .. }
    ));
    send(
        &mut game.white,
        &ClientMessage::Play {
            game_id: first_game.clone(),
            seq: 1,
            mov: WireMove::Pass,
        },
    )
    .await;
    assert_state(
        &recv(&mut game.black).await,
        &first_game,
        2,
        WireColor::Black,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    assert!(matches!(
        recv(&mut game.black).await,
        ServerMessage::MoveAccepted { seq: 2, .. }
    ));
    assert!(matches!(
        recv(&mut game.black).await,
        ServerMessage::GameOver { .. }
    ));
    assert_state(
        &recv(&mut game.white).await,
        &first_game,
        2,
        WireColor::Black,
        Some(WireMove::Pass),
        CapturesDto { black: 0, white: 0 },
    );
    assert!(matches!(
        recv(&mut game.white).await,
        ServerMessage::GameOver { .. }
    ));

    // 仅黑方重新入队：若已匹配会话仍残留队列，会被“幽灵条目”立刻撮合并收到 MatchFound。
    queue_join(&mut game.black, TimeControlDto::default()).await;
    let ghost = timeout(Duration::from_millis(400), game.black.next()).await;
    assert!(
        ghost.is_err(),
        "matched session must not linger in the queue"
    );

    // 白方重新入队后才开始新对局，且手数与棋盘归零。
    queue_join(&mut game.white, TimeControlDto::default()).await;
    let new_game = match recv_until(&mut game.black, |message| {
        matches!(message, ServerMessage::MatchFound { .. })
    })
    .await
    {
        ServerMessage::MatchFound { game_id, .. } => game_id,
        other => panic!("expected MatchFound, got {other:?}"),
    };
    assert_ne!(new_game, first_game, "rematch must create a new game");
    match recv(&mut game.black).await {
        ServerMessage::GameStart {
            game_id,
            moves,
            state,
            ..
        } => {
            assert_eq!(game_id, new_game);
            assert!(moves.is_empty());
            assert_state_dto(&state, 0, WireColor::Black);
        }
        other => panic!("expected GameStart, got {other:?}"),
    }
    match recv(&mut game.white).await {
        ServerMessage::MatchFound { game_id, .. } => assert_eq!(game_id, new_game),
        other => panic!("expected MatchFound, got {other:?}"),
    }
    match recv(&mut game.white).await {
        ServerMessage::GameStart { game_id, .. } => assert_eq!(game_id, new_game),
        other => panic!("expected GameStart, got {other:?}"),
    }
}

#[tokio::test]
async fn timed_game_broadcasts_clock_and_times_out() {
    let time_control = TimeControlDto {
        main_secs: 2,
        byoyomi_secs: 0,
        periods: 0,
    };
    let mut game = start_match_with(time_control, DEFAULT_RESUME_GRACE).await;
    let game_id = game.game_id.clone();

    let message = recv_until(&mut game.black, |message| {
        matches!(message, ServerMessage::Clock { .. })
    })
    .await;
    match message {
        ServerMessage::Clock {
            game_id: id,
            seq,
            clocks,
        } => {
            assert_eq!(id, game_id);
            assert_eq!(seq, 0);
            assert!(!clocks.unlimited);
            assert_eq!(clocks.to_move, WireColor::Black);
            assert!(
                clocks.black.main_left_secs < 2,
                "black clock should tick down, got {clocks:?}"
            );
        }
        other => panic!("expected Clock for black, got {other:?}"),
    }

    for ws in [&mut game.black, &mut game.white] {
        let message = recv_until(ws, |message| {
            matches!(message, ServerMessage::GameOver { .. })
        })
        .await;
        match message {
            ServerMessage::GameOver { seq, result, .. } => {
                assert_eq!(seq, 0);
                assert_eq!(result.reason, EndReasonDto::Timeout);
                assert_eq!(result.winner, Some(WireColor::White));
                assert!((result.black_score - 0.0).abs() < f32::EPSILON);
                assert!((result.white_score - KOMI).abs() < f32::EPSILON);
            }
            other => panic!("expected GameOver by timeout, got {other:?}"),
        }
    }

    let next = timeout(Duration::from_millis(1300), game.black.next()).await;
    assert!(next.is_err(), "clock task must stop after timeout");
}

#[tokio::test]
async fn untimed_game_never_broadcasts_clock() {
    let mut game = start_match().await;

    for ws in [&mut game.black, &mut game.white] {
        let next = timeout(Duration::from_millis(1300), ws.next()).await;
        assert!(
            next.is_err(),
            "untimed game must not broadcast clock updates"
        );
    }
}

#[tokio::test]
async fn invalid_time_control_is_rejected() {
    let server = TestServer::start().await;
    let dir = IdentityDir::new("invalid-time-control");
    let identity = DeviceIdentity::load_or_create_in(dir.path()).expect("identity");
    let mut ws = connect(server.address).await;
    handshake(&mut ws, &identity).await;

    send(
        &mut ws,
        &ClientMessage::QueueJoin {
            board_size: BOARD_SIZE,
            ruleset: Ruleset::Chinese,
            komi: KOMI,
            time_control: TimeControlDto {
                main_secs: 60,
                byoyomi_secs: 3601,
                periods: 3,
            },
        },
    )
    .await;
    assert_error(&recv(&mut ws).await, ErrorCode::InvalidRequest);

    send(
        &mut ws,
        &ClientMessage::QueueJoin {
            board_size: BOARD_SIZE,
            ruleset: Ruleset::Chinese,
            komi: KOMI,
            time_control: TimeControlDto {
                main_secs: 60,
                byoyomi_secs: 30,
                periods: 11,
            },
        },
    )
    .await;
    assert_error(&recv(&mut ws).await, ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn leave_queue_prevents_matching() {
    let server = TestServer::start().await;
    let dir = IdentityDir::new("leave-queue");
    let identity = DeviceIdentity::load_or_create_in(dir.path()).expect("identity");
    let mut ws = connect(server.address).await;
    handshake(&mut ws, &identity).await;

    queue_join(&mut ws, TimeControlDto::default()).await;
    send(&mut ws, &ClientMessage::LeaveQueue).await;

    let dir2 = IdentityDir::new("leave-queue-opponent");
    let other = DeviceIdentity::load_or_create_in(dir2.path()).expect("identity");
    let mut opponent = connect(server.address).await;
    handshake(&mut opponent, &other).await;
    queue_join(&mut opponent, TimeControlDto::default()).await;

    let next = timeout(Duration::from_millis(500), ws.next()).await;
    assert!(next.is_err(), "离开队列后不应再收到 MatchFound");
    let next = timeout(Duration::from_millis(500), opponent.next()).await;
    assert!(next.is_err(), "离开队列者不应被匹配");
}
