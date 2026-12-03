//! 联网对局的状态机（不依赖终端，便于测试）。

use std::time::{Duration, Instant};

use weiqi_core::{Color, GameState, Move, Point};
use weiqi_identity::{DeviceIdentity, auth_message};
use weiqi_protocol::{
    CAPABILITY_HISTORY, CAPABILITY_RESUME, ClientMessage, ClockStateDto, ErrorCode, GameConfigDto,
    MIN_SUPPORTED_VERSION, PROTOCOL_VERSION, Ruleset, ServerMessage, StateDto, TimeControlDto,
    WireColor, WireMove,
};

use crate::app_core::{
    App, BoardView, Effect, Event, GaugeView, Key, Sidebar, SidebarItem, StatusBar, ViewModel,
    fill_ratio, move_sidebar,
};
use crate::convert;
use crate::net::NetEvent;

/// 无消息多久后发送心跳。
const PING_IDLE: Duration = Duration::from_secs(10);
/// 心跳发出后多久未收到任何消息判定连接异常。
const PONG_TIMEOUT: Duration = Duration::from_secs(5);
/// 本地展示的重连宽限估计；服务端宽限为 30s（架构 §9.2）。
const RECONNECT_GRACE: Duration = Duration::from_secs(30);

/// 联网对局所处的阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Authenticating,
    Queued,
    Playing,
    Finished,
}

impl Phase {
    /// 状态栏使用的阶段名称。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Authenticating => "authenticating",
            Self::Queued => "queued",
            Self::Playing => "playing",
            Self::Finished => "finished",
        }
    }
}

/// 服务端下发的全量对局快照（`GameStart` / `Resumed` 共用）。
struct Snapshot {
    game_id: String,
    config: GameConfigDto,
    your_color: WireColor,
    moves: Vec<WireMove>,
    state: StateDto,
    resume_token: Option<String>,
}

/// 联网对局应用：只保存服务器同步来的权威状态，不做乐观更新。
pub struct OnlineApp {
    identity: DeviceIdentity,
    display_name: String,
    board_size: u8,
    komi: f32,
    phase: Phase,
    game_id: Option<String>,
    opponent: Option<String>,
    your_color: Option<Color>,
    to_move: Option<Color>,
    /// 以服务端历史重放得到的本地棋盘。
    game: Option<GameState>,
    /// 重放后的棋子缓存，供渲染读取。
    stones: Vec<(Point, Color)>,
    last_move: Option<Point>,
    captures: (u32, u32),
    mov_number: u32,
    /// 与服务端一致的权威手数，也是下一手 `Play` 的 `seq`。
    local_seq: u64,
    cursor: Point,
    message: String,
    result: Option<String>,
    time_control: TimeControlDto,
    clocks: Option<ClockStateDto>,
    /// 断线恢复令牌；`Resumed` 后轮换。
    resume_token: Option<String>,
    /// 本次连接是否需要发送 `Resume`。
    pending_resume: bool,
    show_help: bool,
    /// 最近一次 `Tick` 注入的时间。
    last_tick: Option<Instant>,
    /// 最近一次收到服务端消息（或建立连接）的时间。
    last_rx: Option<Instant>,
    /// 已发出但尚未得到任何响应的心跳。
    pending_ping: Option<(String, Instant)>,
    next_ping: u64,
    /// 当前是否处于已连接状态（断线后停止心跳）。
    connected: bool,
    /// 是否处于“已断开、等待网络层重连”的状态；此时禁止落子。
    reconnecting: bool,
    /// 重连宽限的本地估计截止时间，用于状态栏倒计时。
    reconnect_deadline: Option<Instant>,
    /// 内嵌 host 的房主确认提示；显示在状态栏第三行。
    host_notice: Option<String>,
}

impl OnlineApp {
    /// 创建联网应用；`display_name` 随 `Hello` 上报，`time_control` 随 `QueueJoin` 上报。
    #[must_use]
    pub fn new(
        identity: DeviceIdentity,
        display_name: String,
        board_size: u8,
        komi: f32,
        time_control: TimeControlDto,
    ) -> Self {
        Self {
            identity,
            display_name,
            board_size,
            komi,
            phase: Phase::Connecting,
            game_id: None,
            opponent: None,
            your_color: None,
            to_move: None,
            game: None,
            stones: Vec::new(),
            last_move: None,
            captures: (0, 0),
            mov_number: 0,
            local_seq: 0,
            cursor: Point::new(board_size / 2, board_size / 2),
            message: String::from("connecting to server..."),
            result: None,
            time_control,
            clocks: None,
            resume_token: None,
            pending_resume: false,
            show_help: false,
            last_tick: None,
            last_rx: None,
            pending_ping: None,
            next_ping: 0,
            connected: false,
            reconnecting: false,
            reconnect_deadline: None,
            host_notice: None,
        }
    }

    /// 构造 v3 `Hello`，初始连接与重连共用。
    fn hello(&self) -> ClientMessage {
        ClientMessage::Hello {
            min_version: MIN_SUPPORTED_VERSION,
            max_version: PROTOCOL_VERSION,
            public_key: self.identity.public_key_base64(),
            machine_code_hash: self.identity.machine_code_hash().to_string(),
            display_name: self.display_name.clone(),
            client_name: String::from("weiqi"),
            client_version: env!("CARGO_PKG_VERSION").to_string(),
            capabilities: vec![CAPABILITY_RESUME.into(), CAPABILITY_HISTORY.into()],
        }
    }

    /// 连接建立（含重连）后需要发送的第一条消息。
    #[must_use]
    pub fn initial_message(&self) -> ClientMessage {
        self.hello()
    }

    /// 每次（重新）连上服务端时调用：尚未终局的对局会标记为待恢复。
    pub fn on_connected(&mut self) -> ClientMessage {
        let resumable =
            self.phase != Phase::Finished && self.game_id.is_some() && self.resume_token.is_some();
        self.pending_resume = resumable;
        if resumable {
            self.phase = Phase::Connecting;
        }
        self.hello()
    }

    fn queue_join(&self) -> ClientMessage {
        ClientMessage::QueueJoin {
            board_size: self.board_size,
            ruleset: Ruleset::Chinese,
            komi: self.komi,
            time_control: self.time_control,
        }
    }

