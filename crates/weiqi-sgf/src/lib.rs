//! 外部 SGF FF\[4\] 导入：读取第三方棋谱主线，转换为 [`GameRecord`]。
//!
//! 支持 2–52 路方形棋盘、中国/日本（含韩国）规则、让子（`HA`）、摆子
//! （`AB` / `AW` / `AE`）、行棋方 `PL`、注释与分支树（[`GameTree`]）。
//! 主线会按 [`GameState`] 逐手校验；分支只保留结构与注释，不做规则校验。

use std::collections::HashSet;
use std::fmt;

use sgf_parse::go::{self, Move as SgfMove, Point as SgfPoint, Prop};
use sgf_parse::{Color as SgfColor, SgfNode};
use weiqi_core::{
    Color, GameConfig, GameMetadata, GameRecord, GameState, Move, Point, Ruleset, handicap_points,
};

/// 外部 SGF 导入错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    /// SGF 语法错误或无法解析。
    Syntax(String),
    /// 当前导入器不支持的特性（如非方形棋盘、未知规则）。
    Unsupported(String),
    /// 不支持的棋盘尺寸。
    BadSize(u8),
    /// 非法落子（越界、轮次错误、认输等）。
    BadMove(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(message) => write!(f, "SGF syntax error: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported SGF feature: {message}"),
            Self::BadSize(size) => {
                write!(
                    f,
                    "unsupported board size {size}: expected a square board of 2..=52"
                )
            }
            Self::BadMove(message) => write!(f, "invalid SGF move: {message}"),
        }
    }
}

impl std::error::Error for ImportError {}

/// SGF 局面标记：三角、方块、圆、叉与文字标签。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    Triangle(Point),
    Square(Point),
    Circle(Point),
    Cross(Point),
    Label { point: Point, text: String },
}

impl Mark {
    /// 标记所在的交叉点。
    #[must_use]
    pub fn point(&self) -> Point {
        match self {
            Mark::Triangle(point)
            | Mark::Square(point)
            | Mark::Circle(point)
            | Mark::Cross(point)
            | Mark::Label { point, .. } => *point,
        }
    }
}

/// 按 `(y, x, 形状)` 排序标记，保证写入 SGF 与界面显示顺序稳定。
pub fn sort_marks(marks: &mut [Mark]) {
    marks.sort_by_key(mark_order);
}

/// 分支树节点：一手棋、局面标记、注释与后续变化。
#[derive(Debug, Clone, PartialEq)]
pub struct GameNode {
    pub mv: Option<Move>,
    /// 当前节点显示的标记（`TR` / `SQ` / `CR` / `MA` / `LB`）。
    pub marks: Vec<Mark>,
    pub comment: Option<String>,
    pub children: Vec<GameNode>,
}

/// 保留分支的棋谱树；主线为「根 → 第一个子节点 → …」。
#[derive(Debug, Clone, PartialEq)]
pub struct GameTree {
    pub config: GameConfig,
    pub setup: Vec<(Point, Color)>,
    pub to_move: Color,
    pub root: GameNode,
}

/// 解析一局外部 SGF，只取主线。
///
/// # Errors
///
/// 语法错误、不支持的非方形棋盘/规则、非法尺寸、摆子或主线落子非法时返回
/// [`ImportError`]。
pub fn parse(text: &str) -> Result<GameRecord, ImportError> {
    parse_with_metadata(text).map(|(record, _)| record)
}

/// 解析一局外部 SGF，同时读取 `DT` / `RE` / `PB` / `PW` 元数据。
///
/// # Errors
///
/// 与 [`parse`] 相同。
pub fn parse_with_metadata(text: &str) -> Result<(GameRecord, GameMetadata), ImportError> {
    let game = parse_document(text)?;
    validate_main_line(&game)?;
    let moves = main_line(&game.root)
        .into_iter()
        .filter_map(|node| node.mv)
        .collect();
    let record = GameRecord {
        config: game.config,
        moves,
        setup: game.setup,
        to_move: game.to_move,
    };
    Ok((record, game.meta))
}

/// 解析一局外部 SGF 并保留全部分支（主线会做规则校验，分支不做）。
///
/// # Errors
///
/// 与 [`parse`] 相同；主线中的认输或非法落子也会返回 [`ImportError::BadMove`]。
pub fn parse_tree(text: &str) -> Result<GameTree, ImportError> {
    let game = parse_document(text)?;
    validate_main_line(&game)?;
    Ok(GameTree {
        config: game.config,
        setup: game.setup,
        to_move: game.to_move,
        root: to_public(&game.root),
    })
}

/// 写出保留分支与注释的 SGF（不写元数据）。
#[must_use]
pub fn write_tree(tree: &GameTree) -> String {
    write_tree_with_metadata(tree, &GameMetadata::default())
}

/// 写出保留分支与注释的 SGF，并把元数据写入根节点。
///
/// 线性分支写成 `;B[..];W[..]`，同一节点的多个后续变化写成并列的
/// `( ... )( ... )`；节点注释写成 `C[..]`。`Move::Resign` 无法在 SGF 中
/// 表示，会被跳过（保留节点及其注释）。
#[must_use]
pub fn write_tree_with_metadata(tree: &GameTree, meta: &GameMetadata) -> String {
    let mut out = String::from("(;");
    push_config(&mut out, tree);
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
    let mut color = tree.to_move;
    push_move_and_comment(&mut out, &tree.root, &mut color);
    push_children(&mut out, &tree.root.children, color);
    out.push(')');
    out
}

