//! 客户端与服务端共享的版本化协议类型。
//!
//! 所有消息以 JSON 传输，使用 internally tagged enum（`type` 字段）编码，例如：
//!
//! ```
//! # use weiqi_protocol::ClientMessage;
//! let msg = ClientMessage::Ping {
//!     nonce: String::from("n-1"),
//! };
//! assert_eq!(
//!     serde_json::to_string(&msg).unwrap(),
//!     r#"{"type":"ping","nonce":"n-1"}"#
//! );
//! ```
//!
//! 棋盘坐标约定：`x` 为列、`y` 为行，取值范围 `0..board_size`，左上角为 `(0, 0)`。
//!
//! # 协议 v3
//!
//! v3 在 v2 的时间制基础上引入**可关联、可去重、可重连**的对局消息：
//!
//! - 每条对局消息都带 `game_id` 与 `seq`（`seq == mov_number`）；客户端据此丢弃
//!   陈旧消息、发现跳号并触发恢复。
//! - [`ServerMessage::State`] 不再携带整盘 `stones`：客户端用 `moves` 与
//!   `last_move` 重放得到棋盘，带宽不随手数平方增长。
//! - [`ServerMessage::GameStart`] / [`ServerMessage::Resumed`] 携带完整历史
//!   `moves` 与嵌套的 [`StateDto`]，用于开局与断线恢复。
//! - [`ClientMessage::Resume`] 携带一次性 `resume_token` 与本地 `last_seq`。
//! - [`ClientMessage::Hello`] 以 `[min_version, max_version]` 协商版本；
//!   v3 服务端对不兼容客户端返回 [`ErrorCode::VersionMismatch`] 并附带
//!   [`MIN_SUPPORTED_VERSION`] 对应的提示。
//!
//! 所有 `seq` 均为 `u64`，且必须严格等于服务端权威手数。

use serde::{Deserialize, Serialize};
use std::fmt;

/// 当前协议版本号。
pub const PROTOCOL_VERSION: u16 = 3;

/// 服务端仍可协商的最低协议版本。
///
/// v3 取代 v2；更低版本客户端会收到 [`ErrorCode::VersionMismatch`]。
pub const MIN_SUPPORTED_VERSION: u16 = 3;

/// 单帧上限：64 KiB。
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// 显示名最大字符数。
pub const MAX_DISPLAY_NAME_CHARS: usize = 32;

/// 判断对端声明的协议版本是否与当前版本一致。
#[must_use]
pub fn is_compatible(version: u16) -> bool {
    version == PROTOCOL_VERSION
}

/// 在 `[min_version, max_version]` 与服务端支持区间之间选择最高共同版本。
///
/// 无交集时返回 `None`。
#[must_use]
pub fn negotiate_version(min_version: u16, max_version: u16) -> Option<u16> {
    if min_version > max_version {
        return None;
    }
    let low = min_version.max(MIN_SUPPORTED_VERSION);
    let high = max_version.min(PROTOCOL_VERSION);
    (low <= high).then_some(high)
}

/// 裁剪显示名：移除控制字符并截断到 [`MAX_DISPLAY_NAME_CHARS`] 个字符。
#[must_use]
pub fn sanitize_display_name(name: &str) -> String {
    name.chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_DISPLAY_NAME_CHARS)
        .collect()
}

/// 单局手数上限：`2 × size²`（含双方 Pass）。
#[must_use]
pub const fn max_moves_for_size(board_size: u8) -> u32 {
    2 * (board_size as u32) * (board_size as u32)
}

/// 线路上的棋子颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireColor {
    Black,
    White,
}

/// 规则集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ruleset {
    Chinese,
}

/// 对局时间制。
///
/// `main_secs == 0` 表示不限时，此时读秒相关字段无意义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeControlDto {
    /// 主时间（秒）；为 `0` 表示不限时。
    pub main_secs: u32,
    /// 每次读秒时长（秒）。
    pub byoyomi_secs: u32,
    /// 读秒次数。
    pub periods: u32,
}

impl TimeControlDto {
    /// 不限时配置。
    #[must_use]
    pub fn unlimited() -> Self {
        Self {
            main_secs: 0,
            byoyomi_secs: 0,
            periods: 0,
        }
    }
}

impl Default for TimeControlDto {
    fn default() -> Self {
        Self::unlimited()
    }
}

/// 单方剩余时钟。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerClockDto {
    /// 主时间剩余（秒）。
    pub main_left_secs: u32,
    /// 当前读秒周期剩余（秒）。
    pub byoyomi_left_secs: u32,
    /// 剩余读秒次数。
    pub periods_left: u32,
    /// 是否已进入读秒。
    pub in_byoyomi: bool,
}

/// 双方时钟状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockStateDto {
    pub black: PlayerClockDto,
    pub white: PlayerClockDto,
    /// 当前轮到哪一方计时。
    pub to_move: WireColor,
    /// 是否不限时。
    pub unlimited: bool,
}

/// 对局配置。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GameConfigDto {
    pub board_size: u8,
    pub komi: f32,
    pub ruleset: Ruleset,
    /// 时间制；默认不限时。
    pub time_control: TimeControlDto,
}