    /// 处理一条服务端消息，返回需要回给服务端的消息。
    pub fn on_server_message(&mut self, message: ServerMessage) -> Vec<ClientMessage> {
        let mut outgoing = Vec::new();
        match message {
            ServerMessage::HelloAck {
                version,
                challenge_nonce,
                ..
            } => {
                if version != PROTOCOL_VERSION {
                    self.phase = Phase::Finished;
                    self.pending_resume = false;
                    self.message =
                        format!("protocol mismatch: server {version}, client {PROTOCOL_VERSION}");
                    return outgoing;
                }
                self.phase = Phase::Authenticating;
                let signature = self
                    .identity
                    .signature_base64(&auth_message(&challenge_nonce, &version.to_string()));
                outgoing.push(ClientMessage::AuthResponse { signature });
                let resume = if self.pending_resume {
                    self.game_id.clone().zip(self.resume_token.clone()).map(
                        |(game_id, resume_token)| ClientMessage::Resume {
                            game_id,
                            resume_token,
                            last_seq: self.local_seq,
                        },
                    )
                } else {
                    None
                };
                if let Some(resume) = resume {
                    outgoing.push(resume);
                    self.message = String::from("resuming...");
                } else {
                    self.pending_resume = false;
                    outgoing.push(self.queue_join());
                    self.message = String::from("authenticating...");
                }
            }
            ServerMessage::MatchFound { game_id, opponent } => {
                self.game_id = Some(game_id);
                self.opponent = Some(opponent.clone());
                self.phase = Phase::Queued;
                self.message = format!("matched with {opponent}, waiting for game start");
            }
            ServerMessage::GameStart {
                game_id,
                config,
                your_color,
                moves,
                state,
                resume_token,
            } => {
                let intro = format!(
                    "game started - you are {}",
                    convert::wire_color_name(your_color)
                );
                self.load_snapshot(
                    Snapshot {
                        game_id,
                        config,
                        your_color,
                        moves,
                        state,
                        resume_token,
                    },
                    intro,
                );
            }
            ServerMessage::State {
                game_id,
                seq,
                mov_number,
                to_move,
                last_move,
                captures,
                clocks,
            } => {
                if self.game_id.as_deref() != Some(game_id.as_str()) {
                    return outgoing;
                }
                if seq <= self.local_seq {
                    return outgoing;
                }
                if seq != self.local_seq + 1 {
                    if let Some(resume_token) = self.resume_token.clone() {
                        outgoing.push(ClientMessage::Resume {
                            game_id,
                            resume_token,
                            last_seq: self.local_seq,
                        });
                        self.message = String::from("resyncing...");
                    } else {
                        self.message =
                            format!("state gap: expected seq {}, got {seq}", self.local_seq + 1);
                    }
                    return outgoing;
                }

                let mut replay_error = None;
                if let Some(mv) = last_move.as_ref() {
                    if let Some(game) = self.game.as_mut() {
                        if let Err(err) = game.play(convert::move_from_wire(mv)) {
                            replay_error = Some(err.to_string());
                        }
                        self.stones = collect_stones(game);
                    }
                }

                self.local_seq = seq;
                self.mov_number = mov_number;
                self.to_move = Some(convert::color_from_wire(to_move));
                self.captures = (captures.black, captures.white);
                self.clocks = Some(clocks);
                self.last_move = last_move.as_ref().and_then(move_point);
                self.phase = Phase::Playing;
                self.message =
                    replay_error.map_or_else(String::new, |err| format!("replay error: {err}"));
            }
            ServerMessage::Clock {
                game_id,
                seq,
                clocks,
            } => {
                if self.game_id.as_deref() != Some(game_id.as_str()) {
                    return outgoing;
                }
                if seq < self.local_seq {
                    return outgoing;
                }
                self.to_move = Some(convert::color_from_wire(clocks.to_move));
                self.clocks = Some(clocks);
            }
            ServerMessage::MoveAccepted { .. } => {
                self.message = String::from("move accepted");
            }
            ServerMessage::Resumed {
                game_id,
                config,
                your_color,
                moves,
                state,
                resume_token,
            } => {
                self.load_snapshot(
                    Snapshot {
                        game_id,
                        config,
                        your_color,
                        moves,
                        state,
                        resume_token,
                    },
                    String::from("resumed"),
                );
            }
            ServerMessage::GameOver {
                game_id,
                seq,
                result,
            } => {
                if self.game_id.as_deref() != Some(game_id.as_str()) {
                    return outgoing;
                }
                if seq < self.local_seq {
                    return outgoing;
                }
                let text = convert::dto_result_text(&result);
                self.result = Some(text.clone());
                self.phase = Phase::Finished;
                self.pending_resume = false;
                self.message = text;
            }
            ServerMessage::Error { code, message, .. } => {
                self.message = format!("error: {code}: {message}");
                match code {
                    // 认证与版本错误无法在当前连接上恢复。
                    ErrorCode::AuthFailed | ErrorCode::VersionMismatch => {
                        self.phase = Phase::Finished;
                        self.pending_resume = false;
                    }
                    // 恢复失败的终局错误；普通对局中的 GameNotFound 只提示不结束会话。
                    ErrorCode::GameNotFound if self.pending_resume => {
                        self.phase = Phase::Finished;
                        self.pending_resume = false;
                    }
                    // InvalidRequest / NotYourTurn / IllegalMove / Busy 等只提示。
                    _ => {}
                }
            }
            ServerMessage::Pong { .. } => {}
        }
        outgoing
    }

    /// 用服务端的全量快照覆盖本地状态（`GameStart` / `Resumed` 共用）。
    fn load_snapshot(&mut self, snapshot: Snapshot, message: String) {
        let Snapshot {
            game_id,
            config,
            your_color,
            moves,
            state,
            resume_token,
        } = snapshot;
        let core_config = match weiqi_core::GameConfig::with_komi(config.board_size, config.komi) {
            Ok(config) => config,
            Err(err) => {
                self.phase = Phase::Finished;
                self.message = format!("invalid game config: {err}");
                return;
            }
        };
        let mut game = GameState::new(core_config);
        let mut replay_error = None;
        for mv in &moves {
            if let Err(err) = game.play(convert::move_from_wire(mv)) {
                replay_error = Some(err.to_string());
            }
        }
        self.board_size = config.board_size;
        self.komi = config.komi;
        self.time_control = config.time_control;
        self.game_id = Some(game_id);
        self.your_color = Some(convert::color_from_wire(your_color));
        self.apply_state_fields(&state);
        self.resume_token = resume_token;
        self.pending_resume = false;
        self.result = None;
        self.phase = Phase::Playing;
        self.stones = collect_stones(&game);
        self.game = Some(game);
        self.clamp_cursor();
        self.message = replay_error.map_or(message, |err| format!("replay error: {err}"));
    }

    /// 从 `StateDto` 同步手数、行棋方、提子、时钟与末手。
    fn apply_state_fields(&mut self, state: &StateDto) {
        self.local_seq = state.seq;
        self.mov_number = state.mov_number;
        self.to_move = Some(convert::color_from_wire(state.to_move));
        self.captures = (state.captures.black, state.captures.white);
        self.clocks = Some(state.clocks);
        self.last_move = state.last_move.as_ref().and_then(move_point);
    }

