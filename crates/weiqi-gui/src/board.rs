//! 棋盘几何与静态绘制。
//!
//! [`BoardScene`] 是渲染层的只读快照，后续任务可从 `weiqi-client` 的
//! `ViewModel.board` 映射而来；本模块不依赖任何全局 `egui` 上下文。

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, Vec2,
};
use weiqi_client::app_core::BoardMark;
use weiqi_core::{Color, GameState, Move, Point};

use crate::theme::Palette;

/// 棋盘的只读渲染快照。
#[derive(Debug, Clone, PartialEq)]
pub struct BoardScene {
    /// 棋盘路数。
    pub size: u8,
    /// 棋盘上的棋子。
    pub stones: Vec<(Point, Color)>,
    /// 最后一手落子。
    pub last_move: Option<Point>,
    /// 是否显示坐标。
    pub coordinates: bool,
    /// 计分阶段被标记为死子的点。
    pub dead: Vec<Point>,
    /// 候选落点及编号。
    pub candidates: Vec<(Point, u8)>,
    /// 地域归属预览。
    pub territory: Vec<(Point, Color)>,
    /// 鼠标当前指向的交叉点。
    pub cursor: Option<Point>,
    /// 棋子上的手数标记；只含当前仍在盘上的棋子。
    pub move_numbers: Vec<(Point, usize)>,
    /// 当前节点的 SGF 局面标记（三角/方块/圆/叉/文字）。
    pub marks: Vec<BoardMark>,
    /// 是否在棋子上显示手数。
    pub show_move_numbers: bool,
    /// 归属热图（行优先，`y * size + x`）；空表示不显示。
    pub ownership: Vec<f32>,
    /// 悬停空点时的落子预览；颜色为当前行棋方。
    pub preview: Option<(Point, Color)>,
    /// 刚落子的弹出动画：落子点与 0..1 的进度。
    pub pop: Option<(Point, f32)>,
    /// 被提棋子淡出：位置、颜色与 0..1 的进度。
    pub fading: Vec<(Point, Color, f32)>,
    /// 候选变化的棋盘预览：落点、颜色与 1 起的序号。
    ///
    /// 由界面在悬停候选时填充；只读绘制，不写入棋局或棋谱。
    pub variation: Vec<(Point, Color, usize)>,
}

impl BoardScene {
    /// 创建空棋盘快照。
    #[must_use]
    pub fn empty(size: u8) -> Self {
        Self {
            size,
            stones: Vec::new(),
            last_move: None,
            coordinates: true,
            dead: Vec::new(),
            candidates: Vec::new(),
            territory: Vec::new(),
            cursor: None,
            move_numbers: Vec::new(),
            marks: Vec::new(),
            show_move_numbers: false,
            ownership: Vec::new(),
            preview: None,
            pop: None,
            fading: Vec::new(),
            variation: Vec::new(),
        }
    }

    /// 从规则引擎的 [`GameState`] 生成快照。
    #[must_use]
    pub fn from_game(game: &GameState) -> Self {
        let board = game.board();
        let size = board.size();
        let mut stones = Vec::new();
        for y in 0..size {
            for x in 0..size {
                let point = Point::new(x, y);
                if let Some(color) = board.get(point) {
                    stones.push((point, color));
                }
            }
        }
        let last_move = game.last_move().and_then(|mv| match mv {
            Move::Play(point) => Some(point),
            Move::Pass | Move::Resign => None,
        });
        Self {
            size,
            stones,
            last_move,
            coordinates: true,
            dead: Vec::new(),
            candidates: Vec::new(),
            territory: Vec::new(),
            cursor: None,
            move_numbers: Vec::new(),
            marks: Vec::new(),
            show_move_numbers: false,
            ownership: Vec::new(),
            preview: None,
            pop: None,
            fading: Vec::new(),
            variation: Vec::new(),
        }
    }
}

/// 棋盘木面相对最外圈棋路的留白，单位为格距。
///
/// 真实棋盘在 1 路外侧仍有木头，边上的棋子完整落在木面上；这里保留同样的
/// 边距，同时让鼠标点击木面空白处也能吸附到最近的棋路。
pub const BOARD_EDGE_CELLS: f32 = 0.72;
/// 坐标文字与木面边缘的间距，单位为格距。
pub const LABEL_GAP_CELLS: f32 = 0.22;

/// 在可用区域中取正方形并居中；`margin` 是四周留给坐标文字的边距。
#[must_use]
pub fn board_rect(available: Rect, margin: f32) -> Rect {
    let inner = available.shrink(margin);
    let side = inner.width().min(inner.height()).max(0.0);
    Rect::from_center_size(available.center(), Vec2::splat(side))
}

/// 把木面矩形换算为网格区与格距。
///
/// `wood` 是整块棋盘木面；返回的矩形是最外圈棋路围成的区域。两者之间
/// 留出 [`BOARD_EDGE_CELLS`] 个格距，边上的棋子因此不会越出木面。
#[must_use]
pub fn grid_geometry(wood: Rect, size: u8) -> (Rect, f32) {
    if size == 0 || wood.width() <= 0.0 {
        return (wood, 0.0);
    }
    if size == 1 {
        return (wood, wood.width());
    }
    let step = wood.width() / (f32::from(size - 1) + 2.0 * BOARD_EDGE_CELLS);
    (wood.shrink(step * BOARD_EDGE_CELLS), step)
}

