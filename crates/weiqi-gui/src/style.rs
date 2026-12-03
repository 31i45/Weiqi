//! 全局视觉样式：暖色纸面、墨色文字、玉绿色强调色与统一圆角。
//!
//! 只设置一次 egui 的 [`egui::Style`]；棋盘内部的木纹、棋子与标记仍由
//! [`crate::board`] 与 [`crate::theme`] 单独绘制。

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Shadow, Stroke, TextStyle, Vec2,
};

/// 页面/面板底色：带一点暖调的纸白。
pub const PAPER: Color32 = Color32::from_rgb(246, 243, 236);
/// 卡片与弹窗底色：比纸面更亮，形成层次。
pub const SURFACE: Color32 = Color32::from_rgb(255, 253, 248);
/// 次级底色：输入框、条纹行与非交互区域。
pub const WASH: Color32 = Color32::from_rgb(238, 233, 223);
/// 正文墨色。
pub const INK: Color32 = Color32::from_rgb(34, 32, 29);
/// 次要文字。
pub const MUTED: Color32 = Color32::from_rgb(110, 105, 96);
/// 细分割线与控件描边。
pub const HAIRLINE: Color32 = Color32::from_rgb(214, 206, 192);
/// 玉绿色强调色。
pub const ACCENT: Color32 = Color32::from_rgb(45, 107, 79);
/// 强调色浅底（选中、悬停）。
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(226, 238, 230);

/// 安装全局样式。字体需先安装，本函数只改颜色、圆角、间距与字号。
pub fn install(ctx: &egui::Context) {
    // 棋盘与纸面配色固定为亮色；不跟随系统深色模式，避免自定义配色被覆盖。
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.all_styles_mut(|style| {
        style.visuals = visuals();
        style.spacing.item_spacing = Vec2::new(10.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 7.0);
        style.spacing.interact_size = Vec2::new(48.0, 30.0);
        style.spacing.slider_width = 170.0;
        style.spacing.window_margin = egui::Margin::same(14);
        style.spacing.menu_margin = egui::Margin::same(10);
        // 浮动滚动条：用浅底色而不是墨色，避免在暖纸面上出现突兀的黑条。
        style.spacing.scroll.foreground_color = false;
        style.spacing.scroll.floating = true;
        style.spacing.scroll.bar_width = 8.0;
        style.spacing.scroll.dormant_handle_opacity = 0.45;
        style.spacing.scroll.active_handle_opacity = 0.8;
        style.spacing.scroll.interact_handle_opacity = 0.9;
        style.spacing.scroll.dormant_background_opacity = 0.0;
        style.spacing.scroll.active_background_opacity = 0.25;
        style.spacing.scroll.interact_background_opacity = 0.35;
        style.text_styles = text_styles();
    });
}

fn text_styles() -> std::collections::BTreeMap<TextStyle, FontId> {
    let proportional = FontFamily::Proportional;
    let monospace = FontFamily::Monospace;
    [
        (TextStyle::Heading, FontId::new(21.0, proportional.clone())),
        (TextStyle::Body, FontId::new(14.0, proportional.clone())),
        (TextStyle::Button, FontId::new(14.0, proportional.clone())),
        (TextStyle::Small, FontId::new(11.5, proportional)),
        (TextStyle::Monospace, FontId::new(13.0, monospace)),
    ]
    .into_iter()
    .collect()
}

fn visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = PAPER;
    visuals.window_fill = SURFACE;
    visuals.faint_bg_color = WASH;
    visuals.extreme_bg_color = Color32::WHITE;
    visuals.code_bg_color = WASH;
    visuals.override_text_color = Some(INK);
    visuals.hyperlink_color = ACCENT;
    visuals.warn_fg_color = Color32::from_rgb(150, 96, 24);
    visuals.error_fg_color = Color32::from_rgb(170, 58, 38);
    visuals.selection = egui::style::Selection {
        bg_fill: ACCENT_SOFT,
        stroke: Stroke::new(1.0, ACCENT),
    };
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0, HAIRLINE);
    visuals.window_shadow = Shadow {
        offset: [0, 12],
        blur: 30,
        spread: 0,
        color: Color32::from_black_alpha(30),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(26),
    };
    visuals.widgets = widgets();
    visuals
}

fn widgets() -> egui::style::Widgets {
    use egui::style::WidgetVisuals;
    let corner = CornerRadius::same(8);
    egui::style::Widgets {
        noninteractive: WidgetVisuals {
            bg_fill: PAPER,
            weak_bg_fill: PAPER,
            bg_stroke: Stroke::new(1.0, HAIRLINE),
            corner_radius: corner,
            fg_stroke: Stroke::new(1.0, MUTED),
            expansion: 0.0,
        },
        inactive: WidgetVisuals {
            bg_fill: WASH,
            weak_bg_fill: WASH,
            bg_stroke: Stroke::new(1.0, HAIRLINE),
            corner_radius: corner,
            fg_stroke: Stroke::new(1.0, INK),
            expansion: 0.0,
        },
        hovered: WidgetVisuals {
            bg_fill: Color32::from_rgb(230, 224, 212),
            weak_bg_fill: Color32::from_rgb(230, 224, 212),
            bg_stroke: Stroke::new(1.0, ACCENT),
            corner_radius: corner,
            fg_stroke: Stroke::new(1.0, INK),
            expansion: 1.0,
        },
        active: WidgetVisuals {
            bg_fill: Color32::from_rgb(219, 211, 196),
            weak_bg_fill: ACCENT_SOFT,
            bg_stroke: Stroke::new(1.0, ACCENT),
            corner_radius: corner,
            fg_stroke: Stroke::new(1.0, INK),
            expansion: 0.0,
        },
        open: WidgetVisuals {
            bg_fill: WASH,
            weak_bg_fill: WASH,
            bg_stroke: Stroke::new(1.0, HAIRLINE),
            corner_radius: corner,
            fg_stroke: Stroke::new(1.0, INK),
            expansion: 0.0,
        },
    }
}

/// 强调色主按钮：用于「开始对局」「继续上一局」「确认」等唯一主动作。
pub fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    primary_button_enabled(ui, label, true)
}

/// 与 [`primary_button`] 相同，但可禁用（例如导入前条件未满足）。
pub fn primary_button_enabled(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            egui::RichText::new(label)
                .color(Color32::WHITE)
                .strong()
                .size(14.0),
        )
        .fill(ACCENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(112.0, 34.0)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_keeps_readable_contrast() {
        let luminance = |color: Color32| {
            0.2126 * f32::from(color.r())
                + 0.7152 * f32::from(color.g())
                + 0.0722 * f32::from(color.b())
        };
        let background = luminance(PAPER).max(luminance(SURFACE));
        assert!(
            background - luminance(INK) > 150.0,
            "正文与底色必须有足够对比度"
        );
        assert!(
            luminance(SURFACE) - luminance(MUTED) > 90.0,
            "次要文字仍需可读"
        );
        assert!(
            luminance(SURFACE) - luminance(ACCENT) > 70.0,
            "强调色在浅底上必须清晰"
        );
    }
}
