//! SGF（Smart Game Format，FF[4] 子集）读写：纯文本实现，无第三方依赖。
//!
//! 仅支持主线对局：`SZ`、`KM`、`RU`、`B`/`W` 落子与 Pass，忽略未知属性；
//! 变着、让子与摆子属性会被拒绝。

use std::fmt;

use crate::{Color, GameConfig, GameState, Move, Point};

/// 一局可持久化的对局记录（config + 开局摆子 + 走子）。
#[derive(Debug, Clone, PartialEq)]
pub struct GameRecord {
    pub config: GameConfig,
    pub moves: Vec<Move>,
    /// 开局摆子（含让子），按写入顺序保留黑/白颜色。
    pub setup: Vec<(Point, Color)>,
    /// 开局行棋方（SGF `PL`）；让子局通常为白方。
    pub to_move: Color,
}

impl GameRecord {
    /// 构造分先、无摆子的记录（黑先）。
    #[must_use]
    pub fn new(config: GameConfig, moves: Vec<Move>) -> Self {
        Self {
            config,
            moves,
            setup: Vec::new(),
            to_move: Color::Black,
        }
    }
}

/// 对局的可选元数据；写入标准 SGF 属性，读取其他工具生成的棋谱同样适用。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameMetadata {
    /// 对局日期 `DT`（如 `2026-11-28`）。
    pub date: Option<String>,
    /// 结果 `RE`（如 `B+3.5`、`W+R`、`W+T`、`0`）。
    pub result: Option<String>,
    /// 黑方名 `PB`。
    pub black_name: Option<String>,
    /// 白方名 `PW`。
    pub white_name: Option<String>,
}

/// SGF 解析 / 写入错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SgfError {
    /// 括号或属性值等语法问题。
    Syntax(String),
    /// 当前子集不支持的特性（变着、让子等）。
    Unsupported(String),
    /// 不支持的棋盘尺寸。
    BadSize(u8),
    /// 非法的落子坐标或轮次。
    BadMove(String),
}

impl fmt::Display for SgfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(message) => write!(f, "SGF syntax error: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported SGF feature: {message}"),
            Self::BadSize(size) => {
                write!(f, "unsupported board size {size}: expected 9, 13 or 19")
            }
            Self::BadMove(message) => write!(f, "invalid SGF move: {message}"),
        }
    }
}

impl std::error::Error for SgfError {}

/// 解析一局 SGF。
///
/// 仅作为内部测试工具保留：产品代码统一使用 `weiqi-sgf`（支持分支/让子/摆子）。
///
/// # Errors
///
/// 语法错误、不支持的特性、非法尺寸或非法落子时返回 [`SgfError`]。
#[cfg(test)]
pub fn parse(text: &str) -> Result<GameRecord, SgfError> {
    parse_with_metadata(text).map(|(game, _)| game)
}

/// 解析一局 SGF，同时返回 `DT` / `RE` / `PB` / `PW` 元数据。
///
/// 仅作为内部测试工具保留；产品代码统一使用 `weiqi-sgf`。
///
/// # Errors
///
/// 语法错误、不支持的特性、非法尺寸或非法落子时返回 [`SgfError`]。
#[cfg(test)]
pub fn parse_with_metadata(text: &str) -> Result<(GameRecord, GameMetadata), SgfError> {
    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0usize;

    skip_ws(&chars, &mut pos);
    if chars.get(pos) != Some(&'(') {
        return Err(SgfError::Syntax("expected '(' at start".to_string()));
    }
    pos += 1;

    let mut nodes: Vec<Vec<(String, Vec<String>)>> = Vec::new();
    loop {
        skip_ws(&chars, &mut pos);
        match chars.get(pos) {
            None => {
                return Err(SgfError::Syntax(
                    "unbalanced parentheses: missing ')'".to_string(),
                ));
            }
            Some(';') => {
                pos += 1;
                nodes.push(parse_node(&chars, &mut pos)?);
            }
            Some(')') => {
                pos += 1;
                break;
            }
            Some('(') => {
                return Err(SgfError::Unsupported(
                    "variations are not supported".to_string(),
                ));
            }
            Some(&other) => {
                return Err(SgfError::Syntax(format!(
                    "unexpected character '{other}' in game tree"
                )));
            }
        }
    }
    skip_ws(&chars, &mut pos);
    if pos < chars.len() {
        return Err(SgfError::Unsupported(
            "multiple game trees or branches are not supported".to_string(),
        ));
    }

    build_game(&nodes)
}

