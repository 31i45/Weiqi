//! 棋盘与界面的颜色主题。

use eframe::egui::Color32;

/// 木纹棋盘底色。
pub const WOOD_BASE: Color32 = Color32::from_rgb(214, 176, 116);
/// 木纹上的浅色条纹。
pub const WOOD_STRIPE: Color32 = Color32::from_rgb(224, 189, 132);
/// 普通网格线。
pub const GRID_LINE: Color32 = Color32::from_rgb(80, 58, 32);
/// 棋盘外框线。
pub const GRID_EDGE: Color32 = Color32::from_rgb(48, 34, 18);
/// 黑子填充。
pub const BLACK_STONE: Color32 = Color32::from_rgb(24, 24, 24);
/// 黑子边缘。
pub const BLACK_STONE_EDGE: Color32 = Color32::from_rgb(0, 0, 0);
/// 白子填充。
pub const WHITE_STONE: Color32 = Color32::from_rgb(246, 246, 242);
/// 白子边缘。
pub const WHITE_STONE_EDGE: Color32 = Color32::from_rgb(120, 120, 112);
/// 末手标记。
pub const LAST_MOVE: Color32 = Color32::from_rgb(220, 64, 48);
/// 死子叉标记。
pub const DEAD_STONE: Color32 = Color32::from_rgb(196, 32, 32);
/// 候选落点数字。
pub const CANDIDATE: Color32 = Color32::from_rgb(24, 92, 196);
/// 棋盘坐标文字。
pub const COORDINATE: Color32 = Color32::from_rgb(92, 70, 44);
/// 黑方地域小点。
pub const TERRITORY_BLACK: Color32 = Color32::from_rgb(30, 30, 30);
/// 白方地域小点。
pub const TERRITORY_WHITE: Color32 = Color32::from_rgb(250, 250, 250);
/// 鼠标悬停交叉点。
pub const CURSOR: Color32 = Color32::from_rgb(32, 128, 96);
/// 错误或警告文字。
pub const WARNING: Color32 = Color32::from_rgb(180, 64, 36);
/// 成功或中性提示文字：与警告色区分，避免「归档成功」看起来像报错。
pub const INFO: Color32 = Color32::from_rgb(34, 108, 82);

/// 一组绘制棋盘所需的颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub wood_base: Color32,
    pub wood_stripe: Color32,
    pub grid_line: Color32,
    pub grid_edge: Color32,
    pub black_stone: Color32,
    pub black_stone_edge: Color32,
    /// 黑子形状标识：白色高光点，灰度下仍能区分黑白。
    pub black_stone_glint: Color32,
    pub white_stone: Color32,
    pub white_stone_edge: Color32,
    /// 白子形状标识：深色内圈。
    pub white_stone_inner: Color32,
    pub last_move: Color32,
    pub dead: Color32,
    /// 死子半透明遮罩。
    pub dead_overlay: Color32,
    pub candidate: Color32,
    /// 候选实心圆上的数字颜色。
    pub candidate_text: Color32,
    pub coordinate: Color32,
    pub territory_black: Color32,
    pub territory_white: Color32,
    pub cursor: Color32,
    /// 是否使用加粗线条/更高对比度。
    pub high_contrast: bool,
    /// 是否在棋子上绘制形状标识（白子内圈）；彩色主题关闭，灰度主题开启。
    pub stone_shape_marker: bool,
}

/// 默认配色。
pub const DEFAULT_PALETTE: Palette = Palette {
    wood_base: WOOD_BASE,
    wood_stripe: WOOD_STRIPE,
    grid_line: GRID_LINE,
    grid_edge: GRID_EDGE,
    black_stone: BLACK_STONE,
    black_stone_edge: BLACK_STONE_EDGE,
    black_stone_glint: Color32::from_rgb(210, 210, 210),
    white_stone: WHITE_STONE,
    white_stone_edge: WHITE_STONE_EDGE,
    white_stone_inner: Color32::from_rgb(96, 96, 90),
    last_move: LAST_MOVE,
    dead: DEAD_STONE,
    dead_overlay: Color32::from_rgba_unmultiplied_const(200, 40, 40, 80),
    candidate: CANDIDATE,
    candidate_text: Color32::WHITE,
    coordinate: COORDINATE,
    territory_black: TERRITORY_BLACK,
    territory_white: TERRITORY_WHITE,
    cursor: CURSOR,
    high_contrast: false,
    stone_shape_marker: false,
};

/// 高对比/色觉辅助配色。
pub const HIGH_CONTRAST_PALETTE: Palette = Palette {
    wood_base: Color32::from_rgb(236, 236, 228),
    wood_stripe: Color32::from_rgb(220, 220, 212),
    grid_line: Color32::from_rgb(16, 16, 16),
    grid_edge: Color32::from_rgb(0, 0, 0),
    black_stone: Color32::from_rgb(0, 0, 0),
    black_stone_edge: Color32::from_rgb(0, 0, 0),
    black_stone_glint: Color32::WHITE,
    white_stone: Color32::from_rgb(255, 255, 255),
    white_stone_edge: Color32::from_rgb(0, 0, 0),
    white_stone_inner: Color32::from_rgb(0, 0, 0),
    last_move: Color32::from_rgb(0, 72, 220),
    dead: Color32::from_rgb(200, 0, 0),
    dead_overlay: Color32::from_rgba_unmultiplied_const(200, 0, 0, 96),
    candidate: Color32::from_rgb(0, 48, 180),
    candidate_text: Color32::WHITE,
    coordinate: Color32::from_rgb(0, 0, 0),
    territory_black: Color32::from_rgb(0, 0, 0),
    territory_white: Color32::from_rgb(255, 255, 255),
    cursor: Color32::from_rgb(0, 128, 72),
    high_contrast: true,
    stone_shape_marker: true,
};

