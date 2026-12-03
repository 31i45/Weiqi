//! 围棋规则引擎：只包含规则、状态与计分，不依赖 IO、网络或序列化。
//!
//! 支持 5–19 路（本地；SGF 上限 52 路）、中国规则（Tromp-Taylor 区域法）
//! 与日本规则（数目法，含死子）、计分阶段、让子/摆子、提子、自杀判定、
//! 简单劫与位置超级劫、`Pass` 与认输；
//! 另含纯文本 SGF 读写（[`sgf`]）与纯逻辑对局时钟（[`clock`]）。

mod board;
mod clock;
mod color;
mod config;
mod game;
mod mv;
mod point;
mod score;
pub mod sgf;
mod zobrist;

pub use board::Board;
pub use clock::{ClockEvent, ClockSnapshot, GameClock, PlayerClockView, TimeControl, TimeSystem};
pub use color::Color;
pub use config::{EndMode, GameConfig, InvalidBoardSize, KoRule, Ruleset};
pub use game::{GameState, MoveSimulation, handicap_points};
pub use mv::{EndReason, Move, MoveOutcome, RuleViolation};
pub use point::Point;
pub use score::{GameResult, Score};
pub use sgf::{GameMetadata, GameRecord, SgfError};