fn push_config(out: &mut String, tree: &GameTree) {
    out.push_str(&format!(
        "SZ[{}]KM[{}]RU[{}]",
        tree.config.size,
        tree.config.komi,
        tree.config.ruleset.sgf_name()
    ));
    if tree.config.handicap > 0 {
        push_property(out, "HA", &tree.config.handicap.to_string());
    }
    if !tree.setup.is_empty() || tree.config.handicap > 0 || tree.to_move == Color::White {
        let black: Vec<Point> = tree
            .setup
            .iter()
            .filter(|(_, color)| *color == Color::Black)
            .map(|(point, _)| *point)
            .collect();
        let white: Vec<Point> = tree
            .setup
            .iter()
            .filter(|(_, color)| *color == Color::White)
            .map(|(point, _)| *point)
            .collect();
        if !black.is_empty() {
            push_list(out, "AB", &sorted_setup(tree.config.size, &black));
        }
        if !white.is_empty() {
            push_list(out, "AW", &sorted_setup(tree.config.size, &white));
        }
        out.push_str("PL[");
        out.push(match tree.to_move {
            Color::Black => 'B',
            Color::White => 'W',
        });
        out.push(']');
    }
}

/// 写一个节点的走子与注释（调用方负责已写出节点开头的 `;`）；`color`
/// 在落子后切换到对方。
fn push_move_and_comment(out: &mut String, node: &GameNode, color: &mut Color) {
    if let Some(mv) = &node.mv {
        match mv {
            Move::Play(point) => {
                out.push(match *color {
                    Color::Black => 'B',
                    Color::White => 'W',
                });
                out.push('[');
                out.push(coord_char(point.x));
                out.push(coord_char(point.y));
                out.push(']');
                *color = color.opposite();
            }
            Move::Pass => {
                out.push(match *color {
                    Color::Black => 'B',
                    Color::White => 'W',
                });
                out.push_str("[]");
                *color = color.opposite();
            }
            Move::Resign => {}
        }
    }
    if let Some(comment) = &node.comment {
        push_property(out, "C", comment);
    }
    push_marks(out, &node.marks);
}

/// 写后续变化：单子节点直接续写，多子节点写成并列变着。
fn push_children(out: &mut String, children: &[GameNode], color: Color) {
    match children.len() {
        0 => {}
        1 => push_node(out, &children[0], color),
        _ => {
            for child in children {
                out.push('(');
                push_node(out, child, color);
                out.push(')');
            }
        }
    }
}