/// 无色（灰度）配色：不依赖色相，仅用明暗区分棋子与标记。
pub const NO_COLOR_PALETTE: Palette = Palette {
    wood_base: Color32::from_rgb(236, 236, 236),
    wood_stripe: Color32::from_rgb(220, 220, 220),
    grid_line: Color32::from_rgb(88, 88, 88),
    grid_edge: Color32::from_rgb(48, 48, 48),
    black_stone: Color32::from_rgb(0, 0, 0),
    black_stone_edge: Color32::from_rgb(0, 0, 0),
    black_stone_glint: Color32::from_rgb(210, 210, 210),
    white_stone: Color32::from_rgb(255, 255, 255),
    white_stone_edge: Color32::from_rgb(104, 104, 104),
    white_stone_inner: Color32::from_rgb(96, 96, 96),
    last_move: Color32::from_rgb(60, 60, 60),
    dead: Color32::from_rgb(72, 72, 72),
    dead_overlay: Color32::from_rgba_unmultiplied_const(60, 60, 60, 80),
    candidate: Color32::from_rgb(96, 96, 96),
    candidate_text: Color32::from_rgb(240, 240, 240),
    coordinate: Color32::from_rgb(72, 72, 72),
    territory_black: Color32::from_rgb(16, 16, 16),
    territory_white: Color32::from_rgb(248, 248, 248),
    cursor: Color32::from_rgb(80, 80, 80),
    high_contrast: false,
    stone_shape_marker: true,
};

/// 主题模式；后续任务可通过设置切换。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Default,
    HighContrast,
    NoColor,
}

impl ThemeMode {
    /// 返回该模式对应的调色板。
    #[must_use]
    pub const fn palette(self) -> Palette {
        match self {
            Self::Default => DEFAULT_PALETTE,
            Self::HighContrast => HIGH_CONTRAST_PALETTE,
            Self::NoColor => NO_COLOR_PALETTE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distance(a: Color32, b: Color32) -> u32 {
        let dr = u32::from(a.r().abs_diff(b.r()));
        let dg = u32::from(a.g().abs_diff(b.g()));
        let db = u32::from(a.b().abs_diff(b.b()));
        dr * dr + dg * dg + db * db
    }

    #[test]
    fn high_contrast_palette_is_actually_high_contrast() {
        assert!(
            distance(
                HIGH_CONTRAST_PALETTE.black_stone,
                HIGH_CONTRAST_PALETTE.white_stone
            ) > distance(DEFAULT_PALETTE.black_stone, DEFAULT_PALETTE.white_stone)
        );
        assert!(
            distance(
                HIGH_CONTRAST_PALETTE.grid_line,
                HIGH_CONTRAST_PALETTE.wood_base
            ) > distance(DEFAULT_PALETTE.grid_line, DEFAULT_PALETTE.wood_base)
        );
    }

    #[test]
    fn stone_textures_remain_distinct_in_grayscale() {
        let markers: Vec<bool> = [DEFAULT_PALETTE, HIGH_CONTRAST_PALETTE, NO_COLOR_PALETTE]
            .iter()
            .map(|palette| palette.stone_shape_marker)
            .collect();
        assert_eq!(markers, vec![false, true, true], "彩色主题不画白子内圈");
        for palette in [DEFAULT_PALETTE, HIGH_CONTRAST_PALETTE, NO_COLOR_PALETTE] {
            assert!(
                distance(palette.black_stone_glint, palette.black_stone) > 40_000,
                "黑子高光点必须与黑子有明显亮度差"
            );
            if palette.stone_shape_marker {
                assert!(
                    distance(palette.white_stone_inner, palette.white_stone) > 40_000,
                    "灰度主题的白子内圈必须与白子有明显亮度差"
                );
            }
        }
    }

    #[test]
    fn markers_are_distinct_from_stones_and_each_other() {
        for palette in [DEFAULT_PALETTE, HIGH_CONTRAST_PALETTE, NO_COLOR_PALETTE] {
            assert!(distance(palette.last_move, palette.black_stone) > 10_000);
            assert!(distance(palette.dead, palette.black_stone) > 10_000);
            assert!(distance(palette.candidate_text, palette.candidate) > 20_000);
            assert!(palette.dead_overlay.a() > 0, "死子遮罩必须半透明可见");
        }
    }

    #[test]
    fn no_color_palette_is_grayscale_and_not_default() {
        let palette = NO_COLOR_PALETTE;
        for color in [
            palette.wood_base,
            palette.wood_stripe,
            palette.grid_line,
            palette.grid_edge,
            palette.black_stone,
            palette.white_stone,
            palette.last_move,
            palette.dead,
            palette.candidate,
            palette.coordinate,
            palette.cursor,
        ] {
            assert_eq!(color.r(), color.g(), "灰度色必须 r == g: {color:?}");
            assert_eq!(color.g(), color.b(), "灰度色必须 g == b: {color:?}");
        }
        assert_ne!(palette.wood_base, DEFAULT_PALETTE.wood_base);
        assert_ne!(palette.grid_line, DEFAULT_PALETTE.grid_line);
        assert_ne!(palette, DEFAULT_PALETTE);
        assert_eq!(ThemeMode::NoColor.palette(), palette);
    }
}
