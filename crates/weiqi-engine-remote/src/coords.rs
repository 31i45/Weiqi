//! 内部坐标与 GTP 坐标互转。
//!
//! 内部坐标原点在左上角，`y` 向下增大；GTP 列用 `A..T`（跳过 `I`），
//! 行自下而上从 `1` 开始，因此 `row = size - y`。

use weiqi_core::{Color, Move, Point};
use weiqi_engine::EngineError;

/// 内部坐标转 GTP 顶点，例如 19 路 `(15, 3)` → `Q16`。
#[must_use]
pub fn to_gtp(point: Point, size: u8) -> String {
    let column = if point.x < 8 {
        (b'A' + point.x) as char
    } else {
        (b'A' + point.x + 1) as char
    };
    let row = size - point.y;
    format!("{column}{row}")
}

/// GTP 顶点转内部走子；`pass` / `resign` 大小写不敏感。
///
/// # Errors
///
/// 顶点无法解析、越界或为空时返回 [`EngineError::Protocol`]。
pub fn parse_gtp(raw: &str, size: u8) -> Result<Move, EngineError> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("pass") {
        return Ok(Move::Pass);
    }
    if raw.eq_ignore_ascii_case("resign") {
        return Ok(Move::Resign);
    }
    let mut chars = raw.chars();
    let Some(column) = chars.next() else {
        return Err(EngineError::Protocol(String::from("empty GTP vertex")));
    };
    let column = column.to_ascii_uppercase();
    if !('A'..='T').contains(&column) || column == 'I' {
        return Err(EngineError::Protocol(format!(
            "invalid GTP column '{column}'"
        )));
    }
    let mut x = column as u8 - b'A';
    if column > 'I' {
        x -= 1;
    }
    let row: u8 = chars
        .as_str()
        .parse()
        .map_err(|_| EngineError::Protocol(format!("invalid GTP vertex '{raw}'")))?;
    if row == 0 || row > size || x >= size {
        return Err(EngineError::Protocol(format!(
            "GTP vertex '{raw}' is outside a {size}x{size} board"
        )));
    }
    Ok(Move::Play(Point::new(x, size - row)))
}

/// GTP 颜色标记。
#[must_use]
pub fn color_marker(color: Color) -> &'static str {
    match color {
        Color::Black => "B",
        Color::White => "W",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_corner_and_star_points() {
        assert_eq!(to_gtp(Point::new(0, 0), 19), "A19");
        assert_eq!(to_gtp(Point::new(15, 3), 19), "Q16");
        // 跳过 I：x=8 对应 J。
        assert_eq!(to_gtp(Point::new(8, 8), 9), "J1");
        assert_eq!(to_gtp(Point::new(18, 18), 19), "T1");
    }

    #[test]
    fn round_trips_every_point_on_supported_boards() {
        for size in [9u8, 13, 19] {
            for y in 0..size {
                for x in 0..size {
                    let point = Point::new(x, y);
                    let text = to_gtp(point, size);
                    assert_eq!(
                        parse_gtp(&text, size),
                        Ok(Move::Play(point)),
                        "{text} on {size}x{size}"
                    );
                }
            }
        }
    }

    #[test]
    fn parses_pass_and_resign_case_insensitively() {
        assert_eq!(parse_gtp("pass", 19), Ok(Move::Pass));
        assert_eq!(parse_gtp("PASS", 19), Ok(Move::Pass));
        assert_eq!(parse_gtp("Resign", 19), Ok(Move::Resign));
    }

    #[test]
    fn rejects_invalid_vertices() {
        assert!(parse_gtp("", 19).is_err());
        assert!(parse_gtp("I5", 19).is_err(), "I is not a GTP column");
        assert!(parse_gtp("U5", 19).is_err());
        assert!(parse_gtp("A0", 19).is_err());
        assert!(parse_gtp("A20", 19).is_err());
        assert!(parse_gtp("K5", 9).is_err(), "K is outside a 9x9 board");
        assert!(parse_gtp("A", 19).is_err());
    }
}