/// 写出一局 SGF；`Move::Resign` 不在主线中表示，会被跳过。
#[must_use]
pub fn write(game: &GameRecord) -> String {
    write_with_metadata(game, &GameMetadata::default())
}

/// 写出带元数据的 SGF；元数据作为根节点属性写入。
///
/// `Move::Resign` 不在主线中表示，会被跳过。
#[must_use]
pub fn write_with_metadata(game: &GameRecord, meta: &GameMetadata) -> String {
    let mut out = String::from("(;FF[4]GM[1]CA[UTF-8]AP[weiqi:0.1.0]");
    out.push_str(&format!(
        "SZ[{}]KM[{}]RU[{}]",
        game.config.size,
        game.config.komi,
        game.config.ruleset.sgf_name()
    ));
    if game.config.handicap > 0 {
        push_property(&mut out, "HA", &game.config.handicap.to_string());
    }
    if !game.setup.is_empty() || game.config.handicap > 0 || game.to_move == Color::White {
        let black: Vec<Point> = game
            .setup
            .iter()
            .filter(|(_, color)| *color == Color::Black)
            .map(|(point, _)| *point)
            .collect();
        let white: Vec<Point> = game
            .setup
            .iter()
            .filter(|(_, color)| *color == Color::White)
            .map(|(point, _)| *point)
            .collect();
        if !black.is_empty() {
            push_list(&mut out, "AB", &sorted_setup(game, &black));
        }
        if !white.is_empty() {
            push_list(&mut out, "AW", &sorted_setup(game, &white));
        }
        out.push_str("PL[");
        out.push(color_marker(game.to_move));
        out.push(']');
    }
    for (ident, value) in [
        ("DT", meta.date.as_deref()),
        ("RE", meta.result.as_deref()),
        ("PB", meta.black_name.as_deref()),
        ("PW", meta.white_name.as_deref()),
    ] {
        if let Some(value) = value {
            push_property(&mut out, ident, value);
        }
    }
    let mut color = game.to_move;
    for mv in &game.moves {
        match mv {
            Move::Play(point) => {
                out.push(';');
                out.push(color_marker(color));
                out.push('[');
                out.push(coord_char(point.x));
                out.push(coord_char(point.y));
                out.push(']');
                color = color.opposite();
            }
            Move::Pass => {
                out.push(';');
                out.push(color_marker(color));
                out.push_str("[]");
                color = color.opposite();
            }
            Move::Resign => {}
        }
    }
    out.push(')');
    out
}

/// 从对局状态生成 SGF（跳过 `Resign`）。
#[must_use]
pub fn from_state(state: &GameState) -> GameRecord {
    GameRecord {
        config: state.config().clone(),
        moves: state
            .history()
            .iter()
            .copied()
            .filter(|mv| !matches!(mv, Move::Resign))
            .collect(),
        setup: state.setup().to_vec(),
        to_move: state.initial_to_move(),
    }
}

fn color_marker(color: Color) -> char {
    match color {
        Color::Black => 'B',
        Color::White => 'W',
    }
}

/// SGF 坐标字符：`a`–`z` 表示 0–25，`A`–`Z` 表示 26–51。
fn coord_char(value: u8) -> char {
    if value < 26 {
        (b'a' + value) as char
    } else {
        (b'A' + value - 26) as char
    }
}