fn push_node(out: &mut String, node: &GameNode, color: Color) {
    out.push(';');
    let mut color = color;
    push_move_and_comment(out, node, &mut color);
    push_children(out, &node.children, color);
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

fn push_list(out: &mut String, ident: &str, points: &[Point]) {
    out.push_str(ident);
    for point in points {
        out.push('[');
        out.push(coord_char(point.x));
        out.push(coord_char(point.y));
        out.push(']');
    }
}

/// 按 `TR` / `SQ` / `CR` / `MA` / `LB` 分组写出标记；点按 `(y, x)` 排序，
/// 保证同一棵树多次保存得到相同文本。
fn push_marks(out: &mut String, marks: &[Mark]) {
    let mut triangles = Vec::new();
    let mut squares = Vec::new();
    let mut circles = Vec::new();
    let mut crosses = Vec::new();
    let mut labels: Vec<(Point, &str)> = Vec::new();
    for mark in marks {
        match mark {
            Mark::Triangle(point) => triangles.push(*point),
            Mark::Square(point) => squares.push(*point),
            Mark::Circle(point) => circles.push(*point),
            Mark::Cross(point) => crosses.push(*point),
            Mark::Label { point, text } => labels.push((*point, text.as_str())),
        }
    }
    for (ident, points) in [
        ("TR", &mut triangles),
        ("SQ", &mut squares),
        ("CR", &mut circles),
        ("MA", &mut crosses),
    ] {
        points.sort_by_key(|point| (point.y, point.x));
        if !points.is_empty() {
            push_list(out, ident, points);
        }
    }
    labels.sort_by_key(|(point, _)| (point.y, point.x));
    if labels.is_empty() {
        return;
    }
    out.push_str("LB");
    for (point, text) in labels {
        out.push('[');
        out.push(coord_char(point.x));
        out.push(coord_char(point.y));
        out.push(':');
        for c in text.chars() {
            if c == '\\' || c == ']' {
                out.push('\\');
            }
            out.push(c);
        }
        out.push(']');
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

/// 摆子导出顺序与读取端一致：先标准让子点，再按 (y, x)。
fn sorted_setup(size: u8, points: &[Point]) -> Vec<Point> {
    let stars = handicap_points(size, 9);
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

/// SGF 树允许的最大嵌套深度；更深的树视为异常输入，避免递归导致栈溢出。
///
/// 19 路对局协议上限为 722 手，正常棋谱（含复盘分支）远低于 1024 层；
/// 恶意构造的数千层文本会在递归栈耗尽前被拒绝。
const MAX_TREE_DEPTH: usize = 1024;

/// 内部节点；比公开 [`GameNode`] 多保留落子颜色，用于主线轮次校验。
struct RawNode {
    color: Option<Color>,
    mv: Option<Move>,
    marks: Vec<Mark>,
    comment: Option<String>,
    children: Vec<RawNode>,
}

struct RawGame {
    config: GameConfig,
    setup: Vec<(Point, Color)>,
    to_move: Color,
    root: RawNode,
    meta: GameMetadata,
}

/// 进入递归解析前先按文本统计树括号深度，超限直接拒绝。
///
/// 攻击者或损坏文件可以用几万层嵌套耗尽解析器与 `Drop` 的栈；在解析开始前
/// 用一次线性扫描拦住，错误信息与 [`convert_node`] 的深度上限保持一致。
fn check_nesting(text: &str) -> Result<(), ImportError> {
    let mut depth = 0usize;
    let mut in_value = false;
    let mut escaped = false;
    for c in text.chars() {
        if in_value {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == ']' {
                in_value = false;
            }
            continue;
        }
        match c {
            '[' => in_value = true,
            '(' => {
                depth += 1;
                if depth > MAX_TREE_DEPTH {
                    return Err(ImportError::Syntax(format!(
                        "SGF tree nesting exceeds the limit of {MAX_TREE_DEPTH} levels"
                    )));
                }
            }
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn parse_document(text: &str) -> Result<RawGame, ImportError> {
    check_nesting(text)?;
    let mut games = go::parse(text).map_err(|err| ImportError::Syntax(err.to_string()))?;
    if games.is_empty() {
        return Err(ImportError::Syntax(String::from("empty SGF collection")));
    }
    if games.len() > 1 {
        return Err(ImportError::Unsupported(String::from(
            "SGF collections with multiple games are not supported; keep only one game tree",
        )));
    }
    let root = games.remove(0);
    let main: Vec<&SgfNode<Prop>> = root.main_variation().collect();

    let (size, komi, ruleset, handicap) = scan_config(&main)?;
    let (mut setup, pl) = scan_setup(&main, size)?;

    let black_count =
        u8::try_from(setup.iter().filter(|(_, c)| *c == Color::Black).count()).unwrap_or(u8::MAX);
    let handicap = match handicap {
        Some(handicap) if handicap >= 2 => {
            if black_count == 0 {
                let points = handicap_points(size, handicap);
                if points.len() != usize::from(handicap) {
                    return Err(ImportError::Unsupported(format!(
                        "cannot place {handicap} handicap stones on a {size}x{size} board"
                    )));
                }
                setup.extend(points.into_iter().map(|point| (point, Color::Black)));
            } else if black_count != handicap {
                return Err(ImportError::BadMove(format!(
                    "HA[{handicap}] does not match the {black_count} black setup stones in AB"
                )));
            }
            black_count.max(handicap)
        }
        _ => 0,
    };

    let config = GameConfig::with_komi(size, komi)
        .map_err(|error| ImportError::BadSize(error.0))?
        .with_ruleset(ruleset)
        .with_handicap(handicap);
    let to_move = pl.unwrap_or(if handicap > 0 {
        Color::White
    } else {
        Color::Black
    });
    let root = convert_node(&root, size, 0)?;
    let meta = scan_metadata(&main);

    Ok(RawGame {
        config,
        setup,
        to_move,
        root,
        meta,
    })
}

/// 读取尺寸、贴目、规则与让子数。
fn scan_config(main: &[&SgfNode<Prop>]) -> Result<(u8, f32, Ruleset, Option<u8>), ImportError> {
    let mut size = 19u8;
    let mut komi = 7.5f32;
    let mut ruleset = Ruleset::Chinese;
    let mut handicap: Option<u8> = None;

    for node in main {
        for prop in node.properties() {
            match prop {
                Prop::SZ((width, height)) => {
                    if width != height {
                        return Err(ImportError::Unsupported(format!(
                            "non-square board SZ[{width}:{height}] is not supported; use a square size 2..=52"
                        )));
                    }
                    size = *width;
                }
                Prop::KM(value) => {
                    if !value.is_finite() {
                        return Err(ImportError::Syntax(String::from("invalid KM value")));
                    }
                    komi = *value as f32;
                }
                Prop::RU(value) => {
                    ruleset = parse_ruleset(value.text.trim())?;
                }
                Prop::HA(value) => {
                    handicap = Some(checked_handicap(*value)?);
                }
                Prop::Invalid(ident, values) if ident == "SZ" => {
                    let raw = values.first().map_or("", String::as_str);
                    return Err(ImportError::Syntax(format!(
                        "invalid SZ value '{raw}': expected a square board size 2..=52"
                    )));
                }
                Prop::Invalid(ident, values) if ident == "KM" => {
                    let raw = values.first().map_or("", String::as_str);
                    return Err(ImportError::Syntax(format!(
                        "invalid KM value '{raw}': expected a number such as 6.5"
                    )));
                }
                Prop::Invalid(ident, values) if ident == "HA" => {
                    let raw = values.first().map_or("", String::as_str);
                    let value: i64 = raw
                        .trim()
                        .parse()
                        .map_err(|_| ImportError::Syntax(format!("invalid HA value '{raw}'")))?;
                    handicap = Some(checked_handicap(value)?);
                }
                _ => {}
            }
        }
    }
    Ok((size, komi, ruleset, handicap))
}

fn parse_ruleset(raw: &str) -> Result<Ruleset, ImportError> {
    if raw.is_empty() || raw.eq_ignore_ascii_case("chinese") {
        Ok(Ruleset::Chinese)
    } else if raw.eq_ignore_ascii_case("japanese") || raw.eq_ignore_ascii_case("korean") {
        Ok(Ruleset::Japanese)
    } else {
        Err(ImportError::Unsupported(format!(
            "ruleset RU[{raw}] is not supported; supported: Chinese, Japanese, Korean"
        )))
    }
}

fn checked_handicap(value: i64) -> Result<u8, ImportError> {
    if (0..=9).contains(&value) {
        Ok(value as u8)
    } else {
        Err(ImportError::Unsupported(format!(
            "handicap HA[{value}] is outside the supported range 0..=9"
        )))
    }
}

/// 摆子扫描结果：按属性顺序应用的棋子，以及最后一个 `PL`。
type SetupScan = (Vec<(Point, Color)>, Option<Color>);

/// 按属性顺序应用 `AB` / `AW` / `AE`，并读取最后一个 `PL`。
fn scan_setup(main: &[&SgfNode<Prop>], size: u8) -> Result<SetupScan, ImportError> {
    let mut setup: Vec<(Point, Color)> = Vec::new();
    let mut to_move: Option<Color> = None;

    for node in main {
        for prop in node.properties() {
            match prop {
                Prop::AB(points) => apply_stones(&mut setup, points, Color::Black, size)?,
                Prop::AW(points) => apply_stones(&mut setup, points, Color::White, size)?,
                Prop::AE(points) => {
                    let removed = checked_points(points, size)?;
                    setup.retain(|(point, _)| !removed.contains(point));
                }
                Prop::PL(color) => {
                    to_move = Some(match color {
                        SgfColor::Black => Color::Black,
                        SgfColor::White => Color::White,
                    });
                }
                Prop::Invalid(ident, values) if matches!(ident.as_str(), "AB" | "AW" | "AE") => {
                    let raw = values.join(",");
                    return Err(ImportError::Syntax(format!(
                        "invalid {ident} setup value '{raw}': expected board coordinates"
                    )));
                }
                Prop::Invalid(ident, values) if ident == "PL" => {
                    let raw = values.first().map_or("", String::as_str);
                    return Err(ImportError::Syntax(format!(
                        "invalid PL value '{raw}': expected B or W"
                    )));
                }
                _ => {}
            }
        }
    }
    Ok((setup, to_move))
}

fn apply_stones(
    setup: &mut Vec<(Point, Color)>,
    points: &HashSet<SgfPoint>,
    color: Color,
    size: u8,
) -> Result<(), ImportError> {
    for point in checked_points(points, size)? {
        setup.retain(|(existing, _)| *existing != point);
        setup.push((point, color));
    }
    Ok(())
}

fn checked_points(points: &HashSet<SgfPoint>, size: u8) -> Result<Vec<Point>, ImportError> {
    let mut checked = Vec::with_capacity(points.len());
    for point in points {
        if point.x >= size || point.y >= size {
            return Err(ImportError::BadMove(format!(
                "setup point ({}, {}) is outside a {size}x{size} board",
                point.x, point.y
            )));
        }
        checked.push(Point::new(point.x, point.y));
    }
    // `HashSet` 无序；按写端相同的规范顺序排序，保证往返后摆子列表逐项相等。
    let stars = handicap_points(size, 9);
    checked.sort_by_key(|point| {
        stars
            .iter()
            .position(|candidate| candidate == point)
            .map_or(
                (1u8, u32::from(point.y) * 52 + u32::from(point.x)),
                |index| (0u8, index as u32),
            )
    });
    Ok(checked)
}

fn scan_metadata(main: &[&SgfNode<Prop>]) -> GameMetadata {
    let mut meta = GameMetadata::default();
    for node in main {
        for prop in node.properties() {
            match prop {
                Prop::DT(value) => {
                    meta.date.get_or_insert_with(|| value.text.clone());
                }
                Prop::RE(value) => {
                    meta.result.get_or_insert_with(|| value.text.clone());
                }
                Prop::PB(value) => {
                    meta.black_name.get_or_insert_with(|| value.text.clone());
                }
                Prop::PW(value) => {
                    meta.white_name.get_or_insert_with(|| value.text.clone());
                }
                _ => {}
            }
        }
    }
    meta
}

fn convert_node(node: &SgfNode<Prop>, size: u8, depth: usize) -> Result<RawNode, ImportError> {
    if depth > MAX_TREE_DEPTH {
        return Err(ImportError::Syntax(format!(
            "SGF tree nesting exceeds the limit of {MAX_TREE_DEPTH} levels"
        )));
    }

    let mut color = None;
    let mut mv = None;
    let mut marks = Vec::new();
    let mut comment = None;

    for prop in node.properties() {
        match prop {
            Prop::B(sgf_move) => {
                if color.is_some() {
                    return Err(ImportError::Syntax(String::from(
                        "node contains more than one move property (B/W)",
                    )));
                }
                color = Some(Color::Black);
                mv = Some(to_move(sgf_move, size)?);
            }
            Prop::W(sgf_move) => {
                if color.is_some() {
                    return Err(ImportError::Syntax(String::from(
                        "node contains more than one move property (B/W)",
                    )));
                }
                color = Some(Color::White);
                mv = Some(to_move(sgf_move, size)?);
            }
            Prop::TR(points) => push_shape(&mut marks, points, size, Mark::Triangle),
            Prop::SQ(points) => push_shape(&mut marks, points, size, Mark::Square),
            Prop::CR(points) => push_shape(&mut marks, points, size, Mark::Circle),
            Prop::MA(points) => push_shape(&mut marks, points, size, Mark::Cross),
            Prop::LB(labels) => {
                for (point, text) in labels {
                    if let Some(point) = board_point(*point, size) {
                        marks.push(Mark::Label {
                            point,
                            text: text.text.clone(),
                        });
                    }
                }
            }
            Prop::C(text) => comment = Some(text.text.clone()),
            Prop::Invalid(ident, values) if ident == "B" || ident == "W" => {
                return Err(invalid_move_error(ident, values));
            }
            // 越界或坏值的标记不影响整局导入，保持与注释相同的宽容度。
            _ => {}
        }
    }
    sort_marks(&mut marks);

    let mut children = Vec::with_capacity(node.children().count());
    for child in node.children() {
        children.push(convert_node(child, size, depth + 1)?);
    }
    Ok(RawNode {
        color,
        mv,
        marks,
        comment,
        children,
    })
}

/// 把 `TR` / `SQ` / `CR` / `MA` 的点集追加为标记，忽略棋盘外的点。
fn push_shape(
    marks: &mut Vec<Mark>,
    points: &HashSet<SgfPoint>,
    size: u8,
    shape: fn(Point) -> Mark,
) {
    marks.extend(
        points
            .iter()
            .filter_map(|point| board_point(*point, size).map(shape)),
    );
}

/// 标记写出与比较的稳定顺序：按 `(y, x, 形状)`。
fn mark_order(mark: &Mark) -> (u8, u8, u8) {
    let (point, rank) = match mark {
        Mark::Triangle(point) => (*point, 0),
        Mark::Square(point) => (*point, 1),
        Mark::Circle(point) => (*point, 2),
        Mark::Cross(point) => (*point, 3),
        Mark::Label { point, .. } => (*point, 4),
    };
    (point.y, point.x, rank)
}

/// SGF 点到棋盘点；越界返回 `None`。
fn board_point(point: SgfPoint, size: u8) -> Option<Point> {
    if point.x < size && point.y < size {
        Some(Point::new(point.x, point.y))
    } else {
        None
    }
}

fn invalid_move_error(ident: &str, values: &[String]) -> ImportError {
    let raw = values.first().map_or("", String::as_str);
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("resign") || trimmed.eq_ignore_ascii_case("res") {
        ImportError::BadMove(format!(
            "{ident}[{raw}] is a resignation; remove the node or record it via RE[...]"
        ))
    } else {
        ImportError::BadMove(format!(
            "invalid {ident} move '{raw}': expected two board coordinates, or empty for pass"
        ))
    }
}

fn to_move(sgf_move: &SgfMove, size: u8) -> Result<Move, ImportError> {
    match sgf_move {
        SgfMove::Pass => Ok(Move::Pass),
        // 传统 B[tt] / W[tt] 在 19 路及以下表示 Pass。
        SgfMove::Move(point) if size <= 19 && point.x == 19 && point.y == 19 => Ok(Move::Pass),
        SgfMove::Move(point) => {
            if point.x >= size || point.y >= size {
                return Err(ImportError::BadMove(format!(
                    "coordinate ({}, {}) is outside a {size}x{size} board",
                    point.x, point.y
                )));
            }
            Ok(Move::Play(Point::new(point.x, point.y)))
        }
    }
}

fn main_line(root: &RawNode) -> Vec<&RawNode> {
    let mut nodes = vec![root];
    let mut current = root;
    while let Some(child) = current.children.first() {
        nodes.push(child);
        current = child;
    }
    nodes
}

fn validate_main_line(game: &RawGame) -> Result<(), ImportError> {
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
    let mut state = GameState::new_with_setup(game.config.clone(), &black, &white, game.to_move)
        .map_err(|err| ImportError::BadMove(format!("invalid setup stones: {err}")))?;

    let mut number = 0usize;
    for node in main_line(&game.root) {
        let Some(mv) = node.mv else {
            continue;
        };
        number += 1;
        let color = node.color.unwrap_or(state.to_move());
        if color != state.to_move() {
            return Err(ImportError::BadMove(format!(
                "move {number} is {} but {} is to move",
                color_name(color),
                color_name(state.to_move())
            )));
        }
        state
            .play(mv)
            .map_err(|err| ImportError::BadMove(format!("move {number}: {err}")))?;
    }
    Ok(())
}

fn color_name(color: Color) -> &'static str {
    match color {
        Color::Black => "Black",
        Color::White => "White",
    }
}

fn to_public(node: &RawNode) -> GameNode {
    GameNode {
        mv: node.mv,
        marks: node.marks.clone(),
        comment: node.comment.clone(),
        children: node.children.iter().map(to_public).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use weiqi_core::sgf;

    fn p(x: u8, y: u8) -> Point {
        Point::new(x, y)
    }

    fn black_setup(record: &GameRecord) -> Vec<Point> {
        record
            .setup
            .iter()
            .filter(|(_, color)| *color == Color::Black)
            .map(|(point, _)| *point)
            .collect()
    }

    #[test]
    fn japanese_and_korean_rules_map_to_japanese_score() {
        for text in [
            "(;FF[4]GM[1]SZ[9]RU[Japanese];B[ee])",
            "(;FF[4]GM[1]SZ[9]RU[Korean];B[ee])",
            "(;FF[4]GM[1]SZ[9]RU[japanese];B[ee])",
        ] {
            let game = parse(text).expect("japanese rules");
            assert_eq!(game.config.ruleset, Ruleset::Japanese, "{text}");
            assert_eq!(game.moves, vec![Move::Play(p(4, 4))]);
        }
        let chinese = parse("(;FF[4]GM[1]SZ[9];B[ee])").expect("default chinese");
        assert_eq!(chinese.config.ruleset, Ruleset::Chinese);
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9]RU[NZ])"),
            Err(ImportError::Unsupported(_))
        ));
    }

    #[test]
    fn handicap_with_ab_sets_setup_and_white_to_move() {
        let game = parse("(;FF[4]GM[1]SZ[9]HA[3]AB[cc][gg][cg];W[ee])").expect("handicap");
        assert_eq!(game.config.handicap, 3);
        assert_eq!(game.setup.len(), 3);
        assert_eq!(game.to_move, Color::White);
        assert_eq!(
            game.setup
                .iter()
                .filter(|(_, c)| *c == Color::Black)
                .count(),
            3
        );
        assert_eq!(game.moves, vec![Move::Play(p(4, 4))]);
    }

    #[test]
    fn handicap_without_ab_generates_star_points() {
        let game = parse("(;FF[4]GM[1]SZ[19]HA[3];W[pp])").expect("handicap");
        assert_eq!(game.config.handicap, 3);
        assert_eq!(
            game.setup,
            vec![
                (p(3, 15), Color::Black),
                (p(15, 3), Color::Black),
                (p(3, 3), Color::Black),
            ]
        );
        assert_eq!(game.to_move, Color::White);
        assert_eq!(handicap_points(19, 3), black_setup(&game));
    }

    #[test]
    fn ha_mismatch_with_ab_is_rejected() {
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9]HA[3]AB[cc][gg])"),
            Err(ImportError::BadMove(_))
        ));
    }

    #[test]
    fn setup_ab_aw_ae_and_pl_apply_in_property_order() {
        let game = parse("(;FF[4]GM[1]SZ[9]AB[dd][ee]AW[ff]AE[dd]PL[W];W[gg])").expect("setup");
        assert_eq!(game.to_move, Color::White);
        assert_eq!(
            game.setup,
            vec![(p(4, 4), Color::Black), (p(5, 5), Color::White),]
        );
        assert_eq!(game.moves, vec![Move::Play(p(6, 6))]);
        // 初始局面由摆子构造，白先。
        let state = GameState::replay_record(&game).expect("replay");
        assert_eq!(state.setup(), game.setup.as_slice());
        assert_eq!(state.initial_to_move(), Color::White);
        assert_eq!(state.board().get(p(4, 4)), Some(Color::Black));
        assert_eq!(state.board().get(p(3, 3)), None);
    }

    #[test]
    fn pl_overrides_handicap_default_color() {
        let game = parse("(;FF[4]GM[1]SZ[9]HA[2]AB[cc][gg]PL[B];B[ee])").expect("pl");
        assert_eq!(game.to_move, Color::Black);
        assert_eq!(game.moves, vec![Move::Play(p(4, 4))]);
    }

    #[test]
    fn branches_are_preserved_and_main_line_is_first_child() {
        let text = "(;FF[4]GM[1]SZ[9]C[root];B[ee]C[main];W[ef](;B[de]C[a];W[dd])(;B[cc]C[b]))";
        let tree = parse_tree(text).expect("tree");
        assert_eq!(tree.root.comment.as_deref(), Some("root"));
        assert_eq!(tree.root.children.len(), 1);
        let first = &tree.root.children[0];
        assert_eq!(first.mv, Some(Move::Play(p(4, 4))));
        assert_eq!(first.comment.as_deref(), Some("main"));
        assert_eq!(first.children.len(), 1);
        assert_eq!(first.children[0].children.len(), 2);
        assert_eq!(first.children[0].children[0].mv, Some(Move::Play(p(3, 4))));
        assert_eq!(first.children[0].children[1].comment.as_deref(), Some("b"));

        // 主线 = 第一个子节点链。
        let game = parse(text).expect("main line");
        assert_eq!(
            game.moves,
            vec![
                Move::Play(p(4, 4)),
                Move::Play(p(4, 5)),
                Move::Play(p(3, 4)),
                Move::Play(p(3, 3)),
            ]
        );
    }

    #[test]
    fn writer_round_trips_branches_and_comments() {
        let text = "(;FF[4]GM[1]SZ[9]C[root];B[aa]C[black](;W[bb]C[var1])(;W[cc]C[var2];B[dd]))";
        let tree = parse_tree(text).expect("tree");
        let out = write_tree(&tree);
        assert!(out.contains("(;W[bb]C[var1])"), "{out}");
        assert!(out.contains("(;W[cc]C[var2];B[dd])"), "{out}");
        let reparsed = parse_tree(&out).expect("round trip");
        assert_eq!(reparsed, tree);
    }

    #[test]
    fn tree_writer_round_trips_marks_and_labels() {
        let text = "(;FF[4]GM[1]SZ[19]AB[ee]TR[dd][pp]SQ[ee]CR[cc]MA[ab]LB[aa:A][bb:1][dd:劫]C[hi];B[ff]TR[gg])";
        let tree = parse_tree(text).expect("tree");
        assert_eq!(
            tree.root.marks,
            vec![
                Mark::Label {
                    point: p(0, 0),
                    text: String::from("A")
                },
                Mark::Cross(p(0, 1)),
                Mark::Label {
                    point: p(1, 1),
                    text: String::from("1")
                },
                Mark::Circle(p(2, 2)),
                Mark::Triangle(p(3, 3)),
                Mark::Label {
                    point: p(3, 3),
                    text: String::from("劫")
                },
                Mark::Square(p(4, 4)),
                Mark::Triangle(p(15, 15)),
            ]
        );
        // 子节点只带自己的标记，不继承父节点。
        assert_eq!(tree.root.children[0].marks, vec![Mark::Triangle(p(6, 6))]);

        let out = write_tree(&tree);
        assert!(out.contains("TR[dd][pp]"), "{out}");
        assert!(out.contains("SQ[ee]"), "{out}");
        assert!(out.contains("CR[cc]"), "{out}");
        assert!(out.contains("MA[ab]"), "{out}");
        assert!(out.contains("LB[aa:A][bb:1][dd:劫]"), "{out}");
        assert!(out.contains("TR[gg]"), "{out}");
        assert_eq!(parse_tree(&out).expect("round trip"), tree);
    }

    #[test]
    fn marks_outside_the_board_are_dropped() {
        let tree = parse_tree("(;FF[4]GM[1]SZ[9]TR[aa][zz]LB[aa:ok][zz:bad])").expect("tree");
        assert_eq!(
            tree.root.marks,
            vec![
                Mark::Triangle(p(0, 0)),
                Mark::Label {
                    point: p(0, 0),
                    text: String::from("ok")
                },
            ]
        );
        let out = write_tree(&tree);
        assert!(out.contains("TR[aa]"), "{out}");
        assert!(out.contains("LB[aa:ok]"), "{out}");
        assert!(!out.contains("zz"), "{out}");
    }

    #[test]
    fn tree_writer_keeps_metadata_and_setup() {
        let tree = parse_tree("(;FF[4]GM[1]SZ[9]HA[2]AB[cc][gg]PL[W];W[ee])").expect("tree");
        let meta = weiqi_core::GameMetadata {
            date: Some(String::from("2026-11-28")),
            result: Some(String::from("W+2.5")),
            black_name: Some(String::from("Black")),
            white_name: Some(String::from("White ] \\")),
        };
        let out = write_tree_with_metadata(&tree, &meta);
        assert!(out.contains("HA[2]"), "{out}");
        assert!(out.contains("PL[W]"), "{out}");
        let (record, parsed) = parse_with_metadata(&out).expect("round trip");
        assert_eq!(parsed, meta);
        assert_eq!(record.moves, vec![Move::Play(p(4, 4))]);
        assert_eq!(parse_tree(&out).expect("tree"), tree);
    }

    #[test]
    fn sizes_2_to_52_and_non_square() {
        for size in [2u8, 5, 7, 10, 11, 19, 52] {
            let text = format!("(;FF[4]GM[1]SZ[{size}];B[aa])");
            let game = parse(&text).unwrap_or_else(|err| panic!("SZ[{size}]: {err}"));
            assert_eq!(game.config.size, size);
            assert_eq!(game.moves, vec![Move::Play(p(0, 0))]);
        }
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9:19];B[aa])"),
            Err(ImportError::Unsupported(_))
        ));
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[1];B[aa])"),
            Err(ImportError::BadSize(1))
        ));
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[53];B[aa])"),
            Err(ImportError::BadSize(53))
        ));

        // 52 路坐标使用大写字母表示 26–51。
        let large = parse("(;FF[4]GM[1]SZ[52];B[Ab])").expect("uppercase coordinate");
        assert_eq!(large.moves, vec![Move::Play(p(26, 1))]);
    }

    #[test]
    fn legacy_tt_is_pass_only_on_small_boards() {
        let game = parse("(;FF[4]GM[1]SZ[9];B[];W[tt])").expect("passes");
        assert_eq!(game.moves, vec![Move::Pass, Move::Pass]);

        // 52 路上 (19,19) 是合法落子，不能当作 Pass。
        let game = parse("(;FF[4]GM[1]SZ[52];B[tt])").expect("large board");
        assert_eq!(game.moves, vec![Move::Play(p(19, 19))]);
    }

    #[test]
    fn metadata_is_read() {
        let text = "(;FF[4]GM[1]SZ[9]DT[2026-11-28]RE[W+R]PB[Black]PW[White];B[ee])";
        let (_, meta) = parse_with_metadata(text).expect("metadata");
        assert_eq!(meta.date.as_deref(), Some("2026-11-28"));
        assert_eq!(meta.result.as_deref(), Some("W+R"));
        assert_eq!(meta.black_name.as_deref(), Some("Black"));
        assert_eq!(meta.white_name.as_deref(), Some("White"));
    }

    #[test]
    fn writer_round_trips_setup_and_initial_color() {
        let config = GameConfig::with_komi(19, 7.5)
            .expect("config")
            .with_handicap(3);
        let record = GameRecord {
            config,
            moves: vec![Move::Play(p(15, 15)), Move::Pass],
            setup: handicap_points(19, 3)
                .into_iter()
                .map(|point| (point, Color::Black))
                .collect(),
            to_move: Color::White,
        };
        let text = sgf::write(&record);
        assert!(text.contains("HA[3]"), "{text}");
        assert!(text.contains("AB["), "{text}");
        assert!(text.contains("PL[W]"), "{text}");
        let parsed = parse(&text).expect("round trip");
        assert_eq!(parsed.setup, record.setup);
        assert_eq!(parsed.to_move, record.to_move);
        assert_eq!(parsed.moves, record.moves);
        assert_eq!(parsed.config.handicap, 3);
    }

    #[test]
    fn writer_emits_aw_for_white_setup() {
        let record = GameRecord {
            config: GameConfig::new(9).expect("config"),
            moves: vec![Move::Play(p(4, 4))],
            setup: vec![(p(3, 3), Color::Black), (p(5, 5), Color::White)],
            to_move: Color::Black,
        };
        let text = sgf::write(&record);
        assert!(text.contains("AB[dd]"), "{text}");
        assert!(text.contains("AW[ff]"), "{text}");
        assert!(text.contains("PL[B]"), "{text}");
        let parsed = parse(&text).expect("round trip");
        assert_eq!(parsed.setup, record.setup);
        assert_eq!(parsed.to_move, Color::Black);
    }

    #[test]
    fn resignation_and_bad_moves_are_actionable_without_panic() {
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9];B[ee];W[resign])"),
            Err(ImportError::BadMove(message)) if message.contains("resignation")
        ));
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9];B[kk])"),
            Err(ImportError::BadMove(_))
        ));
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9];W[ee])"),
            Err(ImportError::BadMove(_))
        ));
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9];B[ee];B[dd])"),
            Err(ImportError::BadMove(_))
        ));
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9]AB[zz])"),
            Err(ImportError::BadMove(_))
        ));
        assert!(matches!(parse("not sgf"), Err(ImportError::Syntax(_))));
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9]"),
            Err(ImportError::Syntax(_))
        ));
    }

    #[test]
    fn handicap_validation_uses_initial_color() {
        // 让子局默认白先；若 SGF 仍以黑先，应报轮次错误而不是静默错色。
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[19]HA[3];B[dd])"),
            Err(ImportError::BadMove(_))
        ));
    }

    #[test]
    fn defaults_match_core_conventions() {
        let game = parse("(;FF[4]GM[1];B[dd])").expect("valid sgf");
        assert_eq!(game.config.size, 19);
        assert!((game.config.komi - 7.5).abs() < f32::EPSILON);
        assert_eq!(game.moves, vec![Move::Play(p(3, 3))]);
        assert!(game.setup.is_empty());
        assert_eq!(game.to_move, Color::Black);
    }

    #[test]
    fn multiple_games_are_rejected() {
        assert!(matches!(
            parse("(;FF[4]GM[1]SZ[9];B[aa])(;FF[4]GM[1]SZ[9];B[bb])"),
            Err(ImportError::Unsupported(_))
        ));
    }

    #[test]
    fn nesting_limit_ignores_parentheses_inside_values() {
        let text = "(;FF[4]GM[1]SZ[9]C[((((]LB[aa:(] ;B[aa])";
        let game = parse(text).expect("parentheses in comments and labels are text");
        assert_eq!(game.moves, vec![Move::Play(p(0, 0))]);
    }

    #[test]
    fn deeply_nested_tree_is_rejected_without_stack_overflow() {
        let text = format!("{}{}", "(;B[aa]".repeat(3000), ")".repeat(3000));
        let err = parse(&text).expect_err("nesting must be rejected");
        assert!(matches!(err, ImportError::Syntax(_)));
        let message = err.to_string();
        assert!(
            message.contains("nesting") || message.contains("depth"),
            "unexpected message: {message}"
        );
        assert!(
            message.contains(&MAX_TREE_DEPTH.to_string()),
            "message should mention the limit: {message}"
        );
    }

    #[test]
    fn tree_nesting_within_limit_still_parses() {
        let mut text = String::from("(;FF[4]GM[1]SZ[9]");
        for _ in 0..100 {
            text.push_str(";C[deep]");
        }
        text.push(')');

        let game = parse(&text).expect("100 levels is within the limit");
        assert_eq!(game.config.size, 9);
        assert!(game.moves.is_empty());

        let tree = parse_tree(&text).expect("100 levels is within the limit");
        let mut depth = 0;
        let mut node = &tree.root;
        while let Some(child) = node.children.first() {
            depth += 1;
            node = child;
        }
        assert_eq!(depth, 100);
    }
}
