//! ratatui 渲染层：只消费 [`ViewModel`]，不改变任何状态。
//!
//! 布局：顶部黑方球员栏（2 行）→ 棋盘 + 侧栏 → 白方球员栏（2 行）→ 状态栏（3 行）。
//! 颜色只是增强，`●/○/x/o/·/✦` 与候选数字保证无色终端仍可分辨。

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Gauge, List, ListItem, Paragraph};
use weiqi_core::{Color as StoneColor, Point};

use crate::app_core::{
    AnalysisPanel, BoardView, CandidateView, DialogView, GaugeView, Language, PanelView,
    PlayerView, Sidebar, StatusBar, Theme, ViewModel, help_lines,
};

/// 每个交叉点在终端上占用的列数。
pub const CELL_WIDTH: u16 = 2;

/// 棋盘区域在左右两侧为行标预留的列数。
const ROW_LABEL_WIDTH: u16 = 3;

/// 低于该宽度时隐藏侧栏，保证棋盘完整。
const SIDEBAR_MIN_SCREEN_WIDTH: u16 = 80;

/// 完整布局的最小终端尺寸。
pub const MIN_SCREEN_WIDTH: u16 = 60;
pub const MIN_SCREEN_HEIGHT: u16 = 20;

/// 低于该高度时启用紧凑布局：单行球员栏 + 两行状态栏，保证 80×24 下
/// 19×19 棋盘仍能完整显示。
pub const COMPACT_HEIGHT: u16 = 28;

/// 普通侧栏宽度。
const SIDEBAR_WIDTH: u16 = 24;

/// 含分析面板时的侧栏宽度。
const ANALYSIS_SIDEBAR_WIDTH: u16 = 34;

/// 分析面板高度。
const ANALYSIS_HEIGHT: u16 = 9;

/// 教练面板高度。
const COACH_HEIGHT: u16 = 8;

/// 分数面板高度。
const SCORE_HEIGHT: u16 = 8;

/// 帮助浮层尺寸（按可用区域收缩）。
const HELP_WIDTH: u16 = 60;

/// 复盘时无光标，用一个越界点避免高亮任何交叉点。
const NO_CURSOR: Point = Point::new(u8::MAX, u8::MAX);

/// 胜率曲线的字符梯度。
const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// 一个交叉点的渲染信息。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoardCell {
    /// 基础字符：黑 `●`、白 `○`、死黑 `x`、死白 `o`、空 `·`、星位 `✦`。
    pub symbol: char,
    /// 棋子颜色；空点为 `None`。
    pub stone: Option<StoneColor>,
    /// 是否被标记为死子。
    pub dead: bool,
    /// 是否为末手。
    pub last_move: bool,
    /// 光标是否在此。
    pub cursor: bool,
    /// 候选序号（1 起）。
    pub candidate: Option<u8>,
    /// 手数。
    pub move_number: Option<usize>,
    /// 归属值（-1..=1）；`None` 表示没有归属数据。
    pub ownership: Option<f32>,
    /// 地域归属；空点上的 `b`/`w` 标记。
    pub territory: Option<StoneColor>,
}

/// 棋盘星位坐标（与 `weiqi-core` 保持一致）。
#[must_use]
pub fn star_points(size: u8) -> Vec<Point> {
    let coords: &[u8] = match size {
        9 => &[2, 4, 6],
        13 => &[3, 6, 9],
        19 => &[3, 9, 15],
        _ => return Vec::new(),
    };
    let mut points = Vec::with_capacity(coords.len() * coords.len());
    for &y in coords {
        for &x in coords {
            points.push(Point::new(x, y));
        }
    }
    points
}

/// 按行生成棋盘的渲染单元（无死子、候选与手数叠加）。
#[must_use]
pub fn board_cells(
    size: u8,
    stones: &[(Point, StoneColor)],
    cursor: Point,
    last_move: Option<Point>,
) -> Vec<Vec<BoardCell>> {
    board_cells_full(
        size,
        stones,
        cursor,
        last_move,
        &[],
        &[],
        &[],
        false,
        &[],
        &[],
    )
}

/// 按行生成棋盘的渲染单元，支持死子、候选、手数、归属与地域叠加。
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn board_cells_full(
    size: u8,
    stones: &[(Point, StoneColor)],
    cursor: Point,
    last_move: Option<Point>,
    dead: &[Point],
    candidates: &[CandidateView],
    move_numbers: &[(Point, usize)],
    show_move_numbers: bool,
    ownership: &[f32],
    territory: &[(Point, StoneColor)],
) -> Vec<Vec<BoardCell>> {
    let stars = star_points(size);
    let has_ownership = ownership.len() == usize::from(size) * usize::from(size);
    (0..size)
        .map(|y| {
            (0..size)
                .map(|x| {
                    let point = Point::new(x, y);
                    let stone = stones
                        .iter()
                        .find(|(stone_point, _)| *stone_point == point)
                        .map(|(_, color)| *color);
                    let is_dead = dead.contains(&point);
                    let territory_color = territory
                        .iter()
                        .find(|(territory_point, _)| *territory_point == point)
                        .map(|(_, color)| *color);
                    let symbol = match stone {
                        Some(StoneColor::Black) if is_dead => 'x',
                        Some(StoneColor::White) if is_dead => 'o',
                        Some(StoneColor::Black) => '●',
                        Some(StoneColor::White) => '○',
                        None if territory_color == Some(StoneColor::Black) => 'b',
                        None if territory_color == Some(StoneColor::White) => 'w',
                        None if stars.contains(&point) => '✦',
                        None => '·',
                    };
                    BoardCell {
                        symbol,
                        stone,
                        dead: is_dead,
                        last_move: last_move == Some(point),
                        cursor: cursor == point,
                        candidate: candidates
                            .iter()
                            .find(|candidate| candidate.point == point)
                            .map(|candidate| candidate.rank),
                        move_number: if show_move_numbers {
                            move_numbers
                                .iter()
                                .rev()
                                .find(|(move_point, _)| *move_point == point)
                                .map(|(_, number)| *number)
                        } else {
                            None
                        },
                        ownership: if has_ownership {
                            Some(ownership[usize::from(y) * usize::from(size) + usize::from(x)])
                        } else {
                            None
                        },
                        territory: territory_color,
                    }
                })
                .collect()
        })
        .collect()
}

/// 按行生成棋盘的纯文本表示（每个交叉点 2 列），供无终端测试断言。
#[cfg(test)]
#[must_use]
pub fn board_lines(
    size: u8,
    stones: &[(Point, StoneColor)],
    cursor: Point,
    last_move: Option<Point>,
) -> Vec<String> {
    board_cells(size, stones, cursor, last_move)
        .into_iter()
        .map(|row| {
            let mut line = String::with_capacity(usize::from(size) * usize::from(CELL_WIDTH));
            for cell in row {
                line.push(cell.symbol);
                line.push(' ');
            }
            line
        })
        .collect()
}