/// 追加一个属性，按 SGF 规则转义 `\` 与 `]`。
fn push_property(out: &mut String, ident: &str, value: &str) {
    out.push_str(ident);
    out.push('[');
    for c in value.chars() {
        if c == '\\' || c == ']' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push(']');
}

/// 追加一个坐标列表属性（如 `AB[aa][bb]`）。
fn push_list(out: &mut String, ident: &str, points: &[Point]) {
    out.push_str(ident);
    for point in points {
        out.push('[');
        out.push(coord_char(point.x));
        out.push(coord_char(point.y));
        out.push(']');
    }
}

/// 摆子导出顺序：先按标准让子点顺序，再按 (y, x)。
///
/// 读取端（`weiqi-sgf`）使用相同顺序，保证 `write` → `parse` 往返后摆子
/// 列表逐项相等。
fn sorted_setup(game: &GameRecord, points: &[Point]) -> Vec<Point> {
    let stars = crate::handicap_points(game.config.size, 9);
    let mut points = points.to_vec();
    points.sort_by_key(|point| {
        stars
            .iter()
            .position(|candidate| candidate == point)
            .map_or(
                (1u8, u32::from(point.y) * 52 + u32::from(point.x)),
                |index| (0u8, index as u32),
            )
    });
    points
}

#[cfg(test)]
fn skip_ws(chars: &[char], pos: &mut usize) {
    while let Some(&c) = chars.get(*pos) {
        if c.is_whitespace() {
            *pos += 1;
        } else {
            break;
        }
    }
}

#[cfg(test)]
fn parse_node(chars: &[char], pos: &mut usize) -> Result<Vec<(String, Vec<String>)>, SgfError> {
    let mut props = Vec::new();
    loop {
        skip_ws(chars, pos);
        let Some(&c) = chars.get(*pos) else {
            break;
        };
        if !c.is_ascii_uppercase() {
            break;
        }
        let mut ident = String::new();
        while let Some(&c) = chars.get(*pos) {
            if c.is_ascii_uppercase() {
                ident.push(c);
                *pos += 1;
            } else {
                break;
            }
        }
        skip_ws(chars, pos);
        let mut values = Vec::new();
        while chars.get(*pos) == Some(&'[') {
            values.push(parse_value(chars, pos)?);
            skip_ws(chars, pos);
        }
        if values.is_empty() {
            return Err(SgfError::Syntax(format!("property {ident} has no value")));
        }
        props.push((ident, values));
    }
    Ok(props)
}

#[cfg(test)]
fn parse_value(chars: &[char], pos: &mut usize) -> Result<String, SgfError> {
    debug_assert_eq!(chars.get(*pos), Some(&'['));
    *pos += 1;
    let mut value = String::new();
    loop {
        let Some(&c) = chars.get(*pos) else {
            return Err(SgfError::Syntax(
                "unbalanced '[' in property value".to_string(),
            ));
        };
        *pos += 1;
        match c {
            '\\' => {
                let Some(&escaped) = chars.get(*pos) else {
                    return Err(SgfError::Syntax("dangling escape in value".to_string()));
                };
                value.push(escaped);
                *pos += 1;
            }
            ']' => return Ok(value),
            other => value.push(other),
        }
    }
}

#[cfg(test)]
fn first_value<'a>(values: &'a [String], ident: &str) -> Result<&'a str, SgfError> {
    values
        .first()
        .map(String::as_str)
        .ok_or_else(|| SgfError::Syntax(format!("property {ident} has no value")))
}

#[cfg(test)]
fn store(slot: &mut Option<String>, values: &[String], ident: &str) -> Result<(), SgfError> {
    *slot = Some(first_value(values, ident)?.to_string());
    Ok(())
}

