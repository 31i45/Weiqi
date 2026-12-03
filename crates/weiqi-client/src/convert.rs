//! 核心类型与协议 DTO 之间的转换与小工具。

use std::time::Duration;

use weiqi_core::{
    Color, EndReason, GameResult, Move, PlayerClockView, Point, TimeControl, TimeSystem,
};
use weiqi_protocol::{
    ClockStateDto, EndReasonDto, GameResultDto, PlayerClockDto, TimeControlDto, WireColor, WireMove,
};

/// 线路颜色 → 核心颜色。
#[must_use]
pub fn color_from_wire(color: WireColor) -> Color {
    match color {
        WireColor::Black => Color::Black,
        WireColor::White => Color::White,
    }
}

/// 核心颜色 → 线路颜色。
///
/// 目前客户端只消费服务端颜色，反向转换保留给后续阶段（如回放/重连）使用。
#[allow(dead_code)]
#[must_use]
pub fn color_to_wire(color: Color) -> WireColor {
    match color {
        Color::Black => WireColor::Black,
        Color::White => WireColor::White,
    }
}

/// 核心颜色的可读名称。
#[must_use]
pub fn color_name(color: Color) -> &'static str {
    match color {
        Color::Black => "Black",
        Color::White => "White",
    }
}

/// 线路颜色 → 可读名称。
#[must_use]
pub fn wire_color_name(color: WireColor) -> &'static str {
    match color {
        WireColor::Black => "Black",
        WireColor::White => "White",
    }
}

/// 围棋惯例的列字母：`A..T` 跳过 `I`。
#[must_use]
pub(crate) fn column_label(x: u8) -> char {
    let column = if x < 8 { b'A' + x } else { b'A' + x + 1 };
    char::from(column)
}

/// 围棋惯例坐标：列 `A..T` 跳过 `I`，行号自下而上（底部为 `1`，顶部为 `size`）。
///
/// 内部棋盘 `y = 0` 位于顶部，因此显示行号为 `size - point.y`。
#[must_use]
pub fn point_label(point: Point, size: u8) -> String {
    format!("{}{}", column_label(point.x), size - point.y)
}

/// 线路走子 → 核心走子。
#[must_use]
pub fn move_from_wire(mv: &WireMove) -> Move {
    match mv {
        WireMove::Play { x, y } => Move::Play(Point::new(*x, *y)),
        WireMove::Pass => Move::Pass,
        WireMove::Resign => Move::Resign,
    }
}

/// 终局原因的中文可读名称（用于状态栏）。
#[must_use]
pub fn end_reason_text(reason: EndReason) -> &'static str {
    match reason {
        EndReason::DoublePass => "double pass",
        EndReason::ScoreAgreed => "score agreed",
        EndReason::Resign => "resignation",
    }
}

fn end_reason_dto_text(reason: EndReasonDto) -> &'static str {
    match reason {
        EndReasonDto::DoublePass => "double pass",
        EndReasonDto::Resign => "resignation",
        EndReasonDto::Timeout => "timeout",
    }
}

/// 协议时间制 → 核心时间制。
///
/// 协议只区分不限时与「主时限 + 读秒」，因此统一映射到读秒制后再归一化；
/// 主时限为零时会变成不限时。
#[must_use]
pub fn time_control_from_dto(dto: TimeControlDto) -> TimeControl {
    TimeControl {
        main: Duration::from_secs(u64::from(dto.main_secs)),
        byoyomi: Duration::from_secs(u64::from(dto.byoyomi_secs)),
        periods: dto.periods,
        system: TimeSystem::Byoyomi,
    }
    .normalized()
}

/// 把单方时钟的秒数部分格式化为状态栏文本。
///
/// 读秒中显示 `4s x2`（剩余读秒秒数 x 剩余周期），否则显示 `MM:SS`。
fn clock_text(
    main_left_secs: u32,
    byoyomi_left_secs: u32,
    periods_left: u32,
    in_byoyomi: bool,
) -> String {
    if in_byoyomi {
        format!("{byoyomi_left_secs}s x{periods_left}")
    } else {
        format!("{:02}:{:02}", main_left_secs / 60, main_left_secs % 60)
    }
}

/// 把核心时钟快照格式化为状态栏文本；不限时显示 `--:--`。
#[must_use]
pub fn player_clock_view_text(view: PlayerClockView) -> String {
    if view.unlimited {
        return String::from("--:--");
    }
    let main_left_secs = u32::try_from(view.main_left.as_secs()).unwrap_or(u32::MAX);
    let byoyomi_left_secs = u32::try_from(view.byoyomi_left.as_secs()).unwrap_or(u32::MAX);
    clock_text(
        main_left_secs,
        byoyomi_left_secs,
        view.periods_left,
        view.in_byoyomi,
    )
}

