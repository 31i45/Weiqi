//! `weiqi-core` 与 `weiqi-protocol` 之间的类型转换。

use weiqi_core::{Color, EndReason, GameConfig, GameResult, Move, Point};
use weiqi_protocol::{EndReasonDto, GameConfigDto, GameResultDto, WireColor, WireMove};

/// 线路走子 → 规则引擎走子。
pub fn wire_move_to_core(mov: &WireMove) -> Move {
    match mov {
        WireMove::Play { x, y } => Move::Play(Point::new(*x, *y)),
        WireMove::Pass => Move::Pass,
        WireMove::Resign => Move::Resign,
    }
}

/// 规则引擎走子 → 线路走子。
pub fn core_move_to_wire(mv: Move) -> WireMove {
    match mv {
        Move::Play(point) => WireMove::Play {
            x: point.x,
            y: point.y,
        },
        Move::Pass => WireMove::Pass,
        Move::Resign => WireMove::Resign,
    }
}

/// 核心颜色 → 线路颜色。
pub const fn color_to_wire(color: Color) -> WireColor {
    match color {
        Color::Black => WireColor::Black,
        Color::White => WireColor::White,
    }
}

/// 线路颜色 → 核心颜色。
pub const fn color_from_wire(color: WireColor) -> Color {
    match color {
        WireColor::Black => Color::Black,
        WireColor::White => Color::White,
    }
}

/// 核心对局配置 → 线路对局配置。
pub fn game_config_to_dto(config: &GameConfig) -> GameConfigDto {
    GameConfigDto::new(config.size, config.komi)
}

/// 核心终局原因 → 线路终局原因。
pub const fn end_reason_to_dto(reason: EndReason) -> EndReasonDto {
    match reason {
        // 服务端只用立即结算；计分确认也映射到既有的双 Pass 终局。
        EndReason::DoublePass | EndReason::ScoreAgreed => EndReasonDto::DoublePass,
        EndReason::Resign => EndReasonDto::Resign,
    }
}

/// 核心对局结果 → 线路对局结果。
pub fn game_result_to_dto(result: &GameResult) -> GameResultDto {
    GameResultDto {
        winner: result.winner.map(color_to_wire),
        reason: end_reason_to_dto(result.reason),
        black_score: result.score.black,
        white_score: result.score.white,
    }
}