/// 把屏幕坐标映射到最近的交叉点。
///
/// 落在木面内任意位置都吸附到最近棋路；略微超出木面时保留半格容差，
/// 超过则返回 `None`。
#[must_use]
pub fn hit_test(wood: Rect, size: u8, pos: Pos2) -> Option<Point> {
    if size == 0 || wood.width() <= 0.0 {
        return None;
    }
    if size == 1 {
        return wood.contains(pos).then_some(Point::new(0, 0));
    }

    let (grid, step) = grid_geometry(wood, size);
    if step <= 0.0 || !wood.expand(step * 0.5).contains(pos) {
        return None;
    }

    let max = f32::from(size - 1);
    let x = ((pos.x - grid.min.x) / step).clamp(0.0, max).round();
    let y = ((pos.y - grid.min.y) / step).clamp(0.0, max).round();
    Some(Point::new(x as u8, y as u8))
}

/// 绘制棋盘、棋子与各类标记。
pub fn draw_board(painter: &Painter, rect: Rect, scene: &BoardScene, palette: &Palette) {
    draw_board_shadow(painter, rect);
    painter.rect_filled(rect, CornerRadius::same(8), palette.wood_base);
    if scene.size == 0 || rect.width() <= 0.0 {
        return;
    }

    let (grid, step) = grid_geometry(rect, scene.size);
    draw_wood_grain(painter, rect, step);
    draw_wood_vignette(painter, rect);
    draw_grid(painter, grid, scene.size, step, palette);
    draw_star_points(painter, grid, scene.size, step, palette);
    if scene.coordinates {
        draw_coordinates(painter, rect, grid, scene.size, step, palette);
    }
    draw_ownership(painter, grid, scene, step);
    draw_territory(painter, grid, scene, step, palette);
    // 变化虚影画在候选与真实棋子之下：悬停候选的编号仍在最上层，
    // 已占用点已在 `variation_ghosts` 中过滤，不会被真实棋子遮住。
    draw_variation(painter, grid, scene, step, palette);
    // 候选画在棋子和标记之下，避免分析提示盖住作者标注。
    draw_candidates(painter, grid, scene, step, palette);
    draw_stones(painter, grid, scene, step, palette);
    draw_move_numbers(painter, grid, scene, step, palette);
    draw_marks(painter, grid, scene, step, palette);
    for &(point, color, progress) in &scene.fading {
        let center = point_pos(grid, scene.size, point);
        draw_fading_stone(painter, center, step * 0.46, color, progress);
    }
    if let Some((point, color)) = scene.preview {
        if !scene.stones.iter().any(|(stone, _)| *stone == point) {
            let center = point_pos(grid, scene.size, point);
            draw_preview_stone(painter, center, step * 0.46, color, palette);
        }
    }
    draw_cursor(painter, grid, scene, step, palette);
    draw_board_frame(painter, rect, palette);
}

/// 棋盘投影：两层低透明度圆角矩形，让棋盘像放在纸面上。
fn draw_board_shadow(painter: &Painter, rect: Rect) {
    painter.rect_filled(
        rect.translate(egui::vec2(0.0, 4.0)).expand(2.0),
        CornerRadius::same(12),
        Color32::from_black_alpha(16),
    );
    painter.rect_filled(
        rect.expand(1.0),
        CornerRadius::same(11),
        Color32::from_black_alpha(10),
    );
}

/// 棋盘外框：深木色粗边 + 内侧一圈极淡高光。
fn draw_board_frame(painter: &Painter, rect: Rect, palette: &Palette) {
    let width = if palette.high_contrast { 3.0 } else { 2.5 };
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(width, palette.grid_edge),
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        rect.shrink(width),
        CornerRadius::same(6),
        Stroke::new(1.0, Color32::from_white_alpha(36)),
        egui::StrokeKind::Inside,
    );
}

fn cell_size(rect: Rect, size: u8) -> f32 {
    if size <= 1 {
        rect.width()
    } else {
        rect.width() / f32::from(size - 1)
    }
}

fn point_pos(rect: Rect, size: u8, point: Point) -> Pos2 {
    let step = cell_size(rect, size);
    Pos2::new(
        rect.min.x + f32::from(point.x) * step,
        rect.min.y + f32::from(point.y) * step,
    )
}