#[cfg(test)]
fn build_game(
    nodes: &[Vec<(String, Vec<String>)>],
) -> Result<(GameRecord, GameMetadata), SgfError> {
    if nodes.is_empty() {
        return Err(SgfError::Syntax("empty SGF game tree".to_string()));
    }

    let mut ff: Option<String> = None;
    let mut gm: Option<String> = None;
    let mut sz: Option<String> = None;
    let mut km: Option<String> = None;
    let mut ru: Option<String> = None;
    let mut meta = GameMetadata::default();

    for node in nodes {
        for (ident, values) in node {
            match ident.as_str() {
                "FF" => store(&mut ff, values, "FF")?,
                "GM" => store(&mut gm, values, "GM")?,
                "SZ" => store(&mut sz, values, "SZ")?,
                "KM" => store(&mut km, values, "KM")?,
                "RU" => store(&mut ru, values, "RU")?,
                "DT" => store(&mut meta.date, values, "DT")?,
                "RE" => store(&mut meta.result, values, "RE")?,
                "PB" => store(&mut meta.black_name, values, "PB")?,
                "PW" => store(&mut meta.white_name, values, "PW")?,
                "HA" => {
                    let raw = first_value(values, "HA")?;
                    let handicap: u32 = raw
                        .trim()
                        .parse()
                        .map_err(|_| SgfError::Syntax(format!("invalid HA value '{raw}'")))?;
                    if handicap > 0 {
                        return Err(SgfError::Unsupported(
                            "handicap games are not supported".to_string(),
                        ));
                    }
                }
                "AB" | "AW" | "AE" => {
                    return Err(SgfError::Unsupported(
                        "setup stones (AB/AW/AE) are not supported".to_string(),
                    ));
                }
                _ => {}
            }
        }
    }

    if let Some(raw) = &ff {
        let version: u32 = raw
            .trim()
            .parse()
            .map_err(|_| SgfError::Syntax(format!("invalid FF value '{raw}'")))?;
        if version != 4 {
            return Err(SgfError::Unsupported(format!(
                "SGF version FF[{version}] is not supported"
            )));
        }
    }
    if let Some(raw) = &gm {
        let game_type: u32 = raw
            .trim()
            .parse()
            .map_err(|_| SgfError::Syntax(format!("invalid GM value '{raw}'")))?;
        if game_type != 1 {
            return Err(SgfError::Unsupported(format!(
                "game type GM[{game_type}] is not supported"
            )));
        }
    }

    let size: u8 = match &sz {
        None => 19,
        Some(raw) => {
            let raw = raw.trim();
            if raw.contains(':') {
                return Err(SgfError::Unsupported(format!(
                    "board size range SZ[{raw}] is not supported"
                )));
            }
            let size: u8 = raw
                .parse()
                .map_err(|_| SgfError::Syntax(format!("invalid SZ value '{raw}'")))?;
            if !matches!(size, 9 | 13 | 19) {
                return Err(SgfError::BadSize(size));
            }
            size
        }
    };

    let komi: f32 = match &km {
        None => 7.5,
        Some(raw) => raw
            .trim()
            .parse()
            .map_err(|_| SgfError::Syntax(format!("invalid KM value '{raw}'")))?,
    };

    if let Some(raw) = &ru {
        if !raw.trim().eq_ignore_ascii_case("Chinese") {
            return Err(SgfError::Unsupported(format!(
                "ruleset RU[{raw}] is not supported"
            )));
        }
    }

    let mut moves = Vec::new();
    let mut expected = Color::Black;
    let mut first = true;
    for node in nodes {
        let mut black: Option<&str> = None;
        let mut white: Option<&str> = None;
        for (ident, values) in node {
            match ident.as_str() {
                "B" => black = Some(first_value(values, "B")?),
                "W" => white = Some(first_value(values, "W")?),
                _ => {}
            }
        }
        let (color, raw) = match (black, white) {
            (Some(_), Some(_)) => {
                return Err(SgfError::Syntax(
                    "node contains both B and W properties".to_string(),
                ));
            }
            (Some(raw), None) => (Color::Black, raw),
            (None, Some(raw)) => (Color::White, raw),
            (None, None) => continue,
        };
        if color != expected {
            return Err(SgfError::BadMove(if first {
                "first move must be black".to_string()
            } else {
                "moves do not alternate in turn order".to_string()
            }));
        }
        moves.push(parse_move_point(raw, size)?);
        expected = expected.opposite();
        first = false;
    }

    let config = GameConfig::with_komi(size, komi).map_err(|error| SgfError::BadSize(error.0))?;
    Ok((GameRecord::new(config, moves), meta))
}

#[cfg(test)]
fn parse_move_point(raw: &str, size: u8) -> Result<Move, SgfError> {
    if raw.is_empty() {
        return Ok(Move::Pass);
    }
    // 传统 B[tt] / W[tt] 在 19 路及以下表示 Pass。
    if size <= 19 && raw.eq_ignore_ascii_case("tt") {
        return Ok(Move::Pass);
    }
    let coords: Vec<char> = raw.chars().collect();
    if coords.len() != 2 {
        return Err(SgfError::BadMove(format!(
            "coordinate '{raw}' must have exactly 2 characters"
        )));
    }
    let x = coord_value(coords[0])?;
    let y = coord_value(coords[1])?;
    if x >= size || y >= size {
        return Err(SgfError::BadMove(format!(
            "coordinate '{raw}' is outside a {size}x{size} board"
        )));
    }
    Ok(Move::Play(Point::new(x, y)))
}