/// 渲染整个界面；所有内容都来自 `view`。
pub fn render(frame: &mut Frame, view: &ViewModel) {
    let area = frame.area();
    if area.width < MIN_SCREEN_WIDTH || area.height < MIN_SCREEN_HEIGHT {
        draw_too_small(frame, area, view.lang);
        return;
    }

    let (compact, rows) = layout_rows(area, view);
    if let Some(player) = &view.black {
        draw_player_bar(frame, rows[0], player, compact, view.lang);
    }
    let (has_sidebar, has_wide_panel) = sidebar_flags(view);
    let (board_area, sidebar_area) = split_main(rows[1], has_sidebar, has_wide_panel);
    draw_board_area(frame, board_area, &view.board, view.theme);
    if let Some(panel_area) = sidebar_area {
        draw_sidebar(frame, panel_area, view);
    } else if let Some(scoring) = &view.scoring {
        draw_panel_overlay(frame, rows[1], scoring);
    }
    if let Some(player) = &view.white {
        draw_player_bar(frame, rows[2], player, compact, view.lang);
    }
    if rows[3].height > 0 {
        if let Some(gauge) = &view.gauge {
            draw_gauge(frame, rows[3], gauge);
        }
    }
    draw_status(frame, rows[4], &view.status, compact);

    if let Some(result) = &view.result {
        draw_panel_overlay(frame, area, result);
    }
    if let Some(dialog) = &view.dialog {
        draw_dialog(frame, area, dialog);
    }
    if view.help {
        draw_help(frame, view.lang);
    }
}

/// 纵向分区与紧凑标志；渲染与鼠标命中共用同一套布局。
fn layout_rows(area: Rect, view: &ViewModel) -> (bool, std::rc::Rc<[Rect]>) {
    let compact = area.height < COMPACT_HEIGHT;
    let player_height = if compact { 1 } else { 2 };
    let top_height = if view.black.is_some() {
        player_height
    } else {
        0
    };
    let bottom_height = if view.white.is_some() {
        player_height
    } else {
        0
    };
    let gauge_height = if view.black.is_none() && view.gauge.is_some() {
        1
    } else {
        0
    };
    let rows = Layout::vertical([
        Constraint::Length(top_height),
        Constraint::Min(0),
        Constraint::Length(bottom_height),
        Constraint::Length(gauge_height),
        Constraint::Length(if compact { 2 } else { 3 }),
    ])
    .split(area);
    (compact, rows)
}

/// 是否显示侧栏，以及侧栏是否使用加宽的分析版式。
fn sidebar_flags(view: &ViewModel) -> (bool, bool) {
    let has_sidebar = view.sidebar.is_some()
        || view.analysis.is_some()
        || view.coach.is_some()
        || view.score.is_some();
    let has_wide_panel = view.analysis.is_some() || view.coach.is_some();
    (has_sidebar, has_wide_panel)
}

/// 终端过小提示：跳过棋盘，避免半截界面。
fn draw_too_small(frame: &mut Frame, area: Rect, lang: Language) {
    let text = match lang {
        Language::Zh => format!(
            "终端太小（最小 {}x{}）",
            MIN_SCREEN_WIDTH, MIN_SCREEN_HEIGHT
        ),
        Language::En => format!(
            "terminal too small (min {}x{})",
            MIN_SCREEN_WIDTH, MIN_SCREEN_HEIGHT
        ),
    };
    let rect = centered(
        area,
        u16::try_from(text.chars().count()).unwrap_or(area.width),
        1,
    );
    frame.render_widget(
        Paragraph::new(Line::styled(
            text,
            Style::default().add_modifier(Modifier::BOLD),
        )),
        rect,
    );
}

/// 主区按终端宽度决定是否附加侧栏。
fn split_main(area: Rect, has_sidebar: bool, has_analysis: bool) -> (Rect, Option<Rect>) {
    if area.width >= SIDEBAR_MIN_SCREEN_WIDTH && has_sidebar {
        let width = if has_analysis {
            ANALYSIS_SIDEBAR_WIDTH
        } else {
            SIDEBAR_WIDTH
        };
        let columns =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(width)]).split(area);
        (columns[0], Some(columns[1]))
    } else {
        (area, None)
    }
}

fn draw_sidebar(frame: &mut Frame, area: Rect, view: &ViewModel) {
    let has_moves = view.sidebar.is_some();
    let has_analysis = view.analysis.is_some();
    let has_coach = view.coach.is_some();
    let has_score = view.score.is_some() || view.scoring.is_some();
    if !has_moves && !has_analysis && !has_coach && !has_score {
        return;
    }
    let mut constraints = Vec::new();
    if has_moves {
        constraints.push(Constraint::Min(3));
    }
    if has_analysis {
        constraints.push(Constraint::Length(ANALYSIS_HEIGHT));
    }
    if has_coach {
        constraints.push(Constraint::Length(COACH_HEIGHT));
    }
    if has_score {
        constraints.push(Constraint::Length(SCORE_HEIGHT));
    }
    let chunks = Layout::vertical(constraints).split(area);
    let mut index = 0;
    if let Some(sidebar) = &view.sidebar {
        draw_moves(frame, chunks[index], sidebar);
        index += 1;
    }
    if let Some(analysis) = &view.analysis {
        draw_analysis(frame, chunks[index], analysis, view.lang);
        index += 1;
    }
    if let Some(coach) = &view.coach {
        draw_panel(frame, chunks[index], coach);
        index += 1;
    }
    if let Some(panel) = view.scoring.as_ref().or(view.score.as_ref()) {
        draw_panel(frame, chunks[index], panel);
    }
}

fn draw_board_area(frame: &mut Frame, area: Rect, board: &BoardView, theme: Theme) {
    let (rect, coordinates) = board_frame(area, board.size, board.coordinates);
    let cursor = board.cursor.unwrap_or(NO_CURSOR);
    frame.render_widget(
        Paragraph::new(board_text_themed(
            board.size,
            &board.stones,
            cursor,
            board.last_move,
            coordinates,
            &board.dead,
            &board.candidates,
            &board.move_numbers,
            board.show_move_numbers,
            &board.ownership,
            &board.territory,
            theme,
        )),
        rect,
    );
}

/// 棋盘外框与最终坐标状态；可用高度不足时自动关闭坐标。
fn board_frame(area: Rect, size: u8, coordinates: bool) -> (Rect, bool) {
    let mut coordinates = coordinates;
    let mut height = u16::from(size) + if coordinates { 2 } else { 0 };
    if height > area.height {
        coordinates = false;
        height = u16::from(size);
    }
    let label_width = if coordinates { ROW_LABEL_WIDTH * 2 } else { 0 };
    let width = u16::from(size) * CELL_WIDTH + label_width;
    (centered(area, width, height), coordinates)
}