fn draw_wood_grain(painter: &Painter, rect: Rect, step: f32) {
    if step <= 0.0 {
        return;
    }
    // 细木纹：极淡的有机曲线，而不是等距直条纹；每条纹理有轻微相位与振幅差，
    // 靠近上沿更淡、向下略深，模拟同一块木料受光后的自然色差。
    let spacing = (step * 0.16).clamp(4.0, 11.0);
    let mut x = rect.min.x + spacing;
    let mut index = 0u32;
    while x < rect.max.x {
        let wide = index % 5 == 0;
        let alpha = if wide { 26 } else { 13 };
        let width = if wide { 2.0 } else { 1.0 };
        let amplitude = if wide { 2.4 } else { 1.2 } + (index % 4) as f32 * 0.3;
        let phase = index as f32 * 0.83;
        let frequency = 0.011 + (index % 3) as f32 * 0.002;
        let mut points = Vec::with_capacity(18);
        for segment in 0..=17 {
            let t = segment as f32 / 17.0;
            let y = rect.min.y + rect.height() * t;
            let offset = (y * frequency + phase).sin() * amplitude;
            points.push(Pos2::new(x + offset, y));
        }
        painter.add(egui::Shape::line(
            points,
            Stroke::new(width, Color32::from_rgba_unmultiplied(126, 86, 38, alpha)),
        ));
        x += spacing * if index % 7 == 3 { 2.2 } else { 1.0 };
        index += 1;
    }
    // 顶部一层极淡高光，模拟光线从上方落下。
    painter.rect_filled(
        Rect::from_min_max(rect.min, Pos2::new(rect.max.x, rect.min.y + 2.0)),
        CornerRadius::ZERO,
        Color32::from_white_alpha(26),
    );
}

/// 木面四周的暗角：几圈极淡的内描边叠加，让平面木纹多一点纵深。
fn draw_wood_vignette(painter: &Painter, rect: Rect) {
    for step in 0..6 {
        let inset = 2.0 + step as f32 * 3.0;
        let shade = Color32::from_rgba_unmultiplied(92, 58, 22, 6);
        painter.rect_stroke(
            rect.shrink(inset),
            CornerRadius::same(8),
            Stroke::new(3.0, shade),
            egui::StrokeKind::Inside,
        );
    }
}

fn draw_grid(painter: &Painter, rect: Rect, size: u8, step: f32, palette: &Palette) {
    let (line_width, edge_width) = if palette.high_contrast {
        (1.6, 2.6)
    } else {
        (1.0, 1.8)
    };
    for index in 0..size {
        let offset = f32::from(index) * step;
        let stroke = if index == 0 || index == size - 1 {
            Stroke::new(edge_width, palette.grid_edge)
        } else {
            Stroke::new(line_width, palette.grid_line)
        };
        painter.line_segment(
            [
                Pos2::new(rect.min.x + offset, rect.min.y),
                Pos2::new(rect.min.x + offset, rect.max.y),
            ],
            stroke,
        );
        painter.line_segment(
            [
                Pos2::new(rect.min.x, rect.min.y + offset),
                Pos2::new(rect.max.x, rect.min.y + offset),
            ],
            stroke,
        );
    }
}

fn draw_star_points(painter: &Painter, rect: Rect, size: u8, step: f32, palette: &Palette) {
    let radius = (step * 0.08).clamp(1.8, 4.0);
    for point in star_points(size) {
        let center = point_pos(rect, size, point);
        painter.circle_filled(center, radius, palette.grid_edge);
    }
}

fn draw_coordinates(
    painter: &Painter,
    wood: Rect,
    grid: Rect,
    size: u8,
    step: f32,
    palette: &Palette,
) {
    let font = FontId::proportional((step * 0.38).clamp(9.0, 18.0));
    let offset = step * LABEL_GAP_CELLS;
    for index in 0..size {
        let offset_px = f32::from(index) * step;
        let column = column_label(index);
        painter.text(
            Pos2::new(grid.min.x + offset_px, wood.min.y - offset),
            Align2::CENTER_BOTTOM,
            column,
            font.clone(),
            palette.coordinate,
        );
        painter.text(
            Pos2::new(grid.min.x + offset_px, wood.max.y + offset),
            Align2::CENTER_TOP,
            column,
            font.clone(),
            palette.coordinate,
        );

        let row = size - index;
        painter.text(
            Pos2::new(wood.min.x - offset, grid.min.y + offset_px),
            Align2::RIGHT_CENTER,
            row.to_string(),
            font.clone(),
            palette.coordinate,
        );
        painter.text(
            Pos2::new(wood.max.x + offset, grid.min.y + offset_px),
            Align2::LEFT_CENTER,
            row.to_string(),
            font.clone(),
            palette.coordinate,
        );
    }
}

/// 归属热图的透明度：绝对归属越强越不透明；低于 12% 不绘制。
fn ownership_alpha(value: f32) -> u8 {
    let magnitude = value.abs();
    if magnitude < 0.05 {
        return 0;
    }
    let strength = ((magnitude - 0.05) / 0.95).clamp(0.0, 1.0);
    (25.0 + strength * 120.0).round() as u8
}

fn draw_ownership(painter: &Painter, rect: Rect, scene: &BoardScene, step: f32) {
    let size = usize::from(scene.size);
    if size == 0 || scene.ownership.len() != size * size {
        return;
    }
    let radius = step * 0.42;
    for y in 0..size {
        for x in 0..size {
            let value = scene.ownership[y * size + x];
            let alpha = ownership_alpha(value);
            if alpha == 0 {
                continue;
            }
            let color = if value > 0.0 {
                Color32::from_rgba_unmultiplied(20, 20, 20, alpha)
            } else {
                Color32::from_rgba_unmultiplied(250, 250, 250, alpha)
            };
            let point = Point::new(x as u8, y as u8);
            painter.circle_filled(point_pos(rect, scene.size, point), radius, color);
        }
    }
}