#[cfg(test)]
fn coord_value(c: char) -> Result<u8, SgfError> {
    if c.is_ascii_lowercase() {
        Ok((c as u8) - b'a')
    } else {
        Err(SgfError::BadMove(format!(
            "invalid board coordinate character '{c}'"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zobrist;

    fn p(x: u8, y: u8) -> Point {
        Point::new(x, y)
    }

    fn sample_moves() -> Vec<Move> {
        // 黑 (1,0) 提白 (0,0)：构造一个含吃子的简短对局。
        vec![
            Move::Play(p(1, 0)),
            Move::Play(p(0, 0)),
            Move::Play(p(0, 1)),
            Move::Pass,
            Move::Play(p(4, 4)),
            Move::Play(p(4, 5)),
        ]
    }

    #[test]
    fn round_trip_for_supported_sizes() {
        for size in [9u8, 13, 19] {
            let game = GameRecord::new(GameConfig::new(size).unwrap(), sample_moves());
            let text = write(&game);
            assert!(text.starts_with("(;FF[4]GM[1]CA[UTF-8]AP[weiqi:0.1.0]"));
            let parsed = parse(&text).unwrap();
            assert_eq!(parsed, game);

            // 重放后局面一致。
            let replayed = GameState::replay(game.config.clone(), &game.moves).unwrap();
            let reparsed = GameState::replay(parsed.config.clone(), &parsed.moves).unwrap();
            assert_eq!(replayed.zobrist(), reparsed.zobrist());
            assert_eq!(
                zobrist::compute(replayed.board().cells()),
                replayed.zobrist()
            );
        }
    }

    #[test]
    fn parsing_capture_matches_replay() {
        let text = "(;FF[4]GM[1]SZ[9]KM[6.5]RU[Chinese];B[ba];W[aa];B[ab])";
        let game = parse(text).unwrap();
        assert_eq!(game.config.size, 9);
        assert_eq!(game.config.komi, 6.5);
        let state = GameState::replay(game.config.clone(), &game.moves).unwrap();
        // 黑 (1,0) 在 (0,0) 白子最后一气上，将其提掉。
        assert_eq!(state.captures(), (1, 0));
        assert_eq!(state.board().get(p(0, 0)), None);
    }

    #[test]
    fn pass_and_tt_coordinates() {
        let game = parse("(;FF[4]SZ[9];B[];W[tt];B[ee])").unwrap();
        assert_eq!(
            game.moves,
            vec![Move::Pass, Move::Pass, Move::Play(p(4, 4))]
        );
    }

    #[test]
    fn missing_optional_properties_default() {
        let game = parse("(;)").unwrap();
        assert_eq!(game.config.size, 19);
        assert_eq!(game.config.komi, 7.5);
        assert_eq!(game.config.ko_rule, crate::KoRule::PositionalSuperko);
        assert!(game.moves.is_empty());
        assert!(game.setup.is_empty());
        assert_eq!(game.to_move, Color::Black);
    }

    #[test]
    fn unknown_properties_are_ignored() {
        let text =
            "(;FF[4]GM[1]SZ[9]KM[7.5]RU[Chinese]PB[Black]PW[White]RE[B+1]C[hello];B[ee]C[x])";
        let game = parse(text).unwrap();
        assert_eq!(game.config.size, 9);
        assert_eq!(game.moves, vec![Move::Play(p(4, 4))]);
    }

    #[test]
    fn ru_is_case_insensitive() {
        assert!(parse("(;SZ[9]RU[chinese])").is_ok());
        assert!(matches!(
            parse("(;SZ[9]RU[Japanese])"),
            Err(SgfError::Unsupported(_))
        ));
    }

    #[test]
    fn invalid_sgf_is_rejected_without_panic() {
        assert!(matches!(parse("(;SZ[10])"), Err(SgfError::BadSize(10))));
        assert!(matches!(
            parse("(;SZ[9:19])"),
            Err(SgfError::Unsupported(_))
        ));
        assert!(matches!(
            parse("(;SZ[9];B[ee](;W[dd])(;W[cc]))"),
            Err(SgfError::Unsupported(_))
        ));
        assert!(matches!(
            parse("(;SZ[9]HA[2])"),
            Err(SgfError::Unsupported(_))
        ));
        assert!(matches!(
            parse("(;SZ[9]AB[dd])"),
            Err(SgfError::Unsupported(_))
        ));
        assert!(matches!(parse("(;SZ[9];B[zz])"), Err(SgfError::BadMove(_))));
        assert!(matches!(
            parse("(;SZ[9];B[ee];B[dd])"),
            Err(SgfError::BadMove(_))
        ));
        assert!(matches!(parse("(;SZ[9];W[ee])"), Err(SgfError::BadMove(_))));
        assert!(matches!(parse("(;SZ[9]"), Err(SgfError::Syntax(_))));
        assert!(matches!(
            parse("(;SZ[9];B[ee]W[dd])"),
            Err(SgfError::Syntax(_))
        ));
        assert!(matches!(parse("(;FF[5])"), Err(SgfError::Unsupported(_))));
        assert!(matches!(parse("(;KM[abc])"), Err(SgfError::Syntax(_))));
        assert!(matches!(parse("not sgf"), Err(SgfError::Syntax(_))));
    }

    #[test]
    fn from_state_matches_round_trip() {
        let config = GameConfig::new(9).unwrap();
        let moves = sample_moves();
        let state = GameState::replay(config, &moves).unwrap();
        let sgf = from_state(&state);
        assert_eq!(sgf.moves, moves);
        let parsed = parse(&write(&sgf)).unwrap();
        assert_eq!(parsed, sgf);
    }

    #[test]
    fn resign_is_skipped() {
        let game = GameRecord::new(
            GameConfig::new(9).unwrap(),
            vec![Move::Play(p(4, 4)), Move::Resign, Move::Play(p(3, 3))],
        );
        let text = write(&game);
        assert!(!text.contains("Resign"));
        // 跳过 Resign 后，剩余两手应保持黑先交替，解析可还原为合法轮次。
        let reparsed = parse(&text).unwrap();
        assert_eq!(
            reparsed.moves,
            vec![Move::Play(p(4, 4)), Move::Play(p(3, 3))]
        );
    }

    #[test]
    fn metadata_round_trips_and_escapes() {
        let game = GameRecord::new(GameConfig::new(9).unwrap(), vec![Move::Play(p(4, 4))]);
        let meta = GameMetadata {
            date: Some(String::from("2026-11-28")),
            result: Some(String::from("B+3.5")),
            black_name: Some(String::from("Human")),
            white_name: Some(String::from("novice_20k ] \\ test")),
        };
        let text = write_with_metadata(&game, &meta);
        assert!(text.contains("DT[2026-11-28]"));
        assert!(text.contains("RE[B+3.5]"));
        let (parsed, parsed_meta) = parse_with_metadata(&text).unwrap();
        assert_eq!(parsed, game);
        assert_eq!(parsed_meta, meta);
    }

    #[test]
    fn missing_metadata_stays_none() {
        let (_, meta) = parse_with_metadata("(;FF[4]SZ[9];B[ee])").unwrap();
        assert_eq!(meta, GameMetadata::default());
    }

    #[test]
    fn writer_emits_ruleset_and_handicap() {
        let japanese = GameRecord::new(
            GameConfig::new(9)
                .unwrap()
                .with_ruleset(crate::Ruleset::Japanese),
            Vec::new(),
        );
        assert!(write(&japanese).contains("RU[Japanese]"));

        let handicap = GameRecord::new(GameConfig::new(19).unwrap().with_handicap(3), Vec::new());
        let text = write(&handicap);
        assert!(text.contains("HA[3]"), "{text}");
        assert!(text.contains("RU[Chinese]"), "{text}");

        // 分先对局不写 HA。
        let even = GameRecord::new(GameConfig::new(9).unwrap(), Vec::new());
        assert!(!write(&even).contains("HA["));
    }
}
