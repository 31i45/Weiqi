use std::fmt;

use crate::Point;

/// 一手棋：落子、停一手或认输。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Play(Point),
    Pass,
    Resign,
}

/// 合法走子带来的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    /// 落子成功，`captured` 为本手提掉的对方棋子数。
    Played {
        captured: usize,
    },
    Passed,
    Resigned,
    /// 该手导致终局（连续两次 `Pass`）。
    Finished,
    /// 连续两次 `Pass` 进入计分阶段，等待双方标记死子并确认。
    Scoring,
}

/// 终局原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    DoublePass,
    Resign,
    /// 双方确认死子后完成计分。
    ScoreAgreed,
}

/// 走子违反规则的类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleViolation {
    OutOfBounds,
    Occupied,
    NotYourTurn,
    Suicide,
    Ko,
    Superko,
    GameOver,
}

impl fmt::Display for RuleViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::OutOfBounds => "move is outside the board",
            Self::Occupied => "point is already occupied",
            Self::NotYourTurn => "it is not this player's turn",
            Self::Suicide => "move is suicide",
            Self::Ko => "move violates the simple ko rule",
            Self::Superko => "move repeats an earlier board position (positional superko)",
            Self::GameOver => "the game is already over",
        };
        f.write_str(message)
    }
}

impl std::error::Error for RuleViolation {}