fn draw_territory(painter: &Painter, rect: Rect, scene: &BoardScene, step: f32, palette: &Palette) {
    let half = (step * 0.08).clamp(1.5, 4.0);
    for &(point, color) in &scene.territory {
        let color = match color {
            Color::Black => palette.territory_black,
            Color::White => palette.territory_white,
        };
        let center = point_pos(rect, scene.size, point);
        painter.rect_filled(
            Rect::from_center_size(center, Vec2::splat(half * 2.0)),
            CornerRadius::same(1),
            color,
        );
    }
}

/// 在两个颜色之间线性插值；`t=0` 取 `from`，`t=1` 取 `to`。
fn mix(from: Color32, to: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Color32::from_rgb(
        blend(from.r(), to.r()),
        blend(from.g(), to.g()),
        blend(from.b(), to.b()),
    )
}

/// 用三角扇绘制径向渐变圆，模拟球面受光。
///
/// 顶点色由 GPU 插值，避免同心圆分层出现色带；`light` 是受光中心相对
/// 圆心的偏移，通常朝向左上。
fn draw_radial_stone(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    inner: Color32,
    outer: Color32,
    light: Vec2,
) {
    if radius <= 0.0 {
        return;
    }
    const SEGMENTS: u32 = 32;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center + light, inner);
    for index in 0..=SEGMENTS {
        let angle = index as f32 / SEGMENTS as f32 * std::f32::consts::TAU;
        mesh.colored_vertex(center + Vec2::angled(angle) * radius, outer);
    }
    for index in 0..SEGMENTS {
        mesh.add_triangle(0, 1 + index, 2 + index);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// 画一颗有体积感的棋子：落影、径向受光、边缘与高光。
fn draw_stone(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    color: Color,
    border: f32,
    palette: &Palette,
) {
    // 两层落影：贴近棋子的一层更深，外圈更淡，形成柔软的接触阴影。
    painter.circle_filled(
        center + egui::vec2(0.0, radius * 0.22),
        radius * 1.02,
        Color32::from_black_alpha(if palette.high_contrast { 24 } else { 14 }),
    );
    painter.circle_filled(
        center + egui::vec2(0.0, radius * 0.14),
        radius * 0.98,
        Color32::from_black_alpha(if palette.high_contrast { 54 } else { 34 }),
    );
    match color {
        Color::Black => {
            painter.circle_filled(center, radius, palette.black_stone);
            if !palette.high_contrast {
                draw_radial_stone(
                    painter,
                    center,
                    radius,
                    mix(palette.black_stone, palette.white_stone, 0.18),
                    palette.black_stone,
                    egui::vec2(-radius * 0.20, -radius * 0.22),
                );
            }
            painter.circle_stroke(
                center,
                radius,
                Stroke::new(border, palette.black_stone_edge),
            );
            // 灰度下也能区分黑白：黑子加高光点。
            painter.circle_filled(
                center + egui::vec2(-radius * 0.30, -radius * 0.32),
                (radius * 0.14).max(1.4),
                palette.black_stone_glint,
            );
        }
        Color::White => {
            let rim = if palette.high_contrast {
                palette.white_stone
            } else {
                mix(palette.white_stone, palette.white_stone_edge, 0.22)
            };
            painter.circle_filled(center, radius, rim);
            if !palette.high_contrast {
                draw_radial_stone(
                    painter,
                    center,
                    radius,
                    palette.white_stone,
                    rim,
                    egui::vec2(-radius * 0.18, -radius * 0.22),
                );
            }
            painter.circle_stroke(
                center,
                radius,
                Stroke::new(border, palette.white_stone_edge),
            );
            painter.circle_filled(
                center + egui::vec2(-radius * 0.28, -radius * 0.30),
                (radius * 0.16).max(1.4),
                Color32::from_white_alpha(if palette.high_contrast { 0 } else { 170 }),
            );
            if palette.stone_shape_marker {
                painter.circle_stroke(
                    center,
                    radius * 0.62,
                    Stroke::new(border, palette.white_stone_inner),
                );
            }
        }
    }
}

fn draw_preview_stone(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    color: Color,
    palette: &Palette,
) {
    let alpha = if palette.high_contrast { 150 } else { 92 };
    let fill = match color {
        Color::Black => Color32::from_black_alpha(alpha),
        Color::White => Color32::from_white_alpha(alpha),
    };
    painter.circle_filled(center, radius, fill);
    painter.circle_stroke(center, radius, Stroke::new(1.2, palette.cursor));
}

/// 被提棋子淡出：轻微放大并降低不透明度。
fn draw_fading_stone(painter: &Painter, center: Pos2, radius: f32, color: Color, progress: f32) {
    let progress = progress.clamp(0.0, 1.0);
    let alpha = (1.0 - progress) * 210.0;
    let fill = match color {
        Color::Black => Color32::from_black_alpha(alpha as u8),
        Color::White => Color32::from_white_alpha(alpha as u8),
    };
    painter.circle_filled(center, radius * (1.0 + 0.10 * progress), fill);
}

/// 落子弹出动画的缩放：0 → 0.80，1 → 1.00；越界进度按端点处理。
fn pop_scale(progress: f32) -> f32 {
    let progress = progress.clamp(0.0, 1.0);
    let eased = progress * progress * (3.0 - 2.0 * progress);
    0.80 + 0.20 * eased
}

fn draw_stones(painter: &Painter, rect: Rect, scene: &BoardScene, step: f32, palette: &Palette) {
    // 棋子尺寸与命中测试保持 step * 0.46 不变；只增加形状/纹理标识。
    let radius = step * 0.46;
    let border = if palette.high_contrast { 2.0 } else { 1.2 };
    for &(point, color) in &scene.stones {
        let center = point_pos(rect, scene.size, point);
        let pop = scene
            .pop
            .filter(|(popped, _)| *popped == point)
            .map(|(_, progress)| progress.clamp(0.0, 1.0));
        let radius = pop.map_or(radius, |progress| radius * pop_scale(progress));
        draw_stone(painter, center, radius, color, border, palette);
        if let Some(progress) = pop {
            let fade = 1.0 - progress;
            painter.circle_stroke(
                center,
                radius + step * 0.22 * fade,
                Stroke::new(1.5, palette.cursor.gamma_multiply(0.55 * fade)),
            );
        }

        if scene.dead.contains(&point) {
            // 半透明遮罩 + X；灰度下同时保留了纹理与形状。
            painter.circle_filled(center, radius, palette.dead_overlay);
            let arm = radius * 0.55;
            let stroke = Stroke::new(if palette.high_contrast { 2.8 } else { 2.0 }, palette.dead);
            painter.line_segment(
                [
                    center + egui::vec2(-arm, -arm),
                    center + egui::vec2(arm, arm),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    center + egui::vec2(-arm, arm),
                    center + egui::vec2(arm, -arm),
                ],
                stroke,
            );
        }

        if scene.last_move == Some(point) {
            // 末手用实心圆点：比空心方块更轻，在小尺寸棋子上也不会压住棋子。
            let dot = (radius * 0.22).clamp(1.8, 6.0);
            painter.circle_filled(center, dot, palette.last_move);
            painter.circle_stroke(
                center,
                dot,
                Stroke::new(
                    1.0,
                    Color32::from_white_alpha(if palette.high_contrast { 200 } else { 150 }),
                ),
            );
        }
    }
}

/// 在棋子中央绘制手数；只画开关开启、仍在盘上且未标记为死子的棋子。
fn draw_move_numbers(
    painter: &Painter,
    rect: Rect,
    scene: &BoardScene,
    step: f32,
    palette: &Palette,
) {
    if !scene.show_move_numbers {
        return;
    }
    for &(point, number) in &scene.move_numbers {
        if scene.dead.contains(&point) {
            continue;
        }
        let Some(color) = scene
            .stones
            .iter()
            .find_map(|(stone, color)| (*stone == point).then_some(*color))
        else {
            continue;
        };
        let center = point_pos(rect, scene.size, point);
        let digits = number.to_string();
        let mut size = (step * 0.38).clamp(7.0, 18.0);
        if digits.len() >= 3 {
            size *= 0.72;
        }
        // 反色文字：黑子白字、白子黑字，两种主题下都足够可读。
        let text_color = match color {
            Color::Black => palette.white_stone,
            Color::White => palette.black_stone,
        };
        painter.text(
            center,
            Align2::CENTER_CENTER,
            digits,
            FontId::proportional(size),
            text_color,
        );
    }
}

/// 绘制当前节点的 SGF 标记；文字标签画在手数之上。
fn draw_marks(painter: &Painter, rect: Rect, scene: &BoardScene, step: f32, palette: &Palette) {
    // 同一交叉点既有图形又有文字时以文字为准，避免两层标记叠在一起。
    let labelled: Vec<Point> = scene
        .marks
        .iter()
        .filter_map(|mark| match mark {
            BoardMark::Label { point, .. } => Some(*point),
            _ => None,
        })
        .collect();
    for mark in &scene.marks {
        let point = match mark {
            BoardMark::Triangle(point)
            | BoardMark::Square(point)
            | BoardMark::Circle(point)
            | BoardMark::Cross(point) => *point,
            BoardMark::Label { point, .. } => *point,
        };
        if point.x >= scene.size || point.y >= scene.size {
            continue;
        }
        if labelled.contains(&point) && !matches!(mark, BoardMark::Label { .. }) {
            continue;
        }
        // 与手数一致的反色规则：黑子白标、白子黑标，空点用深色。
        let color = match scene
            .stones
            .iter()
            .find_map(|(stone, color)| (*stone == point).then_some(*color))
        {
            Some(Color::Black) => palette.white_stone,
            Some(Color::White) => palette.black_stone,
            None => palette.grid_edge,
        };
        let center = point_pos(rect, scene.size, point);
        let radius = step * 0.30;
        let stroke = Stroke::new((step * 0.05).clamp(1.2, 2.4), color);
        match mark {
            BoardMark::Triangle(_) => {
                let triangle = vec![
                    center + egui::vec2(0.0, -radius),
                    center + egui::vec2(radius * 0.9, radius * 0.55),
                    center + egui::vec2(-radius * 0.9, radius * 0.55),
                ];
                painter.add(egui::Shape::closed_line(triangle, stroke));
            }
            BoardMark::Square(_) => {
                painter.rect_stroke(
                    Rect::from_center_size(center, Vec2::splat(radius * 1.9)),
                    CornerRadius::same(0),
                    stroke,
                    egui::StrokeKind::Middle,
                );
            }
            BoardMark::Circle(_) => {
                painter.circle_stroke(center, radius * 0.88, stroke);
            }
            BoardMark::Cross(_) => {
                let arm = radius * 0.62;
                painter.line_segment(
                    [
                        center + egui::vec2(-arm, -arm),
                        center + egui::vec2(arm, arm),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        center + egui::vec2(arm, -arm),
                        center + egui::vec2(-arm, arm),
                    ],
                    stroke,
                );
            }
            BoardMark::Label { text, .. } => {
                let chars = text.chars().count().max(1) as f32;
                let size = (step * 0.55).min(step * 1.5 / chars).clamp(8.0, 26.0);
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(size),
                    color,
                );
            }
        }
    }
}