    /// 处理按键：返回需要 `main` 执行的消息或退出。
    fn on_key(&mut self, key: Key) -> Vec<Effect> {
        if key == Key::Help {
            self.toggle_help();
            return Vec::new();
        }
        if self.show_help {
            self.show_help = false;
            return Vec::new();
        }
        match key {
            Key::Quit => vec![Effect::Quit],
            Key::Up => {
                self.move_cursor(0, -1);
                Vec::new()
            }
            Key::Down => {
                self.move_cursor(0, 1);
                Vec::new()
            }
            Key::Left => {
                self.move_cursor(-1, 0);
                Vec::new()
            }
            Key::Right => {
                self.move_cursor(1, 0);
                Vec::new()
            }
            Key::Enter => self.send_play(WireMove::Play {
                x: self.cursor.x,
                y: self.cursor.y,
            }),
            Key::Pass => self.send_play(WireMove::Pass),
            Key::Resign => self.send_play(WireMove::Resign),
            Key::Save => {
                self.message = String::from("save is not available online");
                Vec::new()
            }
            Key::Requeue => self
                .requeue()
                .map_or_else(Vec::new, |message| vec![Effect::Send(message)]),
            Key::First
            | Key::Last
            | Key::Help
            | Key::Blunder
            | Key::Hint
            | Key::Undo
            | Key::ToggleCoordinates
            | Key::Pause
            | Key::ToggleMoveNumbers
            | Key::DeadStone
            | Key::Cancel
            | Key::BranchPrev
            | Key::BranchNext
            | Key::DeleteNode
            | Key::CursorUp
            | Key::CursorDown
            | Key::CursorLeft
            | Key::CursorRight
            | Key::ToggleOwnership
            | Key::TogglePerspective
            | Key::Coach
            | Key::Practice
            | Key::Candidate(_) => Vec::new(),
        }
    }

    fn send_play(&mut self, mov: WireMove) -> Vec<Effect> {
        self.build_play(mov)
            .map_or_else(Vec::new, |message| vec![Effect::Send(message)])
    }

    /// 处理网络层事件：握手、消息与断线提示。
    fn on_net(&mut self, event: NetEvent) -> Vec<Effect> {
        match event {
            NetEvent::Connected => {
                self.connected = true;
                self.reconnecting = false;
                self.reconnect_deadline = None;
                self.last_rx = self.last_tick;
                self.pending_ping = None;
                vec![Effect::Send(self.on_connected())]
            }
            NetEvent::Message(message) => {
                self.connected = true;
                self.reconnecting = false;
                self.reconnect_deadline = None;
                self.last_rx = self.last_tick;
                self.pending_ping = None;
                self.on_server_message(message)
                    .into_iter()
                    .map(Effect::Send)
                    .collect()
            }
            NetEvent::Disconnected(text) => {
                self.connected = false;
                self.reconnecting = true;
                self.reconnect_deadline = self.last_tick.map(|now| now + RECONNECT_GRACE);
                self.pending_ping = None;
                self.last_rx = None;
                self.set_message(text);
                Vec::new()
            }
        }
    }

    /// 心跳：静默 20s 发一次 ping，发出后 10s 无任何消息则提示连接异常。
    fn heartbeat(&mut self, now: Instant) -> Vec<Effect> {
        let Some(last_rx) = self.last_rx else {
            return Vec::new();
        };
        if let Some((_, sent_at)) = &self.pending_ping {
            if now.saturating_duration_since(*sent_at) >= PONG_TIMEOUT {
                self.pending_ping = None;
                self.last_rx = None;
                self.connected = false;
                self.reconnecting = true;
                self.reconnect_deadline = Some(now + RECONNECT_GRACE);
                self.message = String::from("connection timed out - reconnecting...");
            }
            return Vec::new();
        }
        if now.saturating_duration_since(last_rx) >= PING_IDLE {
            let nonce = format!("ping-{}", self.next_ping);
            self.next_ping += 1;
            self.pending_ping = Some((nonce.clone(), now));
            return vec![Effect::Send(ClientMessage::Ping { nonce })];
        }
        Vec::new()
    }

    /// 终局后再战：清空上一局并重新入队。
    fn requeue(&mut self) -> Option<ClientMessage> {
        if self.phase != Phase::Finished {
            self.message = String::from("cannot requeue now");
            return None;
        }
        self.game = None;
        self.stones.clear();
        self.last_move = None;
        self.captures = (0, 0);
        self.mov_number = 0;
        self.local_seq = 0;
        self.result = None;
        self.to_move = None;
        self.game_id = None;
        self.opponent = None;
        self.clocks = None;
        self.your_color = None;
        self.resume_token = None;
        self.pending_resume = false;
        self.phase = Phase::Queued;
        self.message = String::from("requeued, waiting for an opponent");
        Some(self.queue_join())
    }

    fn build_play(&mut self, mov: WireMove) -> Option<ClientMessage> {
        let game_id = self.action_game_id()?;
        self.message = String::from("waiting for the server...");
        Some(ClientMessage::Play {
            game_id,
            seq: self.local_seq,
            mov,
        })
    }

    /// 校验当前是否可以行动，返回对局 id；不可行动时写入提示。
    fn action_game_id(&mut self) -> Option<String> {
        if self.reconnecting {
            self.message = String::from("reconnecting - moves are disabled");
            return None;
        }
        if self.phase != Phase::Playing {
            self.message = String::from("no active game");
            return None;
        }
        let Some(game_id) = self.game_id.clone() else {
            self.message = String::from("no active game");
            return None;
        };
        if !self.is_my_turn() {
            self.message = String::from("not your turn");
            return None;
        }
        Some(game_id)
    }

    /// 按偏移移动光标；越界时钳制在当前棋盘内。
    pub fn move_cursor(&mut self, dx: i8, dy: i8) {
        let max = i16::from(self.board_size) - 1;
        let x = (i16::from(self.cursor.x) + i16::from(dx)).clamp(0, max);
        let y = (i16::from(self.cursor.y) + i16::from(dy)).clamp(0, max);
        self.cursor = Point::new(x as u8, y as u8);
    }

    fn clamp_cursor(&mut self) {
        let max = self.board_size.saturating_sub(1);
        self.cursor = Point::new(self.cursor.x.min(max), self.cursor.y.min(max));
    }

    /// 是否轮到自己落子。
    #[must_use]
    pub fn is_my_turn(&self) -> bool {
        self.phase == Phase::Playing && self.your_color.is_some() && self.your_color == self.to_move
    }

    /// 当前阶段。
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// 棋盘尺寸。
    #[must_use]
    pub fn board_size(&self) -> u8 {
        self.board_size
    }

    /// 贴目。
    #[must_use]
    pub fn komi(&self) -> f32 {
        self.komi
    }

    /// 当前对局 id；未匹配时为 `None`。
    #[must_use]
    pub fn game_id(&self) -> Option<&str> {
        self.game_id.as_deref()
    }

    /// 与服务端一致的权威手数，也是下一手 `Play` 的 `seq`。
    #[must_use]
    pub fn local_seq(&self) -> u64 {
        self.local_seq
    }

    /// 服务器的权威手数（显示用）。
    #[must_use]
    pub fn mov_number(&self) -> u32 {
        self.mov_number
    }

    /// 最新时钟状态；尚未收到 `State` / `Clock` 时为 `None`。
    #[must_use]
    pub fn clocks(&self) -> Option<&ClockStateDto> {
        self.clocks.as_ref()
    }