/// 把屏幕坐标映射为棋盘交叉点；点击在棋盘之外时返回 `None`。
///
/// 与 [`render`] 使用完全相同的纵向分区与棋盘居中逻辑，因此终端尺寸变化后
/// 命中结果仍然一致。
#[must_use]
pub fn board_hit_test(area: Rect, view: &ViewModel, column: u16, row: u16) -> Option<Point> {
    if area.width < MIN_SCREEN_WIDTH || area.height < MIN_SCREEN_HEIGHT {
        return None;
    }
    let (_, rows) = layout_rows(area, view);
    let (has_sidebar, has_wide_panel) = sidebar_flags(view);
    let (board_area, _) = split_main(rows[1], has_sidebar, has_wide_panel);
    let (rect, coordinates) = board_frame(board_area, view.board.size, view.board.coordinates);
    let left = rect.x + if coordinates { ROW_LABEL_WIDTH } else { 0 };
    let top = rect.y + u16::from(coordinates);
    if column < left || row < top {
        return None;
    }
    let x = (column - left) / CELL_WIDTH;
    let row_index = row - top;
    let size = u16::from(view.board.size);
    if x >= size || row_index >= size {
        return None;
    }
    Some(Point::new(
        u8::try_from(x).ok()?,
        u8::try_from(size - 1 - row_index).ok()?,
    ))
}

/// 棋盘文本：`coordinates` 为真时四周带坐标，否则只画交叉点。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn board_text(
    size: u8,
    stones: &[(Point, StoneColor)],
    cursor: Point,
    last_move: Option<Point>,
    coordinates: bool,
    dead: &[Point],
    candidates: &[CandidateView],
    move_numbers: &[(Point, usize)],
    show_move_numbers: bool,
    ownership: &[f32],
    territory: &[(Point, StoneColor)],
) -> Text<'static> {
    board_text_themed(
        size,
        stones,
        cursor,
        last_move,
        coordinates,
        dead,
        candidates,
        move_numbers,
        show_move_numbers,
        ownership,
        territory,
        Theme::Default,
    )
}

/// 按主题渲染棋盘文本；无色主题只保留符号与修饰符。
#[allow(clippy::too_many_arguments)]
fn board_text_themed(
    size: u8,
    stones: &[(Point, StoneColor)],
    cursor: Point,
    last_move: Option<Point>,
    coordinates: bool,
    dead: &[Point],
    candidates: &[CandidateView],
    move_numbers: &[(Point, usize)],
    show_move_numbers: bool,
    ownership: &[f32],
    territory: &[(Point, StoneColor)],
    theme: Theme,
) -> Text<'static> {
    let extra = usize::from(coordinates) * 2;
    let mut lines = Vec::with_capacity(usize::from(size) + extra);
    if coordinates {
        lines.push(column_labels_line(size));
    }
    for (y, cells) in board_cells_full(
        size,
        stones,
        cursor,
        last_move,
        dead,
        candidates,
        move_numbers,
        show_move_numbers,
        ownership,
        territory,
    )
    .into_iter()
    .enumerate()
    {
        let label = row_label(usize::from(size) - y);
        let mut spans = Vec::with_capacity(usize::from(size) + extra);
        if coordinates {
            spans.push(Span::raw(label.clone()));
        }
        for cell in cells {
            spans.push(cell_span_themed(cell, theme));
        }
        if coordinates {
            spans.push(Span::raw(label));
        }
        lines.push(Line::from(spans));
    }
    if coordinates {
        lines.push(column_labels_line(size));
    }
    Text::from(lines)
}

/// 单个交叉点固定占 2 列，避免叠加标记破坏棋盘对齐。
#[cfg(test)]
fn cell_span(cell: BoardCell) -> Span<'static> {
    cell_span_themed(cell, Theme::Default)
}

/// 按主题渲染单个交叉点；无色主题不设置前景/背景色。
fn cell_span_themed(cell: BoardCell, theme: Theme) -> Span<'static> {
    let (mut text, mut style) = if let Some(number) = cell.move_number {
        let style = if theme == Theme::NoColor {
            Style::default()
        } else {
            Style::default().fg(stone_color(theme, cell.stone))
        };
        (
            format!("{:>2}", if number > 99 { number % 100 } else { number }),
            style,
        )
    } else if let Some(rank) = cell.candidate {
        let style = if theme == Theme::NoColor {
            Style::default().add_modifier(Modifier::BOLD)
        } else if cell.stone.is_some() {
            Style::default()
                .fg(Color::Black)
                .bg(candidate_color(theme, rank))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(candidate_color(theme, rank))
                .add_modifier(Modifier::BOLD)
        };
        (format!("{rank} "), style)
    } else {
        (format!("{} ", cell.symbol), base_style(theme, cell))
    };
    if cell.dead && cell.move_number.is_none() {
        style = style.add_modifier(Modifier::DIM);
    }
    if cell.last_move {
        style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    if cell.cursor {
        style = style.add_modifier(Modifier::REVERSED);
    }
    if theme != Theme::NoColor {
        // 归属热图：黑方优势偏红、白方优势偏绿；无色终端仍靠 b/w 符号区分。
        if let Some(value) = cell.ownership {
            if value >= 0.2 {
                style = style.bg(Color::Indexed(52));
            } else if value <= -0.2 {
                style = style.bg(Color::Indexed(22));
            }
        }
        if let Some(color) = cell.territory {
            style = style.fg(match color {
                StoneColor::Black => Color::LightRed,
                StoneColor::White => Color::LightGreen,
            });
        }
    }
    // 极端情况下 `{:>2}` 已是 2 列；其余分支均为「字符 + 空格」。
    if text.chars().count() < 2 {
        text.push(' ');
    }
    Span::styled(text, style)
}

fn base_style(theme: Theme, cell: BoardCell) -> Style {
    if theme == Theme::NoColor {
        return Style::default();
    }
    match cell.stone {
        Some(color) => Style::default().fg(stone_color(theme, Some(color))),
        None => Style::default().fg(Color::DarkGray),
    }
}

fn stone_color(theme: Theme, color: Option<StoneColor>) -> Color {
    match theme {
        Theme::NoColor => Color::Reset,
        Theme::HighContrast => match color {
            Some(StoneColor::Black) => Color::LightYellow,
            Some(StoneColor::White) => Color::White,
            None => Color::Blue,
        },
        Theme::Default => match color {
            Some(StoneColor::Black) => Color::DarkGray,
            Some(StoneColor::White) => Color::White,
            None => Color::DarkGray,
        },
    }
}