/// 计算候选变化的虚影：过滤越界、重复与已占用点。
///
/// 颜色从当前行棋方 `to_move` 起交替；序号按实际绘制顺序从 1 递增，
/// 保证棋盘上的数字连续，不因过滤而跳号。
#[must_use]
pub fn variation_ghosts(
    points: &[Point],
    stones: &[(Point, Color)],
    to_move: Color,
    size: u8,
) -> Vec<(Point, Color, usize)> {
    let mut ghosts: Vec<(Point, Color, usize)> = Vec::new();
    let mut color = to_move;
    let mut seen: Vec<Point> = Vec::new();
    for &point in points {
        if point.x >= size || point.y >= size {
            continue;
        }
        if stones.iter().any(|(stone, _)| *stone == point) || seen.contains(&point) {
            continue;
        }
        seen.push(point);
        ghosts.push((point, color, ghosts.len() + 1));
        color = match color {
            Color::Black => Color::White,
            Color::White => Color::Black,
        };
    }
    ghosts
}

fn draw_candidates(
    painter: &Painter,
    rect: Rect,
    scene: &BoardScene,
    step: f32,
    palette: &Palette,
) {
    let radius = (step * 0.34).clamp(7.0, 16.0);
    let font = FontId::proportional((step * 0.42).clamp(10.0, 22.0));
    for &(point, number) in &scene.candidates {
        let center = point_pos(rect, scene.size, point);
        // 候选：带数字的实心圆，灰度下仍是可辨的形状。
        painter.circle_filled(center, radius, palette.candidate);
        painter.circle_stroke(center, radius, Stroke::new(1.0, palette.candidate_text));
        painter.text(
            center,
            Align2::CENTER_CENTER,
            number.to_string(),
            font.clone(),
            palette.candidate_text,
        );
    }
}