impl GameConfigDto {
    /// 以指定棋盘尺寸与贴目创建配置，规则集固定为 [`Ruleset::Chinese`]，时间制不限时。
    #[must_use]
    pub fn new(board_size: u8, komi: f32) -> Self {
        Self {
            board_size,
            komi,
            ruleset: Ruleset::Chinese,
            time_control: TimeControlDto::default(),
        }
    }
}

impl Default for GameConfigDto {
    fn default() -> Self {
        Self::new(19, 7.5)
    }
}

/// 双方提子数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturesDto {
    /// 黑方提子数。
    pub black: u32,
    /// 白方提子数。
    pub white: u32,
}

/// 对局增量状态（不含棋盘棋子）。
///
/// 客户端以 `moves` 重放得到棋子；本结构只描述最新一手与计数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateDto {
    /// 服务端权威手数，等于 `mov_number`。
    pub seq: u64,
    /// 已走手数。
    pub mov_number: u32,
    /// 当前行棋方。
    pub to_move: WireColor,
    /// 末手；开局为 `None`。
    pub last_move: Option<WireMove>,
    /// 双方提子数。
    pub captures: CapturesDto,
    /// 双方时钟。
    pub clocks: ClockStateDto,
}

/// 终局原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReasonDto {
    DoublePass,
    Resign,
    Timeout,
}

/// 对局结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameResultDto {
    /// 胜方；和棋或未判定时为 `None`。
    pub winner: Option<WireColor>,
    pub reason: EndReasonDto,
    pub black_score: f32,
    pub white_score: f32,
}

/// 一手走子。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireMove {
    Play { x: u8, y: u8 },
    Pass,
    Resign,
}

impl WireMove {
    /// 若为落子则返回坐标 `(x, y)`，否则返回 `None`。
    #[must_use]
    pub fn as_point(&self) -> Option<(u8, u8)> {
        match *self {
            Self::Play { x, y } => Some((x, y)),
            Self::Pass | Self::Resign => None,
        }
    }
}

/// 协议错误码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    VersionMismatch,
    NotYourTurn,
    IllegalMove,
    GameNotFound,
    AuthFailed,
    Internal,
    InvalidRequest,
    /// 服务端繁忙（邮箱或队列已满），请稍后重试。
    Busy,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::VersionMismatch => "version mismatch",
            Self::NotYourTurn => "not your turn",
            Self::IllegalMove => "illegal move",
            Self::GameNotFound => "game not found",
            Self::AuthFailed => "authentication failed",
            Self::Internal => "internal error",
            Self::InvalidRequest => "invalid request",
            Self::Busy => "server busy",
        };
        f.write_str(text)
    }
}

/// 客户端声明的能力。
pub const CAPABILITY_RESUME: &str = "resume";
/// 客户端声明支持完整历史。
pub const CAPABILITY_HISTORY: &str = "history";

/// 客户端发往服务端的消息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        min_version: u16,
        max_version: u16,
        public_key: String,
        machine_code_hash: String,
        display_name: String,
        client_name: String,
        client_version: String,
        capabilities: Vec<String>,
    },
    AuthResponse {
        signature: String,
    },
    QueueJoin {
        board_size: u8,
        ruleset: Ruleset,
        komi: f32,
        time_control: TimeControlDto,
    },
    LeaveQueue,
    Play {
        game_id: String,
        seq: u64,
        mov: WireMove,
    },
    Resume {
        game_id: String,
        resume_token: String,
        last_seq: u64,
    },
    Ping {
        nonce: String,
    },
}

/// 服务端发往客户端的消息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    HelloAck {
        /// 服务端选定的协议版本。
        version: u16,
        /// 服务端当前时间（Unix 毫秒），用于客户端粗校时。
        server_time_ms: u64,
        challenge_nonce: String,
        capabilities: Vec<String>,
    },
    MatchFound {
        game_id: String,
        opponent: String,
    },
    GameStart {
        game_id: String,
        config: GameConfigDto,
        your_color: WireColor,
        /// 完整历史（开局为空）。
        moves: Vec<WireMove>,
        state: StateDto,
        /// 断线恢复令牌；仅内存保存，恢复成功后轮换。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_token: Option<String>,
    },
    /// 增量状态：`StateDto` 平铺在 `game_id` 旁。
    State {
        game_id: String,
        seq: u64,
        mov_number: u32,
        to_move: WireColor,
        last_move: Option<WireMove>,
        captures: CapturesDto,
        clocks: ClockStateDto,
    },
    /// 时钟更新；`seq` 小于客户端本地值时丢弃。
    Clock {
        game_id: String,
        seq: u64,
        clocks: ClockStateDto,
    },
    MoveAccepted {
        game_id: String,
        seq: u64,
    },
    /// 断线恢复：全量历史与状态。
    Resumed {
        game_id: String,
        config: GameConfigDto,
        your_color: WireColor,
        moves: Vec<WireMove>,
        state: StateDto,
        /// 轮换后的新令牌。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_token: Option<String>,
    },
    GameOver {
        game_id: String,
        seq: u64,
        result: GameResultDto,
    },
    Error {
        code: ErrorCode,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        game_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    Pong {
        nonce: String,
    },
}