fn candidate_color(theme: Theme, rank: u8) -> Color {
    match theme {
        Theme::NoColor => Color::Reset,
        Theme::HighContrast => match rank {
            1 => Color::LightGreen,
            2 => Color::LightYellow,
            _ => Color::LightCyan,
        },
        Theme::Default => match rank {
            1 => Color::Green,
            2 => Color::Yellow,
            _ => Color::Cyan,
        },
    }
}

fn column_labels_line(size: u8) -> Line<'static> {
    let mut text = " ".repeat(usize::from(ROW_LABEL_WIDTH));
    for x in 0..size {
        text.push(crate::convert::column_label(x));
        text.push(' ');
    }
    text.push_str(&" ".repeat(usize::from(ROW_LABEL_WIDTH)));
    Line::from(text)
}

/// 行标：自下而上，顶部 `size`、底部 `1`，两端各占 3 列。
fn row_label(number: usize) -> String {
    format!("{number:>2} ")
}

/// 2 行球员栏：姓名/等级/执子 + 时钟、提子与行棋指示。
///
/// 紧凑布局下压成单行，为 19×19 棋盘腾出垂直空间。
fn draw_player_bar(
    frame: &mut Frame,
    area: Rect,
    player: &PlayerView,
    compact: bool,
    lang: Language,
) {
    if area.height == 0 {
        return;
    }
    let active = player.active;
    let marker = if active { "▶" } else { " " };
    let stone = match player.color {
        StoneColor::Black => "●",
        StoneColor::White => "○",
    };
    let rank = player
        .rank
        .as_ref()
        .map(|rank| format!(" ({rank})"))
        .unwrap_or_default();
    let name_style = Style::default()
        .fg(if active { Color::Cyan } else { Color::Reset })
        .add_modifier(if active {
            Modifier::BOLD
        } else {
            Modifier::empty()
        });
    let captures = crate::i18n::t(lang, "提子", "captures");
    if compact {
        let line = format!(
            "{marker} {stone} {}{rank} · {} · {captures} {}",
            player.name, player.clock, player.captures
        );
        frame.render_widget(Paragraph::new(Line::styled(line, name_style)), area);
        return;
    }
    let detail = format!(
        "{} · {captures} {} · {}",
        player.clock, player.captures, player.name
    );
    let lines = vec![
        Line::styled(
            format!("{marker} {stone} {}{rank}", side_name(player.color, lang)),
            name_style,
        ),
        Line::styled(detail, Style::default().fg(Color::DarkGray)),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

fn side_name(color: StoneColor, lang: Language) -> &'static str {
    crate::i18n::color(lang, color)
}

fn draw_moves(frame: &mut Frame, area: Rect, sidebar: &Sidebar) {
    let items = sidebar
        .items
        .iter()
        .map(|item| {
            let style = if item.highlight {
                Style::default()
                    .add_modifier(Modifier::BOLD)
                    .fg(Color::Cyan)
            } else {
                Style::default()
            };
            ListItem::new(Line::styled(item.text.clone(), style))
        })
        .collect::<Vec<_>>();
    let list = List::new(items).block(Block::bordered().title(sidebar.title.clone()));
    frame.render_widget(list, area);
}

fn draw_analysis(frame: &mut Frame, area: Rect, analysis: &AnalysisPanel, lang: Language) {
    let mut lines = analysis
        .lines
        .iter()
        .map(|line| Line::from(line.clone()))
        .collect::<Vec<_>>();
    // 启发分析没有胜率曲线：只画启发分走势，避免把固定 50% 当成胜率。
    if analysis.heuristic {
        if !analysis.score_curve.is_empty() {
            let label = crate::i18n::t(lang, "启发分", "heuristic");
            lines.push(Line::from(format!(
                "{label} {}",
                score_sparkline(&analysis.score_curve)
            )));
        }
    } else {
        let trend = crate::i18n::t(lang, "走势", "trend");
        let score = crate::i18n::t(lang, "目差", "score");
        lines.push(Line::from(format!(
            "{trend} {}",
            sparkline(&analysis.curve)
        )));
        if !analysis.score_curve.is_empty() {
            lines.push(Line::from(format!(
                "{score} {}",
                score_sparkline(&analysis.score_curve)
            )));
        }
    }
    let panel = Paragraph::new(lines).block(Block::bordered().title(analysis.title.clone()));
    frame.render_widget(panel, area);
}

fn draw_panel(frame: &mut Frame, area: Rect, panel: &PanelView) {
    let lines = panel
        .lines
        .iter()
        .map(|line| Line::from(line.clone()))
        .collect::<Vec<_>>();
    let widget = Paragraph::new(lines).block(Block::bordered().title(panel.title.clone()));
    frame.render_widget(widget, area);
}

/// 居中覆盖层：终局结果、计分提示等。
fn draw_panel_overlay(frame: &mut Frame, area: Rect, panel: &PanelView) {
    let width = panel
        .lines
        .iter()
        .map(|line| Line::from(line.as_str()).width())
        .max()
        .unwrap_or(20)
        .max(Line::from(panel.title.as_str()).width());
    let width = u16::try_from(width + 4).unwrap_or(area.width);
    let height = u16::try_from(panel.lines.len() + 2).unwrap_or(area.height);
    let rect = centered(area, width, height);
    frame.render_widget(Clear, rect);
    draw_panel(frame, rect, panel);
}

fn draw_dialog(frame: &mut Frame, area: Rect, dialog: &DialogView) {
    let width = dialog
        .lines
        .iter()
        .map(|line| Line::from(line.as_str()).width())
        .max()
        .unwrap_or(20)
        .max(Line::from(dialog.title.as_str()).width());
    let width = u16::try_from(width + 4).unwrap_or(area.width);
    let height = u16::try_from(dialog.lines.len() + 2).unwrap_or(area.height);
    let rect = centered(area, width, height);
    frame.render_widget(Clear, rect);
    let lines = dialog
        .lines
        .iter()
        .map(|line| Line::from(line.clone()))
        .collect::<Vec<_>>();
    let widget = Paragraph::new(lines).block(
        Block::bordered()
            .title(dialog.title.clone())
            .border_style(Style::default().fg(Color::Yellow)),
    );
    frame.render_widget(widget, rect);
}

/// 把胜率序列画成一行方块字符；空序列显示 `--`。
fn sparkline(curve: &[f32]) -> String {
    if curve.is_empty() {
        return String::from("--");
    }
    curve
        .iter()
        .map(|value| {
            let index = (value.clamp(0.0, 1.0) * 7.0).round() as usize;
            SPARK_CHARS[index.min(SPARK_CHARS.len() - 1)]
        })
        .collect()
}

/// 把目差序列（黑方视角，约 -20..20）画成一行方块字符；空序列显示 `--`。
fn score_sparkline(curve: &[f32]) -> String {
    if curve.is_empty() {
        return String::from("--");
    }
    curve
        .iter()
        .map(|value| {
            let normalized = ((value / 20.0) + 0.5).clamp(0.0, 1.0);
            let index = (normalized * 7.0).round() as usize;
            SPARK_CHARS[index.min(SPARK_CHARS.len() - 1)]
        })
        .collect()
}

/// 状态栏；紧凑布局保留状态行与最新反馈（按键提示用 `?` 查看），共两行。
fn draw_status(frame: &mut Frame, area: Rect, status: &StatusBar, compact: bool) {
    let lines = if compact {
        vec![
            Line::from(status.lines[0].clone()),
            Line::from(status.lines[2].clone()),
        ]
    } else {
        status
            .lines
            .iter()
            .map(|line| Line::from(line.clone()))
            .collect()
    };
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_gauge(frame: &mut Frame, area: Rect, gauge: &GaugeView) {
    let gauge = Gauge::default()
        .ratio(gauge.ratio)
        .label(Span::raw(gauge.label.clone()));
    frame.render_widget(gauge, area);
}

/// 帮助浮层：文案来自 [`help_lines`]，默认中文。
fn draw_help(frame: &mut Frame, lang: Language) {
    let lines = help_lines(lang);
    let height = u16::try_from(lines.len() + 2).unwrap_or(frame.area().height);
    let rect = centered(frame.area(), HELP_WIDTH, height);
    frame.render_widget(Clear, rect);
    let lines = lines
        .iter()
        .map(|line| Line::from(*line))
        .collect::<Vec<_>>();
    let title = match lang {
        Language::Zh => " 帮助 ",
        Language::En => " Help ",
    };
    let help = Paragraph::new(lines).block(Block::bordered().title(title));
    frame.render_widget(help, rect);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use weiqi_core::{GameConfig, TimeControl};
    use weiqi_engine::{Analysis, Candidate};

    use crate::app_core::{
        App, Effect, EngineEvent, EngineResponse, Event, Key, PanelView, PlayerView, ViewModel,
    };
    use crate::app_local::LocalApp;
    use crate::app_review::ReviewApp;

    use super::*;

    const SAMPLE_SGF: &str = "(;FF[4]GM[1]SZ[9]KM[7.5];B[ee];W[ef];B[de];W[dd];B[cc])";

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn draw<F>(width: u16, height: u16, render_fn: F) -> String
    where
        F: FnOnce(&mut Frame),
    {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal.draw(render_fn).expect("draw");
        buffer_text(&terminal)
    }

    fn play(app: &mut LocalApp, key: Key) {
        app.update(Event::Key(key));
    }

    fn sample_view() -> ViewModel {
        ViewModel {
            board: BoardView {
                size: 9,
                stones: vec![
                    (Point::new(0, 0), StoneColor::Black),
                    (Point::new(1, 0), StoneColor::White),
                    (Point::new(2, 0), StoneColor::Black),
                ],
                cursor: Some(Point::new(4, 4)),
                last_move: Some(Point::new(2, 0)),
                coordinates: true,
                dead: vec![Point::new(2, 0)],
                candidates: vec![CandidateView {
                    point: Point::new(4, 4),
                    rank: 1,
                    winrate: Some(0.6),
                    score_lead: Some(2.0),
                    pv_points: Vec::new(),
                }],
                move_numbers: vec![(Point::new(0, 0), 1), (Point::new(1, 0), 2)],
                marks: Vec::new(),
                show_move_numbers: false,
                ownership: Vec::new(),
                territory: Vec::new(),
            },
            sidebar: Some(Sidebar {
                title: String::from(" Moves "),
                items: vec![crate::app_core::SidebarItem {
                    text: String::from("1. A9"),
                    highlight: true,
                }],
            }),
            move_list: None,
            gauge: None,
            status: StatusBar {
                lines: [
                    String::from("line one"),
                    String::from("line two"),
                    String::from("line three"),
                ],
            },
            analysis: None,
            coach: None,
            help: false,
            black: Some(PlayerView {
                name: String::from("Black"),
                color: StoneColor::Black,
                rank: None,
                clock: String::from("00:30"),
                clock_seconds: Some(30),
                clock_percent: Some(100),
                clock_low: true,
                in_byoyomi: false,
                captures: 2,
                active: true,
            }),
            white: Some(PlayerView {
                name: String::from("White"),
                color: StoneColor::White,
                rank: None,
                clock: String::from("00:20"),
                clock_seconds: Some(20),
                clock_percent: Some(67),
                clock_low: true,
                in_byoyomi: false,
                captures: 1,
                active: false,
            }),
            score: Some(PanelView {
                title: String::from(" Score "),
                lines: vec![String::from("B 4.0 : W 3.0")],
            }),
            result: None,
            dialog: None,
            scoring: None,
            lang: Language::En,
            theme: Theme::Default,
        }
    }

    #[test]
    fn board_hit_test_maps_screen_cells_to_points() {
        let view = sample_view();
        let area = Rect::new(0, 0, 100, 40);
        let (_, rows) = layout_rows(area, &view);
        let (has_sidebar, has_wide) = sidebar_flags(&view);
        let (board_area, _) = split_main(rows[1], has_sidebar, has_wide);
        let (rect, coordinates) = board_frame(board_area, view.board.size, view.board.coordinates);
        assert!(coordinates, "sample view shows coordinates");
        let left = rect.x + ROW_LABEL_WIDTH;
        let top = rect.y + 1;

        // 左上角交叉点 (0, 8) 与右下角 (8, 0)。
        assert_eq!(
            board_hit_test(area, &view, left, top),
            Some(Point::new(0, 8))
        );
        assert_eq!(
            board_hit_test(area, &view, left + 2 * 8, top + 8),
            Some(Point::new(8, 0))
        );
        // 同一交叉点的第二个字符列仍然命中该点。
        assert_eq!(
            board_hit_test(area, &view, left + 1, top),
            Some(Point::new(0, 8))
        );
        // 行标列、棋盘右侧与底部之外都不命中。
        assert_eq!(board_hit_test(area, &view, rect.x, top), None);
        assert_eq!(board_hit_test(area, &view, left + 2 * 9, top), None);
        assert_eq!(board_hit_test(area, &view, left, top + 9), None);
        // 终端过小时不命中，避免与“too small”提示错位。
        assert_eq!(board_hit_test(Rect::new(0, 0, 40, 10), &view, 0, 0), None);
    }

    #[test]
    fn board_hit_test_without_coordinates_starts_at_corner() {
        let mut view = sample_view();
        view.board.coordinates = false;
        let area = Rect::new(0, 0, 100, 40);
        let (_, rows) = layout_rows(area, &view);
        let (has_sidebar, has_wide) = sidebar_flags(&view);
        let (board_area, _) = split_main(rows[1], has_sidebar, has_wide);
        let (rect, coordinates) = board_frame(board_area, view.board.size, false);
        assert!(!coordinates);
        assert_eq!(
            board_hit_test(area, &view, rect.x, rect.y),
            Some(Point::new(0, 8))
        );
        assert_eq!(
            board_hit_test(area, &view, rect.x + 2 * 8, rect.y + 8),
            Some(Point::new(8, 0))
        );
    }

    #[test]
    fn board_lines_match_size_and_symbols() {
        let stones = [
            (Point::new(0, 0), StoneColor::Black),
            (Point::new(1, 0), StoneColor::White),
        ];
        for size in [9_u8, 13, 19] {
            let lines = board_lines(size, &stones, Point::new(2, 2), Some(Point::new(1, 0)));
            assert_eq!(lines.len(), usize::from(size));
            assert!(
                lines
                    .iter()
                    .all(|line| line.chars().count() == usize::from(size) * 2)
            );
        }

        let lines = board_lines(9, &stones, Point::new(2, 2), Some(Point::new(1, 0)));
        assert!(lines[0].contains('●'));
        assert!(lines[0].contains('○'));
        assert!(lines.iter().any(|line| line.contains('·')));
        assert!(lines.iter().any(|line| line.contains('✦')));
    }

    #[test]
    fn board_cells_mark_dead_and_candidates_without_color() {
        let stones = [
            (Point::new(0, 0), StoneColor::Black),
            (Point::new(1, 0), StoneColor::White),
        ];
        let candidates = [CandidateView {
            point: Point::new(2, 2),
            rank: 2,
            winrate: None,
            score_lead: None,
            pv_points: Vec::new(),
        }];
        let cells = board_cells_full(
            9,
            &stones,
            Point::new(4, 4),
            None,
            &[Point::new(0, 0), Point::new(1, 0)],
            &candidates,
            &[],
            false,
            &[],
            &[],
        );
        assert_eq!(cells[0][0].symbol, 'x');
        assert_eq!(cells[0][1].symbol, 'o');
        assert_eq!(cells[2][2].candidate, Some(2));
        // 候选数字与死子符号都不依赖颜色即可区分。
        assert_eq!(cell_span(cells[2][2]).content.as_ref(), "2 ");
        assert_eq!(cell_span(cells[0][0]).content.as_ref(), "x ");
    }

    #[test]
    fn no_color_theme_keeps_stones_dead_and_candidates_distinct() {
        let stones = [
            (Point::new(0, 0), StoneColor::Black),
            (Point::new(1, 0), StoneColor::White),
        ];
        let candidates = [CandidateView {
            point: Point::new(2, 2),
            rank: 2,
            winrate: None,
            score_lead: None,
            pv_points: Vec::new(),
        }];
        let cells = board_cells_full(
            9,
            &stones,
            Point::new(4, 4),
            None,
            &[Point::new(0, 0), Point::new(1, 0)],
            &candidates,
            &[],
            false,
            &[],
            &[],
        );
        let dead = cell_span_themed(cells[0][0], Theme::NoColor);
        assert_eq!(dead.content.as_ref(), "x ");
        assert_eq!(dead.style.fg, None);
        assert_eq!(dead.style.bg, None);
        let white = cell_span_themed(cells[0][1], Theme::NoColor);
        assert_eq!(white.content.as_ref(), "o ");
        let candidate = cell_span_themed(cells[2][2], Theme::NoColor);
        assert_eq!(candidate.content.as_ref(), "2 ");
        assert_eq!(candidate.style.fg, None);
        assert_eq!(candidate.style.bg, None);
        assert!(
            candidate.style.add_modifier.contains(Modifier::BOLD),
            "candidate rank must stay bold without color"
        );
    }

    #[test]
    fn high_contrast_theme_uses_distinct_colors() {
        assert_ne!(
            stone_color(Theme::HighContrast, Some(StoneColor::Black)),
            stone_color(Theme::Default, Some(StoneColor::Black))
        );
        assert_ne!(
            stone_color(Theme::HighContrast, Some(StoneColor::Black)),
            stone_color(Theme::HighContrast, Some(StoneColor::White))
        );
        assert_eq!(
            stone_color(Theme::NoColor, Some(StoneColor::Black)),
            Color::Reset
        );
        assert_ne!(
            candidate_color(Theme::HighContrast, 1),
            candidate_color(Theme::Default, 1)
        );
    }

    #[test]
    fn ownership_overlay_uses_symbol_and_background() {
        let mut ownership = vec![0.0f32; 81];
        ownership[0] = -0.8;
        ownership[80] = 0.8;
        let cells = board_cells_full(
            9,
            &[],
            Point::new(4, 4),
            None,
            &[],
            &[],
            &[],
            false,
            &ownership,
            &[
                (Point::new(0, 0), StoneColor::White),
                (Point::new(8, 8), StoneColor::Black),
            ],
        );
        // 无色终端靠 b/w 符号区分归属，颜色只是增强。
        assert_eq!(cells[0][0].symbol, 'w');
        assert_eq!(cells[8][8].symbol, 'b');
        let white = cell_span(cells[0][0]);
        assert_eq!(white.content.as_ref(), "w ");
        assert_eq!(white.style.bg, Some(Color::Indexed(22)));
        assert_eq!(cells[0][0].ownership, Some(-0.8));
        let black = cell_span(cells[8][8]);
        assert_eq!(black.style.bg, Some(Color::Indexed(52)));
    }

    #[test]
    fn board_text_respects_coordinate_toggle() {
        let cursor = Point::new(4, 4);
        let labeled = board_text(9, &[], cursor, None, true, &[], &[], &[], false, &[], &[]);
        let plain = board_text(9, &[], cursor, None, false, &[], &[], &[], false, &[], &[]);
        assert_eq!(labeled.lines.len(), 11);
        assert_eq!(plain.lines.len(), 9);
        assert_eq!(
            labeled.lines[0].width(),
            usize::from(9 * CELL_WIDTH + ROW_LABEL_WIDTH * 2)
        );
        assert_eq!(plain.lines[0].width(), usize::from(9 * CELL_WIDTH));
    }

    #[test]
    fn rendered_buffer_contains_stones_and_empties() {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        app.move_cursor(-4, -4);
        play(&mut app, Key::Enter);
        app.move_cursor(2, 0);
        play(&mut app, Key::Enter);
        app.move_cursor(0, 2);
        play(&mut app, Key::Enter);

        let view = app.view();
        let text = draw(60, 30, |frame| render(frame, &view));
        assert!(text.contains('●'));
        assert!(text.contains('○'));
        assert!(text.contains('·'));
    }

    #[test]
    fn wide_local_game_shows_players_coordinates_sidebar_and_score() {
        let mut app = LocalApp::with_time_control(
            GameConfig::with_komi(9, 7.5).expect("config"),
            TimeControl::byoyomi(Duration::from_secs(58), Duration::from_secs(30), 3),
        );
        app.set_language(Language::En);
        app.move_cursor(-4, -4);
        play(&mut app, Key::Enter);

        let view = app.view();
        let text = draw(100, 30, |frame| render(frame, &view));
        assert!(text.contains('A'), "column label A missing:\n{text}");
        assert!(text.contains('1'), "row label 1 missing");
        assert!(text.contains("Moves"), "sidebar missing");
        assert!(text.contains("00:"), "clock label missing");
        assert!(text.contains("Black"), "black player bar missing");
        assert!(text.contains("White"), "white player bar missing");
        assert!(text.contains("Score"), "score panel missing");
    }

    #[test]
    fn narrow_screen_hides_sidebar_but_keeps_full_board() {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        app.move_cursor(-4, -4);
        play(&mut app, Key::Enter);

        let view = app.view();
        let text = draw(60, 20, |frame| render(frame, &view));
        assert!(text.contains('A'), "column label A missing");
        assert!(text.contains('J'), "last column label J missing");
        assert!(!text.contains("Moves"), "sidebar must be hidden below 80");
    }

    #[test]
    fn too_small_terminal_shows_clear_message() {
        let view = sample_view();
        let text = draw(50, 19, |frame| render(frame, &view));
        assert!(text.contains("terminal too small"), "{text}");
        assert!(text.contains("60x20"), "{text}");
    }

    #[test]
    fn review_renders_moves_analysis_and_navigation_mode() {
        let mut app = ReviewApp::load(SAMPLE_SGF).expect("valid sgf");
        app.set_language(Language::En);
        let start = draw(100, 30, |frame| render(frame, &app.view()));
        assert!(!start.contains("Moves"), "no moves at move 0");
        assert!(start.contains("Analysis"), "analysis panel missing");
        assert!(start.contains("navigation mode"), "nav mode missing");

        app.to_end();
        let text = draw(100, 30, |frame| render(frame, &app.view()));
        assert!(text.contains("Moves"), "sidebar missing");
        assert!(text.contains("move 5/5"), "status line missing");
        assert!(!text.contains("Help"), "help overlay must stay hidden");
    }

    #[test]
    fn analysis_panel_renders_winrate_candidates_and_curve() {
        let mut app = ReviewApp::load(SAMPLE_SGF).expect("valid sgf");
        app.set_language(Language::En);
        app.enable_analysis();
        let effects = app.update(Event::Key(Key::Right));
        let request = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Engine(request) => Some(request),
                _ => None,
            })
            .expect("analysis request");
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(Analysis {
                winrate: 0.38,
                score_lead: 3.0,
                candidates: vec![Candidate {
                    point: Point::new(2, 2),
                    visits: 120,
                    winrate: 0.37,
                    score_lead: 2.0,
                    pv: vec![Point::new(3, 5), Point::new(4, 4)],
                }],
                ownership: Vec::new(),
            })),
        }));

        let text = draw(100, 30, |frame| render(frame, &app.view()));
        assert!(text.contains("winrate B 62.0%"), "{text}");
        // 候选胜率与根胜率统一为黑方视角：白方 37% = 黑方 63%。
        assert!(text.contains("top C7 63.0%"), "{text}");
        assert!(text.contains("trend"), "{text}");
        assert!(text.contains('▅'), "sparkline char missing: {text}");
    }

    #[test]
    fn analysis_panel_without_cache_still_renders_placeholders() {
        let mut app = ReviewApp::load(SAMPLE_SGF).expect("valid sgf");
        app.set_language(Language::En);
        app.enable_analysis();
        let text = draw(100, 30, |frame| render(frame, &app.view()));
        assert!(text.contains("winrate B --"));
        assert!(text.contains("loss --"));
        assert!(text.contains("top --"));
        assert!(text.contains("trend --"));
    }

    #[test]
    fn help_overlay_is_chinese_by_default_and_english_on_request() {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        assert!(!app.help_visible());

        app.toggle_help();
        assert!(app.help_visible());
        let shown = draw(100, 30, |frame| render(frame, &app.view()));
        assert!(shown.contains('帮'), "Chinese help title missing");
        assert!(shown.contains('提'), "hint help missing");
        assert!(shown.contains('悔'), "undo help missing");
        assert!(shown.contains('坐'), "coordinates help missing");
        assert!(shown.contains('计'), "scoring help missing");
        assert!(shown.contains('手'), "move-number help missing");

        let mut english = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        english.set_language(Language::En);
        english.toggle_help();
        let text = draw(100, 30, |frame| render(frame, &english.view()));
        assert!(text.contains("Help"), "English help title missing");
        assert!(text.contains("toggle move numbers"), "English keys missing");
        assert!(text.contains("dead stone"), "English scoring keys missing");

        app.toggle_help();
        assert!(!app.help_visible());
        let hidden = draw(100, 30, |frame| render(frame, &app.view()));
        assert!(!hidden.contains('帮'), "help overlay must be cleared");
    }

    #[test]
    fn local_hint_panel_renders_on_wide_and_narrow_screens() {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        app.set_language(Language::En);
        let effects = app.update(Event::Key(Key::Hint));
        let request = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Engine(request) => Some(request),
                _ => None,
            })
            .expect("hint request");
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(Analysis {
                winrate: 0.55,
                score_lead: 2.5,
                candidates: vec![Candidate {
                    point: Point::new(2, 2),
                    visits: 0,
                    winrate: 0.5,
                    score_lead: 9.0,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            })),
        }));

        let wide = draw(100, 30, |frame| render(frame, &app.view()));
        assert!(wide.contains("Hint"), "hint panel missing: {wide}");
        assert!(wide.contains("heur"), "heuristic label missing: {wide}");
        // 候选点在棋盘上以数字 1 标出。
        assert!(wide.contains("1 "), "candidate marker missing: {wide}");

        let narrow = draw(60, 20, |frame| render(frame, &app.view()));
        assert!(narrow.contains('A'), "board must stay visible: {narrow}");
        assert!(!narrow.contains("Hint"), "sidebar hidden when narrow");
    }

    #[test]
    fn move_numbers_toggle_renders_numbers_instead_of_stones() {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        app.move_cursor(-4, -4);
        play(&mut app, Key::Enter);
        app.move_cursor(1, 0);
        play(&mut app, Key::Enter);

        let before = draw(80, 24, |frame| render(frame, &app.view()));
        assert!(before.contains('●'));

        play(&mut app, Key::ToggleMoveNumbers);
        assert!(app.view().board.show_move_numbers);
        let after = draw(80, 24, |frame| render(frame, &app.view()));
        // 棋盘上的棋子已被手数替换；球员栏仍使用 ●/○。
        assert!(after.contains(" 1"), "move number 1 missing: {after}");
        assert!(after.contains(" 2"), "move number 2 missing: {after}");
    }

    #[test]
    fn coach_panel_and_practice_message_render() {
        let mut app = ReviewApp::load(SAMPLE_SGF).expect("valid sgf");
        app.set_language(Language::En);
        app.enable_analysis();
        app.store_analysis(
            0,
            Analysis {
                winrate: 0.7,
                score_lead: 2.0,
                candidates: vec![Candidate {
                    point: Point::new(2, 2),
                    visits: 80,
                    winrate: 0.7,
                    score_lead: 2.0,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            },
        );
        app.store_analysis(
            1,
            Analysis {
                winrate: 0.6,
                score_lead: 1.0,
                candidates: Vec::new(),
                ownership: Vec::new(),
            },
        );
        app.update(Event::Key(Key::Coach));
        let text = draw(120, 40, |frame| render(frame, &app.view()));
        assert!(text.contains("Coach"), "coach panel missing: {text}");
        assert!(text.contains("accuracy"), "accuracy line missing: {text}");
        assert!(text.contains("blunder"), "error counts missing: {text}");

        app.update(Event::Key(Key::Practice));
        let text = draw(120, 40, |frame| render(frame, &app.view()));
        assert!(
            text.contains("practice"),
            "practice message missing: {text}"
        );
        assert!(text.contains("Coach"), "coach must stay visible: {text}");
    }

    #[test]
    fn empty_view_renders_without_sidebar() {
        let view = ViewModel {
            board: BoardView {
                size: 9,
                stones: Vec::new(),
                cursor: Some(Point::new(4, 4)),
                last_move: None,
                coordinates: true,
                dead: Vec::new(),
                candidates: Vec::new(),
                move_numbers: Vec::new(),
                marks: Vec::new(),
                show_move_numbers: false,
                ownership: Vec::new(),
                territory: Vec::new(),
            },
            sidebar: None,
            move_list: None,
            gauge: None,
            status: StatusBar {
                lines: [
                    String::from("line one"),
                    String::from("line two"),
                    String::from("line three"),
                ],
            },
            analysis: None,
            coach: None,
            help: false,
            black: None,
            white: None,
            score: None,
            result: None,
            dialog: None,
            scoring: None,
            lang: Language::Zh,
            theme: Theme::Default,
        };
        let text = draw(80, 24, |frame| render(frame, &view));
        assert!(text.contains("line one"));
        assert!(!text.contains("Moves"));
    }

    #[test]
    fn compact_80x24_keeps_full_19x19_board_visible() {
        let mut view = sample_view();
        view.board.size = 19;
        view.board.stones = Vec::new();
        view.board.cursor = Some(Point::new(9, 9));
        view.board.last_move = None;
        view.board.coordinates = true;
        view.board.dead = Vec::new();
        view.board.candidates = Vec::new();
        view.board.move_numbers = Vec::new();
        view.sidebar = None;
        view.analysis = None;
        view.coach = None;
        view.score = None;
        view.scoring = None;
        view.result = None;
        view.dialog = None;

        let text = draw(80, 24, |frame| render(frame, &view));
        assert!(!text.contains("terminal too small"), "{text}");
        let chars: Vec<char> = text.chars().collect();
        let board_rows = chars
            .chunks(80_usize)
            .filter(|row| {
                row.iter()
                    .filter(|symbol| matches!(symbol, '·' | '✦' | '●' | '○'))
                    .count()
                    >= 19
            })
            .count();
        assert_eq!(board_rows, 19, "19×19 棋盘必须完整显示:\n{text}");
    }

    #[test]
    fn full_120x40_layout_keeps_coordinates_and_sidebar() {
        let mut view = sample_view();
        view.board.size = 19;
        view.board.stones = Vec::new();
        view.board.cursor = Some(Point::new(9, 9));
        view.board.last_move = None;
        view.board.dead = Vec::new();
        view.board.candidates = Vec::new();
        view.board.move_numbers = Vec::new();

        let text = draw(120, 40, |frame| render(frame, &view));
        assert!(text.contains('A'), "column label missing:\n{text}");
        assert!(text.contains("19"), "row label 19 missing:\n{text}");
        assert!(text.contains('✦'), "star points missing:\n{text}");
        assert!(text.contains("Moves"), "sidebar missing:\n{text}");
        assert!(text.contains("Score"), "score panel missing:\n{text}");
    }

    #[test]
    fn compact_player_bars_and_status_fit_80x24() {
        let view = sample_view();
        let text = draw(80, 24, |frame| render(frame, &view));
        assert!(text.contains("Black"), "{text}");
        assert!(text.contains("White"), "{text}");
        assert!(text.contains("00:30"), "{text}");
        // 紧凑状态栏只保留状态行与反馈行，按键提示改为 `?` 查看。
        assert!(text.contains("line one"), "{text}");
        assert!(text.contains("line three"), "{text}");
        assert!(!text.contains("line two"), "{text}");
    }

    #[test]
    fn result_dialog_and_scoring_overlays_render() {
        let mut view = sample_view();
        view.result = Some(PanelView {
            title: String::from(" Result "),
            lines: vec![
                String::from("Black wins by score agreed"),
                String::from("B 12.0 : W 7.5"),
                String::from("n: new game · s: save SGF · q: quit"),
            ],
        });
        let text = draw(120, 40, |frame| render(frame, &view));
        assert!(text.contains("Result"));
        assert!(text.contains("Black wins"));
        assert!(text.contains("new game"));

        view.result = None;
        view.dialog = Some(DialogView {
            title: String::from(" Resign "),
            lines: vec![String::from("Resign this game?")],
        });
        let text = draw(120, 40, |frame| render(frame, &view));
        assert!(text.contains("Resign this game?"));

        view.dialog = None;
        view.scoring = Some(PanelView {
            title: String::from(" Scoring "),
            lines: vec![
                String::from("Japanese · komi 6.5"),
                String::from("dead B 2 · W 1"),
                String::from("arrows move · d dead"),
                String::from("enter: agree"),
                String::from("esc: resume"),
            ],
        });
        let text = draw(120, 40, |frame| render(frame, &view));
        assert!(text.contains("Scoring"));
        assert!(text.contains("dead B 2"));
        assert!(text.contains("esc"));
    }
}