    /// 本局时间制；未收到 `GameStart` 时为入队时上报的值。
    #[must_use]
    pub fn time_control(&self) -> TimeControlDto {
        self.time_control
    }

    /// 打开帮助浮层。
    pub fn show_help(&mut self) {
        self.show_help = true;
    }

    /// 切换帮助浮层的可见性。
    pub fn toggle_help(&mut self) {
        self.show_help = !self.show_help;
    }

    /// 帮助浮层是否可见。
    #[must_use]
    pub fn help_visible(&self) -> bool {
        self.show_help
    }

    /// 当前行棋方；未开局时为 `None`。
    #[must_use]
    pub fn to_move(&self) -> Option<Color> {
        self.to_move
    }

    /// 自己的颜色；未开局时为 `None`。
    #[must_use]
    pub fn your_color(&self) -> Option<Color> {
        self.your_color
    }

    /// 对手显示名。
    #[must_use]
    pub fn opponent(&self) -> Option<&str> {
        self.opponent.as_deref()
    }

    /// 双方提子数。
    #[must_use]
    pub fn captures(&self) -> (u32, u32) {
        self.captures
    }

    /// 棋盘上的棋子。
    #[must_use]
    pub fn stones(&self) -> &[(Point, Color)] {
        &self.stones
    }

    /// 完整走子历史（供 UI 侧栏）。
    #[must_use]
    pub fn history(&self) -> &[Move] {
        self.game.as_ref().map_or(&[], GameState::history)
    }

    /// 末手落子位置。
    #[must_use]
    pub fn last_move(&self) -> Option<Point> {
        self.last_move
    }

    /// 当前光标位置。
    #[must_use]
    pub fn cursor(&self) -> Point {
        self.cursor
    }

    /// 当前提示或错误信息。
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 终局结果文案。
    #[must_use]
    pub fn result_text(&self) -> Option<String> {
        self.result.clone()
    }

    /// 网络层（连接/断开）的提示，直接展示在状态栏。
    pub fn set_message(&mut self, message: String) {
        self.message = message;
    }

    /// 设置房主确认提示；`None` 恢复普通状态栏内容。
    pub fn set_host_notice(&mut self, notice: Option<String>) {
        self.host_notice = notice;
    }

    fn gauge(&self) -> Option<GaugeView> {
        let control = self.time_control;
        if control.main_secs == 0 {
            return None;
        }
        let clocks = self.clocks.as_ref()?;
        if clocks.unlimited {
            return None;
        }
        let view = match convert::color_from_wire(clocks.to_move) {
            Color::Black => &clocks.black,
            Color::White => &clocks.white,
        };
        let (left, total) = if view.in_byoyomi {
            (
                f64::from(view.byoyomi_left_secs),
                f64::from(control.byoyomi_secs),
            )
        } else {
            (f64::from(view.main_left_secs), f64::from(control.main_secs))
        };
        Some(GaugeView {
            ratio: fill_ratio(left, total),
            label: convert::clock_state_text(clocks),
        })
    }

    fn sidebar(&self) -> Option<Sidebar> {
        let history = self.history();
        if !history.is_empty() {
            return move_sidebar(history, self.board_size, history.len().checked_sub(1));
        }
        let last = self.last_move.map_or_else(
            || String::from("-"),
            |point| convert::point_label(point, self.board_size),
        );
        Some(Sidebar {
            title: String::from(" Moves "),
            items: vec![SidebarItem {
                text: format!("last {last}  move {}", self.mov_number),
                highlight: false,
            }],
        })
    }

    fn status(&self) -> StatusBar {
        let (black, white) = self.captures;
        let clocks = self
            .clocks
            .as_ref()
            .map_or_else(String::new, convert::clock_state_text);
        let phase = if self.reconnecting {
            "reconnecting"
        } else {
            self.phase.label()
        };
        let mut first_line = format!(
            "{} | opponent: {} | you: {} | {} to move | captures B {} W {} | move {} | komi {:.1}",
            phase,
            self.opponent.as_deref().unwrap_or("-"),
            self.your_color.map_or("-", convert::color_name),
            self.to_move.map_or("-", convert::color_name),
            black,
            white,
            self.mov_number,
            self.komi
        );
        if !clocks.is_empty() {
            first_line.push_str(" | ");
            first_line.push_str(&clocks);
        }
        StatusBar {
            lines: [
                first_line,
                format!(
                    "arrows: move  enter: play  p: pass  r: resign  ?: help  q: quit{}",
                    if self.is_my_turn() {
                        "  [your turn]"
                    } else {
                        ""
                    }
                ),
                self.connection_notice(),
            ],
        }
    }

    /// 状态栏第三行：房主确认优先，其次重连倒计时，否则结果或提示。
    fn connection_notice(&self) -> String {
        if let Some(notice) = &self.host_notice {
            return notice.clone();
        }
        if !self.reconnecting {
            return self.result.clone().unwrap_or_else(|| self.message.clone());
        }
        let left = self
            .reconnect_deadline
            .zip(self.last_tick)
            .map_or(RECONNECT_GRACE, |(deadline, now)| {
                deadline.saturating_duration_since(now)
            });
        if left.is_zero() {
            String::from("reconnect grace expired · moves disabled")
        } else {
            format!("reconnecting... {}s left · moves disabled", left.as_secs())
        }
    }
}

impl App for OnlineApp {
    fn update(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Key(key) => self.on_key(key),
            Event::Click(_) => Vec::new(),
            Event::Net(event) => self.on_net(event),
            Event::Tick(now) => {
                self.last_tick = Some(now);
                if self.connected && self.last_rx.is_none() {
                    self.last_rx = Some(now);
                }
                self.heartbeat(now)
            }
            Event::Engine(_) => Vec::new(),
            Event::SaveCompleted { .. } | Event::Notice(_) => Vec::new(),
        }
    }

    fn view(&self) -> ViewModel {
        ViewModel {
            board: BoardView {
                size: self.board_size,
                stones: self.stones.clone(),
                cursor: Some(self.cursor),
                last_move: self.last_move,
                coordinates: true,
                dead: Vec::new(),
                candidates: Vec::new(),
                move_numbers: Vec::new(),
                marks: Vec::new(),
                show_move_numbers: false,
                ownership: Vec::new(),
                territory: Vec::new(),
            },
            sidebar: self.sidebar(),
            move_list: None,
            gauge: self.gauge(),
            status: self.status(),
            analysis: None,
            coach: None,
            help: self.show_help,
            black: None,
            white: None,
            score: None,
            result: None,
            dialog: None,
            scoring: None,
            lang: crate::app_core::Language::default(),
            theme: crate::app_core::Theme::default(),
        }
    }
}

/// 从对局棋盘收集所有棋子。
fn collect_stones(game: &GameState) -> Vec<(Point, Color)> {
    let size = game.config().size;
    let board = game.board();
    let mut stones = Vec::new();
    for y in 0..size {
        for x in 0..size {
            let point = Point::new(x, y);
            if let Some(color) = board.get(point) {
                stones.push((point, color));
            }
        }
    }
    stones
}