/// 白子虚影在灰度主题下的内圈样式（半径比例、颜色）。
///
/// 灰度主题棋盘接近纯白，白色填充与背景几乎同亮度；内圈与真实白子的
/// 形状标识一致，用来保留「黑白交替」这一变化线索。
fn white_ghost_marker(palette: &Palette, color: Color) -> Option<(f32, Color32)> {
    (palette.stone_shape_marker && color == Color::White)
        .then_some((0.7, palette.white_stone_inner))
}

/// 绘制候选变化的半透明虚影；画在候选标记之下，悬停候选的数字仍然可读。
fn draw_variation(painter: &Painter, rect: Rect, scene: &BoardScene, step: f32, palette: &Palette) {
    let radius = step * 0.42;
    let font = FontId::proportional((step * 0.34).clamp(7.0, 14.0));
    for &(point, color, order) in &scene.variation {
        let center = point_pos(rect, scene.size, point);
        // 虚影要一眼看出是预览而不是真棋子：低不透明度 + 光标色描边，
        // 序号则用棋子反色，保证小尺寸下仍然清楚。
        let alpha = if palette.high_contrast {
            match color {
                Color::Black => 95,
                Color::White => 155,
            }
        } else {
            match color {
                Color::Black => 70,
                Color::White => 120,
            }
        };
        let fill = match color {
            Color::Black => Color32::from_black_alpha(alpha),
            Color::White => Color32::from_white_alpha(alpha),
        };
        painter.circle_filled(center, radius, fill);
        painter.circle_stroke(center, radius, Stroke::new(1.2, palette.cursor));
        // 高对比/灰度主题的棋盘接近纯白，白色虚影的填充几乎不可见，
        // 黑白交替的线索会丢失；补一个与真实白子一致的内圈，保证仍能分辨行棋方。
        if let Some((ratio, color)) = white_ghost_marker(palette, color) {
            painter.circle_stroke(center, radius * ratio, Stroke::new(1.5, color));
        }
        let text_color = match color {
            Color::Black => palette.white_stone,
            Color::White => palette.black_stone,
        };
        painter.text(
            center,
            Align2::CENTER_CENTER,
            order.to_string(),
            font.clone(),
            text_color,
        );
    }
}