/// 按时间制把单方时钟格式化为状态栏文本。
///
/// - 绝对限时：`MM:SS`
/// - 读秒：主时限 `MM:SS`，读秒中 `4s x2`
/// - Fischer：`MM:SS +5s`（每手加秒）
/// - 加拿大：主时限 `MM:SS`，周期中 `30s x20`（剩余秒数 × 剩余手数）
#[must_use]
pub fn player_clock_text(control: TimeControl, view: PlayerClockView) -> String {
    if control.system == TimeSystem::None || view.unlimited {
        return String::from("--:--");
    }
    let main_left_secs = u32::try_from(view.main_left.as_secs()).unwrap_or(u32::MAX);
    let byoyomi_left_secs = u32::try_from(view.byoyomi_left.as_secs()).unwrap_or(u32::MAX);
    match control.system {
        TimeSystem::None => String::from("--:--"),
        TimeSystem::Absolute => clock_text(main_left_secs, 0, 0, false),
        TimeSystem::Byoyomi => clock_text(
            main_left_secs,
            byoyomi_left_secs,
            view.periods_left,
            view.in_byoyomi,
        ),
        TimeSystem::Fischer => {
            let increment_secs = u32::try_from(control.byoyomi.as_secs()).unwrap_or(u32::MAX);
            format!(
                "{} +{increment_secs}s",
                clock_text(main_left_secs, 0, 0, false)
            )
        }
        TimeSystem::Canadian => {
            if view.in_byoyomi {
                format!("{byoyomi_left_secs}s x{}", view.periods_left)
            } else {
                clock_text(main_left_secs, 0, 0, false)
            }
        }
    }
}

fn player_clock_dto_text(clock: &PlayerClockDto, unlimited: bool) -> String {
    if unlimited {
        return String::from("--:--");
    }
    clock_text(
        clock.main_left_secs,
        clock.byoyomi_left_secs,
        clock.periods_left,
        clock.in_byoyomi,
    )
}

/// 把线路时钟状态格式化为 `B 09:58 W 10:00`；不限时显示 `B --:-- W --:--`。
#[must_use]
pub fn clock_state_text(clocks: &ClockStateDto) -> String {
    format!(
        "B {} W {}",
        player_clock_dto_text(&clocks.black, clocks.unlimited),
        player_clock_dto_text(&clocks.white, clocks.unlimited)
    )
}

fn format_result(winner: Option<&str>, reason: &str, black: f32, white: f32) -> String {
    match winner {
        Some(name) => format!("{name} wins by {reason} (B {black:.1} : W {white:.1})"),
        None => format!("Draw by {reason} (B {black:.1} : W {white:.1})"),
    }
}

/// 把核心终局结果格式化为状态栏文案。
#[must_use]
pub fn result_text(result: &GameResult) -> String {
    format_result(
        result.winner.map(color_name),
        end_reason_text(result.reason),
        result.score.black,
        result.score.white,
    )
}

/// 把服务端下发的终局结果格式化为状态栏文案。
#[must_use]
pub fn dto_result_text(result: &GameResultDto) -> String {
    format_result(
        result.winner.map(wire_color_name),
        end_reason_dto_text(result.reason),
        result.black_score,
        result.white_score,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_and_move_conversions_round_trip() {
        for (core, wire) in [
            (Color::Black, WireColor::Black),
            (Color::White, WireColor::White),
        ] {
            assert_eq!(color_from_wire(wire), core);
            assert_eq!(color_to_wire(core), wire);
        }

        assert_eq!(
            move_from_wire(&WireMove::Play { x: 3, y: 4 }),
            Move::Play(Point::new(3, 4))
        );
        assert_eq!(move_from_wire(&WireMove::Pass), Move::Pass);
        assert_eq!(move_from_wire(&WireMove::Resign), Move::Resign);
    }

    #[test]
    fn point_label_skips_i_and_counts_rows_from_bottom() {
        // 9 路：(0,0)=A9（顶部）、(8,0)=J9（跳过 I）、(2,2)=C7、(0,8)=A1（底部）。
        assert_eq!(point_label(Point::new(0, 0), 9), "A9");
        assert_eq!(point_label(Point::new(8, 0), 9), "J9");
        assert_eq!(point_label(Point::new(2, 2), 9), "C7");
        assert_eq!(point_label(Point::new(0, 8), 9), "A1");
        // 19 路：(8,0)=J19（顶部）、(18,18)=T1（底部）。
        assert_eq!(point_label(Point::new(8, 0), 19), "J19");
        assert_eq!(point_label(Point::new(18, 18), 19), "T1");
    }
}