/// `WireMove` 为落子时返回坐标。
fn move_point(mv: &WireMove) -> Option<Point> {
    match convert::move_from_wire(mv) {
        Move::Play(point) => Some(point),
        Move::Pass | Move::Resign => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use weiqi_identity::verify_signature;
    use weiqi_protocol::{CapturesDto, EndReasonDto, GameResultDto, PlayerClockDto, WireColor};

    use super::*;

    fn test_identity() -> DeviceIdentity {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "weiqi-client-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let identity = DeviceIdentity::load_or_create_in(&dir).expect("create identity");
        let _ = std::fs::remove_dir_all(&dir);
        identity
    }

    fn app(identity: DeviceIdentity) -> OnlineApp {
        OnlineApp::new(
            identity,
            String::from("tester"),
            9,
            7.5,
            TimeControlDto::default(),
        )
    }

    fn press(app: &mut OnlineApp, key: Key) -> Vec<Effect> {
        app.update(Event::Key(key))
    }

    fn sent(effects: Vec<Effect>) -> Option<ClientMessage> {
        effects.into_iter().find_map(|effect| match effect {
            Effect::Send(message) => Some(message),
            _ => None,
        })
    }

    fn unlimited_clocks() -> ClockStateDto {
        ClockStateDto {
            black: PlayerClockDto {
                main_left_secs: 0,
                byoyomi_left_secs: 0,
                periods_left: 0,
                in_byoyomi: false,
            },
            white: PlayerClockDto {
                main_left_secs: 0,
                byoyomi_left_secs: 0,
                periods_left: 0,
                in_byoyomi: false,
            },
            to_move: WireColor::Black,
            unlimited: true,
        }
    }

    fn state(seq: u64, to_move: WireColor, last_move: Option<WireMove>) -> StateDto {
        StateDto {
            seq,
            mov_number: u32::try_from(seq).expect("seq fits in u32"),
            to_move,
            last_move,
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        }
    }

    fn start_game(app: &mut OnlineApp, token: Option<&str>) {
        app.on_server_message(ServerMessage::GameStart {
            game_id: String::from("g1"),
            config: GameConfigDto::new(9, 7.5),
            your_color: WireColor::Black,
            moves: Vec::new(),
            state: state(0, WireColor::Black, None),
            resume_token: token.map(String::from),
        });
    }

    #[test]
    fn hello_declares_v3_range_capabilities_and_identity() {
        let identity = test_identity();
        let public_key = identity.public_key_base64();
        let machine_code_hash = identity.machine_code_hash().to_string();
        let app = app(identity);

        match app.initial_message() {
            ClientMessage::Hello {
                min_version,
                max_version,
                public_key: sent_key,
                machine_code_hash: sent_hash,
                display_name,
                client_name,
                client_version,
                capabilities,
            } => {
                assert_eq!(min_version, MIN_SUPPORTED_VERSION);
                assert_eq!(max_version, PROTOCOL_VERSION);
                assert_eq!(sent_key, public_key);
                assert_eq!(sent_hash, machine_code_hash);
                assert_eq!(display_name, "tester");
                assert_eq!(client_name, "weiqi");
                assert_eq!(client_version, env!("CARGO_PKG_VERSION"));
                assert_eq!(
                    capabilities,
                    vec![
                        String::from(CAPABILITY_RESUME),
                        String::from(CAPABILITY_HISTORY)
                    ]
                );
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn hello_ack_produces_valid_auth_and_queue_join() {
        let identity = test_identity();
        let public_key = identity.public_key_base64();
        let control = TimeControlDto {
            main_secs: 600,
            byoyomi_secs: 30,
            periods: 3,
        };
        let mut app = OnlineApp::new(identity, String::from("tester"), 9, 7.5, control);

        let outgoing = app.on_server_message(ServerMessage::HelloAck {
            version: PROTOCOL_VERSION,
            server_time_ms: 0,
            challenge_nonce: String::from("nonce-123"),
            capabilities: Vec::new(),
        });

        assert_eq!(outgoing.len(), 2);
        let signature = match &outgoing[0] {
            ClientMessage::AuthResponse { signature } => signature.clone(),
            other => panic!("expected AuthResponse, got {other:?}"),
        };
        match &outgoing[1] {
            ClientMessage::QueueJoin {
                board_size,
                ruleset,
                komi,
                time_control,
            } => {
                assert_eq!(*board_size, 9);
                assert_eq!(*ruleset, Ruleset::Chinese);
                assert!((*komi - 7.5).abs() < f32::EPSILON);
                assert_eq!(*time_control, control);
            }
            other => panic!("expected QueueJoin, got {other:?}"),
        }

        verify_signature(
            &public_key,
            &auth_message("nonce-123", &PROTOCOL_VERSION.to_string()),
            &signature,
        )
        .expect("signature must verify");
        assert_eq!(app.phase(), Phase::Authenticating);
    }

    #[test]
    fn hello_ack_rejects_version_mismatch() {
        let mut app = app(test_identity());
        let outgoing = app.on_server_message(ServerMessage::HelloAck {
            version: PROTOCOL_VERSION + 1,
            server_time_ms: 0,
            challenge_nonce: String::from("nonce"),
            capabilities: Vec::new(),
        });

        assert!(outgoing.is_empty());
        assert_eq!(app.phase(), Phase::Finished);
        assert!(app.message().contains("protocol mismatch"));
    }

    #[test]
    fn seq_matches_local_seq_and_turn_gating() {
        let mut app = app(test_identity());
        start_game(&mut app, None);

        assert!(app.is_my_turn());
        let outgoing = sent(press(&mut app, Key::Enter));
        match outgoing {
            Some(ClientMessage::Play { game_id, seq, mov }) => {
                assert_eq!(game_id, "g1");
                assert_eq!(seq, 0);
                assert_eq!(
                    mov,
                    WireMove::Play {
                        x: app.cursor().x,
                        y: app.cursor().y
                    }
                );
            }
            other => panic!("expected Play, got {other:?}"),
        }

        app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 1,
            mov_number: 1,
            to_move: WireColor::White,
            last_move: Some(WireMove::Pass),
            captures: CapturesDto { black: 1, white: 0 },
            clocks: unlimited_clocks(),
        });
        assert_eq!(app.local_seq(), 1);
        assert!(!app.is_my_turn());
        assert!(sent(press(&mut app, Key::Enter)).is_none());
        assert_eq!(app.message(), "not your turn");

        app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 2,
            mov_number: 2,
            to_move: WireColor::Black,
            last_move: Some(WireMove::Pass),
            captures: CapturesDto { black: 1, white: 0 },
            clocks: unlimited_clocks(),
        });
        assert!(app.is_my_turn());
        match sent(press(&mut app, Key::Pass)) {
            Some(ClientMessage::Play { seq, mov, .. }) => {
                assert_eq!(seq, 2);
                assert_eq!(mov, WireMove::Pass);
            }
            other => panic!("expected Play/Pass, got {other:?}"),
        }
    }

    #[test]
    fn resign_is_sent_as_play_message() {
        let mut app = app(test_identity());
        start_game(&mut app, None);

        match sent(press(&mut app, Key::Resign)) {
            Some(ClientMessage::Play { game_id, seq, mov }) => {
                assert_eq!(game_id, "g1");
                assert_eq!(seq, 0);
                assert_eq!(mov, WireMove::Resign);
            }
            other => panic!("expected Play/Resign, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_state_seq_is_ignored() {
        let mut app = app(test_identity());
        start_game(&mut app, None);

        app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 1,
            mov_number: 1,
            to_move: WireColor::White,
            last_move: Some(WireMove::Play { x: 2, y: 2 }),
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        });
        assert_eq!(app.local_seq(), 1);
        assert_eq!(app.stones().len(), 1);

        let outgoing = app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 1,
            mov_number: 1,
            to_move: WireColor::White,
            last_move: Some(WireMove::Play { x: 3, y: 3 }),
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        });

        assert!(outgoing.is_empty());
        assert_eq!(app.local_seq(), 1);
        assert_eq!(app.stones().len(), 1);
        assert_eq!(app.last_move(), Some(Point::new(2, 2)));
    }

    #[test]
    fn state_gap_requests_resume_with_local_seq() {
        let mut app = app(test_identity());
        start_game(&mut app, Some("tok"));

        let outgoing = app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 3,
            mov_number: 3,
            to_move: WireColor::White,
            last_move: Some(WireMove::Play { x: 1, y: 1 }),
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        });

        assert_eq!(outgoing.len(), 1);
        match &outgoing[0] {
            ClientMessage::Resume {
                game_id,
                resume_token,
                last_seq,
            } => {
                assert_eq!(game_id, "g1");
                assert_eq!(resume_token, "tok");
                assert_eq!(*last_seq, 0);
            }
            other => panic!("expected Resume, got {other:?}"),
        }
        assert_eq!(app.message(), "resyncing...");
        assert_eq!(app.local_seq(), 0);
        assert!(app.stones().is_empty());
    }

    #[test]
    fn state_gap_without_token_reports_error() {
        let mut app = app(test_identity());
        start_game(&mut app, None);

        let outgoing = app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 2,
            mov_number: 2,
            to_move: WireColor::White,
            last_move: Some(WireMove::Play { x: 1, y: 1 }),
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        });

        assert!(outgoing.is_empty());
        assert!(app.message().contains("state gap"));
        assert_eq!(app.local_seq(), 0);
    }

    #[test]
    fn game_start_replays_moves_into_board_and_history() {
        let mut app = app(test_identity());
        let moves = vec![
            WireMove::Play { x: 2, y: 2 },
            WireMove::Play { x: 3, y: 3 },
            WireMove::Play { x: 4, y: 4 },
        ];
        app.on_server_message(ServerMessage::GameStart {
            game_id: String::from("g1"),
            config: GameConfigDto::new(9, 7.5),
            your_color: WireColor::White,
            moves: moves.clone(),
            state: StateDto {
                seq: 3,
                mov_number: 3,
                to_move: WireColor::Black,
                last_move: Some(moves[2].clone()),
                captures: CapturesDto { black: 0, white: 0 },
                clocks: unlimited_clocks(),
            },
            resume_token: Some(String::from("tok")),
        });

        assert_eq!(app.phase(), Phase::Playing);
        assert_eq!(app.local_seq(), 3);
        assert_eq!(app.history().len(), 3);
        assert_eq!(app.stones().len(), 3);
        assert_eq!(app.last_move(), Some(Point::new(4, 4)));
        assert_eq!(app.your_color(), Some(Color::White));
        assert!(!app.is_my_turn());
        assert!(app.message().contains("game started"));
    }

    #[test]
    fn resumed_replaces_board_and_rotates_token() {
        let mut app = app(test_identity());
        start_game(&mut app, Some("tok"));

        let moves = vec![
            WireMove::Play { x: 2, y: 2 },
            WireMove::Play { x: 3, y: 3 },
            WireMove::Play { x: 4, y: 4 },
            WireMove::Play { x: 5, y: 5 },
        ];
        app.on_server_message(ServerMessage::Resumed {
            game_id: String::from("g1"),
            config: GameConfigDto::new(9, 7.5),
            your_color: WireColor::White,
            moves: moves.clone(),
            state: StateDto {
                seq: 4,
                mov_number: 4,
                to_move: WireColor::White,
                last_move: Some(moves[3].clone()),
                captures: CapturesDto { black: 0, white: 0 },
                clocks: unlimited_clocks(),
            },
            resume_token: Some(String::from("tok2")),
        });

        assert_eq!(app.phase(), Phase::Playing);
        assert_eq!(app.local_seq(), 4);
        assert_eq!(app.history().len(), 4);
        assert_eq!(app.stones().len(), 4);
        assert_eq!(app.last_move(), Some(Point::new(5, 5)));
        assert_eq!(app.message(), "resumed");

        let outgoing = app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 9,
            mov_number: 9,
            to_move: WireColor::Black,
            last_move: Some(WireMove::Play { x: 6, y: 6 }),
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        });
        match &outgoing[0] {
            ClientMessage::Resume {
                resume_token,
                last_seq,
                ..
            } => {
                assert_eq!(resume_token, "tok2");
                assert_eq!(*last_seq, 4);
            }
            other => panic!("expected Resume, got {other:?}"),
        }
    }

    #[test]
    fn on_connected_starts_resume_flow_for_unfinished_game() {
        let mut app = app(test_identity());
        start_game(&mut app, Some("tok"));
        app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 1,
            mov_number: 1,
            to_move: WireColor::White,
            last_move: Some(WireMove::Play { x: 2, y: 2 }),
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        });

        let hello = app.on_connected();
        assert!(matches!(hello, ClientMessage::Hello { .. }));
        assert_eq!(app.phase(), Phase::Connecting);

        let outgoing = app.on_server_message(ServerMessage::HelloAck {
            version: PROTOCOL_VERSION,
            server_time_ms: 0,
            challenge_nonce: String::from("nonce-9"),
            capabilities: Vec::new(),
        });
        assert_eq!(outgoing.len(), 2);
        match &outgoing[1] {
            ClientMessage::Resume {
                game_id,
                resume_token,
                last_seq,
            } => {
                assert_eq!(game_id, "g1");
                assert_eq!(resume_token, "tok");
                assert_eq!(*last_seq, 1);
            }
            other => panic!("expected Resume, got {other:?}"),
        }
        assert_eq!(app.phase(), Phase::Authenticating);
    }

    #[test]
    fn on_connected_after_finish_does_not_resume() {
        let mut app = app(test_identity());
        start_game(&mut app, Some("tok"));
        app.on_server_message(ServerMessage::GameOver {
            game_id: String::from("g1"),
            seq: 1,
            result: GameResultDto {
                winner: Some(WireColor::White),
                reason: EndReasonDto::Resign,
                black_score: 0.0,
                white_score: 7.5,
            },
        });

        app.on_connected();
        let outgoing = app.on_server_message(ServerMessage::HelloAck {
            version: PROTOCOL_VERSION,
            server_time_ms: 0,
            challenge_nonce: String::from("nonce-9"),
            capabilities: Vec::new(),
        });
        assert_eq!(outgoing.len(), 2);
        assert!(matches!(outgoing[1], ClientMessage::QueueJoin { .. }));
    }

    #[test]
    fn clock_with_stale_seq_is_dropped() {
        let mut app = app(test_identity());
        start_game(&mut app, None);
        app.on_server_message(ServerMessage::State {
            game_id: String::from("g1"),
            seq: 1,
            mov_number: 1,
            to_move: WireColor::White,
            last_move: Some(WireMove::Pass),
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(),
        });

        let clocks = ClockStateDto {
            black: PlayerClockDto {
                main_left_secs: 58,
                byoyomi_left_secs: 0,
                periods_left: 0,
                in_byoyomi: false,
            },
            white: PlayerClockDto {
                main_left_secs: 60,
                byoyomi_left_secs: 0,
                periods_left: 0,
                in_byoyomi: false,
            },
            to_move: WireColor::White,
            unlimited: false,
        };

        app.on_server_message(ServerMessage::Clock {
            game_id: String::from("g1"),
            seq: 0,
            clocks,
        });
        assert_eq!(app.clocks(), Some(&unlimited_clocks()));

        app.on_server_message(ServerMessage::Clock {
            game_id: String::from("g1"),
            seq: 1,
            clocks,
        });
        assert_eq!(app.clocks(), Some(&clocks));
        assert_eq!(app.to_move(), Some(Color::White));
        assert_eq!(app.mov_number(), 1);
        assert!(app.stones().is_empty());
    }

    #[test]
    fn clock_for_other_game_is_ignored() {
        let mut app = app(test_identity());
        start_game(&mut app, None);

        let clocks = ClockStateDto {
            to_move: WireColor::White,
            unlimited: false,
            ..unlimited_clocks()
        };
        app.on_server_message(ServerMessage::Clock {
            game_id: String::from("other"),
            seq: 1,
            clocks,
        });

        assert_eq!(app.clocks(), Some(&unlimited_clocks()));
        assert_eq!(app.to_move(), Some(Color::Black));
    }

    #[test]
    fn game_over_sets_result() {
        let mut app = app(test_identity());
        start_game(&mut app, None);
        app.on_server_message(ServerMessage::GameOver {
            game_id: String::from("g1"),
            seq: 1,
            result: GameResultDto {
                winner: Some(WireColor::White),
                reason: EndReasonDto::DoublePass,
                black_score: 3.0,
                white_score: 10.5,
            },
        });

        assert_eq!(app.phase(), Phase::Finished);
        assert!(app.result_text().is_some_and(|text| text.contains("White")));
    }

    #[test]
    fn stale_game_over_is_ignored() {
        let mut app = app(test_identity());
        let moves = vec![WireMove::Play { x: 2, y: 2 }, WireMove::Play { x: 3, y: 3 }];
        app.on_server_message(ServerMessage::GameStart {
            game_id: String::from("g1"),
            config: GameConfigDto::new(9, 7.5),
            your_color: WireColor::Black,
            moves: moves.clone(),
            state: state(2, WireColor::Black, Some(moves[1].clone())),
            resume_token: None,
        });

        app.on_server_message(ServerMessage::GameOver {
            game_id: String::from("g1"),
            seq: 1,
            result: GameResultDto {
                winner: Some(WireColor::White),
                reason: EndReasonDto::DoublePass,
                black_score: 0.0,
                white_score: 7.5,
            },
        });

        assert_eq!(app.phase(), Phase::Playing);
        assert!(app.result_text().is_none());
    }

    #[test]
    fn timeout_game_over_mentions_timeout() {
        let mut app = app(test_identity());
        start_game(&mut app, None);
        app.on_server_message(ServerMessage::GameOver {
            game_id: String::from("g1"),
            seq: 1,
            result: GameResultDto {
                winner: Some(WireColor::White),
                reason: EndReasonDto::Timeout,
                black_score: 0.0,
                white_score: 7.5,
            },
        });

        assert_eq!(app.phase(), Phase::Finished);
        let text = app.result_text().expect("result");
        assert!(text.contains("timeout"));
        assert!(text.contains("White"));
    }

    #[test]
    fn auth_error_finishes_game() {
        let mut app = app(test_identity());
        app.on_server_message(ServerMessage::Error {
            code: ErrorCode::AuthFailed,
            message: String::from("bad signature"),
            game_id: None,
            request_id: None,
        });
        assert_eq!(app.phase(), Phase::Finished);
        assert!(app.message().contains("authentication failed"));
    }

    #[test]
    fn game_not_found_finishes_resume() {
        let mut app = app(test_identity());
        start_game(&mut app, Some("tok"));
        app.on_connected();
        app.on_server_message(ServerMessage::Error {
            code: ErrorCode::GameNotFound,
            message: String::from("resume grace period expired"),
            game_id: Some(String::from("g1")),
            request_id: None,
        });
        assert_eq!(app.phase(), Phase::Finished);
        assert!(app.message().contains("game not found"));
    }

    #[test]
    fn playing_requires_game_start() {
        let mut app = app(test_identity());
        assert!(sent(press(&mut app, Key::Enter)).is_none());
        assert_eq!(app.phase(), Phase::Connecting);
    }

    #[test]
    fn requeue_after_game_over_clears_state_and_joins_queue() {
        let control = TimeControlDto {
            main_secs: 600,
            byoyomi_secs: 30,
            periods: 3,
        };
        let mut app = OnlineApp::new(test_identity(), String::from("tester"), 9, 7.5, control);
        let moves = vec![WireMove::Play { x: 2, y: 2 }];
        app.on_server_message(ServerMessage::GameStart {
            game_id: String::from("g1"),
            config: GameConfigDto {
                time_control: control,
                ..GameConfigDto::new(9, 7.5)
            },
            your_color: WireColor::Black,
            moves: moves.clone(),
            state: state(1, WireColor::White, Some(moves[0].clone())),
            resume_token: Some(String::from("tok")),
        });
        app.on_server_message(ServerMessage::GameOver {
            game_id: String::from("g1"),
            seq: 2,
            result: GameResultDto {
                winner: Some(WireColor::White),
                reason: EndReasonDto::DoublePass,
                black_score: 1.0,
                white_score: 8.5,
            },
        });
        assert_eq!(app.phase(), Phase::Finished);
        assert!(!app.stones().is_empty());

        let outgoing = sent(press(&mut app, Key::Requeue));
        match outgoing {
            Some(ClientMessage::QueueJoin {
                board_size,
                ruleset,
                komi,
                time_control,
            }) => {
                assert_eq!(board_size, 9);
                assert_eq!(ruleset, Ruleset::Chinese);
                assert!((komi - 7.5).abs() < f32::EPSILON);
                assert_eq!(time_control, control);
            }
            other => panic!("expected QueueJoin, got {other:?}"),
        }
        assert_eq!(app.phase(), Phase::Queued);
        assert!(app.stones().is_empty());
        assert!(app.history().is_empty());
        assert_eq!(app.mov_number(), 0);
        assert_eq!(app.local_seq(), 0);
        assert!(app.game_id().is_none());
        assert!(app.resume_token.is_none());
        assert!(app.result_text().is_none());
        assert_eq!(app.message(), "requeued, waiting for an opponent");
    }

    #[test]
    fn requeue_before_finish_is_rejected() {
        let mut connecting = app(test_identity());
        assert!(press(&mut connecting, Key::Requeue).is_empty());
        assert_eq!(connecting.message(), "cannot requeue now");

        let mut playing = app(test_identity());
        start_game(&mut playing, None);
        assert!(press(&mut playing, Key::Requeue).is_empty());
        assert_eq!(playing.phase(), Phase::Playing);
        assert_eq!(playing.message(), "cannot requeue now");
    }

    #[test]
    fn save_is_rejected_online() {
        let mut app = app(test_identity());
        assert!(press(&mut app, Key::Save).is_empty());
        assert_eq!(app.message(), "save is not available online");
    }

    #[test]
    fn hint_and_undo_are_ignored_online() {
        let mut app = app(test_identity());
        start_game(&mut app, None);
        let message = app.message().to_owned();
        let seq = app.local_seq();

        assert!(press(&mut app, Key::Hint).is_empty());
        assert!(press(&mut app, Key::Undo).is_empty());
        assert_eq!(app.local_seq(), seq);
        assert_eq!(app.history().len(), 0);
        assert_eq!(app.message(), message);
        assert!(app.view().analysis.is_none());
    }

    fn connected_app(now: Instant) -> OnlineApp {
        let mut app = app(test_identity());
        app.update(Event::Tick(now));
        let hello = sent(app.update(Event::Net(NetEvent::Connected)));
        assert!(matches!(hello, Some(ClientMessage::Hello { .. })));
        app
    }

    #[test]
    fn heartbeat_pings_after_idle_and_reports_timeout() {
        let start = Instant::now();
        let mut app = connected_app(start);

        assert!(
            app.update(Event::Tick(start + Duration::from_secs(9)))
                .is_empty()
        );
        let ping = sent(app.update(Event::Tick(start + Duration::from_secs(10))));
        match ping {
            Some(ClientMessage::Ping { nonce }) => assert_eq!(nonce, "ping-0"),
            other => panic!("expected Ping, got {other:?}"),
        }

        // 发出心跳后 5s 内不重复发送，也不误判断线。
        assert!(
            app.update(Event::Tick(start + Duration::from_secs(13)))
                .is_empty()
        );
        assert!(!app.message().contains("timed out"));

        // 满 5s 未收到任何消息 → 明示连接异常并等待网络层重连。
        app.update(Event::Tick(start + Duration::from_secs(15)));
        assert!(app.message().contains("timed out"));
        assert!(!app.connected);
    }

    #[test]
    fn connect_without_message_still_starts_heartbeat() {
        let start = Instant::now();
        let mut app = app(test_identity());
        app.update(Event::Net(NetEvent::Connected));
        app.update(Event::Tick(start));

        assert!(
            app.update(Event::Tick(start + Duration::from_secs(9)))
                .is_empty()
        );
        let ping = sent(app.update(Event::Tick(start + Duration::from_secs(10))));
        assert!(matches!(ping, Some(ClientMessage::Ping { .. })));
    }

    #[test]
    fn server_message_resets_heartbeat_window() {
        let start = Instant::now();
        let mut app = connected_app(start);
        app.update(Event::Tick(start + Duration::from_secs(10)));
        app.update(Event::Net(NetEvent::Message(ServerMessage::Pong {
            nonce: String::from("pong"),
        })));

        assert!(
            app.update(Event::Tick(start + Duration::from_secs(19)))
                .is_empty()
        );
        let ping = sent(app.update(Event::Tick(start + Duration::from_secs(20))));
        assert!(matches!(ping, Some(ClientMessage::Ping { .. })));
    }

    #[test]
    fn disconnect_is_visible_in_view_status() {
        let start = Instant::now();
        let mut app = connected_app(start);
        app.update(Event::Net(NetEvent::Disconnected(String::from(
            "connection lost",
        ))));

        assert_eq!(app.message(), "connection lost");
        let status = app.view().status;
        assert!(
            status.lines[0].contains("reconnecting"),
            "{:?}",
            status.lines
        );
        assert!(
            status.lines[2].contains("moves disabled"),
            "{:?}",
            status.lines
        );
    }

    #[test]
    fn disconnect_disables_moves_and_shows_grace_countdown() {
        let start = Instant::now();
        let mut app = connected_app(start);
        start_game(&mut app, None);
        app.update(Event::Net(NetEvent::Disconnected(String::from(
            "connection lost",
        ))));
        app.update(Event::Tick(start + Duration::from_secs(5)));

        let status = app.view().status;
        assert!(
            status.lines[0].contains("reconnecting"),
            "{:?}",
            status.lines
        );
        assert!(status.lines[2].contains("25s left"), "{:?}", status.lines);
        assert!(sent(press(&mut app, Key::Enter)).is_none());
        assert!(app.message().contains("moves are disabled"));

        app.update(Event::Net(NetEvent::Connected));
        app.update(Event::Tick(start + Duration::from_secs(6)));
        let status = app.view().status;
        assert!(!status.lines[0].contains("reconnecting"));
        assert!(!status.lines[2].contains("moves disabled"));
    }

    #[test]
    fn view_exposes_board_sidebar_and_turn_hint() {
        let mut app = app(test_identity());
        let view = app.view();
        assert_eq!(view.board.size, 9);
        assert_eq!(view.board.cursor, Some(app.cursor()));
        assert!(view.sidebar.is_some(), "placeholder sidebar is shown");
        assert!(view.status.lines[0].contains("connecting"));

        start_game(&mut app, None);
        let view = app.view();
        assert!(view.status.lines[1].contains("[your turn]"));
        assert_eq!(view.board.stones.len(), 0);
    }

    #[test]
    fn host_notice_takes_over_status_line_until_cleared() {
        let mut app = app(test_identity());
        app.set_host_notice(Some(String::from(
            "join request from bob — y accept / n decline",
        )));
        assert!(app.view().status.lines[2].contains("join request from bob"));

        app.set_host_notice(Some(String::from("accepted bob")));
        assert_eq!(app.view().status.lines[2], "accepted bob");

        app.set_host_notice(None);
        assert_eq!(app.view().status.lines[2], "connecting to server...");
    }
}