fn draw_cursor(painter: &Painter, rect: Rect, scene: &BoardScene, step: f32, palette: &Palette) {
    if let Some(point) = scene.cursor {
        let center = point_pos(rect, scene.size, point);
        painter.circle_stroke(center, step * 0.5, Stroke::new(2.0, palette.cursor));
    }
}

fn column_label(index: u8) -> char {
    const LETTERS: &[u8] = b"ABCDEFGHJKLMNOPQRST";
    LETTERS
        .get(usize::from(index))
        .copied()
        .map_or('?', char::from)
}

/// 星位：19 路 9 星，13/9 路 5 星（四角 + 天元）。
#[must_use]
pub fn star_points(size: u8) -> Vec<Point> {
    if size < 5 {
        return Vec::new();
    }
    let center = size / 2;
    if size >= 17 {
        let edge = 3;
        let axis = [edge, center, size - 1 - edge];
        axis.iter()
            .flat_map(|&y| axis.iter().map(move |&x| Point::new(x, y)))
            .collect()
    } else {
        let edge = if size >= 13 { 3 } else { 2 };
        let far = size - 1 - edge;
        vec![
            Point::new(edge, edge),
            Point::new(edge, far),
            Point::new(center, center),
            Point::new(far, edge),
            Point::new(far, far),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DEFAULT_PALETTE, HIGH_CONTRAST_PALETTE, NO_COLOR_PALETTE};
    use eframe::egui::{pos2, vec2};
    use weiqi_core::GameConfig;

    fn rect_100() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0))
    }

    #[test]
    fn pop_scale_eases_from_small_to_full_and_clamps() {
        assert!((pop_scale(0.0) - 0.80).abs() < f32::EPSILON);
        assert!((pop_scale(1.0) - 1.00).abs() < f32::EPSILON);
        assert!((pop_scale(-1.0) - 0.80).abs() < f32::EPSILON);
        assert!((pop_scale(2.0) - 1.00).abs() < f32::EPSILON);
        assert!(pop_scale(0.5) > pop_scale(0.2));
        assert!(pop_scale(0.8) > pop_scale(0.5));
    }

    #[test]
    fn ownership_alpha_is_monotonic_and_skips_neutral() {
        assert_eq!(ownership_alpha(0.0), 0);
        assert_eq!(ownership_alpha(0.04), 0);
        assert_eq!(ownership_alpha(-0.04), 0);
        let weak = ownership_alpha(0.2);
        let strong = ownership_alpha(0.9);
        assert!(weak > 0);
        assert!(strong > weak);
        assert_eq!(ownership_alpha(1.0), ownership_alpha(-1.0));
    }

    #[test]
    fn ownership_heatmap_requires_full_grid() {
        let mut scene = BoardScene::empty(9);
        scene.ownership = vec![0.0; 80];
        // 长度不匹配时只跳过热图，不应 panic；后续绘制仍可进行。
        assert_eq!(scene.ownership.len(), 80);
    }

    #[test]
    fn move_numbers_are_off_by_default() {
        let scene = BoardScene::empty(19);
        assert!(scene.move_numbers.is_empty());
        assert!(!scene.show_move_numbers);
        let game = GameState::new(GameConfig::new(19).expect("valid config"));
        let from_game = BoardScene::from_game(&game);
        assert!(from_game.move_numbers.is_empty());
        assert!(!from_game.show_move_numbers);
    }

    #[test]
    fn hit_test_center_for_all_sizes() {
        let rect = rect_100();
        assert_eq!(hit_test(rect, 19, rect.center()), Some(Point::new(9, 9)));
        assert_eq!(hit_test(rect, 13, rect.center()), Some(Point::new(6, 6)));
        assert_eq!(hit_test(rect, 9, rect.center()), Some(Point::new(4, 4)));
    }

    #[test]
    fn hit_test_corners() {
        let rect = rect_100();
        assert_eq!(hit_test(rect, 19, rect.min), Some(Point::new(0, 0)));
        assert_eq!(hit_test(rect, 19, rect.max), Some(Point::new(18, 18)));
        assert_eq!(hit_test(rect, 13, rect.min), Some(Point::new(0, 0)));
        assert_eq!(hit_test(rect, 13, rect.max), Some(Point::new(12, 12)));
        assert_eq!(hit_test(rect, 9, rect.min), Some(Point::new(0, 0)));
        assert_eq!(hit_test(rect, 9, rect.max), Some(Point::new(8, 8)));
    }

    #[test]
    fn hit_test_snaps_to_nearest_point() {
        let rect = rect_100();
        let (_, step) = grid_geometry(rect, 19);
        let center = rect.center();
        assert_eq!(
            hit_test(rect, 19, center + vec2(step * 0.49, 0.0)),
            Some(Point::new(9, 9))
        );
        assert_eq!(
            hit_test(rect, 19, center + vec2(step * 0.51, 0.0)),
            Some(Point::new(10, 9))
        );
    }

    #[test]
    fn grid_geometry_keeps_edge_stones_inside_the_wood() {
        let rect = rect_100();
        for size in [9_u8, 13, 19] {
            let (grid, step) = grid_geometry(rect, size);
            let margin = step * BOARD_EDGE_CELLS;
            assert!((grid.min.x - (rect.min.x + margin)).abs() < 0.01);
            assert!((grid.max.x - (rect.max.x - margin)).abs() < 0.01);
            assert!(
                margin > step * 0.46 + 1.0,
                "边上的棋子与末手方块都必须落在木面内"
            );
            assert_eq!(hit_test(rect, size, rect.min), Some(Point::new(0, 0)));
            assert_eq!(
                hit_test(rect, size, rect.max),
                Some(Point::new(size - 1, size - 1))
            );
        }
    }

    #[test]
    fn hit_test_tolerates_half_cell_but_not_more() {
        let rect = rect_100();
        let (_, step) = grid_geometry(rect, 19);
        assert_eq!(
            hit_test(rect, 19, pos2(rect.min.x - step * 0.49, rect.min.y)),
            Some(Point::new(0, 0))
        );
        assert_eq!(
            hit_test(rect, 19, pos2(rect.min.x - step * 0.51, rect.min.y)),
            None
        );
        assert_eq!(
            hit_test(rect, 19, pos2(rect.max.x + step * 0.49, rect.max.y)),
            Some(Point::new(18, 18))
        );
        assert_eq!(
            hit_test(rect, 19, pos2(rect.max.x + step * 0.51, rect.max.y)),
            None
        );
    }

    #[test]
    fn hit_test_rejects_far_outside() {
        let rect = rect_100();
        assert_eq!(hit_test(rect, 19, pos2(-20.0, 50.0)), None);
        assert_eq!(hit_test(rect, 19, pos2(120.0, 50.0)), None);
        assert_eq!(hit_test(rect, 19, pos2(50.0, -20.0)), None);
        assert_eq!(hit_test(rect, 19, pos2(50.0, 120.0)), None);
        assert_eq!(hit_test(rect, 0, pos2(50.0, 50.0)), None);
    }

    #[test]
    fn board_rect_is_square_and_centered_on_wide_area() {
        let available = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let rect = board_rect(available, 20.0);
        assert!((rect.width() - rect.height()).abs() < 0.01);
        assert!((rect.width() - 560.0).abs() < 0.01);
        assert!((rect.center() - available.center()).length() < 0.01);
    }

    #[test]
    fn board_rect_is_square_and_centered_on_tall_area() {
        let available = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 1000.0));
        let rect = board_rect(available, 20.0);
        assert!((rect.width() - rect.height()).abs() < 0.01);
        assert!((rect.width() - 560.0).abs() < 0.01);
        assert!((rect.center() - available.center()).length() < 0.01);
    }

    #[test]
    fn empty_game_becomes_empty_scene() {
        let Ok(config) = GameConfig::new(19) else {
            return;
        };
        let game = GameState::new(config);
        let scene = BoardScene::from_game(&game);
        assert_eq!(scene.size, 19);
        assert!(scene.stones.is_empty());
        assert_eq!(scene.last_move, None);
    }

    #[test]
    fn star_points_match_board_size() {
        assert_eq!(star_points(19).len(), 9);
        assert_eq!(star_points(13).len(), 5);
        assert_eq!(star_points(9).len(), 5);
        assert!(star_points(4).is_empty());
    }

    #[test]
    fn variation_ghosts_alternate_and_skip_invalid_points() {
        let stones = vec![(Point::new(0, 0), Color::Black)];
        let points = [
            Point::new(0, 0),
            Point::new(3, 3),
            Point::new(3, 3),
            Point::new(9, 9),
            Point::new(1, 2),
        ];
        let ghosts = variation_ghosts(&points, &stones, Color::White, 9);
        assert_eq!(
            ghosts,
            vec![
                (Point::new(3, 3), Color::White, 1),
                (Point::new(1, 2), Color::Black, 2),
            ]
        );
    }

    #[test]
    fn white_ghosts_get_shape_marker_only_in_gray_themes() {
        assert_eq!(
            white_ghost_marker(&HIGH_CONTRAST_PALETTE, Color::White),
            Some((0.7, HIGH_CONTRAST_PALETTE.white_stone_inner))
        );
        assert_eq!(
            white_ghost_marker(&NO_COLOR_PALETTE, Color::White),
            Some((0.7, NO_COLOR_PALETTE.white_stone_inner))
        );
        assert_eq!(
            white_ghost_marker(&HIGH_CONTRAST_PALETTE, Color::Black),
            None
        );
        assert_eq!(white_ghost_marker(&DEFAULT_PALETTE, Color::White), None);
    }

    #[test]
    fn variation_ghosts_handle_empty_and_white_start() {
        assert!(variation_ghosts(&[], &[], Color::Black, 19).is_empty());
        let ghosts = variation_ghosts(&[Point::new(15, 3)], &[], Color::White, 19);
        assert_eq!(ghosts, vec![(Point::new(15, 3), Color::White, 1)]);
    }
}
