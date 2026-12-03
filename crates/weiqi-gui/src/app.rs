//! 原生窗口壳、开局前设置页与本地人机对局界面。
//!
//! 界面只负责布局、绘制与输入映射；对局、AI、存档与计分全部交给
//! [`crate::session::GameSession`]，档位与设置逻辑交给 [`crate::setup`]。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use weiqi_bot::{Backend, BotCatalog, BotProfile, ProfileStatus};
use weiqi_client::app_core::{
    Event, Key, Language as AppLanguage, MoveList, PanelView, Theme as AppTheme, ViewModel,
};
use weiqi_client::app_review::MarkTool;
use weiqi_client::autosave::{AutosaveFile, AutosaveLoad, LoadedAutosave};
use weiqi_client::coach::ErrorKind;
use weiqi_client::library::{self, LibraryEntry};
use weiqi_client::local_settings::{
    LocalSettings, MAX_HANDICAP, MAX_KOMI, MIN_KOMI, REVIEW_SECONDS_CHOICES, REVIEW_SPEED_CHOICES,
};
use weiqi_client::profile::{OpponentStats, Profile};
use weiqi_client::{i18n, local_data};
use weiqi_core::{Color, Move, Point, Ruleset, TimeControl, TimeSystem};

use crate::board::{
    BOARD_EDGE_CELLS, BoardScene, LABEL_GAP_CELLS, board_rect, draw_board, hit_test,
    variation_ghosts,
};
use crate::engine_manager::EngineManager;
use crate::engine_setup::{self, PreparedEngines};
use crate::fonts::{self, NO_CJK_FONT_EN};
use crate::input;
use crate::review::ReviewSession;
use crate::session::{GameSession, NoticeLevel, SessionConfig, SessionNotice};
use crate::setup::{HealthChoice, HealthPrompt, SetupState, default_time_control};
use crate::sound::Sound;
use crate::theme::{CURSOR, INFO, Palette, ThemeMode, WARNING};

/// 时钟与 AI 回合的推进间隔。
const TICK: Duration = Duration::from_millis(250);
/// 复盘自动播放每手的基准间隔（100% 速度）。
const REVIEW_AUTOPLAY_INTERVAL: Duration = Duration::from_millis(700);

/// 把播放速度百分比换算成每手间隔：50% 慢一倍，200% 快一倍。
#[must_use]
fn review_autoplay_interval(speed_percent: u32) -> Duration {
    let speed = speed_percent.max(1);
    REVIEW_AUTOPLAY_INTERVAL.mul_f64(100.0 / f64::from(speed))
}

/// 在慢/常速/快之间循环，供播放速度按钮使用。
#[must_use]
fn next_review_speed(current: u32) -> u32 {
    let index = REVIEW_SPEED_CHOICES
        .iter()
        .position(|speed| *speed == current)
        .unwrap_or(1);
    REVIEW_SPEED_CHOICES[(index + 1) % REVIEW_SPEED_CHOICES.len()]
}

/// 播放速度按钮文案：50% → `0.5×`，100% → `1×`，200% → `2×`。
#[must_use]
fn review_speed_label(speed_percent: u32) -> &'static str {
    match speed_percent {
        50 => "0.5×",
        200 => "2×",
        _ => "1×",
    }
}
/// 宽窗口用右侧栏的最小宽度。
const WIDE_LAYOUT_MIN_WIDTH: f32 = 900.0;
/// 需要压缩间距、隐藏次要说明的最小宽度。
const COMPACT_MIN_WIDTH: f32 = 820.0;
/// 需要压缩间距、隐藏次要说明的最小高度。
const COMPACT_MIN_HEIGHT: f32 = 650.0;
/// 设置页允许的棋盘尺寸档位。
const BOARD_SIZES: [u8; 8] = [5, 7, 9, 11, 13, 15, 17, 19];
/// 窗口贴底时预留的高度：避开任务栏/程序坞，保证底部操作面板可点击。
const WINDOW_BOTTOM_RESERVE: f32 = 56.0;
/// 对局只读棋谱的行高（标签高度）；比复盘列表更紧凑，避免挤占玩家栏。
const GAME_MOVE_LIST_ROW_HEIGHT: f32 = 18.0;
/// 对局只读棋谱的列数：300 pt 侧栏内 4 列可在 6 行内放下 24 手。
const GAME_MOVE_LIST_COLUMNS: usize = 4;
/// 对局棋谱面板的最小高度（只覆盖标题与一两行）。
const GAME_MOVE_LIST_MIN_HEIGHT: f32 = 120.0;
/// 对局棋谱面板的最大高度；超出后内部滚动。
///
/// 上限不再随手数无限增长：400 pt 会让长局棋谱占掉半个侧栏，把实时胜率
/// 与提子信息挤出首屏。260 pt 约显示最近 36 手（9 行），更长的棋谱在
/// 面板内滚动并贴住最后手，时钟与胜率始终留在首屏。
const GAME_MOVE_LIST_MAX_HEIGHT: f32 = 260.0;
/// 复盘棋谱面板的最小高度：标题 + 一行手数。
const REVIEW_MOVE_LIST_MIN_HEIGHT: f32 = 60.0;
/// 复盘棋谱面板的最大高度；上方给分析卡的走势图与候选留出首屏空间。
const REVIEW_MOVE_LIST_MAX_HEIGHT: f32 = 200.0;
/// 复盘棋谱面板占右栏高度的比例。
const REVIEW_MOVE_LIST_FRACTION: f32 = 0.27;
/// 复盘分析卡内走势图的固定高度：压缩到 80 pt 后，宽屏首屏可同时容纳
/// 曲线、胜率摘要与候选按钮。
const REVIEW_CURVE_HEIGHT: f32 = 80.0;
/// 复盘棋谱面板的标题、分隔线、面板内边距与行间距合计高度（含余量）。
const REVIEW_MOVE_LIST_HEADER_HEIGHT: f32 = 56.0;
/// 复盘棋谱单行高度（含行间距）。
const REVIEW_MOVE_LIST_ROW_STEP: f32 = 32.0;
/// 设置页左栏宽度策略：返回（默认宽度，宽度上限）。
///
/// 窄屏必须封顶 300 pt：可拖拽栏宽会被记住，从宽屏缩到 800 宽时若仍保留
/// 460，右侧设置列只剩约 300 pt，`Japanese (6.5)`、`White` 等选项被水平裁切。
#[must_use]
pub fn setup_opponents_width(narrow: bool) -> (f32, Option<f32>) {
    if narrow {
        (300.0, Some(300.0))
    } else {
        (460.0, None)
    }
}

/// 构造没有淡入动画的提示弹窗。
///
/// `egui::Modal` 的默认区域带淡入动画。在「页面静止、弹窗由一次性输入打开」
/// 的路径上，淡入可能长期停在起始帧：无引擎提示实测只剩几个百分点的不透明度，
/// 文字被下层页面压住。提示弹窗不需要入场动画，统一关闭淡入，保证首帧就是
/// 完整可读的。
pub(crate) fn instant_modal(id: &'static str) -> egui::Modal {
    let id = egui::Id::unique(id);
    let area = egui::Area::new(id)
        .kind(egui::UiKind::Modal)
        .sense(egui::Sense::hover())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .order(egui::Order::Foreground)
        .interactable(true)
        .fade_in(false);
    egui::Modal::new(id).area(area)
}

/// 设置页底部操作区高度：只有「开始对局」等工具栏。
const SETUP_FOOTER_HEIGHT: f32 = 96.0;
/// 设置页底部操作区高度：工具栏 + 「上一局存档」卡片（标题、摘要与继续按钮）。
const SETUP_FOOTER_HEIGHT_RESUME: f32 = 184.0;
/// 设置页的时间制。
const TIME_SYSTEMS: [TimeSystem; 5] = [
    TimeSystem::None,
    TimeSystem::Absolute,
    TimeSystem::Byoyomi,
    TimeSystem::Fischer,
    TimeSystem::Canadian,
];

/// 界面语言。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Zh,
    En,
}

impl Language {
    /// 窗口标题。
    #[must_use]
    pub const fn window_title(self) -> &'static str {
        self.labels().window_title
    }

    /// 当前语言的集中文案表。
    #[must_use]
    pub const fn labels(self) -> &'static crate::l10n::L10n {
        crate::l10n::labels(self)
    }

    /// 按当前语言选择文案；只用于本表之外的动态短语。
    #[must_use]
    pub const fn text(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }

    /// 客户端（规则/教练文案）使用的语言枚举。
    #[must_use]
    pub const fn core(self) -> weiqi_client::app_core::Language {
        match self {
            Self::Zh => weiqi_client::app_core::Language::Zh,
            Self::En => weiqi_client::app_core::Language::En,
        }
    }

    const fn from_app(lang: AppLanguage) -> Self {
        match lang {
            AppLanguage::Zh => Self::Zh,
            AppLanguage::En => Self::En,
        }
    }

    const fn app(self) -> AppLanguage {
        match self {
            Self::Zh => AppLanguage::Zh,
            Self::En => AppLanguage::En,
        }
    }
}

/// 复盘分析图的曲线种类。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CurveMode {
    /// 黑方胜率（0%…100%）。
    #[default]
    Winrate,
    /// 黑方视角目差（正黑负白，以 0 为中轴）。
    Score,
}

/// 窗口尺寸决定的面板布局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    /// ≥900 宽：右侧栏。
    Wide,
    /// <900 宽：底部栏。
    Narrow,
    /// <820 宽或 <650 高：底部栏并压缩间距、隐藏次要说明。
    Compact,
}

/// 棋谱库列表的排序方式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GallerySort {
    /// 文件名（时间戳）倒序，最新在前。
    #[default]
    Newest,
    /// 时间戳正序，最早在前。
    Oldest,
    /// 手数从多到少。
    MostMoves,
    /// 手数从少到多。
    FewestMoves,
}

impl GallerySort {
    /// 下拉框中的全部选项。
    pub const ALL: [Self; 4] = [
        Self::Newest,
        Self::Oldest,
        Self::MostMoves,
        Self::FewestMoves,
    ];

    /// 当前语言的选项名。
    #[must_use]
    pub const fn label(self, lang: Language) -> &'static str {
        let l = lang.labels();
        match self {
            Self::Newest => l.gallery_sort_newest,
            Self::Oldest => l.gallery_sort_oldest,
            Self::MostMoves => l.gallery_sort_most_moves,
            Self::FewestMoves => l.gallery_sort_fewest_moves,
        }
    }
}

/// 棋谱库条目的摘要行：日期 · 路数 · 手数 · 结果 · 对手。
///
/// 结果与对手都可能缺失：热座对局没有对手名，未分胜负的棋谱没有结果。
/// 缺失项直接省略，而不是输出 `· -` 这种悬空分隔符；`with_moves` 为
/// `false` 时用于删除确认，省掉手数让确认句更短。
#[must_use]
pub fn gallery_meta(entry: &LibraryEntry, lang: Language, with_moves: bool) -> String {
    let l = lang.labels();
    let mut parts = Vec::new();
    // 没有 `DT` 属性的棋谱 `played_at` 为空；此时省略日期，避免行首悬空 `·`。
    let date = entry.played_at.trim();
    if !date.is_empty() {
        parts.push(date.to_owned());
    }
    parts.push(format!("{}x{}", entry.size, entry.size));
    if with_moves {
        parts.push(format!("{} {}", entry.moves, l.record_moves));
    }
    if let Some(raw) = entry.result.as_deref() {
        parts.push(gallery_result(raw, lang));
    }
    if let Some(opponent) = entry
        .opponent
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        // 本机存档写入的是档位 id（`kyu_10k`）；按当前语言换成展示名，
        // 中文界面不再出现 `kata_5k`。未知名字（导入 SGF 的姓名）原样保留。
        parts.push(opponent_label(opponent, lang));
    }
    parts.join(" · ")
}

/// 读取失败警告的摘要行：条数 +「无法读取」+ 悬停提示。
///
/// 完整路径与解析原因放在悬停提示里；主列表前只留一行，避免 800×600 下
/// 被几条带绝对路径的警告挤掉棋谱。
#[must_use]
pub fn gallery_warning_summary(count: usize, lang: Language) -> String {
    let l = lang.labels();
    match lang {
        Language::Zh => format!("{count} {}（悬停查看详情）", l.gallery_unreadable_many),
        Language::En => format!(
            "{count} {} (hover for details)",
            count_label(
                count as u64,
                lang,
                l.gallery_unreadable_one,
                l.gallery_unreadable_many
            )
        ),
    }
}

/// 把 [`library::list`] 的警告压成「文件名: 原因」，完整路径留给悬停提示。
///
/// 警告形如 `skipping C:\Users\…\games\bad.sgf: <原因>`；直接在列表里
/// 展示会把整条绝对路径铺满一行，在窄窗口下反复折行。
#[must_use]
pub fn gallery_warning_detail(warning: &str) -> String {
    let rest = warning.strip_prefix("skipping ").unwrap_or(warning);
    let (path, reason) = rest.split_once(": ").unwrap_or((rest, ""));
    // 警告串可能来自任意平台，按 `/` 与 `\\` 两种分隔符取文件名。
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path);
    if reason.is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {reason}")
    }
}

/// 按查询过滤并排序棋谱库条目。
///
/// 查询不区分大小写，匹配 id、对手、日期与本地化后的结果串；空白查询
/// 返回全部条目。时间类排序与 [`library::list`] 一致按 id（时间戳）比较。
#[must_use]
pub fn gallery_visible<'a>(
    entries: &'a [LibraryEntry],
    query: &str,
    sort: GallerySort,
    lang: Language,
) -> Vec<&'a LibraryEntry> {
    let needle = query.trim().to_lowercase();
    let mut visible: Vec<&LibraryEntry> = entries
        .iter()
        .filter(|entry| {
            if needle.is_empty() {
                return true;
            }
            let result = entry
                .result
                .as_deref()
                .map_or_else(String::new, |raw| gallery_result(raw, lang));
            let opponent = entry.opponent.as_deref().unwrap_or_default();
            // 既支持搜索存档里的档位 id，也支持界面显示的本地化名称。
            let opponent_display = entry
                .opponent
                .as_deref()
                .map(|id| opponent_label(id, lang))
                .unwrap_or_default();
            entry.id.to_lowercase().contains(&needle)
                || opponent.to_lowercase().contains(&needle)
                || opponent_display.to_lowercase().contains(&needle)
                || entry.played_at.to_lowercase().contains(&needle)
                || result.to_lowercase().contains(&needle)
        })
        .collect();
    match sort {
        GallerySort::Newest => visible.sort_by(|left, right| right.id.cmp(&left.id)),
        GallerySort::Oldest => visible.sort_by(|left, right| left.id.cmp(&right.id)),
        GallerySort::MostMoves => visible.sort_by(|left, right| {
            right
                .moves
                .cmp(&left.moves)
                .then_with(|| right.id.cmp(&left.id))
        }),
        GallerySort::FewestMoves => visible.sort_by(|left, right| {
            left.moves
                .cmp(&right.moves)
                .then_with(|| right.id.cmp(&left.id))
        }),
    }
    visible
}

/// 对手统计行按局数降序、同局数按档位 id 升序。
///
/// `BTreeMap` 的原始顺序只按 id，局数多的对手会散落在列表中；战绩页应把
/// 最常对弈的档位排在前面，且相同局数时顺序保持稳定。
fn record_opponent_rows(profile: &Profile) -> Vec<(&str, &OpponentStats)> {
    let mut rows: Vec<(&str, &OpponentStats)> = profile
        .opponents
        .iter()
        .map(|(id, stats)| (id.as_str(), stats))
        .collect();
    rows.sort_by(|left, right| {
        right
            .1
            .games
            .cmp(&left.1.games)
            .then_with(|| left.0.cmp(right.0))
    });
    rows
}

/// 只按分出胜负的对局计算胜率；全平或没有对局时返回 `None`。
fn record_win_rate(wins: u64, losses: u64) -> Option<f64> {
    if wins + losses == 0 {
        None
    } else {
        Some(wins as f64 / (wins + losses) as f64)
    }
}

/// 战绩页的数字块：大号数值 + 小号说明。
///
/// 不用 `Frame` 包裹：不同内容会让外框高度相差几像素，横向排列时按基线
/// 对齐就会上下错位；这里统一分配固定大小的区域，四块严格同高同宽。
fn record_stat_tile(ui: &mut egui::Ui, value: u64, label: &str) {
    ui.allocate_ui_with_layout(
        egui::vec2(84.0, 52.0),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.label(RichText::new(value.to_string()).size(24.0).strong());
            ui.label(RichText::new(label).size(12.0).color(crate::style::MUTED));
        },
    );
}

/// 总览与复盘/重练统计（战绩页左栏）。
fn record_summary_ui(ui: &mut egui::Ui, profile: &Profile, lang: Language, l: &crate::l10n::L10n) {
    if profile.games > 0 {
        ui.label(RichText::new(l.record_totals).strong());
        ui.add_space(4.0);
        // 用 `Grid` 而不是 `horizontal_wrapped`：四块卡在窄窗口下按列对齐，
        // 不会因为文字基线不同而上下错位。
        egui::Grid::new("record_totals")
            .num_columns(4)
            .spacing([10.0, 4.0])
            .show(ui, |ui| {
                record_stat_tile(ui, profile.games, l.record_games);
                record_stat_tile(ui, profile.wins, l.record_wins);
                record_stat_tile(ui, profile.losses, l.record_losses);
                record_stat_tile(ui, profile.draws, l.record_draws);
            });
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "{}: {}",
                l.record_winrate,
                percent_text(profile.win_rate(), lang)
            ))
            .strong(),
        );
        if let Some(last) = profile.last_played {
            ui.label(
                RichText::new(format!(
                    "{}: {}",
                    l.record_last,
                    local_data::format_utc(last)
                ))
                .size(12.0)
                .color(crate::style::MUTED),
            );
        }
    }
    if profile.review_moves > 0 {
        // 只有前面确实渲染了对局统计时才分隔；否则页面顶部会多出一条
        // 贴着标题栏的孤立横线。
        if profile.games > 0 {
            ui.separator();
        }
        ui.label(
            RichText::new(format!(
                "{}: {} {} · {} {}",
                l.record_review,
                profile.review_moves,
                count_label(
                    profile.review_moves,
                    lang,
                    l.record_move_one,
                    l.record_moves
                ),
                l.record_accuracy,
                accuracy_text(profile.average_accuracy(), lang)
            ))
            .strong(),
        );
    }
    if profile.practice_attempts > 0 {
        let rate = profile.practice_corrections as f64 / profile.practice_attempts as f64;
        if profile.games > 0 || profile.review_moves > 0 {
            ui.separator();
        }
        ui.label(
            RichText::new(format!(
                "{}: {}/{} {} · {:.1}%",
                l.record_practice,
                profile.practice_corrections,
                profile.practice_attempts,
                l.record_corrected,
                rate * 100.0
            ))
            .strong(),
        );
    }
}

/// 按对手的战绩表（战绩页右栏）。
fn record_opponents_ui(
    ui: &mut egui::Ui,
    profile: &Profile,
    lang: Language,
    l: &crate::l10n::L10n,
) {
    if profile.opponents.is_empty() {
        return;
    }
    ui.label(RichText::new(l.record_by_opponent).strong());
    ui.add_space(4.0);
    egui::Grid::new("record_opponents")
        .num_columns(6)
        .spacing([14.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            ui.strong(l.record_col_opponent);
            ui.strong(l.record_col_games);
            ui.strong(l.record_wins);
            ui.strong(l.record_losses);
            ui.strong(l.record_draws);
            ui.strong(l.record_winrate);
            ui.end_row();
            for (id, stats) in record_opponent_rows(profile) {
                ui.label(opponent_label(id, lang));
                ui.label(stats.games.to_string());
                ui.label(stats.wins.to_string());
                ui.label(stats.losses.to_string());
                ui.label(stats.draws.to_string());
                match record_win_rate(stats.wins, stats.losses) {
                    Some(rate) => {
                        ui.add(
                            egui::ProgressBar::new(rate as f32)
                                .desired_width(96.0)
                                .text(percent_text(Some(rate), lang)),
                        );
                    }
                    None => {
                        ui.label("—");
                    }
                }
                ui.end_row();
            }
        });
}

/// 错误类型累计（战绩页底部整行，避免挤在窄栏里反复折行）。
fn record_errors_ui(ui: &mut egui::Ui, profile: &Profile, lang: Language, l: &crate::l10n::L10n) {
    let mut errors: Vec<(&String, &u64)> = profile
        .error_counts
        .iter()
        .filter(|(_, count)| **count > 0)
        .collect();
    if errors.is_empty() {
        return;
    }
    errors.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(l.record_errors).strong());
        let text = errors
            .iter()
            .map(|(key, count)| format!("{} {count}", error_label(key, lang)))
            .collect::<Vec<_>>()
            .join(" · ");
        ui.label(text);
    });
}

/// 设置页的 Enter 快捷开始：仅在没有控件聚焦、没有文本输入、没有弹出层时
/// 触发，避免与下拉框选择、输入框提交或按钮焦点冲突。
#[must_use]
fn setup_enter_starts(
    has_focus: bool,
    wants_keyboard: bool,
    popup_open: bool,
    enter: bool,
) -> bool {
    enter && !has_focus && !wants_keyboard && !popup_open
}

/// 按是否显示「上一局存档」选择设置页底部操作区高度。
///
/// 固定 150 pt 时，存档卡片的「继续上一局」按钮会被底部裁掉；这里给卡片
/// 预留标题、摘要与按钮的完整高度，小窗口下内容仍可滚动。
#[must_use]
pub fn setup_footer_height(has_resume: bool) -> f32 {
    if has_resume {
        SETUP_FOOTER_HEIGHT_RESUME
    } else {
        SETUP_FOOTER_HEIGHT
    }
}

/// 读取自动化截图请求：`WEIQI_GUI_SHOT=<path>`，可选
/// `WEIQI_GUI_SHOT_DELAY_MS`（默认 1500）。正常启动时返回 `None`。
///
/// 用于锁屏或远程会话下无法从系统层截屏时，让应用自己把下一帧写成
/// PPM；只在测试/取证时设置环境变量，常规启动没有任何行为变化。
fn screenshot_request() -> Option<(PathBuf, Instant)> {
    let path = std::env::var_os("WEIQI_GUI_SHOT")?;
    let delay = std::env::var("WEIQI_GUI_SHOT_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1500)
        .min(60_000);
    Some((
        PathBuf::from(path),
        Instant::now() + Duration::from_millis(delay),
    ))
}

/// 读取自动落子钩子：`WEIQI_GUI_AUTOMOVE=<x>,<y>`，可选
/// `WEIQI_GUI_AUTOMOVE_MS`（默认 2500）。正常启动时返回 `None`。
///
/// 只用于锁屏取证：开局建立后自动在指定交叉点落一手，随后截图即可看到
/// AI 的真实应手（例如开局是否离开对手所在的角）。
fn auto_move_request() -> Option<(weiqi_core::Point, Instant)> {
    let value = std::env::var("WEIQI_GUI_AUTOMOVE").ok()?;
    let (x, y) = value.split_once(',')?;
    let point = weiqi_core::Point::new(x.trim().parse().ok()?, y.trim().parse().ok()?);
    let delay = std::env::var("WEIQI_GUI_AUTOMOVE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(2500)
        .min(120_000);
    Some((point, Instant::now() + Duration::from_millis(delay)))
}

/// 读取重练试下钩子：`WEIQI_GUI_AUTOVARIATION=<x>,<y>`，可选
/// `WEIQI_GUI_AUTOVARIATION_MS`（默认 3000）。正常启动时返回 `None`。
///
/// 只用于锁屏取证：先由 `WEIQI_GUI_AUTOPRACTICE_MS` 进入重练，再到点把光标
/// 移到指定交叉点并按下 Enter，截取「改对 / 仍然更差」的重练反馈。
fn auto_variation_request() -> Option<(weiqi_core::Point, Instant)> {
    let value = std::env::var("WEIQI_GUI_AUTOVARIATION").ok()?;
    let (x, y) = value.split_once(',')?;
    let point = weiqi_core::Point::new(x.trim().parse().ok()?, y.trim().parse().ok()?);
    let delay = std::env::var("WEIQI_GUI_AUTOVARIATION_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(3000)
        .min(120_000);
    Some((point, Instant::now() + Duration::from_millis(delay)))
}

/// 读取分支切换钩子：`WEIQI_GUI_AUTOBRANCH=next|prev`，可选
/// `WEIQI_GUI_AUTOBRANCH_MS`（默认 3000）。正常启动时返回 `None`。
///
/// 只用于锁屏取证：先由 `WEIQI_GUI_AUTOVARIATION` 造出兄弟分支，再到点切换
/// 一次，截取棋盘、棋谱与分支指示同步变化的一帧。
fn auto_branch_request() -> Option<(Key, Instant)> {
    let value = std::env::var("WEIQI_GUI_AUTOBRANCH").ok()?;
    let key = match value.trim().to_ascii_lowercase().as_str() {
        "next" => Key::BranchNext,
        "prev" => Key::BranchPrev,
        _ => return None,
    };
    let delay = std::env::var("WEIQI_GUI_AUTOBRANCH_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(3000)
        .min(120_000);
    Some((key, Instant::now() + Duration::from_millis(delay)))
}

/// 读取标记工具钩子：`WEIQI_GUI_AUTOMARK=triangle|square|circle|cross|label`，
/// 可选 `WEIQI_GUI_AUTOMARK_MS`（默认 3000）。只用于锁屏取证。
fn auto_mark_request() -> Option<(MarkTool, Instant)> {
    let value = std::env::var("WEIQI_GUI_AUTOMARK").ok()?;
    let tool = match value.trim().to_ascii_lowercase().as_str() {
        "triangle" => MarkTool::Triangle,
        "square" => MarkTool::Square,
        "circle" => MarkTool::Circle,
        "cross" => MarkTool::Cross,
        "label" => MarkTool::Label,
        _ => return None,
    };
    let delay = std::env::var("WEIQI_GUI_AUTOMARK_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(3000)
        .min(120_000);
    Some((tool, Instant::now() + Duration::from_millis(delay)))
}

/// 读取标记点击钩子：`WEIQI_GUI_AUTOMARK_CLICK=<x>,<y>`，可选 `_MS`（默认 5000）。
fn auto_mark_click_request() -> Option<(weiqi_core::Point, Instant)> {
    let value = std::env::var("WEIQI_GUI_AUTOMARK_CLICK").ok()?;
    let (x, y) = value.split_once(',')?;
    let point = weiqi_core::Point::new(x.trim().parse().ok()?, y.trim().parse().ok()?);
    let delay = std::env::var("WEIQI_GUI_AUTOMARK_CLICK_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(5000)
        .min(120_000);
    Some((point, Instant::now() + Duration::from_millis(delay)))
}

/// 拖入或命令行打开的文件是否为 SGF 棋谱（扩展名不区分大小写）。
#[must_use]
pub fn is_sgf_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sgf"))
}

/// 按窗口逻辑像素选择布局；纯函数便于覆盖 800×600 与高 DPI 缩放。
#[must_use]
pub fn layout_mode(width: f32, height: f32) -> LayoutMode {
    if width < COMPACT_MIN_WIDTH || height < COMPACT_MIN_HEIGHT {
        LayoutMode::Compact
    } else if width >= WIDE_LAYOUT_MIN_WIDTH {
        LayoutMode::Wide
    } else {
        LayoutMode::Narrow
    }
}

/// 完整棋谱两列布局的行数（每行两手）。
#[must_use]
pub fn move_list_rows(count: usize) -> usize {
    count.div_ceil(2)
}

/// 复盘手数列表末尾补的空行数。
///
/// `show_rows` 会把滚动位置钳制在「内容高度 − 视口高度」，内容刚好等于
/// 可视行数时，最后一行永远无法对齐到顶部，首行与末行都只剩半截。补一屏
/// 空行后任意一行都能滚到行边界，滚动时不再出现切半的棋子编号。
#[must_use]
pub fn move_list_padding_rows(viewport_height: f32, step: f32) -> usize {
    if step <= 0.0 || viewport_height <= 0.0 {
        return 0;
    }
    (viewport_height / step).ceil() as usize + 1
}

/// 对局只读棋谱的行数（每行四手）。
#[must_use]
pub fn game_move_list_rows(count: usize) -> usize {
    count.div_ceil(GAME_MOVE_LIST_COLUMNS)
}

/// 对局只读棋谱面板的高度：24 手（6 行）内完整展示，更长则滚动。
///
/// 行距按全局 `item_spacing.y = 8`（18 pt 标签 + 8 pt 间距）计算，
/// 标题与面板内边距约 44 pt。
#[must_use]
pub fn game_move_list_height(count: usize) -> f32 {
    let rows = game_move_list_rows(count) as f32;
    (rows * (GAME_MOVE_LIST_ROW_HEIGHT + 8.0) + 44.0)
        .clamp(GAME_MOVE_LIST_MIN_HEIGHT, GAME_MOVE_LIST_MAX_HEIGHT)
}

/// 复盘右栏底部棋谱面板高度：按内容行数收缩，宽屏最多 200 pt。
///
/// 上限取「栏高 27%」并钳制 170–200 pt：宽屏 820 高约 200 pt；800×600
/// 紧凑窗口只剩约 554 pt 栏高，缩到 170 pt。短棋谱再按「标题 + 行数」
/// 收缩，避免两手的棋谱占满 200 pt 留下大片空白。
#[must_use]
pub fn review_move_list_height(panel_height: f32, rows: usize) -> f32 {
    let cap = if panel_height <= 0.0 || !panel_height.is_finite() {
        REVIEW_MOVE_LIST_MAX_HEIGHT
    } else {
        (panel_height * REVIEW_MOVE_LIST_FRACTION).clamp(170.0, REVIEW_MOVE_LIST_MAX_HEIGHT)
    };
    let needed = REVIEW_MOVE_LIST_HEADER_HEIGHT + rows as f32 * REVIEW_MOVE_LIST_ROW_STEP;
    needed.min(cap).max(REVIEW_MOVE_LIST_MIN_HEIGHT)
}

/// 复盘「对局信息」的单行输入；返回本帧是否有改动。
///
/// 两个字段一行，800×600 下展开后仍能把分析面板留在首屏。
fn meta_field(
    ui: &mut egui::Ui,
    label: &str,
    hint: &str,
    value: &mut Option<String>,
    width: f32,
) -> bool {
    let mut text = value.clone().unwrap_or_default();
    ui.label(RichText::new(label).size(13.0));
    let response = ui.add_sized(
        [width, 22.0],
        egui::TextEdit::singleline(&mut text)
            .hint_text(hint)
            .char_limit(40),
    );
    if response.changed() {
        *value = (!text.trim().is_empty()).then(|| text.trim().to_owned());
        true
    } else {
        false
    }
}

/// 教练错误类型的固定配色：色条与图例中同一种错误颜色一致。
fn kind_color(kind: ErrorKind) -> egui::Color32 {
    use ErrorKind as K;
    match kind {
        K::MissedCapture => egui::Color32::from_rgb(196, 74, 56),
        K::SelfAtari => egui::Color32::from_rgb(214, 122, 42),
        K::Ladder => egui::Color32::from_rgb(146, 88, 164),
        K::ConnectAndDie => egui::Color32::from_rgb(160, 96, 64),
        K::Captured => egui::Color32::from_rgb(176, 52, 78),
        K::EyeFill => egui::Color32::from_rgb(46, 140, 128),
        K::IgnoredAtari => egui::Color32::from_rgb(196, 92, 122),
        K::PointlessAtari => egui::Color32::from_rgb(132, 140, 52),
        K::EndgameOrder => egui::Color32::from_rgb(64, 112, 176),
        K::LowLineRepeat => egui::Color32::from_rgb(104, 118, 140),
        K::GeneralLoss => egui::Color32::from_rgb(150, 82, 72),
    }
}

/// 完整棋谱右侧的逐手损失：10% 起深红、5% 起橙、其余次要墨色。
///
/// 与左侧 `?!` / `?` / `??` 后缀同一阈值；未分析的手留空。
fn loss_atom(loss: Option<f32>) -> egui::RichText {
    let Some(loss) = loss else {
        return egui::RichText::new("");
    };
    let color = if loss >= 0.10 {
        egui::Color32::from_rgb(170, 58, 38)
    } else if loss >= 0.05 {
        egui::Color32::from_rgb(180, 96, 36)
    } else {
        crate::style::MUTED
    };
    egui::RichText::new(format!("−{:.1}%", loss * 100.0))
        .size(10.5)
        .color(color)
}

/// 计算把窗口拉回显示器可见区域所需的位移（逻辑像素）；无需移动时为零。
///
/// 只处理「右下越界」：越界量超过窗口左上坐标时停在 0，绝不移出屏幕外。
/// `monitor` 是窗口所在显示器的尺寸；未知（0）时不做任何移动。
#[must_use]
pub fn placement_correction(outer: egui::Rect, monitor: egui::Vec2) -> egui::Vec2 {
    if monitor.x <= 0.0 || monitor.y <= 0.0 || outer.width() <= 0.0 || outer.height() <= 0.0 {
        return egui::Vec2::ZERO;
    }
    let overflow_x = (outer.max.x - monitor.x).max(0.0);
    let dx = if overflow_x > 0.0 {
        (-overflow_x).max(-outer.min.x)
    } else {
        0.0
    };
    let usable_bottom = monitor.y - WINDOW_BOTTOM_RESERVE;
    let overflow_y = (outer.max.y - usable_bottom).max(0.0);
    let dy = if overflow_y > 0.0 {
        (-overflow_y).max(-outer.min.y)
    } else {
        0.0
    };
    egui::Vec2::new(dx, dy)
}

/// 窗口比显示器还大时，返回可用的窗口尺寸；已放得下则返回 `None`。
///
/// 显示器只有 1024×600 这类小屏时，默认 1280×860 窗口会让右侧设置栏与
/// 底部按钮永久落在屏幕外。这里给标题栏与任务栏留出固定余量。
#[must_use]
pub fn window_size_fit(outer: egui::Rect, monitor: egui::Vec2) -> Option<egui::Vec2> {
    if monitor.x <= 0.0 || monitor.y <= 0.0 || outer.width() <= 0.0 || outer.height() <= 0.0 {
        return None;
    }
    let available = egui::Vec2::new((monitor.x - 32.0).max(320.0), (monitor.y - 88.0).max(240.0));
    if outer.width() <= available.x && outer.height() <= available.y {
        return None;
    }
    Some(egui::Vec2::new(
        outer.width().min(available.x),
        outer.height().min(available.y),
    ))
}

/// 关闭窗口时应记录哪个逻辑尺寸。
///
/// 最大化/全屏/最小化时返回 `None`，保留上次的普通窗口尺寸；几何未知或
/// 非正尺寸也返回 `None`，避免把退化的尺寸写进设置。
#[must_use]
pub fn remembered_window_size(
    size: Option<egui::Vec2>,
    maximized: bool,
    fullscreen: bool,
    minimized: bool,
) -> Option<egui::Vec2> {
    if maximized || fullscreen || minimized {
        return None;
    }
    let size = size?;
    if size.x > 0.0 && size.y > 0.0 && size.x.is_finite() && size.y.is_finite() {
        Some(size)
    } else {
        None
    }
}

/// 字体探测决定的有效语言：找不到中文字体时绝不进入中文模式，避免方框乱码。
#[must_use]
pub fn effective_language(requested: Language, stored: Language, font_ok: bool) -> Language {
    if requested == Language::En || stored == Language::En {
        Language::En
    } else if font_ok {
        Language::Zh
    } else {
        Language::En
    }
}

/// 启动时「继续上一局」卡片的数据。
#[derive(Debug, Clone)]
pub struct ResumeCard {
    /// 可继续的已校验存档；`None` 表示不能继续。
    pub loaded: Option<LoadedAutosave>,
    /// 存档存在但恢复失败的原因。
    pub error: Option<String>,
    /// 损坏/版本不符等读取警告；文件会保留。
    pub warning: Option<String>,
}

impl ResumeCard {
    /// 是否可以继续上一局。
    #[must_use]
    pub fn can_resume(&self) -> bool {
        self.loaded.is_some()
    }

    /// 卡片是否会在界面上占用空间（可继续、恢复失败或损坏警告）。
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.loaded.is_some() || self.error.is_some() || self.warning.is_some()
    }

    fn summary_lines(&self, lang: Language, catalog: &BotCatalog) -> Vec<String> {
        let Some(loaded) = &self.loaded else {
            return Vec::new();
        };
        let l = lang.labels();
        let side = match loaded.human {
            Color::Black => l.black_side,
            Color::White => l.white_side,
        };
        // 存档只存稳定 id；展示时按当前语言解析成可读名称与等级。
        let opponent = loaded.opponent.as_deref().map_or_else(
            || String::from(l.hotseat),
            |id| {
                catalog
                    .get(id)
                    .map_or_else(|| id.to_owned(), |profile| profile_label(profile, lang))
            },
        );
        vec![
            format!(
                "{} {}×{} · {} · {} {}",
                l.board,
                loaded.config.size,
                loaded.config.size,
                i18n::ruleset(lang.app(), loaded.config.ruleset),
                l.moves,
                loaded.game.move_number(),
            ),
            format!("{}: {opponent} · {side}", l.opponent),
            format!(
                "{}: {}",
                l.saved_at,
                local_data::format_utc(loaded.saved_at),
            ),
        ]
    }
}

/// 由读取结果构造继续卡片：损坏只给警告，恢复失败则禁用继续。
#[must_use]
pub fn resume_card(load: AutosaveLoad) -> ResumeCard {
    let Some(file) = load.saved else {
        return ResumeCard {
            loaded: None,
            error: None,
            warning: load.warning,
        };
    };
    match file.restore() {
        Ok(loaded) => ResumeCard {
            loaded: Some(loaded),
            error: None,
            warning: None,
        },
        Err(error) => ResumeCard {
            loaded: None,
            error: Some(error),
            warning: None,
        },
    }
}

/// 保存对话框的默认文件名：`weiqi-<日期>-vs-<对手|hotseat>.sgf`。
#[must_use]
pub fn default_save_name(date: &str, opponent: Option<&str>) -> String {
    let date = sanitize_file_component(date);
    let date = if date.is_empty() {
        String::from("unknown-date")
    } else {
        date
    };
    let opponent = opponent
        .map(sanitize_file_component)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| String::from("hotseat"));
    format!("weiqi-{date}-vs-{opponent}.sgf")
}

fn sanitize_file_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    sanitized.trim_matches('-').to_owned()
}

/// 对局操作按钮的可用性。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiState {
    /// 可以在棋盘落子。
    pub can_play: bool,
    pub can_pass: bool,
    pub can_resign: bool,
    /// 终局后按 R 表示进入复盘。
    pub can_review: bool,
    /// 可以悔棋；AI 思考中也允许（撤销会作废在途的走子请求）。
    pub can_undo: bool,
    pub can_hint: bool,
    pub can_save: bool,
    pub can_requeue: bool,
    /// AI 正在思考（非人类回合且对局未结束）。
    pub thinking: bool,
    /// 双 Pass 后、确认前的死子协商阶段。
    pub scoring: bool,
    /// 对局已暂停：时钟冻结，落子与操作禁用。
    pub paused: bool,
    /// 可以暂停或继续（终局、计分、思考与对话框之外）。
    pub can_pause: bool,
}

/// 由只读视图推导按钮状态；纯函数便于单测。
///
/// `human` 是人类执子颜色，`ai` 表示是否存在 AI 对手（热座为 `false`）。
/// AI 思考中即「有 AI、轮到对方、未终局也未计分」，据此禁用落子与操作。
#[must_use]
pub fn ui_state(
    view: &ViewModel,
    human: Color,
    move_count: u32,
    ai: bool,
    paused: bool,
) -> UiState {
    let ended = view.result.is_some();
    let scoring = view.scoring.is_some();
    let dialog = view.dialog.is_some();
    let active = active_color(view).unwrap_or(human);
    let thinking = ai && !ended && !scoring && active != human;
    let can_pause = !ended && !scoring && !dialog && !thinking;
    let live = !ended && !scoring && !dialog && !thinking && !paused;
    // 悔棋在 AI 思考中也允许：撤销人类刚下的一手会同时作废在途走子请求，
    // 迟到的引擎结果按请求号丢弃（见 `LocalApp::undo_effect`），不会落到新局面上。
    let can_undo = !ended && !scoring && !dialog && !paused && move_count > 0;
    UiState {
        can_play: live,
        can_pass: live,
        can_resign: live,
        can_review: ended,
        can_undo,
        can_hint: live,
        // 终局后仍允许保存（哪怕零手认输）；计分阶段也允许保存当前局面。
        can_save: !dialog && (ended || move_count > 0),
        can_requeue: ended,
        thinking,
        scoring,
        paused,
        can_pause: can_pause || paused,
    }
}

/// 快捷键是否被当前界面状态允许；方向键、候选、坐标与退出不受限。
///
/// 与工具栏按钮共用 [`UiState`]，防止 AI 思考或确认框打开时用键盘绕过禁用。
#[must_use]
fn key_allowed(state: &UiState, key: Key, dialog_open: bool) -> bool {
    match key {
        Key::Pass => state.can_pass,
        // 终局后 R 不再是认输，而是进入复盘；两者共用同一个快捷键。
        Key::Resign => state.can_resign || state.can_review,
        Key::Undo => state.can_undo,
        Key::Requeue => state.can_requeue,
        Key::Save => state.can_save,
        Key::Hint => state.can_hint,
        Key::Pause => state.can_pause,
        Key::Help => !dialog_open,
        _ => true,
    }
}

/// 会话提示的着色：成功用信息色，失败/降级用警告色。
fn notice_color(level: NoticeLevel) -> egui::Color32 {
    match level {
        NoticeLevel::Info => INFO,
        NoticeLevel::Warning => WARNING,
    }
}

/// 提示是否已出现在状态栏文本中；紧凑模式会隐藏第三行，按实际显示判断。
///
/// 会话提示会同时写入 `LocalApp` 状态栏与 `GameSession.notices`，侧栏若再画一次
/// 就会重复（保存成功、继续对局等）。这里以状态栏为准去重。
/// 语言开关上「切到中文」的文案。
///
/// 英文模式按设计不加载 CJK 字体，若仍写「中文」会显示成方框；因此英文
/// 界面用 Latin 文案「Chinese」，切回中文后再显示「中文」。
#[must_use]
fn language_toggle_label(lang: AppLanguage) -> &'static str {
    match lang {
        AppLanguage::Zh => "中文",
        AppLanguage::En => "Chinese",
    }
}

/// 棋盘四周留给坐标文字的边距。
///
/// 木面最外圈棋路内侧留 [`BOARD_EDGE_CELLS`] 个格距给边上的棋子；
/// 坐标文字贴在木面外侧 [`LABEL_GAP_CELLS`] 个格距处，再向外占一个字号
/// （`step*0.38`，夹在 9–18 px）。`step` 依赖边距，迭代三次即收敛，
/// 避免 800×600 等小窗口下棋盘上沿坐标被裁。
#[must_use]
pub fn board_margin(side: f32, size: u8, compact: bool) -> f32 {
    let size = size.max(2);
    let min_margin = if compact { 12.0 } else { 18.0 };
    let mut margin = (side * 0.9 / (f32::from(size) + 0.8)).max(min_margin);
    for _ in 0..3 {
        let wood = (side - margin * 2.0).max(0.0);
        let step = (wood / (f32::from(size - 1) + 2.0 * BOARD_EDGE_CELLS)).max(0.0);
        margin = margin.max(step * LABEL_GAP_CELLS + (step * 0.38).clamp(9.0, 18.0));
    }
    margin
}

/// 棋盘画布本帧的布局标志。
#[derive(Debug, Clone, Default)]
struct CanvasFlags {
    /// 紧凑模式：缩小棋盘边距。
    compact: bool,
    /// 确认框刚打开：把焦点移到「确认」按钮。
    focus_dialog: bool,
    /// 刚落子的弹出动画：落子点与 0..1 的进度。
    pop: Option<(weiqi_core::Point, f32)>,
    /// 被提棋子淡出：位置、颜色与 0..1 的进度。
    fading: Vec<(Point, Color, f32)>,
    /// 对局侧栏悬停候选的变化预览（点列与首手颜色）。
    variation: Option<(Vec<Point>, Color)>,
}

/// 对局侧栏本帧产生的动作。
#[derive(Debug, Clone, Default)]
struct InfoOutcome {
    /// 结果页要求回到开局前设置页。
    wants_setup: bool,
    /// 用户点击了对局内语言按钮。
    lang: Option<AppLanguage>,
    /// 用户切换了高对比开关。
    theme: Option<AppTheme>,
    /// 用户切换了落子音效开关。
    sound: Option<bool>,
    /// 用户切换了实时胜率开关。
    winrate: Option<bool>,
    /// 用户打开了换对手弹窗。
    change_opponent: bool,
    /// 结果页要求进入复盘并自动分析。
    wants_quality: bool,
    /// 悬停候选的变化点，供同帧棋盘预览；移开即清空。
    pv_preview: Option<Vec<Point>>,
}

/// 后台准备引擎的任务；结果通过通道回传，避免阻塞界面线程。
enum PendingLaunch {
    /// 新开一局。
    New {
        /// 准备线程回传的引擎集合。
        rx: Receiver<PreparedEngines>,
        /// 准备成功后用于构造会话的配置。
        config: SessionConfig,
        /// 开始准备的时刻，用于显示等待时长。
        started: Instant,
    },
    /// 从自动存档继续对局。
    Resume {
        rx: Receiver<PreparedEngines>,
        /// 留在界面线程的存档数据，收到引擎后才构造会话。
        loaded: Box<LoadedAutosave>,
        lang: AppLanguage,
        theme: AppTheme,
        coordinates: bool,
        started: Instant,
    },
    /// 从复盘局面继续人机对弈。
    Practice {
        rx: Receiver<PreparedEngines>,
        /// 复盘当时构造的会话配置（尺寸/贴目/对手）。
        config: SessionConfig,
        /// 复盘当前局面的完整历史，收到引擎后重建可继续落子的对局。
        state: Box<weiqi_core::GameState>,
        started: Instant,
    },
}

impl PendingLaunch {
    /// 准备线程的回传通道。
    fn rx(&self) -> &Receiver<PreparedEngines> {
        match self {
            Self::New { rx, .. } | Self::Resume { rx, .. } | Self::Practice { rx, .. } => rx,
        }
    }

    /// 开始准备的时刻。
    fn started(&self) -> Instant {
        match self {
            Self::New { started, .. }
            | Self::Resume { started, .. }
            | Self::Practice { started, .. } => *started,
        }
    }

    /// 是否为恢复存档任务。
    fn is_resume(&self) -> bool {
        matches!(self, Self::Resume { .. })
    }
}

/// 当前行棋方；球员栏缺失时返回 `None`。
fn active_color(view: &ViewModel) -> Option<Color> {
    if view.black.as_ref().is_some_and(|player| player.active) {
        Some(Color::Black)
    } else if view.white.as_ref().is_some_and(|player| player.active) {
        Some(Color::White)
    } else {
        None
    }
}

/// 复盘退出确认的目标：关闭窗口，或返回开局/棋谱库。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewExit {
    Window,
    Leave,
}

/// GUI 应用状态。
pub struct GuiApp {
    lang: Language,
    session: Option<GameSession>,
    setup: Option<SetupState>,
    /// 启动/回到设置页时读取的自动存档卡片。
    resume: Option<ResumeCard>,
    palette: Palette,
    last_tick: Instant,
    last_notice: Option<SessionNotice>,
    probe_fonts: bool,
    forced_english: bool,
    /// 窗口关闭已处理，避免重复写自动存档。
    close_handled: bool,
    /// 上一帧是否已有确认框，用于打开时把焦点移到「确认」。
    dialog_open_last: bool,
    /// 已检查过初始窗口位置；只在拿到显示器信息后置位一次。
    window_placement_checked: bool,
    /// 最近一次非最大化/全屏/最小化的窗口逻辑尺寸，退出时写回设置。
    last_regular_size: Option<egui::Vec2>,
    /// 正在后台准备的启动任务；`None` 表示没有待处理启动。
    pending_launch: Option<PendingLaunch>,
    /// 当前复盘会话；存在时界面只显示复盘。
    review: Option<ReviewSession>,
    /// 棋谱库；存在时界面只显示归档列表。
    gallery: Option<GalleryState>,
    /// 棋谱库中等待确认删除的条目（id、展示文案）。
    gallery_delete: Option<(String, String)>,
    /// 棋谱库搜索框内容；退出棋谱库时清空。
    gallery_query: String,
    /// 棋谱库排序方式。
    gallery_sort: GallerySort,
    /// 战绩页；存在时界面只显示本机统计。
    record: Option<RecordState>,
    /// 设置页「等级说明」弹窗是否打开。
    rank_help: bool,
    /// 上一帧推进复盘分析的时刻。
    review_tick: Instant,
    /// 复盘分析图当前显示的曲线；只影响绘制，不改变当前手索引。
    review_curve: CurveMode,
    /// 完整棋谱列表待应用的滚动偏移；当前手滚出视野时设置一次。
    review_move_list_offset: Option<f32>,
    /// 当前复盘来源的 SGF 路径；从磁盘打开时用于「保存」对话框沿用原文件名。
    review_source: Option<PathBuf>,
    /// 复盘注释草稿；光标换手时按当前节点重新载入。
    review_comment: String,
    /// 上一帧注释输入框是否持有键盘焦点。
    review_comment_focus: bool,
    /// 请求把焦点移入注释输入框（`C` 或按钮）。
    review_focus_comment: bool,
    /// 复盘是否正在自动播放（Space 或侧栏按钮切换）。
    review_autoplay: bool,
    /// 自动播放下一手的时刻；暂停时忽略。
    review_autoplay_next: Instant,
    /// 教练面板刚打开或报告更新：若其内容不在滚动视口内，滚动到教练标题。
    review_coach_scroll: bool,
    /// 上一帧教练报告的内容指纹；变化时重新检查可见性。
    review_coach_signature: Option<(usize, usize, usize)>,
    /// 当前配色模式；复盘与设置页共享。
    theme: AppTheme,
    /// 复盘期间请求退出，等待用户确认是否保存；区分关窗口与返回上级。
    review_exit_prompt: Option<ReviewExit>,
    /// 复盘「从这手续弈」确认框是否打开。
    review_continue_prompt: bool,
    /// 续弈失败原因；在复盘里以弹窗展示。
    review_practice_error: Option<String>,
    /// 用户已确认退出，下一次关闭请求不再拦截。
    allow_close: bool,
    /// 设置页的引擎管理弹窗。
    engines: EngineManager,
    /// 对局中的换对手弹窗。
    opponent_modal: bool,
    /// 已见手数，用于触发落子动画。
    seen_moves: u32,
    /// 落子动画开始时刻。
    move_anim: Option<Instant>,
    /// 上一帧的棋子快照，用于计算被提棋子。
    last_stones: Vec<(weiqi_core::Point, Color)>,
    /// 提子淡出动画：被提棋子与开始时刻。
    capture_anim: Option<(Vec<(weiqi_core::Point, Color)>, Instant)>,
    /// 落子音效输出；设备不可用时静默降级。
    sound: Sound,
    /// 复盘分析强度（秒）；只提供快/标准/深三档。
    review_seconds: u32,
    /// 复盘自动播放速度（百分比）；只提供慢/常速/快三档。
    review_speed: u32,
    /// 自动化截图：目标文件与触发时刻；正常运行为 `None`。
    shot: Option<(PathBuf, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTORESUME` 存在时启动后直接继续自动存档。
    auto_resume: bool,
    /// 测试钩子：`WEIQI_GUI_AUTOAGREE` 存在时在计分局面自动同意一次。
    auto_agree: bool,
    /// 测试钩子：`WEIQI_GUI_AUTOHELP` 存在时进入对局/复盘后打开一次帮助浮层。
    auto_help: bool,
    /// 测试钩子：`WEIQI_GUI_AUTOCOACH` 存在时进入复盘后打开一次教练面板。
    auto_coach: bool,
    /// 测试钩子：`WEIQI_GUI_AUTOPERSPECTIVE` 存在时进入复盘后切到白方视角。
    auto_perspective: bool,
    /// 测试钩子：`WEIQI_GUI_AUTOSCROLL` 把复盘信息区固定在指定滚动偏移。
    auto_scroll: Option<f32>,
    /// 测试钩子：`WEIQI_GUI_AUTOPVHOVER=<rank>` 让指定候选按悬停处理，
    /// 用于截图取证变化虚影。
    auto_pv_hover: Option<u8>,
    /// 测试钩子：`WEIQI_GUI_AUTOMETA` 存在时默认展开「对局信息」。
    auto_meta: bool,
    /// 测试钩子：`WEIQI_GUI_AUTOEXITREVIEW_MS` 到点后发送一次 `Key::Quit`。
    auto_exit_review: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOLEAVE_MS` 到点后弹出「退出复盘？」确认框。
    auto_leave_prompt: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOCOMMENT` 到点后把文本写进当前手注释。
    auto_comment: Option<(String, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTOSAVE_TO` 到点后跳过对话框，直接保存到指定路径。
    auto_save_to: Option<(PathBuf, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTORESIGN_MS` 到点后发送一次 `Key::Resign`。
    auto_resign: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTORESIGN_CONFIRM_MS` 到点后确认认输对话框。
    auto_resign_confirm: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOQUALITY_MS` 到点后在结果页点「复盘并分析」。
    auto_quality: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOUNDO_MS` 到点后发送一次 `Key::Undo`。
    auto_undo: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTODELETE` 在棋谱库打开删除确认。
    auto_delete: bool,
    /// 测试钩子：`WEIQI_GUI_AUTOENTER_MS` 到点后注入一次 Enter，验证键盘开局。
    auto_enter: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOMOVE=<x>,<y>` 到点后点击一次指定交叉点。
    auto_move: Option<(weiqi_core::Point, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTOHINT_MS` 到点后在对局里请求一次提示。
    auto_hint: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOPRACTICE_MS` 到点后在复盘里进入错题重练。
    auto_practice: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOVARIATION=<x>,<y>` 到点后重练试下一手。
    auto_variation: Option<(weiqi_core::Point, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTOBRANCH=next|prev` 到点后切换一次兄弟分支。
    auto_branch: Option<(Key, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTOCONTINUE_MS` 到点后打开「从这手续弈？」确认框。
    auto_continue_prompt: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOCONTINUE_CONFIRM_MS` 到点后直接开始续弈。
    auto_continue_confirm: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTORIGHT=<n>` 到点后连按 n 次右键，跳到第 n 手。
    auto_right: Option<(u32, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTODEEP_MS` 到点后开始整局深度分析。
    auto_deep: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOPROMOTE_MS` 到点后把当前变化设为主线。
    auto_promote: Option<Instant>,
    /// 测试钩子：`WEIQI_GUI_AUTOMARK=triangle|square|circle|cross|label`。
    auto_mark: Option<(MarkTool, Instant)>,
    /// 测试钩子：`WEIQI_GUI_AUTOMARK_CLICK=<x>,<y>` 到点后在当前节点切换标记。
    auto_mark_click: Option<(weiqi_core::Point, Instant)>,
    /// 从结果页点「复盘并分析」后，进入复盘时自动打开教练并开始整局扫描。
    review_auto_quality: bool,
}

impl GuiApp {
    /// 创建应用：进入开局前设置页；失败时显示可行动错误而不是 panic。
    #[must_use]
    pub fn new(cc: &eframe::CreationContext<'_>, requested: Language) -> Self {
        let mut setup = SetupState::load();
        let stored = Language::from_app(setup.settings.language);
        // 英文界面也尝试加载 CJK：对手名、棋谱元数据仍可能是中文，缺字会变方框；
        // 系统没有中文字体时英文界面照常工作，只是中文数据无法显示。
        let font_path = fonts::install_fonts(&cc.egui_ctx);
        let font_ok = font_path.is_some();
        let wants_zh = requested == Language::Zh || stored == Language::Zh;
        crate::style::install(&cc.egui_ctx);
        let lang = effective_language(requested, stored, font_ok);
        let forced_english = lang == Language::En;
        if forced_english {
            setup.settings.language = AppLanguage::En;
        }

        let theme = setup.settings.theme();
        let palette = palette_for(theme);
        let setup_sound = setup.settings.sound;
        let review_seconds = setup.settings.review_seconds;
        let review_speed = setup.settings.review_speed;
        let notice = if wants_zh && !font_ok {
            Some(String::from(NO_CJK_FONT_EN))
        } else {
            setup.warning_for(lang.app())
        };
        cc.egui_ctx
            .send_viewport_cmd(egui::ViewportCommand::Title(lang.window_title().to_owned()));

        let mut app = Self {
            lang,
            session: None,
            setup: Some(setup),
            resume: Some(resume_card(AutosaveFile::load())),
            palette,
            last_tick: Instant::now(),
            last_notice: notice.map(SessionNotice::warning),
            probe_fonts: font_path.is_some(),
            forced_english,
            close_handled: false,
            dialog_open_last: false,
            window_placement_checked: false,
            last_regular_size: None,
            pending_launch: None,
            review: None,
            gallery: None,
            gallery_delete: None,
            gallery_query: String::new(),
            gallery_sort: GallerySort::Newest,
            record: None,
            rank_help: false,
            review_tick: Instant::now(),
            review_curve: CurveMode::default(),
            review_move_list_offset: None,
            review_source: None,
            review_comment: String::new(),
            review_comment_focus: false,
            review_focus_comment: false,
            review_autoplay: false,
            review_autoplay_next: Instant::now(),
            review_coach_scroll: false,
            review_coach_signature: None,
            theme,
            review_exit_prompt: None,
            review_continue_prompt: false,
            review_practice_error: None,
            allow_close: false,
            engines: EngineManager::default(),
            opponent_modal: false,
            seen_moves: 0,
            move_anim: None,
            last_stones: Vec::new(),
            capture_anim: None,
            sound: Sound::new(setup_sound),
            review_seconds,
            review_speed,
            shot: screenshot_request(),
            auto_resume: std::env::var_os("WEIQI_GUI_AUTORESUME").is_some(),
            auto_agree: std::env::var_os("WEIQI_GUI_AUTOAGREE").is_some(),
            auto_help: std::env::var_os("WEIQI_GUI_AUTOHELP").is_some(),
            auto_coach: std::env::var_os("WEIQI_GUI_AUTOCOACH").is_some(),
            auto_perspective: std::env::var_os("WEIQI_GUI_AUTOPERSPECTIVE").is_some(),
            auto_scroll: std::env::var("WEIQI_GUI_AUTOSCROLL")
                .ok()
                .and_then(|value| value.parse::<f32>().ok()),
            auto_pv_hover: std::env::var("WEIQI_GUI_AUTOPVHOVER")
                .ok()
                .and_then(|value| value.parse::<u8>().ok()),
            auto_meta: std::env::var_os("WEIQI_GUI_AUTOMETA").is_some(),
            auto_exit_review: std::env::var("WEIQI_GUI_AUTOEXITREVIEW_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_leave_prompt: std::env::var("WEIQI_GUI_AUTOLEAVE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_continue_prompt: std::env::var("WEIQI_GUI_AUTOCONTINUE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_continue_confirm: std::env::var("WEIQI_GUI_AUTOCONTINUE_CONFIRM_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_right: std::env::var("WEIQI_GUI_AUTORIGHT")
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .map(|steps| {
                    let delay = std::env::var("WEIQI_GUI_AUTORIGHT_MS")
                        .ok()
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or(2500)
                        .min(120_000);
                    (
                        steps.min(1_000),
                        Instant::now() + Duration::from_millis(delay),
                    )
                }),
            auto_deep: std::env::var("WEIQI_GUI_AUTODEEP_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_promote: std::env::var("WEIQI_GUI_AUTOPROMOTE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_mark: auto_mark_request(),
            auto_mark_click: auto_mark_click_request(),
            review_auto_quality: false,
            auto_comment: std::env::var("WEIQI_GUI_AUTOCOMMENT").ok().map(|text| {
                let delay = std::env::var("WEIQI_GUI_AUTOCOMMENT_MS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(5000)
                    .min(120_000);
                (text, Instant::now() + Duration::from_millis(delay))
            }),
            auto_save_to: std::env::var_os("WEIQI_GUI_AUTOSAVE_TO").map(|path| {
                let delay = std::env::var("WEIQI_GUI_AUTOSAVE_TO_MS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(7000)
                    .min(120_000);
                (
                    PathBuf::from(path),
                    Instant::now() + Duration::from_millis(delay),
                )
            }),
            auto_resign: std::env::var("WEIQI_GUI_AUTORESIGN_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_resign_confirm: std::env::var("WEIQI_GUI_AUTORESIGN_CONFIRM_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_quality: std::env::var("WEIQI_GUI_AUTOQUALITY_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_undo: std::env::var("WEIQI_GUI_AUTOUNDO_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_delete: std::env::var_os("WEIQI_GUI_AUTODELETE").is_some(),
            auto_enter: std::env::var("WEIQI_GUI_AUTOENTER_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_move: auto_move_request(),
            auto_hint: std::env::var("WEIQI_GUI_AUTOHINT_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_practice: std::env::var("WEIQI_GUI_AUTOPRACTICE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms.min(120_000))),
            auto_variation: auto_variation_request(),
            auto_branch: auto_branch_request(),
        };
        // 测试钩子：锁屏下无法点击设置页的「棋谱库」，直接以棋谱库作为首屏。
        if std::env::var_os("WEIQI_GUI_AUTOGALLERY").is_some() {
            app.gallery = Some(GalleryState::load());
        }
        // 测试钩子：同上，直接以「战绩」作为首屏。
        if std::env::var_os("WEIQI_GUI_AUTORECORD").is_some() {
            app.record = Some(RecordState::load());
        }
        // 测试钩子：设置页的「引擎…」需要鼠标点击，锁屏取证时直接打开弹窗。
        if std::env::var_os("WEIQI_GUI_AUTOENGINE").is_some() {
            let (size, komi) = app.setup.as_ref().map_or((19, 7.5), |setup| {
                (setup.settings.board_size, setup.settings.komi)
            });
            app.engines.open(size, komi);
        }
        // 测试钩子：设置页的「等级说明」同样需要点击，锁屏取证时直接打开。
        if std::env::var_os("WEIQI_GUI_AUTORANKHELP").is_some() {
            app.rank_help = true;
        }
        app
    }

    /// 首帧把窗口移回显示器可见区域，避免底部操作面板落在屏幕外。
    ///
    /// 部分桌面会把新窗口放在级联偏下的位置；窗口底边一旦超出显示器，
    /// 「开始对局 / 继续上一局」就会在屏幕外且点不到。这里只在确实越界时
    /// 平移，且平移后不会越过屏幕左上边界（不跨显示器）。
    fn clamp_window_placement(&mut self, ctx: &egui::Context) {
        if self.window_placement_checked {
            return;
        }
        let (outer, monitor) = ctx.input(|input| {
            let viewport = input.viewport();
            (viewport.outer_rect, viewport.monitor_size)
        });
        let (Some(outer), Some(monitor)) = (outer, monitor) else {
            // 首帧可能还拿不到几何信息，下一帧再试。
            return;
        };
        self.window_placement_checked = true;
        let mut outer = outer;
        if let Some(size) = window_size_fit(outer, monitor) {
            // 显示器比默认窗口还小时，先缩到工作区，再按新尺寸校正位置，
            // 否则右下角按钮会永久落在屏幕外。
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            outer.max = outer.min + size;
        }
        let delta = placement_correction(outer, monitor);
        if delta != egui::Vec2::ZERO {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(outer.min + delta));
        }
    }

    /// 测试钩子：设置 `WEIQI_GUI_AUTORESUME` 时，首帧直接继续上一局。
    fn maybe_auto_resume(&mut self) {
        if !self.auto_resume || self.session.is_some() {
            return;
        }
        self.auto_resume = false;
        if let Some(loaded) = self.resume.as_mut().and_then(|card| card.loaded.take()) {
            self.resume_game(loaded);
        }
    }

    /// 测试钩子：设置 `WEIQI_GUI_AUTOAGREE` 时，进入计分后自动同意一次。
    ///
    /// 结果页不写自动存档，锁屏下无法通过点击走到终局；该钩子复用
    /// 与「同意」按钮完全相同的按键事件，仅用于截取结果页取证。
    fn maybe_auto_agree(&mut self) {
        if !self.auto_agree {
            return;
        }
        let scoring = self
            .session
            .as_ref()
            .is_some_and(|session| session.app().is_scoring());
        if !scoring {
            return;
        }
        self.auto_agree = false;
        if let Some(session) = self.session.as_mut() {
            session.handle(Event::Key(Key::Enter));
        }
    }

    /// 测试钩子：`WEIQI_GUI_AUTOMOVE` 到点后在棋盘上点击一次指定交叉点。
    ///
    /// 走 [`crate::session::GameSession::click`] 的「先移动光标、再点同点落子」
    /// 语义；会话尚未建立时继续等待，便于配合 `WEIQI_GUI_AUTOENTER_MS` 使用。
    fn maybe_auto_move(&mut self, ctx: &egui::Context) {
        let Some((point, at)) = self.auto_move else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.auto_move = None;
        session.click(point);
    }

    /// 测试钩子：`WEIQI_GUI_AUTOHINT_MS` 到点后发送一次提示请求。
    fn maybe_auto_hint(&mut self, ctx: &egui::Context) {
        let Some(at) = self.auto_hint else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.auto_hint = None;
        session.handle(Event::Key(Key::Hint));
        ctx.request_repaint();
    }

    /// 测试钩子：`WEIQI_GUI_AUTORESIGN_MS` 到点后发送一次认输，
    /// 用于锁屏截取确认弹窗（确认/取消仍由真实按钮与 Enter/Esc 驱动）。
    fn maybe_auto_resign(&mut self, ctx: &egui::Context) {
        let Some(at) = self.auto_resign else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.auto_resign = None;
        session.handle(Event::Key(Key::Resign));
    }

    /// 测试钩子：`WEIQI_GUI_AUTORESIGN_CONFIRM_MS` 到点后按 Enter 确认认输。
    ///
    /// 仅用于结果页取证：配合 `AUTORESIGN_MS` 走完「认输 → 确认 → 结果页」。
    fn maybe_auto_resign_confirm(&mut self, ctx: &egui::Context) {
        let Some(at) = self.auto_resign_confirm else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        if session.view().dialog.is_none() {
            // 确认框还没出现时继续等，避免 Enter 变成落子。
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        self.auto_resign_confirm = None;
        session.handle(Event::Key(Key::Enter));
    }

    /// 测试钩子：`WEIQI_GUI_AUTOQUALITY_MS` 到点后在结果页进入「复盘并分析」。
    ///
    /// 复用与按钮相同的路径：终局后的 Resign 进入复盘，并置自动分析标记。
    fn maybe_auto_quality(&mut self, ctx: &egui::Context) {
        let Some(at) = self.auto_quality else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        if session.view().result.is_none() {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        self.auto_quality = None;
        session.handle(Event::Key(Key::Resign));
        self.review_auto_quality = true;
    }

    /// 测试钩子：`WEIQI_GUI_AUTOUNDO_MS` 到点后发送一次悔棋，
    /// 用于在 AI 思考中撤销人类刚落的一手并作废在途请求。
    fn maybe_auto_undo(&mut self, ctx: &egui::Context) {
        let Some(at) = self.auto_undo else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.auto_undo = None;
        session.handle(Event::Key(Key::Undo));
    }

    /// 测试钩子：`WEIQI_GUI_AUTOHELP` 在会话建立后发送一次 `Key::Help`。
    ///
    /// 与「快捷键与帮助」链接走同一事件；对局与复盘都适用，只用于锁屏下
    /// 截取帮助浮层。
    fn maybe_auto_help(&mut self) {
        if !self.auto_help {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            self.auto_help = false;
            session.handle(Event::Key(Key::Help));
        } else if let Some(review) = self.review.as_mut() {
            self.auto_help = false;
            review.handle(Key::Help);
        }
    }

    /// 测试钩子：`WEIQI_GUI_AUTOCOACH` 在复盘建立后发送一次 `Key::Coach`。
    ///
    /// 只用于截取教练面板；对局中没有教练面板，因此忽略。
    fn maybe_auto_coach(&mut self) {
        if !self.auto_coach {
            return;
        }
        if let Some(review) = self.review.as_mut() {
            self.auto_coach = false;
            review.handle(Key::Coach);
        }
    }

    /// 测试钩子：`WEIQI_GUI_AUTOPERSPECTIVE` 在复盘建立后切到白方视角。
    ///
    /// 只用于截取视角按钮及其翻转后的读数；对局中没有分析视角，因此忽略。
    fn maybe_auto_perspective(&mut self) {
        if !self.auto_perspective {
            return;
        }
        if let Some(review) = self.review.as_mut() {
            self.auto_perspective = false;
            review.handle(Key::TogglePerspective);
        }
    }

    /// 测试钩子：`WEIQI_GUI_AUTOPRACTICE_MS` 到点后进入错题重练。
    ///
    /// 重练需要已完成至少两手的真实损失；调用方应把时间排在整盘扫描之后。
    fn maybe_auto_practice(&mut self, ctx: &egui::Context) {
        let Some(at) = self.auto_practice else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(review) = self.review.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.auto_practice = None;
        review.handle(Key::Practice);
    }

    /// 测试钩子：`WEIQI_GUI_AUTOVARIATION` 到点后在重练里试下一手。
    ///
    /// 走「移动光标 + Enter」的键盘路径，与分析回填后的改对判断连成闭环。
    fn maybe_auto_variation(&mut self, ctx: &egui::Context) {
        let Some((point, at)) = self.auto_variation else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(review) = self.review.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.auto_variation = None;
        review.set_cursor(point);
        review.handle(Key::Enter);
    }

    /// 测试钩子：`WEIQI_GUI_AUTOBRANCH` 到点后切换一次兄弟分支。
    ///
    /// 与 `[` / `]` 走同一个按键路径；会话尚未建立时继续等待。
    fn maybe_auto_branch(&mut self, ctx: &egui::Context) {
        let Some((key, at)) = self.auto_branch else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        let Some(review) = self.review.as_mut() else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        self.auto_branch = None;
        review.handle(key);
    }

    /// 到点后抓取一帧并写成 PPM（`P6`）；供锁屏等无法外部截屏时取证。
    fn maybe_take_screenshot(&mut self, ctx: &egui::Context) {
        let Some((_, at)) = &self.shot else {
            return;
        };
        let now = Instant::now();
        if now < *at {
            ctx.request_repaint_after(*at - now);
            return;
        }
        let Some((path, _)) = self.shot.take() else {
            return;
        };
        ctx.request_repaint();
        ctx.request_screenshot(move |image| {
            let [width, height] = image.size;
            let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
            ppm.reserve(width * height * 3);
            for pixel in &image.pixels {
                ppm.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
            }
            let _ = std::fs::write(&path, ppm);
        });
    }

    fn verify_fonts_once(&mut self, ctx: &egui::Context) {
        if !self.probe_fonts {
            return;
        }
        self.probe_fonts = false;
        if !fonts::fonts_ready(ctx) {
            self.lang = Language::En;
            self.forced_english = true;
            self.last_notice = Some(SessionNotice::warning(NO_CJK_FONT_EN));
            if let Some(setup) = self.setup.as_mut() {
                setup.settings.language = AppLanguage::En;
            }
            if let Some(session) = self.session.as_mut() {
                session.set_language(AppLanguage::En);
                session.handle(Event::Notice(String::from(NO_CJK_FONT_EN)));
            }
            self.persist_settings(|settings| settings.language = AppLanguage::En);
            self.last_notice = Some(SessionNotice::warning(NO_CJK_FONT_EN));
            ctx.set_fonts(egui::FontDefinitions::default());
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                Language::En.window_title().to_owned(),
            ));
        }
    }

    /// 切换到中文前装载 CJK 字体；失败时保持英文并提示，避免方框乱码。
    fn enable_chinese(&mut self, ctx: &egui::Context) -> bool {
        if fonts::install_fonts(ctx).is_some() {
            self.lang = Language::Zh;
            self.forced_english = false;
            self.probe_fonts = true;
            true
        } else {
            self.forced_english = true;
            self.last_notice = Some(SessionNotice::warning(NO_CJK_FONT_EN));
            false
        }
    }

    /// 立即写回一项设置（语言/主题）；失败只提示，不中断对局。
    fn persist_settings(&mut self, update: impl FnOnce(&mut LocalSettings)) {
        let mut loaded = LocalSettings::load();
        update(&mut loaded.settings);
        if let Err(err) = loaded.settings.save() {
            self.last_notice = Some(SessionNotice::warning(err));
        }
    }

    /// 每帧记录当前普通窗口尺寸；最大化/全屏/最小化时保留上次尺寸。
    fn track_window_size(&mut self, ctx: &egui::Context) {
        let (size, maximized, fullscreen, minimized) = ctx.input(|input| {
            let viewport = input.viewport();
            (
                viewport.inner_rect.map(|rect| rect.size()),
                viewport.maximized.unwrap_or(false),
                viewport.fullscreen.unwrap_or(false),
                viewport.minimized.unwrap_or(false),
            )
        });
        if let Some(size) = remembered_window_size(size, maximized, fullscreen, minimized) {
            self.last_regular_size = Some(size);
        }
    }

    /// 把最近记录的普通窗口尺寸写入设置；尺寸未变化时不写盘。
    ///
    /// 退出钩子也会调用一次，覆盖窗内「退出」按钮、标题栏关闭等所有正常
    /// 退出路径，而不依赖某一帧一定收到 `close_requested`。
    fn persist_window_size(&mut self) {
        let Some(size) = self.last_regular_size else {
            return;
        };
        let width = size.x.round();
        let height = size.y.round();
        let mut loaded = LocalSettings::load();
        if loaded.settings.window_size() == Some((width, height)) {
            return;
        }
        loaded.settings.set_window_size(width, height);
        if let Err(err) = loaded.settings.save() {
            self.last_notice = Some(SessionNotice::warning(err));
        }
    }

    fn title_bar(
        &self,
        ui: &mut egui::Ui,
        session: &mut Option<GameSession>,
        ctx: &egui::Context,
    ) -> bool {
        let mut wants_setup = false;
        egui::Panel::top("title_bar").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                // 系统标题栏已显示应用名；页眉只显示当前阶段，避免两行同名。
                let title = if session.is_some() {
                    self.lang.labels().game_header_title
                } else {
                    self.lang.labels().setup_header_title
                };
                ui.label(
                    RichText::new(title)
                        .strong()
                        .size(15.0)
                        .color(crate::style::MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(self.lang.labels().quit).clicked() {
                        if let Some(session) = session.as_mut() {
                            if !session.request_quit() {
                                session.handle(Event::Key(weiqi_client::app_core::Key::Cancel));
                                session.request_quit();
                            }
                        }
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if session.is_some() {
                        ui.separator();
                        // 中途返回设置页：先写自动存档，首页会立即出现「继续上一局」。
                        if ui
                            .button(self.lang.text("设置页", "Setup"))
                            .on_hover_text(self.lang.text(
                                "保存当前对局并返回设置页",
                                "save this game and return to setup",
                            ))
                            .clicked()
                        {
                            wants_setup = true;
                        }
                    }
                });
            });
            ui.add_space(2.0);
        });
        wants_setup
    }

    /// 对局操作按钮；点击等价于发送对应按键。
    fn toolbar(&self, ui: &mut egui::Ui, session: &mut GameSession, state: &UiState) {
        let l = self.lang.labels();
        let buttons = [
            (l.pass_button, state.can_pass, Key::Pass),
            (l.resign_button, state.can_resign, Key::Resign),
            (
                if state.paused {
                    l.unpause_button
                } else {
                    l.pause_button
                },
                state.can_pause,
                Key::Pause,
            ),
            (l.undo_button, state.can_undo, Key::Undo),
            (l.new_game_button, state.can_requeue, Key::Requeue),
            (l.save_button, state.can_save, Key::Save),
            (l.hint_button, state.can_hint, Key::Hint),
        ];
        ui.horizontal_wrapped(|ui| {
            for (label, enabled, key) in buttons {
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    if key == Key::Save {
                        self.prompt_save(session);
                    } else {
                        session.handle(Event::Key(key));
                    }
                }
            }
        });
    }

    /// 打开原生保存对话框；取消只提示，不改变棋局。
    fn prompt_save(&self, session: &mut GameSession) {
        // 已有确认框时不再叠加系统对话框。
        if session.view().dialog.is_some() {
            return;
        }
        let date = local_data::date_utc(local_data::now_unix());
        let name = default_save_name(&date, session.opponent_id());
        let picked = rfd::FileDialog::new()
            .set_file_name(&name)
            .add_filter("SGF", &["sgf"])
            .save_file();
        match picked {
            Some(path) => {
                session.set_save_path(Some(path));
                session.handle(Event::Key(Key::Save));
            }
            None => session.handle(Event::Notice(self.lang.labels().save_cancelled.to_owned())),
        }
    }

    /// 计分卡片：展示计分面板与实时分数，并提供同意/续弈按钮。
    ///
    /// 紧凑底栏只有约 230 pt：宽屏按「摘要 → 分数明细 → 按钮」排，
    /// 紧凑改为「摘要 → 按钮 → 分数明细」，并把末尾三行键位提示让给
    /// 顶部「快捷键」入口，保证「同意 / 继续对局」留在首屏。
    fn scoring_section(
        &self,
        ui: &mut egui::Ui,
        session: &mut GameSession,
        scoring: &PanelView,
        score: Option<&PanelView>,
        compact: bool,
        single_action_row: bool,
    ) {
        let lines: &[String] = if compact {
            scoring_summary_lines(&scoring.lines)
        } else {
            &scoring.lines
        };
        ui.label(RichText::new(scoring.title.trim()).strong());
        for line in lines {
            ui.add(egui::Label::new(RichText::new(line).size(13.0)).wrap());
        }
        if !compact {
            if let Some(score) = score {
                ui.add_space(4.0);
                self.score_detail(ui, score);
            }
        }
        ui.add_space(6.0);
        let l = self.lang.labels();
        // 底栏高度有限（紧凑 230 pt、窄屏 210 pt）：死子建议与「同意/继续」
        // 分两行会把主操作「同意」挤出首屏（800×600 实测只露出一半）。
        // 合成一行后四个按钮仍能排下，主操作无需滚动即可点击。
        if single_action_row {
            ui.horizontal_wrapped(|ui| {
                self.dead_stone_buttons(ui, session);
                if crate::style::primary_button(ui, l.agree_button).clicked() {
                    session.handle(Event::Key(Key::Enter));
                }
                if ui.button(l.resume_button).clicked() {
                    session.handle(Event::Key(Key::Cancel));
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| self.dead_stone_buttons(ui, session));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if crate::style::primary_button(ui, l.agree_button).clicked() {
                    session.handle(Event::Key(Key::Enter));
                }
                if ui.button(l.resume_button).clicked() {
                    session.handle(Event::Key(Key::Cancel));
                }
            });
        }
        if compact {
            if let Some(score) = score {
                ui.add_space(6.0);
                self.score_detail(ui, score);
            }
        }
    }

    /// 计分阶段的死子建议与清除按钮；紧凑布局并入主操作行。
    fn dead_stone_buttons(&self, ui: &mut egui::Ui, session: &mut GameSession) {
        let l = self.lang.labels();
        if session.dead_suggestion_pending() {
            ui.spinner();
            ui.label(RichText::new(l.suggest_dead_pending).size(13.0));
        } else if ui
            .button(l.suggest_dead_button)
            .on_hover_text(l.suggest_dead_hint)
            .clicked()
        {
            session.request_dead_suggestion();
        }
        if ui.button(l.clear_dead_button).clicked() {
            session.clear_dead_stones();
        }
    }

    /// 计分明细块：规则、每方算式与提子数。
    fn score_detail(&self, ui: &mut egui::Ui, score: &PanelView) {
        ui.label(RichText::new(score.title.trim()).strong());
        for line in &score.lines {
            ui.add(egui::Label::new(RichText::new(line).size(13.0)).wrap());
        }
    }

    /// 结果卡片：胜方、原因、分数明细与再来一局/保存/设置/退出。
    ///
    /// 返回（是否回到设置页、是否要求复盘并分析）。
    fn result_section(
        &self,
        ui: &mut egui::Ui,
        session: &mut GameSession,
        result: &PanelView,
        ctx: &egui::Context,
        compact: bool,
    ) -> (bool, bool) {
        ui.label(RichText::new(result.title.trim()).strong());
        // 第一行是定局结论，放大并用强调色；最后一行是快捷键提示，压小弱化。
        if let Some((headline, rest)) = result.lines.split_first() {
            ui.add(
                egui::Label::new(
                    RichText::new(headline)
                        .size(16.0)
                        .strong()
                        .color(crate::style::ACCENT),
                )
                .wrap(),
            );
            if let Some((hint, details)) = rest.split_last() {
                for line in details {
                    ui.add(egui::Label::new(RichText::new(line).size(13.0)).wrap());
                }
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(RichText::new(hint).size(12.0).color(crate::style::MUTED))
                        .wrap(),
                );
            }
        }
        ui.add_space(6.0);
        let l = self.lang.labels();
        let mut wants_setup = false;
        let mut wants_quality = false;
        ui.horizontal_wrapped(|ui| {
            // 终局后的首要动作是复盘：用主按钮把教学价值放在第一视线。
            if crate::style::primary_button(ui, l.review_button).clicked() {
                session.handle(Event::Key(Key::Resign));
            }
            if ui
                .button(l.review_quality_button)
                .on_hover_text(l.review_quality_tip)
                .clicked()
            {
                // 终局后 Resign 键的语义是进入复盘。
                session.handle(Event::Key(Key::Resign));
                wants_quality = true;
            }
            if ui.button(l.play_again_button).clicked() {
                session.handle(Event::Key(Key::Requeue));
            }
            if ui.button(l.save_sgf_button).clicked() {
                self.prompt_save(session);
            }
            if ui.button(l.new_game_settings_button).clicked() {
                wants_setup = true;
            }
            if ui.button(l.quit_button).clicked() {
                session.request_quit();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
        if !compact {
            // 紧凑底栏只剩约 230 pt：这句复盘价值说明会刚好被窗口底边裁成
            // 半行，而「Review」主按钮本身已经表达了入口；宽屏保留说明。
            ui.add(
                egui::Label::new(
                    RichText::new(l.review_value_hint)
                        .size(12.0)
                        .color(crate::style::MUTED),
                )
                .wrap(),
            );
        }
        (wants_setup, wants_quality)
    }

    /// 侧栏/底栏；返回本帧产生的语言/主题切换与回到设置页请求。
    fn info_panel(
        &self,
        ui: &mut egui::Ui,
        session: &mut GameSession,
        view: &ViewModel,
        state: &UiState,
        layout: LayoutMode,
        ctx: &egui::Context,
    ) -> InfoOutcome {
        let compact = layout == LayoutMode::Compact;
        let mut outcome = InfoOutcome::default();
        let mut draw = |ui: &mut egui::Ui| {
            if compact {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);
                ui.spacing_mut().button_padding = egui::vec2(4.0, 2.0);
            }
            // 宽窗口把完整棋谱固定在右栏底部；窄窗口放进滚动内容末尾。
            if layout == LayoutMode::Wide {
                if let Some(list) = &view.move_list {
                    egui::Panel::bottom("game_move_list_panel")
                        .exact_size(game_move_list_height(list.items.len()))
                        .resizable(false)
                        .show(ui, |ui| {
                            game_move_list(ui, list, self.palette.last_move);
                        });
                }
            }
            // 全部内容都放进滚动区，800×600 下按钮不会被裁切。
            let mut scroll = egui::ScrollArea::vertical()
                .id_salt("game_info_scroll")
                .auto_shrink([false, false]);
            let mut restore_visuals: Option<egui::Visuals> = None;
            if layout != LayoutMode::Wide {
                // 底栏高度有限，内容必然溢出：常显滚动条，明确告诉用户下面还有内容。
                scroll = scroll
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);
                restore_visuals = Some(compact_scroll_bar(ui));
            }
            scroll.show(ui, |ui| {
                if let Some(visuals) = restore_visuals.clone() {
                    *ui.visuals_mut() = visuals;
                }
                if compact {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);
                    ui.spacing_mut().button_padding = egui::vec2(4.0, 2.0);
                }
                let l = self.lang.labels();
                self.toolbar(ui, session, state);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .link(RichText::new(l.shortcuts_link).size(12.5))
                        .on_hover_text(gui_key_hint(Language::from_app(view.lang)))
                        .clicked()
                    {
                        session.handle(Event::Key(Key::Help));
                    }
                });
                ui.separator();
                // 提示放在卡片之前：计分时按钮在页面下部，结果提示若排在
                // 卡片/玩家行之后会被滚出可视区，用户看不到「建议死子」的结果。
                if let Some(notice) = &self.last_notice {
                    ui.colored_label(notice_color(notice.level), &notice.text);
                }
                let message = session.app().message();
                if !message.is_empty()
                    && self.last_notice.as_ref().map(|n| n.text.as_str()) != Some(message)
                {
                    ui.add(egui::Label::new(RichText::new(message).size(13.0)).wrap());
                }
                // 计分/终局卡片放在最上方，保证在滚动区域里第一眼可见。
                if let Some(result) = &view.result {
                    let (wants_setup, wants_quality) =
                        self.result_section(ui, session, result, ctx, compact);
                    outcome.wants_setup |= wants_setup;
                    outcome.wants_quality |= wants_quality;
                    ui.separator();
                }
                if let Some(scoring) = &view.scoring {
                    self.scoring_section(
                        ui,
                        session,
                        scoring,
                        view.score.as_ref(),
                        compact,
                        layout != LayoutMode::Wide,
                    );
                    ui.separator();
                }
                if let Some(black) = &view.black {
                    player_row(ui, black, view.lang, compact);
                }
                if let Some(white) = &view.white {
                    player_row(ui, white, view.lang, compact);
                }
                if layout != LayoutMode::Wide {
                    // 底栏高度有限：规则、贴目与手数合成一行紧跟玩家，
                    // 保证 800×600 首屏同时看到双方、形势与对局元数据。
                    let config = session.app().game().config();
                    ui.label(
                        RichText::new(compact_meta_line(
                            view.lang,
                            config.ruleset,
                            config.komi,
                            session.app().game().move_number(),
                        ))
                        .size(13.0),
                    );
                }
                if view.result.is_none() && view.scoring.is_none() {
                    let available = session.winrate_available();
                    let mut show = session.show_winrate_enabled();
                    let response =
                        ui.add_enabled(available, egui::Checkbox::new(&mut show, l.live_winrate));
                    if response.changed() {
                        outcome.winrate = Some(show);
                    }
                    if !available {
                        response.on_hover_text(l.live_winrate_unavailable);
                    }
                    if show && available {
                        match session.black_winrate() {
                            Some(black) => {
                                let width = ui.available_width().clamp(120.0, 240.0);
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(width, 10.0),
                                    egui::Sense::hover(),
                                );
                                let painter = ui.painter();
                                let split = rect.left() + rect.width() * black;
                                let black_rect = egui::Rect::from_min_max(
                                    rect.min,
                                    egui::pos2(split, rect.max.y),
                                );
                                painter.rect_filled(
                                    rect,
                                    egui::CornerRadius::same(5),
                                    self.palette.white_stone,
                                );
                                painter.rect_filled(
                                    black_rect,
                                    egui::CornerRadius::same(5),
                                    self.palette.black_stone,
                                );
                                painter.rect_stroke(
                                    rect,
                                    egui::CornerRadius::same(5),
                                    egui::Stroke::new(1.0, self.palette.grid_edge),
                                    egui::StrokeKind::Inside,
                                );
                                let black_pct = winrate_percent(black);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("{} {black_pct}%", l.winrate_black))
                                            .size(12.5),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {}%",
                                            l.winrate_white,
                                            100 - black_pct
                                        ))
                                        .size(12.5),
                                    );
                                    if session.winrate_pending() {
                                        ui.spinner();
                                    }
                                });
                                if let Some(score) = session.black_score_lead() {
                                    ui.label(RichText::new(score_lead_text(score, l)).size(12.5));
                                }
                                ui.label(
                                    RichText::new(l.winrate_quick_note)
                                        .size(11.0)
                                        .color(crate::style::MUTED),
                                );
                            }
                            None if session.winrate_pending() => {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(RichText::new(l.live_winrate_pending).size(12.5));
                                });
                                ctx.request_repaint_after(Duration::from_millis(100));
                            }
                            None => {
                                ui.label(RichText::new(l.live_winrate_no_result).size(12.5));
                            }
                        }
                    }
                }
                if !view.board.candidates.is_empty()
                    && view.result.is_none()
                    && view.scoring.is_none()
                    && session.show_winrate_enabled()
                {
                    ui.separator();
                    let preview_hint = view
                        .board
                        .candidates
                        .iter()
                        .any(|candidate| candidate.pv_points.len() > 1);
                    let heading = if preview_hint {
                        format!(
                            "{} · {}",
                            l.ai_suggestions,
                            self.lang.text("悬停预览变化", "hover to preview")
                        )
                    } else {
                        l.ai_suggestions.to_owned()
                    };
                    ui.label(RichText::new(heading).size(12.0).strong());
                    let to_move_black = view.black.as_ref().is_some_and(|player| player.active);
                    for candidate in &view.board.candidates {
                        let text = candidate_summary(
                            candidate.rank,
                            candidate.point,
                            view.board.size,
                            candidate.winrate,
                            candidate.score_lead,
                            to_move_black,
                        );
                        let response = ui.selectable_label(false, RichText::new(text).size(12.5));
                        if (response.hovered() || self.auto_pv_hover == Some(candidate.rank))
                            && candidate.pv_points.len() > 1
                        {
                            outcome.pv_preview = Some(candidate.pv_points.clone());
                        }
                        if response.clicked() && state.can_play {
                            // 棋盘点击走「先选点、再落子」的双击语义，侧栏行必须同样调用。
                            session.click(candidate.point);
                        }
                    }
                    if view
                        .board
                        .candidates
                        .iter()
                        .any(|candidate| candidate.winrate.is_some())
                    {
                        ui.label(
                            RichText::new(l.ai_suggestions_hint)
                                .size(11.0)
                                .color(crate::style::MUTED),
                        );
                    }
                }
                // 轮 AI 时明确显示思考状态与已用时长，避免像卡住。
                if state.thinking {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let text = match session.thinking_elapsed_secs() {
                            Some(secs) => format!("{} {secs:.1}s", l.ai_thinking),
                            None => String::from(l.ai_thinking),
                        };
                        ui.label(RichText::new(text).size(13.0));
                    });
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                if view.result.is_none() && view.scoring.is_none() {
                    ui.horizontal_wrapped(|ui| {
                        if session.opponent_switch_pending() {
                            ui.spinner();
                            ui.label(RichText::new(l.switching_opponent).size(13.0));
                        } else if ui.button(l.change_opponent).clicked() {
                            outcome.change_opponent = true;
                        }
                    });
                }
                ui.separator();
                // 外部分析已有结构化候选时，用上方紧凑列表代替文本提示面板，避免重复；
                // 纯 Rust 仍保留带理由的文本面板。
                let has_engine_candidates = view
                    .board
                    .candidates
                    .iter()
                    .any(|candidate| candidate.winrate.is_some());
                if let Some(analysis) = &view.analysis {
                    if !(has_engine_candidates && session.show_winrate_enabled()) {
                        ui.separator();
                        ui.label(RichText::new(analysis.title.trim()).strong());
                        for line in &analysis.lines {
                            ui.add(egui::Label::new(RichText::new(line).size(13.0)).wrap());
                        }
                    }
                }
                if layout == LayoutMode::Wide {
                    ui.separator();
                    let config = session.app().game().config();
                    ui.label(format!(
                        "{}: {} · {} {:.1}",
                        l.rules,
                        i18n::ruleset(view.lang, config.ruleset),
                        l.komi,
                        config.komi
                    ));
                    ui.label(format!(
                        "{}: {}",
                        l.moves,
                        session.app().game().move_number()
                    ));
                }
                if layout != LayoutMode::Wide {
                    if let Some(list) = &view.move_list {
                        ui.separator();
                        // 与宽屏一致按手数给足高度：24 手（6 行）不触发内层滚动，
                        // 外层信息区滚动即可看全，避免出现嵌套滚动条。
                        ui.allocate_ui(
                            egui::vec2(
                                ui.available_width(),
                                game_move_list_height(list.items.len()),
                            ),
                            |ui| game_move_list(ui, list, self.palette.last_move),
                        );
                    }
                }
                // 语言/主题/音效/手数属于低频设置，统一压到信息区末尾：
                // 宽屏首屏先把时钟、胜率与规则让给对局本身；紧凑布局同样
                // 只把它们放在滚动区最后，并常显滚动条提示下方还有内容。
                ui.separator();
                self.display_controls(ui, view, session, &mut outcome);
            });
            if let Some(visuals) = restore_visuals {
                *ui.visuals_mut() = visuals;
            }
        };
        match layout {
            LayoutMode::Wide => {
                egui::Panel::right("info_panel")
                    .default_size(300.0)
                    .resizable(false)
                    .show(ui, |ui| draw(ui));
            }
            LayoutMode::Narrow | LayoutMode::Compact => {
                let height = if compact { 230.0 } else { 210.0 };
                egui::Panel::bottom("info_panel_bottom")
                    .default_size(height)
                    .resizable(false)
                    .show(ui, |ui| draw(ui));
            }
        }
        outcome
    }

    /// 对局内的语言、高对比、音效与手数开关；即时生效并写回设置。
    fn display_controls(
        &self,
        ui: &mut egui::Ui,
        view: &ViewModel,
        session: &mut GameSession,
        outcome: &mut InfoOutcome,
    ) {
        let l = self.lang.labels();
        let mut high = view.theme == AppTheme::HighContrast;
        let mut sound = self.sound.enabled();
        let mut numbers = view.board.show_move_numbers;
        // 显示设置属于低频操作，压成一组可换行的开关，避免在侧栏里
        // 占掉四整行高度。
        ui.horizontal_wrapped(|ui| {
            ui.label(l.language);
            if ui
                .selectable_label(
                    view.lang == AppLanguage::Zh,
                    language_toggle_label(view.lang),
                )
                .clicked()
            {
                outcome.lang = Some(AppLanguage::Zh);
            }
            if ui
                .selectable_label(view.lang == AppLanguage::En, "English")
                .clicked()
            {
                outcome.lang = Some(AppLanguage::En);
            }
            ui.separator();
            if ui.checkbox(&mut high, l.high_contrast_toggle).changed() {
                outcome.theme = Some(if high {
                    AppTheme::HighContrast
                } else {
                    AppTheme::Default
                });
            }
            ui.separator();
            let response = ui.add_enabled(
                self.sound.available(),
                egui::Checkbox::new(&mut sound, l.sound),
            );
            if let Some(error) = self.sound.error() {
                ui.colored_label(crate::style::MUTED, l.unavailable)
                    .on_hover_text(error.message(self.lang == Language::En));
            }
            if response.changed() {
                outcome.sound = Some(sound);
            }
            ui.separator();
            if ui.checkbox(&mut numbers, l.show_move_numbers).changed() {
                session.handle(Event::Key(Key::ToggleMoveNumbers));
            }
        });
    }

    fn central(
        &self,
        ui: &mut egui::Ui,
        session: &mut GameSession,
        view: &ViewModel,
        state: &UiState,
        flags: CanvasFlags,
        ctx: &egui::Context,
    ) {
        let mut scene = scene_from_view(view);
        scene.pop = flags.pop;
        scene.fading = flags.fading;
        if let Some((points, color)) = &flags.variation {
            scene.variation = variation_ghosts(points, &scene.stones, *color, scene.size);
        }
        let dialog = view.dialog.clone();
        egui::CentralPanel::default().show(ui, |ui| {
            let available = ui.available_rect_before_wrap();
            let (response, painter) = ui.allocate_painter(available.size(), egui::Sense::click());
            // 坐标文字所需边距随棋盘路数变化，避免小棋盘或大窗口时被裁切。
            let side = available.width().min(available.height());
            let margin = board_margin(side, scene.size, flags.compact);
            let rect = board_rect(response.rect, margin);
            if state.can_play && !state.thinking {
                if let Some(point) = response
                    .hover_pos()
                    .and_then(|pos| hit_test(rect, scene.size, pos))
                    .filter(|point| session.app().game().is_legal(Move::Play(*point)))
                {
                    let color = active_color(view).unwrap_or(session.human_color());
                    scene.preview = Some((point, color));
                }
            }
            draw_board(&painter, rect, &scene, &self.palette);

            // 计分阶段允许点击标记死子；其余阶段只在可以正常行棋时响应。
            if response.clicked() && (state.scoring || state.can_play) && !state.thinking {
                if let Some(pos) = response.interact_pointer_pos() {
                    if let Some(point) = hit_test(rect, scene.size, pos) {
                        session.click(point);
                    }
                }
            }
        });

        if let Some(dialog) = dialog {
            // 每帧最多发送一个确认/取消；Modal 会遮罩背景并在顶层接收键盘焦点。
            let mut action = None;
            let l = self.lang.labels();
            instant_modal("game_confirm").show(ctx, |ui| {
                ui.set_max_width((ctx.content_rect().width() - 80.0).clamp(240.0, 520.0));
                ui.label(RichText::new(dialog.title.trim()).strong());
                for line in &dialog.lines {
                    ui.add(egui::Label::new(line).wrap());
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let confirm = crate::style::primary_button(ui, l.confirm_button);
                    if flags.focus_dialog {
                        confirm.request_focus();
                    }
                    if confirm.clicked() {
                        action = Some(Key::Enter);
                    }
                    if ui.button(l.cancel_button).clicked() {
                        action = Some(Key::Cancel);
                    }
                });
            });
            if let Some(key) = action {
                session.handle(Event::Key(key));
            }
        }
    }

    fn handle_keys(&self, ctx: &egui::Context, session: &mut GameSession) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        // 快捷键必须与按钮可用性一致，避免绕过禁用状态触发操作。
        let view = session.view();
        let state = ui_state(
            &view,
            session.human_color(),
            session.move_count(),
            session.has_ai(),
            session.app().is_paused(),
        );
        let dialog_open = view.dialog.is_some();
        // 有按钮/文本框持有焦点时，Enter 交给控件自己激活，避免与全局确认冲突；
        // Esc 仍保留为关闭对话框/取消。
        let widget_focused = ctx.memory(|memory| memory.focused().is_some());
        // 空格固定用于暂停：先从输入队列消费，避免同一帧里再激活获得焦点的
        // 按钮/复选框（egui 会在按下空格时二次触发焦点控件）。
        if !dialog_open
            && state.can_pause
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Space))
        {
            session.handle(Event::Key(Key::Pause));
        }
        const KEYS: [egui::Key; 20] = [
            egui::Key::ArrowUp,
            egui::Key::ArrowDown,
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
            egui::Key::Enter,
            egui::Key::Escape,
            egui::Key::P,
            egui::Key::R,
            egui::Key::U,
            egui::Key::N,
            egui::Key::S,
            egui::Key::H,
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::T,
            egui::Key::M,
            egui::Key::D,
            egui::Key::Questionmark,
            egui::Key::Q,
        ];
        let mut pressed = Vec::new();
        ctx.input(|input| {
            for key in KEYS {
                if key == egui::Key::Enter && widget_focused {
                    continue;
                }
                if input.key_pressed(key) {
                    pressed.push(key);
                }
            }
        });
        for key in pressed {
            if let Some(mapped) = input::key_event(key) {
                if !key_allowed(&state, mapped, dialog_open) {
                    continue;
                }
                if mapped == Key::Save {
                    self.prompt_save(session);
                } else {
                    session.handle(Event::Key(mapped));
                }
            }
        }
    }

    /// 对局内切换语言：中文需要可用的 CJK 字体，否则保持英文并提示。
    fn switch_language(
        &mut self,
        ctx: &egui::Context,
        session: &mut GameSession,
        lang: AppLanguage,
    ) {
        match lang {
            AppLanguage::En => {
                session.set_language(AppLanguage::En);
                self.lang = Language::En;
                self.persist_settings(|settings| settings.language = AppLanguage::En);
            }
            AppLanguage::Zh => {
                if self.enable_chinese(ctx) {
                    session.set_language(AppLanguage::Zh);
                    self.persist_settings(|settings| settings.language = AppLanguage::Zh);
                } else {
                    session.handle(Event::Notice(String::from(NO_CJK_FONT_EN)));
                }
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            self.lang.window_title().to_owned(),
        ));
    }

    fn game_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(mut session) = self.session.take() else {
            return;
        };

        if session.poll_opponent_switch() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if session.opponent_switch_pending() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if session.poll_engines() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if session.poll_dead_suggestion() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if session.dead_suggestion_pending() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        let now = Instant::now();
        let elapsed = now.duration_since(self.last_tick);
        if elapsed >= TICK {
            session.tick(now);
            self.last_tick = now;
            ctx.request_repaint_after(TICK);
        } else {
            ctx.request_repaint_after(TICK - elapsed);
        }

        self.handle_keys(ctx, &mut session);

        self.last_notice = session.notices().last().cloned();

        let mut view = session.view();
        self.lang = Language::from_app(view.lang);
        let state = ui_state(
            &view,
            session.app().human_color(),
            session.app().game().move_number(),
            session.app().ai_config().is_some(),
            session.app().is_paused(),
        );
        let moves = session.app().game().move_number();
        let stones = view.board.stones.clone();
        if moves != self.seen_moves {
            if moves == self.seen_moves + 1 {
                self.sound.play_place();
                let removed = disappeared_stones(&self.last_stones, &stones);
                if !removed.is_empty() {
                    self.capture_anim = Some((removed, Instant::now()));
                }
            } else {
                self.capture_anim = None;
            }
            self.last_stones = stones;
            self.seen_moves = moves;
            self.move_anim = view.board.last_move.map(|_| Instant::now());
        }
        let pop = self.move_anim.and_then(|start| {
            let progress = start.elapsed().as_secs_f32() / 0.18;
            if progress >= 1.0 {
                None
            } else {
                let eased = progress * progress * (3.0 - 2.0 * progress);
                view.board.last_move.map(|point| (point, eased))
            }
        });
        if pop.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            self.move_anim = None;
        }
        let mut fading = Vec::new();
        if let Some((captured, start)) = &self.capture_anim {
            let progress = start.elapsed().as_secs_f32() / 0.28;
            if progress < 1.0 {
                fading.extend(
                    captured
                        .iter()
                        .map(|&(point, color)| (point, color, progress)),
                );
            } else {
                self.capture_anim = None;
            }
        }
        if !fading.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        let rect = ctx.content_rect();
        let layout = layout_mode(rect.width(), rect.height());
        let outcome = self.info_panel(ui, &mut session, &view, &state, layout, ctx);
        self.review_auto_quality |= outcome.wants_quality;
        if let Some(theme) = outcome.theme {
            session.set_theme(theme);
            self.palette = palette_for(theme);
            self.persist_settings(|settings| settings.theme = theme.key().to_owned());
        }
        if let Some(enabled) = outcome.sound {
            self.sound.set_enabled(enabled);
            if let Some(setup) = self.setup.as_mut() {
                setup.settings.sound = enabled;
            }
            self.persist_settings(|settings| settings.sound = enabled);
        }
        if let Some(enabled) = outcome.winrate {
            session.set_show_winrate(enabled);
            if let Some(setup) = self.setup.as_mut() {
                setup.settings.show_winrate = enabled;
            }
            self.persist_settings(|settings| settings.show_winrate = enabled);
        }
        if let Some(lang) = outcome.lang {
            self.switch_language(ctx, &mut session, lang);
            view = session.view();
            self.lang = Language::from_app(view.lang);
        }
        if outcome.change_opponent {
            self.opponent_modal = true;
        }
        let dialog_open = view.dialog.is_some();
        let focus_dialog = dialog_open && !self.dialog_open_last;
        self.dialog_open_last = dialog_open;
        let variation = outcome
            .pv_preview
            .clone()
            .and_then(|points| active_color(&view).map(|color| (points, color)));
        self.central(
            ui,
            &mut session,
            &view,
            &state,
            CanvasFlags {
                compact: layout == LayoutMode::Compact,
                focus_dialog,
                pop,
                fading,
                variation,
            },
            ctx,
        );

        if view.help {
            // 帮助浮层：关闭按钮、Esc、点击遮罩都会发送一次 Key::Help 收起。
            let mut action = None;
            let max_width = (ctx.content_rect().width() - 80.0).clamp(240.0, 520.0);
            let modal = instant_modal("gui_help").show(ctx, |ui| {
                ui.set_max_width(max_width);
                ui.heading(self.lang.text("帮助", "Help"));
                ui.add_space(4.0);
                for line in gui_help_lines(self.lang) {
                    ui.add(egui::Label::new(RichText::new(*line).size(13.0)).wrap());
                }
                ui.add_space(8.0);
                if ui.button(self.lang.text("关闭", "Close")).clicked() {
                    action = Some(Key::Help);
                }
            });
            if modal.should_close() {
                action = Some(Key::Help);
            }
            if let Some(key) = action {
                session.handle(Event::Key(key));
            }
        }

        if self.opponent_modal {
            self.opponent_modal_ui(ctx, &mut session);
        }

        if outcome.wants_setup {
            // 先请求退出以写入自动存档，再回到设置页；本轮不继续该局。
            if !session.request_quit() {
                session.handle(Event::Key(Key::Cancel));
                session.request_quit();
            }
            self.enter_setup();
            self.last_notice = None;
            return;
        }

        if session.should_quit() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        if let Some((record, metadata)) = session.take_review_request() {
            let mut metadata = metadata;
            if metadata.date.is_none() {
                metadata.date = Some(local_data::date_utc(local_data::now_unix()));
            }
            let text = weiqi_core::sgf::write_with_metadata(&record, &metadata);
            // 复盘始终重新解析最强分析引擎：对局中的提示引擎可能只是纯 Rust，
            // 不能因为对手弱就放弃归属与胜率分析。
            match ReviewSession::load(
                &text,
                self.lang.app(),
                view.theme,
                view.board.coordinates,
                None,
            ) {
                Ok(mut review) => {
                    review.set_analysis_ms(self.review_seconds.saturating_mul(1_000));
                    self.review = Some(review);
                    self.review_source = None;
                    self.review_move_list_offset = None;
                    self.review_autoplay = false;
                    self.review_comment.clear();
                    self.review_comment_focus = false;
                    self.review_focus_comment = false;
                    self.review_tick = Instant::now();
                    self.session = None;
                    return;
                }
                Err(err) => {
                    self.last_notice = Some(SessionNotice::warning(match self.lang {
                        Language::Zh => format!("无法进入复盘：{err}"),
                        Language::En => format!("cannot open review: {err}"),
                    }));
                }
            }
        }

        self.session = Some(session);
    }

    /// 对局中的换对手弹窗：保留当前局面，后台准备新引擎。
    fn opponent_modal_ui(&mut self, ctx: &egui::Context, session: &mut GameSession) {
        let l = self.lang.labels();
        let current = session.opponent_id().map(str::to_owned);
        let mut chosen = None;
        let mut close = false;
        let max_width = (ctx.content_rect().width() - 80.0).clamp(260.0, 480.0);
        let modal = instant_modal("change_opponent").show(ctx, |ui| {
            ui.set_max_width(max_width);
            ui.heading(l.change_opponent);
            ui.add(egui::Label::new(RichText::new(l.change_opponent_hint).size(13.0)).wrap());
            ui.add_space(4.0);
            let Some(setup) = self.setup.as_mut() else {
                return;
            };
            egui::ScrollArea::vertical()
                .max_height(340.0)
                .show(ui, |ui| {
                    for status in setup.visible() {
                        let title = format!(
                            "{} · {}",
                            status.display_name(self.lang == Language::En),
                            status.rank
                        );
                        let label = if current.as_deref() == Some(status.id.as_str()) {
                            format!("{title} ({})", l.current)
                        } else {
                            title
                        };
                        let response = ui.add_enabled(status.available, egui::Button::new(label));
                        if response.clicked() {
                            chosen = Some(status.id.clone());
                        }
                        if !status.available {
                            if let Some(reason) =
                                status.unavailable_reason(self.lang == Language::En)
                            {
                                response.on_hover_text(reason);
                            }
                        }
                    }
                });
            ui.add_space(6.0);
            if ui.button(l.cancel).clicked() {
                close = true;
            }
        });
        if modal.should_close() {
            close = true;
        }
        if let Some(id) = chosen {
            session.request_opponent_switch(&id);
            if let Some(setup) = self.setup.as_mut() {
                setup.selected = Some(id.clone());
                setup.settings.last_opponent = Some(id.clone());
            }
            self.persist_settings(|settings| settings.last_opponent = Some(id));
            self.opponent_modal = false;
        } else if close {
            self.opponent_modal = false;
        }
    }

    fn setup_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // 测试钩子：锁屏下无法发送真实按键，直接注入一次 Enter 事件。
        if let Some(deadline) = self.auto_enter {
            let now = Instant::now();
            if now >= deadline {
                self.auto_enter = None;
                ctx.input_mut(|input| {
                    input.events.push(egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    });
                });
            } else {
                ctx.request_repaint_after(deadline - now);
            }
        }
        let engine_open = self.engines.is_open();
        let health_open = self.setup.as_ref().is_some_and(|setup| setup.health_dialog);
        // Enter 快捷开始：任何弹窗打开或有控件聚焦时都不抢占按键。
        let enter_start = !engine_open
            && !self.rank_help
            && !health_open
            && setup_enter_starts(
                ctx.memory(|memory| memory.focused().is_some()),
                ctx.egui_wants_keyboard_input(),
                ctx.any_popup_open(),
                ctx.input(|input| input.key_pressed(egui::Key::Enter)),
            );
        let outcome = {
            let Some(setup) = self.setup.as_mut() else {
                return;
            };
            render_setup(
                ui,
                ctx,
                setup,
                self.lang,
                self.last_notice.as_ref(),
                self.resume.as_ref(),
                &self.sound,
            )
        };

        let mut notice = None;
        let mut language_after = None;
        if outcome.language_changed {
            let target = self
                .setup
                .as_ref()
                .map(|setup| Language::from_app(setup.settings.language))
                .unwrap_or_default();
            // 切到中文前先确认字体可用；失败则退回英文，避免方框乱码。
            let accepted = target != Language::Zh || self.enable_chinese(ctx);
            let final_language = if accepted {
                target
            } else {
                if let Some(setup) = self.setup.as_mut() {
                    setup.settings.language = AppLanguage::En;
                }
                Language::En
            };
            if let Some(setup) = self.setup.as_ref() {
                if let Err(err) = setup.persist_immediate() {
                    notice = Some(err);
                }
            }
            if !accepted {
                notice = Some(String::from(NO_CJK_FONT_EN));
            }
            language_after = Some(final_language);
        } else if outcome.theme_changed || outcome.sound_changed {
            if outcome.sound_changed {
                let enabled = self
                    .setup
                    .as_ref()
                    .is_some_and(|setup| setup.settings.sound);
                self.sound.set_enabled(enabled);
            }
            if let Some(setup) = self.setup.as_ref() {
                if let Err(err) = setup.persist_immediate() {
                    notice = Some(err);
                }
            }
        }
        let theme_after = self
            .setup
            .as_ref()
            .map_or(AppTheme::default(), |setup| setup.settings.theme());
        let health = outcome.health;
        let start = outcome.start || enter_start;

        if let Some(language) = language_after {
            self.lang = language;
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                language.window_title().to_owned(),
            ));
        }
        self.palette = palette_for(theme_after);
        self.theme = theme_after;
        if let Some(message) = notice {
            self.last_notice = Some(SessionNotice::warning(message));
        }
        if outcome.rank_help {
            // 当帧只记录打开请求，下一帧再画弹窗；否则这次点击会被 Modal 当成「点外部」立即关闭。
            self.rank_help = true;
        } else if self.rank_help {
            draw_rank_help(ctx, self.lang, &mut self.rank_help);
        }

        if outcome.gallery {
            self.gallery = Some(GalleryState::load());
            self.gallery_delete = None;
            self.gallery_query.clear();
            return;
        }

        if outcome.record {
            self.record = Some(RecordState::load());
            return;
        }

        if outcome.resume {
            let loaded = self.resume.as_mut().and_then(|card| card.loaded.take());
            if let Some(loaded) = loaded {
                self.resume_game(loaded);
            }
            return;
        }

        if outcome.engine_manager {
            let (size, komi) = self.setup.as_ref().map_or((19, 7.5), |setup| {
                (setup.settings.board_size, setup.settings.komi)
            });
            self.engines.open(size, komi);
        }

        if let Some(choice) = health {
            if choice == HealthChoice::EngineSetup {
                if let Some(setup) = self.setup.as_mut() {
                    setup.health_dialog = false;
                    setup.health_focus = false;
                }
                let (size, komi) = self.setup.as_ref().map_or((19, 7.5), |setup| {
                    (setup.settings.board_size, setup.settings.komi)
                });
                self.engines.open(size, komi);
            } else {
                let config = self
                    .setup
                    .as_mut()
                    .and_then(|setup| setup.apply_choice(choice));
                if let Some(config) = config {
                    self.launch(config);
                    return;
                }
            }
        }
        if start {
            self.begin_game();
            return;
        }

        // 弹窗最后绘制，保证盖在设置页之上；扫描/导入完成后刷新档位可用性。
        if self.engines.show(ctx, self.lang) {
            if let Some(setup) = self.setup.as_mut() {
                setup.reload_engines();
            }
        }
    }

    /// 复盘界面：棋盘、手数导航、分析曲线、教练与错题重练。
    fn review_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(mut review) = self.review.take() else {
            self.review_coach_signature = None;
            return;
        };

        if review.poll() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        let now = Instant::now();
        if now.duration_since(self.review_tick) >= Duration::from_millis(150) {
            review.tick();
            self.review_tick = now;
            // 自动播放与后台分析共用 150 ms 心跳；到点前进一手，末手自动停。
            // 注释输入框持有焦点时暂停推进，避免边输入边换手。
            if self.review_autoplay
                && !self.review_comment_focus
                && now >= self.review_autoplay_next
            {
                if review.index() < review.total() {
                    review.handle(Key::Right);
                    self.review_autoplay_next = now + review_autoplay_interval(self.review_speed);
                } else {
                    self.review_autoplay = false;
                }
            }
            ctx.request_repaint_after(Duration::from_millis(150));
        }

        self.handle_review_keys(ctx, &mut review);
        // 测试钩子：到点后离开复盘，触发 Drop 里的档案写入，用于验证
        // 「复盘统计 → 战绩页」闭环。
        if self
            .auto_exit_review
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.auto_exit_review = None;
            review.handle(Key::Quit);
        }
        // 与 Q / 返回按钮相同的退出确认；用于锁屏截图取证。
        if self
            .auto_leave_prompt
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.auto_leave_prompt = None;
            self.review_exit_prompt = Some(ReviewExit::Leave);
        }
        // 续弈弹窗与确认钩子：与真实按钮共用同一构造/启动路径。
        if let Some((steps, deadline)) = self.auto_right {
            if Instant::now() >= deadline {
                self.auto_right = None;
                for _ in 0..steps {
                    review.handle(Key::Right);
                }
            }
        }
        if self.review_auto_quality {
            self.review_auto_quality = false;
            if !review.coach_visible() {
                review.toggle_coach();
            }
            self.review_coach_scroll = true;
            // 留出引擎就绪与首屏布局时间，再做整局扫描。
            self.auto_deep = Some(Instant::now() + Duration::from_millis(800));
        }
        if self
            .auto_deep
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.auto_deep = None;
            review.start_deep_scan();
        }
        if self
            .auto_promote
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.auto_promote = None;
            review.promote_current_line();
        }
        if let Some((tool, deadline)) = self.auto_mark {
            if Instant::now() >= deadline {
                self.auto_mark = None;
                review.set_mark_tool(Some(tool));
            }
        }
        if let Some((point, deadline)) = self.auto_mark_click {
            if Instant::now() >= deadline {
                self.auto_mark_click = None;
                review.toggle_mark(point);
            }
        }
        if self
            .auto_continue_prompt
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.auto_continue_prompt = None;
            self.review_continue_prompt = true;
        }
        if self
            .auto_continue_confirm
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.auto_continue_confirm = None;
            match self.review_practice_request(&review) {
                Ok((config, state)) => self.launch_practice(config, state),
                Err(err) => self.review_practice_error = Some(err),
            }
        }
        // 注释与保存钩子按真实编辑路径走：写入当前手注释 → 直接落盘。
        if let Some((text, at)) = self.auto_comment.as_ref() {
            if Instant::now() >= *at {
                let text = text.clone();
                self.auto_comment = None;
                self.review_focus_comment = true;
                self.review_comment = text.clone();
                review.set_current_comment(&text);
            }
        }
        if let Some((path, at)) = self.auto_save_to.as_ref() {
            if Instant::now() >= *at {
                let path = path.clone();
                self.auto_save_to = None;
                review.set_save_path(Some(path));
                review.handle(Key::Save);
            }
        }
        let view = review.view();
        self.lang = Language::from_app(view.lang);
        self.draw_review(ui, ctx, &mut review, &view);

        // 续弈准备期间仍停留在复盘上，遮罩需在复盘界面之上绘制。
        if self.pending_launch.is_some() {
            self.launch_modal(ctx);
        }

        if review.should_quit() {
            self.review = None;
            self.review_autoplay = false;
            if self.gallery.is_none() {
                self.enter_setup();
            }
            return;
        }
        // 复盘需要持续轮询后台分析结果；egui 是事件驱动的，不主动请求重绘会
        // 在引擎返回后停在“分析中”，直到下一次用户输入。
        ctx.request_repaint_after(Duration::from_millis(100));
        self.review = Some(review);
    }

    fn handle_review_keys(&mut self, ctx: &egui::Context, review: &mut ReviewSession) {
        // 注释输入框获得焦点时，字母与方向键属于文本编辑，不触发复盘快捷键。
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        // 空格切换自动播放；先消费按键，避免再触发持有焦点的按钮。
        let space =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Space));
        if space {
            self.toggle_review_autoplay(review);
            return;
        }
        if ctx.input(|input| {
            input.key_pressed(egui::Key::C)
                && !input.modifiers.ctrl
                && !input.modifiers.alt
                && !input.modifiers.command
        }) {
            self.review_autoplay = false;
            self.review_focus_comment = true;
            return;
        }
        let mut pressed: Vec<Key> = Vec::new();
        ctx.input(|input| {
            let shift = input.modifiers.shift;
            if input.key_pressed(egui::Key::ArrowLeft) {
                pressed.push(if shift { Key::CursorLeft } else { Key::Left });
            }
            if input.key_pressed(egui::Key::ArrowRight) {
                pressed.push(if shift { Key::CursorRight } else { Key::Right });
            }
            if input.key_pressed(egui::Key::ArrowUp) {
                pressed.push(Key::CursorUp);
            }
            if input.key_pressed(egui::Key::ArrowDown) {
                pressed.push(Key::CursorDown);
            }
            for (key, mapped) in [
                (egui::Key::Home, Key::First),
                (egui::Key::End, Key::Last),
                (egui::Key::Enter, Key::Enter),
                (egui::Key::Escape, Key::Cancel),
                (egui::Key::B, Key::Blunder),
                (egui::Key::O, Key::ToggleOwnership),
                (egui::Key::V, Key::TogglePerspective),
                (egui::Key::E, Key::Coach),
                (egui::Key::P, Key::Practice),
                (egui::Key::T, Key::ToggleCoordinates),
                (egui::Key::M, Key::ToggleMoveNumbers),
                (egui::Key::S, Key::Save),
                (egui::Key::OpenBracket, Key::BranchPrev),
                (egui::Key::CloseBracket, Key::BranchNext),
                (egui::Key::Delete, Key::DeleteNode),
                (egui::Key::Backspace, Key::DeleteNode),
                (egui::Key::U, Key::Undo),
                (egui::Key::Questionmark, Key::Help),
                (egui::Key::Q, Key::Quit),
            ] {
                if input.key_pressed(key) {
                    pressed.push(mapped);
                }
            }
        });
        // 任何手动键（导航、删除、保存等）都暂停自动播放，避免抢控制权。
        if !pressed.is_empty() {
            self.review_autoplay = false;
        }
        for key in pressed {
            if key == Key::Save {
                if let Some(path) = review_save_dialog(self.review_source.as_deref()) {
                    review.set_save_path(Some(path));
                    review.handle(Key::Save);
                }
            } else if key == Key::Quit {
                // Q 与返回按钮都先确认再退出，避免分支/注释未保存就丢失；
                // 窗口关闭走同一条模态（`ReviewExit::Window`）。
                self.review_exit_prompt = Some(ReviewExit::Leave);
            } else {
                review.handle(key);
            }
        }
    }

    /// 切换复盘自动播放；从末手开始时回到开局，避免点了没反应。
    fn toggle_review_autoplay(&mut self, review: &mut ReviewSession) {
        self.review_autoplay = !self.review_autoplay;
        if self.review_autoplay {
            if review.index() >= review.total() {
                review.handle(Key::First);
            }
            self.review_autoplay_next =
                Instant::now() + review_autoplay_interval(self.review_speed);
        }
    }

    /// 复盘注释编辑：跟随当前手；输入即写入内存树，保存 SGF 时一并写出。
    fn review_comment_editor(&mut self, ui: &mut egui::Ui, review: &mut ReviewSession) {
        let l = self.lang.labels();
        if !self.review_comment_focus {
            let current = review.current_comment().unwrap_or_default();
            if self.review_comment != current {
                self.review_comment.clear();
                self.review_comment.push_str(current);
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(l.review_comment).strong());
            if !self.review_comment.trim().is_empty()
                && ui.small_button(l.review_comment_clear).clicked()
            {
                self.review_comment.clear();
                review.set_current_comment("");
                self.review_comment_focus = false;
            }
        });
        let response = ui.add(
            egui::TextEdit::multiline(&mut self.review_comment)
                .id_salt("review_comment")
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text(self.lang.text(
                    "为当前手添加注释…（C 聚焦）",
                    "add a note for this move... (C to focus)",
                )),
        );
        if self.review_focus_comment {
            response.request_focus();
            // 注释在分析之后，按 C 聚焦时可能仍在视口下方：滚入视口，
            // 否则键盘输入会落在看不见的输入框里。
            response.scroll_to_me(Some(egui::Align::Center));
            self.review_focus_comment = false;
        }
        if response.changed() {
            review.set_current_comment(&self.review_comment);
        }
        if response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            response.surrender_focus();
        }
        self.review_comment_focus = response.has_focus();
    }

    /// 复盘次级信息：标记工具、分叉手、重点手与对局信息。
    ///
    /// 宽屏按「定位 → 标注 → 跳转 → 补全信息 → 分析」排列在分析卡之前；
    /// 紧凑窗口（800×600）里这些区块约 110 pt，会把走势图与胜率摘要挤出
    /// 首屏，因此由调用方把它们放到分析卡之后。
    fn review_secondary_info(&mut self, ui: &mut egui::Ui, review: &mut ReviewSession) {
        let l = self.lang.labels();
        // 选中标记工具后左键切换标记，右键清除，Esc 退出。
        let active_tool = review.mark_tool();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(l.review_marks).strong());
            for (tool, label, tip) in [
                (MarkTool::Triangle, "△", l.review_mark_triangle_tip),
                (MarkTool::Square, "□", l.review_mark_square_tip),
                (MarkTool::Circle, "○", l.review_mark_circle_tip),
                (MarkTool::Cross, "×", l.review_mark_cross_tip),
                (
                    MarkTool::Label,
                    l.review_mark_label,
                    l.review_mark_label_tip,
                ),
            ] {
                let selected = active_tool == Some(tool);
                if ui
                    .selectable_label(selected, label)
                    .on_hover_text(tip)
                    .clicked()
                {
                    review.set_mark_tool(if selected { None } else { Some(tool) });
                }
            }
        });
        if active_tool == Some(MarkTool::Label) {
            let mut label = review.label_text().to_owned();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut label)
                        .hint_text(l.review_mark_label_hint)
                        .desired_width(150.0),
                )
                .changed()
            {
                review.set_label_text(&label);
            }
        }
        if active_tool.is_some() {
            ui.label(
                RichText::new(l.review_mark_hint)
                    .size(11.0)
                    .color(crate::style::MUTED),
            );
        }
        // 整条线路上的分叉位置，点击即可过去查看。
        let branch_points = review.branch_points();
        if !branch_points.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(l.review_branch_points).strong());
                for node in branch_points {
                    if ui
                        .button(node.to_string())
                        .on_hover_text(l.review_jump_move)
                        .clicked()
                    {
                        self.review_autoplay = false;
                        review.goto(node);
                    }
                }
            });
            ui.add_space(4.0);
        }
        // 整局分析出的最大几处亏损，直接点手数跳过去。
        let key_moves = review.key_moves(3);
        if !key_moves.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(l.review_key_moves).strong());
                for (node, loss) in key_moves {
                    let response = ui
                        .button(format!("{node} · -{:.1}%", loss * 100.0))
                        .on_hover_text(l.review_jump_move);
                    if response.clicked() {
                        self.review_autoplay = false;
                        review.goto(node);
                    }
                }
            });
            ui.add_space(4.0);
        }
        ui.add_space(4.0);
        // 分享棋谱前补全黑白棋手、日期与结果，保存时写回 SGF。
        egui::CollapsingHeader::new(self.lang.text("对局信息", "Game info"))
            .id_salt("review_meta")
            .default_open(self.auto_meta)
            .show(ui, |ui| {
                let mut meta = review.metadata().clone();
                let mut changed = false;
                ui.horizontal(|ui| {
                    changed |= meta_field(
                        ui,
                        self.lang.text("黑方", "Black"),
                        "PB",
                        &mut meta.black_name,
                        112.0,
                    );
                    changed |= meta_field(
                        ui,
                        self.lang.text("白方", "White"),
                        "PW",
                        &mut meta.white_name,
                        112.0,
                    );
                });
                ui.horizontal(|ui| {
                    changed |= meta_field(
                        ui,
                        self.lang.text("日期", "Date"),
                        "2026-12-01",
                        &mut meta.date,
                        112.0,
                    );
                    changed |= meta_field(
                        ui,
                        self.lang.text("结果", "Result"),
                        "B+3.5",
                        &mut meta.result,
                        112.0,
                    );
                });
                if changed {
                    review.set_metadata(meta);
                }
                // 贴目与规则同样写进 SGF（`KM` / `RU`）：导入的棋谱常缺
                // 贴目或沿用错误规则，复盘时可直接校正。
                ui.horizontal(|ui| {
                    ui.label(RichText::new(l.komi).size(13.0));
                    let mut komi = review.komi();
                    let response = ui.add_sized(
                        [56.0, 22.0],
                        egui::DragValue::new(&mut komi)
                            .speed(0.5)
                            .range(0.0..=100.0)
                            .fixed_decimals(1),
                    );
                    if response.changed() {
                        review.set_komi(komi);
                    }
                    ui.add_space(10.0);
                    ui.label(RichText::new(l.rules).size(13.0));
                    let ruleset = review.ruleset();
                    egui::ComboBox::from_id_salt("review_ruleset")
                        .width(72.0)
                        .selected_text(match ruleset {
                            Ruleset::Chinese => l.rule_chinese,
                            Ruleset::Japanese => l.rule_japanese,
                        })
                        .show_ui(ui, |ui| {
                            let mut picked = ruleset;
                            ui.selectable_value(&mut picked, Ruleset::Chinese, l.rule_chinese);
                            ui.selectable_value(&mut picked, Ruleset::Japanese, l.rule_japanese);
                            if picked != ruleset {
                                review.set_ruleset(picked);
                            }
                        });
                });
                ui.label(
                    RichText::new(self.lang.text("保存时写入 SGF", "written to SGF on save"))
                        .size(11.0)
                        .color(crate::style::MUTED),
                );
            });
    }

    fn draw_review(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        review: &mut ReviewSession,
        view: &ViewModel,
    ) {
        let l = self.lang.labels();
        let compact = layout_mode(ctx.content_rect().width(), ctx.content_rect().height())
            == LayoutMode::Compact;
        // 长局首屏的分析与重点手会把教练区推到折叠线下；教练刚打开或
        // 扫描回填新报告时，若内容不在视口内就滚到教练标题，避免半行。
        let coach_signature = view.coach.as_ref().map(|coach| {
            (
                coach.title.len(),
                coach.lines.len(),
                coach.lines.iter().map(String::len).sum(),
            )
        });
        if coach_signature.is_some() && coach_signature != self.review_coach_signature {
            self.review_coach_scroll = true;
        }
        self.review_coach_signature = coach_signature;
        let mut back = false;
        egui::Panel::top("review_header")
            .exact_size(46.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(format!("← {}", l.review_back)).clicked() {
                        back = true;
                    }
                    ui.separator();
                    if ui.button("|<").on_hover_text(l.review_first).clicked() {
                        review.handle(Key::First);
                    }
                    if ui.button("<").on_hover_text(l.review_prev).clicked() {
                        review.handle(Key::Left);
                    }
                    if ui.button(">").on_hover_text(l.review_next).clicked() {
                        review.handle(Key::Right);
                    }
                    if ui.button(">|").on_hover_text(l.review_last).clicked() {
                        review.handle(Key::Last);
                    }
                    ui.label(format!("{} / {}", review.index(), review.total()));
                    if let Some(branch) = review.branch_indicator() {
                        ui.label(RichText::new(branch).color(crate::style::MUTED));
                    }
                    // 紧凑窗口横向空间不足，状态行会换行后被 46 pt 标题栏裁掉；
                    // 改为在右侧信息区顶部展示同一行元数据。
                    if !compact {
                        ui.separator();
                        ui.label(RichText::new(view.status.lines[0].trim()).strong());
                    }
                    // 复盘帮助原先只能靠 `?` 键发现；在顶栏右侧给一个入口，
                    // 与对局页的「快捷键与玩法」链接一致。保存是文档级操作，
                    // 放在顶栏后右栏主操作只剩一行，显示开关不再被挤到折叠线下。
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("?").on_hover_text(l.shortcuts_link).clicked() {
                            review.handle(Key::Help);
                        }
                        if ui.button(l.review_save).clicked() {
                            if let Some(path) = review_save_dialog(self.review_source.as_deref()) {
                                review.set_save_path(Some(path));
                                review.handle(Key::Save);
                            }
                        }
                        // 分析强度是复盘的核心观感设置：放在固定顶栏，不随
                        // 信息区滚动沉到折叠线下。
                        let mut depth = self.review_seconds;
                        egui::ComboBox::from_id_salt("review_depth")
                            .selected_text(review_depth_label(l, depth))
                            .width(92.0)
                            .show_ui(ui, |ui| {
                                for seconds in REVIEW_SECONDS_CHOICES {
                                    ui.selectable_value(
                                        &mut depth,
                                        seconds,
                                        review_depth_label(l, seconds),
                                    );
                                }
                            });
                        ui.label(
                            RichText::new(l.review_depth)
                                .size(12.0)
                                .color(crate::style::MUTED),
                        );
                        if depth != self.review_seconds {
                            self.review_seconds = depth;
                            review.set_analysis_ms(depth.saturating_mul(1_000));
                            self.persist_settings(|settings| settings.review_seconds = depth);
                        }
                    });
                });
            });
        if back {
            self.review_exit_prompt = Some(ReviewExit::Leave);
        }

        let mut lang_request = None;
        let mut theme_request = None;
        // 本帧悬停候选的有效变化点；右栏关闭后据此生成棋盘虚影。
        let mut pv_hover_points: Vec<weiqi_core::Point> = Vec::new();
        egui::Panel::right("review_info")
            .default_size(330.0)
            .resizable(false)
            .show(ui, |ui| {
                // 复盘右栏的信息量随分析结果增长；固定 220 pt 的棋谱面板在
                // 800×600 下会挤掉注释框与分析卡，这里按栏高取三成并封顶，
                // 短棋谱再按实际行数收缩。
                let list_rows = view
                    .move_list
                    .as_ref()
                    .map_or(0, |list| move_list_rows(list.items.len()));
                let list_height = review_move_list_height(ui.available_height(), list_rows);
                egui::Panel::bottom("review_move_list_panel")
                    .exact_size(list_height)
                    .show(ui, |ui| {
                        let Some(list) = &view.move_list else {
                            return;
                        };
                        ui.separator();
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(list.title.trim()).strong());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let state = review.app().current_state();
                                    let terminal = state.result().is_some() || state.is_scoring();
                                    let empty =
                                        state.history().is_empty() && state.setup().is_empty();
                                    let ready =
                                        !terminal && !empty && self.pending_launch.is_none();
                                    let response = ui
                                        .add_enabled(
                                            ready,
                                            egui::Button::new(
                                                RichText::new(l.review_continue).size(12.0),
                                            ),
                                        )
                                        .on_hover_text(l.review_continue_tip)
                                        .on_disabled_hover_text(if terminal {
                                            l.review_continue_finished
                                        } else if empty {
                                            l.review_continue_empty
                                        } else {
                                            self.lang.text("正在准备引擎…", "preparing engine…")
                                        });
                                    if response.clicked() {
                                        self.review_continue_prompt = true;
                                    }
                                    let main_line = review.is_main_line();
                                    if ui
                                        .add_enabled(
                                            !main_line,
                                            egui::Button::new(
                                                RichText::new(l.review_promote).size(12.0),
                                            ),
                                        )
                                        .on_hover_text(l.review_promote_tip)
                                        .on_disabled_hover_text(l.review_promote_done)
                                        .clicked()
                                    {
                                        review.promote_current_line();
                                    }
                                },
                            );
                        });
                        let row_height = 24.0;
                        let step = row_height + ui.spacing().item_spacing.y;
                        let rows = move_list_rows(list.items.len());
                        // 末尾补一屏空行，让最后几手也能对齐到行边界。
                        let padding = move_list_padding_rows(ui.available_height(), step);
                        let total_rows = rows + padding;
                        let current_row = list
                            .items
                            .iter()
                            .position(|item| item.highlight)
                            .map(|index| index / 2);
                        let mut area = egui::ScrollArea::vertical()
                            .id_salt("review_move_list")
                            .auto_shrink([false, false])
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                            );
                        if let Some(offset) = self.review_move_list_offset.take() {
                            area = area.vertical_scroll_offset(offset);
                        }
                        let mut jump = None;
                        // 长棋谱在底部面板里必然超出一屏：用可见滑块提示可回看。
                        let restore_visuals = muted_floating_scroll_bar(ui);
                        let output = area.show_rows(ui, row_height, total_rows, |ui, range| {
                            *ui.visuals_mut() = restore_visuals;
                            let cell = ((ui.available_width() - 6.0) / 2.0).max(48.0);
                            for row in range {
                                if row >= rows {
                                    // 尾部空行只占位，用来支撑滚动范围。
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(ui.available_width(), row_height),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.set_min_height(row_height);
                                        },
                                    );
                                    continue;
                                }
                                // 行高必须与 show_rows 的步长一致，否则滚动位置会漂移。
                                ui.allocate_ui_with_layout(
                                    egui::vec2(ui.available_width(), row_height),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.set_min_height(row_height);
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        for column in 0..2 {
                                            let index = row * 2 + column;
                                            match list.items.get(index) {
                                                Some(item) => {
                                                    let response = ui.add_sized(
                                                        [cell, row_height - 2.0],
                                                        egui::Button::selectable(
                                                            item.highlight,
                                                            (
                                                                egui::Atom::from(
                                                                    item.text.as_str(),
                                                                ),
                                                                egui::Atom::grow(),
                                                                egui::Atom::from(loss_atom(
                                                                    item.loss,
                                                                )),
                                                            ),
                                                        ),
                                                    );
                                                    let response = match item.loss {
                                                        Some(loss) => {
                                                            let detail = match self.lang {
                                                                Language::Zh => format!(
                                                                    "损失 {:.1}% · 本手准确率 {:.1}%",
                                                                    loss * 100.0,
                                                                    (1.0 - loss) * 100.0
                                                                ),
                                                                Language::En => format!(
                                                                    "loss {:.1}% · move accuracy {:.1}%",
                                                                    loss * 100.0,
                                                                    (1.0 - loss) * 100.0
                                                                ),
                                                            };
                                                            response.on_hover_text(detail)
                                                        }
                                                        None => response,
                                                    };
                                                    if response.clicked() {
                                                        jump = Some(item.number);
                                                    }
                                                }
                                                None => {
                                                    ui.add_space(cell);
                                                }
                                            }
                                        }
                                    },
                                );
                            }
                        });
                        // 只在当前手滚出可视区域时定位，用户在小范围内手动滚动不被打断。
                        if let Some(row) = current_row {
                            let top = row as f32 * step;
                            let view_top = output.state.clamped_offset().y;
                            let view_bottom = view_top + output.inner_rect.height();
                            if top < view_top - 0.5 || top + row_height > view_bottom + 0.5 {
                                self.review_move_list_offset =
                                    Some(((row as f32 - 2.0) * step).max(0.0));
                                ui.ctx().request_repaint();
                            }
                        }
                        if let Some(number) = jump {
                            review.goto(number);
                        }
                    });
                // 自动播放、失误、删除、重练是复盘的主操作，长局里信息区
                // 再高也不该把它们挤到折叠线下；放在棋谱面板上方的固定条，
                // 高度随语言与换行自适应。
                egui::Panel::bottom("review_actions_panel").show(ui, |ui| {
                    ui.separator();
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let playing = self.review_autoplay;
                        let label = match (compact, playing) {
                            (true, false) => l.review_play_short,
                            (true, true) => l.review_pause_short,
                            (false, false) => l.review_play,
                            (false, true) => l.review_pause,
                        };
                        if ui
                            .selectable_label(playing, label)
                            .on_hover_text(self.lang.text(
                                "按固定节奏逐手前进，末手自动停止；手动操作会暂停",
                                "advance at a fixed pace and stop at the end; manual input pauses",
                            ))
                            .clicked()
                        {
                            self.toggle_review_autoplay(review);
                        }
                        // 播放速度紧邻自动播放：慢速用于细看，快速用于扫谱。
                        let speed = self.review_speed;
                        if ui
                            .button(review_speed_label(speed))
                            .on_hover_text(self.lang.text(
                                "自动播放速度：0.5× 慢速 / 1× 常速 / 2× 快速（点击切换）",
                                "autoplay speed: 0.5x slow / 1x normal / 2x fast (click to cycle)",
                            ))
                            .clicked()
                        {
                            let next = next_review_speed(speed);
                            self.review_speed = next;
                            if self.review_autoplay {
                                self.review_autoplay_next =
                                    Instant::now() + review_autoplay_interval(next);
                            }
                            self.persist_settings(|settings| settings.review_speed = next);
                        }
                        if ui.button(l.review_blunder).clicked() {
                            review.handle(Key::Blunder);
                        }
                        if ui
                            .add_enabled(review.can_delete(), egui::Button::new(l.review_delete))
                            .on_hover_text(self.lang.text(
                                "删除当前手及其后续变化",
                                "delete this move and its later variations",
                            ))
                            .clicked()
                        {
                            review.handle(Key::DeleteNode);
                        }
                        if review.can_undo_delete() && ui.button(l.review_undo_delete).clicked() {
                            review.handle(Key::Undo);
                        }
                        let practice_tip = match review.current_issue() {
                            Some((node, loss)) => match self.lang {
                                Language::Zh => {
                                    format!("重练第 {node} 手（损失 {:.1}%）", loss * 100.0)
                                }
                                Language::En => {
                                    format!("practice move {node} (loss {:.1}%)", loss * 100.0)
                                }
                            },
                            None => String::from(self.lang.text(
                                "当前手不是问题手：重练最大失误",
                                "current move is fine: practice the biggest loss",
                            )),
                        };
                        if ui
                            .button(l.review_practice)
                            .on_hover_text(practice_tip)
                            .clicked()
                        {
                            review.handle(Key::Practice);
                        }
                    });
                    ui.add_space(6.0);
                });
                // 同位置变化固定在各滚动区之上：教练展开后信息区会滚到报告，
                // 变化列表若留在滚动内容里会被挤走，用户只剩 [ / ] 盲切。
                let siblings = review.siblings();
                if !siblings.is_empty() {
                    egui::Panel::top("review_variation_bar").show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(l.review_variations).strong());
                            for entry in &siblings {
                                // 当前分支用加粗文本，其余用按钮：一眼能看出
                                // 哪些可以点、哪些已经在看。
                                if entry.current {
                                    ui.label(RichText::new(entry.label.as_str()).strong());
                                } else {
                                    let mut response = ui.button(entry.label.as_str());
                                    if let Some(comment) = entry.comment.as_deref() {
                                        let first = comment.lines().next().unwrap_or_default();
                                        response = response.on_hover_text(first);
                                    }
                                    if response.clicked() {
                                        self.review_autoplay = false;
                                        review.goto_sibling(entry.index);
                                    }
                                }
                            }
                        });
                        ui.add_space(4.0);
                    });
                }
                // 复盘信息（注释、开关、自动播放）通常在首屏之外；默认悬浮
                // 滑块与暖纸背景近乎同色，看不出还能滚动。改为次要墨色滑块。
                let restore_visuals = muted_floating_scroll_bar(ui);
                let mut info_scroll = egui::ScrollArea::vertical()
                    .id_salt("review_info_scroll")
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);
                // 取证钩子：把信息区固定在指定偏移，锁屏也能截到分析卡中段。
                if let Some(offset) = self.auto_scroll {
                    info_scroll = info_scroll.vertical_scroll_offset(offset);
                }
                info_scroll.show(ui, |ui| {
                        *ui.visuals_mut() = restore_visuals;
                        // 复盘信息密集，行距从全局 8 收到 6，给分析卡的走势图
                        // 与候选多让出首屏高度。
                        ui.spacing_mut().item_spacing.y = 6.0;
                        if let Some(players) = review.players_line() {
                            ui.label(RichText::new(players).strong());
                        }
                        let metadata = review.metadata();
                        if let Some(info) = review_info_line(
                            metadata.date.as_deref(),
                            metadata.result.as_deref(),
                            self.lang,
                        ) {
                            ui.label(RichText::new(info).size(12.0).color(crate::style::MUTED));
                        }
                        if compact {
                            ui.label(
                                RichText::new(view.status.lines[0].trim())
                                    .size(12.0)
                                    .color(crate::style::MUTED),
                            );
                        }
                        let total = review.total();
                        let mut position = review.index() as i32;
                        if ui
                            .add(
                                egui::Slider::new(&mut position, 0..=total as i32)
                                    // 数值框内的前后缀随语言切换：英文 `Move 0`、
                                    // 中文 `第 0 手`；放在数值后当标签会读成
                                    // `0 Move` / `0 手数`。
                                    .prefix(self.lang.text("第 ", "Move "))
                                    .suffix(self.lang.text(" 手", "")),
                            )
                            .changed()
                        {
                            review.goto(position as usize);
                        }
                        // 宽屏按「定位 → 标注 → 跳转 → 补全信息 → 分析」排列；
                        // 紧凑窗口把这块移到分析之后，保证走势图与胜率摘要
                        // 在 800×600 首屏可见。
                        if !compact {
                            self.review_secondary_info(ui, review);
                            ui.separator();
                        }
                        // 分析卡优先于注释：宽屏 1100×820 里三行注释框会把
                        // 候选按钮推到固定操作条下方；统一改为分析之后再编辑
                        // 注释，两种布局的首屏都能看完整分析。

                        if review.analysis_pending() {
                            ui.label(l.review_analysis_pending);
                        }
                        if let Some(analysis) = &view.analysis {
                            ui.separator();
                            // 复盘侧栏固定约 330 pt：整条标题会在「节点」处
                            // 折出孤字。GUI 把最后一段（曲线覆盖说明）拆到
                            // 第二行并用小号弱化字，TUI 仍使用客户端单行标题。
                            let (primary, note) = analysis_title_parts(&analysis.title);
                            ui.horizontal(|ui| {
                                let title = ui.label(RichText::new(primary).strong());
                                if compact {
                                    if let Some(note) = note {
                                        title.on_hover_text(note);
                                    }
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if let Some((done, total)) = review.deep_scan_progress() {
                                            if ui.small_button(l.review_deep_scan_stop).clicked() {
                                                review.cancel_deep_scan();
                                            }
                                            ui.label(
                                                RichText::new(format!("{done}/{total}"))
                                                    .size(12.0)
                                                    .color(crate::style::MUTED),
                                            );
                                        } else if review.can_deep_scan()
                                            && ui
                                                .small_button(l.review_deep_scan)
                                                .on_hover_text(l.review_deep_scan_tip)
                                                .clicked()
                                        {
                                            review.start_deep_scan();
                                        }
                                        // 视角放在深度分析左侧：深度分析保持最右，
                                        // 标题行在 330 pt 侧栏内不换行。
                                        let view_label = match review.perspective() {
                                            Color::Black => l.review_view_black,
                                            Color::White => l.review_view_white,
                                        };
                                        if ui
                                            .small_button(view_label)
                                            .on_hover_text(l.review_view_tip)
                                            .clicked()
                                        {
                                            review.handle(Key::TogglePerspective);
                                        }
                                    },
                                );
                            });
                            if let Some(note) = note {
                                // 紧凑窗口把说明收进标题悬停，给曲线与摘要让出
                                // 约 18 pt，保证 800×600 首屏能看到胜率读数。
                                if !compact {
                                    ui.label(
                                        RichText::new(note).size(12.0).color(crate::style::MUTED),
                                    );
                                }
                            }
                            // 整局走势先于数值摘要：宽屏首屏即可看到曲线全貌，
                            // 再往下才是当前局的胜率/损失/目差与候选。
                            let has_winrate = !analysis.heuristic && analysis.curve.len() >= 2;
                            let has_score = analysis.score_curve.len() >= 2;
                            // 紧凑窗口把走势图压到 64 pt，让摘要与候选进入首屏。
                            let curve_height = if compact {
                                64.0
                            } else {
                                REVIEW_CURVE_HEIGHT
                            };
                            if analysis.heuristic {
                                // 纯 Rust 启发分析没有胜率：只画启发分走势。
                                // 固定 50% 的占位胜率绝不能画成真实曲线。
                                if has_score {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(l.review_heuristic_tab)
                                                .size(12.0)
                                                .color(crate::style::MUTED),
                                        );
                                        if let Some(value) = cached_value(
                                            &analysis.curve_nodes,
                                            &analysis.score_curve,
                                            review.index(),
                                        ) {
                                            ui.label(
                                                RichText::new(heuristic_marker(value))
                                                    .size(12.0)
                                                    .color(self.palette.last_move),
                                            );
                                        }
                                    });
                                    if let Some(node) = draw_score_curve(
                                        ui,
                                        &analysis.score_curve,
                                        &analysis.curve_nodes,
                                        review.index(),
                                        review.total(),
                                        curve_height,
                                        &self.palette,
                                        true,
                                    ) {
                                        review.goto(node);
                                    }
                                }
                            } else if has_winrate || has_score {
                                ui.horizontal_wrapped(|ui| {
                                    ui.selectable_value(
                                        &mut self.review_curve,
                                        CurveMode::Winrate,
                                        l.review_winrate_tab,
                                    );
                                    ui.selectable_value(
                                        &mut self.review_curve,
                                        CurveMode::Score,
                                        l.review_score_tab,
                                    );
                                    // 目差模式把当前值放在切换行，省掉一整行标签。
                                    if self.review_curve == CurveMode::Score {
                                        if let Some(value) = cached_value(
                                            &analysis.curve_nodes,
                                            &analysis.score_curve,
                                            review.index(),
                                        ) {
                                            ui.label(
                                                RichText::new(score_marker(value))
                                                    .size(12.0)
                                                    .color(self.palette.last_move),
                                            );
                                        }
                                    }
                                });
                                match self.review_curve {
                                    CurveMode::Winrate if has_winrate => {
                                        if let Some(node) = draw_winrate_curve(
                                            ui,
                                            &analysis.curve,
                                            &analysis.curve_nodes,
                                            review.index(),
                                            review.total(),
                                            curve_height,
                                            &self.palette,
                                        ) {
                                            review.goto(node);
                                        }
                                    }
                                    CurveMode::Winrate => {
                                        ui.label(RichText::new(l.review_winrate_empty).size(12.0));
                                    }
                                    CurveMode::Score if has_score => {
                                        if let Some(node) = draw_score_curve(
                                            ui,
                                            &analysis.score_curve,
                                            &analysis.curve_nodes,
                                            review.index(),
                                            review.total(),
                                            curve_height,
                                            &self.palette,
                                            false,
                                        ) {
                                            review.goto(node);
                                        }
                                    }
                                    CurveMode::Score => {
                                        ui.label(RichText::new(l.review_score_empty).size(12.0));
                                    }
                                }
                            }
                            for (index, line) in analysis.lines.iter().enumerate() {
                                if Some(index) == analysis.candidate_line
                                    && !analysis.candidates.is_empty()
                                {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        for candidate in &analysis.candidates {
                                            let label = format!(
                                                "{}  {}",
                                                candidate.rank, candidate.summary
                                            );
                                            let mut hover_text = match self.lang {
                                                Language::Zh if candidate.pv.is_empty() => {
                                                    String::from("点击在此下一手变化")
                                                }
                                                Language::Zh => {
                                                    format!("变化 {} · 点击落子", candidate.pv)
                                                }
                                                Language::En if candidate.pv.is_empty() => {
                                                    String::from("click to play this variation")
                                                }
                                                Language::En => {
                                                    format!("pv {} · click to play", candidate.pv)
                                                }
                                            };
                                            if candidate.pv_points.len() > 1 {
                                                hover_text.push_str(match self.lang {
                                                    Language::Zh => " · 悬停可在棋盘预览变化",
                                                    Language::En => {
                                                        " · hover to preview on the board"
                                                    }
                                                });
                                            }
                                            let response = ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new(label).size(12.0),
                                                    )
                                                    .min_size(egui::vec2(0.0, 22.0))
                                                    .corner_radius(egui::CornerRadius::same(6)),
                                                )
                                                .on_hover_text(hover_text);
                                            if response.hovered()
                                                || self.auto_pv_hover == Some(candidate.rank)
                                            {
                                                pv_hover_points = candidate.pv_points.clone();
                                            }
                                            if response.clicked() {
                                                review.set_cursor(candidate.point);
                                                review.handle(Key::Enter);
                                            }
                                        }
                                    });
                                    continue;
                                }
                                ui.add(egui::Label::new(RichText::new(line).size(13.0)).wrap());
                            }
                        }
                        if review.show_ownership() && view.board.ownership.is_empty() {
                            ui.label(
                                self.lang
                                    .text("归属数据尚未就绪…", "ownership data not ready..."),
                            );
                        }
                        // 紧凑窗口把标记/重点手/对局信息放到分析之后：打开
                        // 复盘即可看到走势图、胜率摘要与前三候选。
                        if compact {
                            ui.separator();
                            self.review_secondary_info(ui, review);
                            ui.separator();
                        }
                        if let Some(coach) = &view.coach {
                            ui.separator();
                            let title = ui.label(RichText::new(coach.title.trim()).strong());
                            let mut block = title.rect;
                            let issues = review.coach_issues();
                            let mut skip = 0;
                            if let Some(first) = coach.lines.first() {
                                let response = ui
                                    .add(egui::Label::new(RichText::new(first).size(13.0)).wrap());
                                block = block.union(response.rect);
                                skip = 1;
                            }
                            for issue in &issues {
                                let text = match self.lang {
                                    Language::Zh => format!(
                                        "→ 第 {} 手 {} −{:.1}%",
                                        issue.node,
                                        issue.kind.label(self.lang.core()),
                                        issue.loss * 100.0
                                    ),
                                    Language::En => format!(
                                        "→ m{} {} -{:.1}%",
                                        issue.node,
                                        issue.kind.label(self.lang.core()),
                                        issue.loss * 100.0
                                    ),
                                };
                                let response = ui
                                    .add(
                                        egui::Label::new(
                                            RichText::new(text)
                                                .size(13.0)
                                                .color(crate::style::ACCENT),
                                        )
                                        .sense(egui::Sense::click())
                                        .wrap(),
                                    )
                                    .on_hover_text(&issue.explanation);
                                block = block.union(response.rect);
                                if response.clicked() {
                                    self.review_autoplay = false;
                                    review.goto(issue.node);
                                }
                            }
                            skip += issues.len();
                            let counts = review.coach_counts();
                            if !counts.is_empty() {
                                let total: u32 = counts.iter().map(|(_, count)| *count).sum();
                                let width = ui.available_width().min(320.0);
                                let (rect, response) = ui.allocate_exact_size(
                                    egui::vec2(width, 8.0),
                                    egui::Sense::hover(),
                                );
                                {
                                    let painter = ui.painter();
                                    let mut left = rect.left();
                                    for (index, (kind, count)) in counts.iter().enumerate() {
                                        let fraction = *count as f32 / total as f32;
                                        let segment = if index + 1 == counts.len() {
                                            (rect.right() - left).max(0.0)
                                        } else {
                                            (rect.width() * fraction).max(3.0)
                                        };
                                        painter.rect_filled(
                                            egui::Rect::from_min_size(
                                                egui::pos2(left, rect.top()),
                                                egui::vec2(segment, rect.height()),
                                            ),
                                            2.0,
                                            kind_color(*kind),
                                        );
                                        left += segment;
                                    }
                                }
                                let summary = counts
                                    .iter()
                                    .map(|(kind, count)| {
                                        format!("{} {count}", kind.label(self.lang.core()))
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" · ");
                                response.on_hover_text(summary);
                                block = block.union(rect);
                                ui.horizontal_wrapped(|ui| {
                                    for (kind, count) in &counts {
                                        ui.label(
                                            RichText::new("■")
                                                .size(10.0)
                                                .color(kind_color(*kind)),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{} {count}",
                                                kind.label(self.lang.core())
                                            ))
                                            .size(12.0),
                                        );
                                    }
                                });
                                // 原来的「错误类型 …」文本行由色条与图例取代。
                                skip += 1;
                            }
                            for line in coach.lines.iter().skip(skip) {
                                let response =
                                    ui.add(egui::Label::new(RichText::new(line).size(13.0)).wrap());
                                block = block.union(response.rect);
                            }
                            if self.review_coach_scroll {
                                if !ui.clip_rect().contains_rect(block) {
                                    title.scroll_to_me(Some(egui::Align::TOP));
                                }
                                self.review_coach_scroll = false;
                            }
                        }
                        ui.separator();
                        self.review_comment_editor(ui, review);
                        ui.separator();
                        // 低频显示设置放在分析之后；主操作已固定在棋谱上方的
                        // 操作条里，任何窗口高度下都不会被内容挤出首屏。
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .selectable_label(review.show_ownership(), l.review_ownership)
                                .clicked()
                            {
                                review.handle(Key::ToggleOwnership);
                            }
                            if ui
                                .selectable_label(review.coach_visible(), l.review_coach)
                                .clicked()
                            {
                                review.handle(Key::Coach);
                            }
                            if ui
                                .selectable_label(review.coordinates(), l.review_coordinates)
                                .clicked()
                            {
                                review.handle(Key::ToggleCoordinates);
                            }
                            if ui
                                .selectable_label(review.show_move_numbers(), l.show_move_numbers)
                                .clicked()
                            {
                                review.handle(Key::ToggleMoveNumbers);
                            }
                            // 语言与主题属于低频显示设置，和其余开关一起放在分析之后，
                            // 不再占用分析卡之前的首屏空间。
                            ui.separator();
                            ui.label(l.language);
                            if ui
                                .selectable_label(
                                    self.lang == Language::Zh,
                                    language_toggle_label(self.lang.app()),
                                )
                                .clicked()
                            {
                                lang_request = Some(AppLanguage::Zh);
                            }
                            if ui
                                .selectable_label(self.lang == Language::En, "English")
                                .clicked()
                            {
                                lang_request = Some(AppLanguage::En);
                            }
                            let mut high = self.theme == AppTheme::HighContrast;
                            if ui.checkbox(&mut high, l.high_contrast_toggle).changed() {
                                theme_request = Some(if high {
                                    AppTheme::HighContrast
                                } else {
                                    AppTheme::Default
                                });
                            }
                        });
                        if let Some(notice) = review.last_notice() {
                            // 复盘内部的提示已作为分析面板最后一行展示；
                            // 这里只补会话级提示（引擎准备、保存失败等），
                            // 避免同一句在同屏出现两遍。
                            let shown_in_analysis = view
                                .analysis
                                .as_ref()
                                .and_then(|panel| panel.lines.last())
                                .is_some_and(|line| line == notice);
                            if !shown_in_analysis {
                                ui.separator();
                                ui.colored_label(WARNING, notice);
                            }
                        }
                        ui.separator();
                        ui.label(
                            RichText::new(l.review_variation_hint)
                                .size(12.0)
                                .color(crate::style::MUTED),
                        );
                        for line in view.status.lines.iter().skip(1) {
                            // 注释由上方注释卡片完整展示；状态行只保留位置与分支信息。
                            let cut = line.find(" | comment ").or_else(|| line.find(" | 注释 "));
                            let text = cut.map_or(line.as_str(), |index| &line[..index]);
                            ui.add(egui::Label::new(RichText::new(text).size(13.0)).wrap());
                        }
                        // 与下方固定的 Move list 面板留出呼吸空间，避免最后一行紧贴分隔线。
                        ui.add_space(10.0);
                    });
            });

        if let Some(lang) = lang_request {
            let accepted = lang != AppLanguage::Zh || self.enable_chinese(ctx);
            if accepted {
                review.set_language(lang);
                self.lang = Language::from_app(lang);
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                    self.lang.window_title().to_owned(),
                ));
                self.persist_settings(|settings| settings.language = lang);
            }
        }
        if let Some(theme) = theme_request {
            review.set_theme(theme);
            self.theme = theme;
            self.palette = palette_for(theme);
            self.persist_settings(|settings| settings.theme = theme.key().to_owned());
        }

        let mut scene = scene_from_view(view);
        if !pv_hover_points.is_empty() {
            let to_move = review.app().current_state().to_move();
            scene.variation =
                variation_ghosts(&pv_hover_points, &scene.stones, to_move, scene.size);
        }
        egui::CentralPanel::default().show(ui, |ui| {
            let available = ui.available_rect_before_wrap();
            let (response, painter) = ui.allocate_painter(available.size(), egui::Sense::click());
            let side = available.width().min(available.height());
            let margin = board_margin(side, scene.size, compact);
            let rect = board_rect(response.rect, margin);
            draw_board(&painter, rect, &scene, &self.palette);
            if let Some(pos) = response.interact_pointer_pos() {
                let shift = ctx.input(|i| i.modifiers.shift);
                if review.mark_tool().is_some() {
                    // 标记模式：左键添加/切换，右键清除；不落子、不摆变化。
                    if let Some(point) = hit_test(rect, scene.size, pos) {
                        if response.secondary_clicked() {
                            review.clear_mark(point);
                        } else if response.clicked() {
                            review.set_cursor(point);
                            review.toggle_mark(point);
                        }
                    }
                } else if response.secondary_clicked() || (response.clicked() && shift) {
                    if let Some(point) = hit_test(rect, scene.size, pos) {
                        if let Err(err) = review.play_variation(point) {
                            self.last_notice = Some(SessionNotice::warning(err));
                        }
                    }
                } else if response.double_clicked() {
                    if let Some(point) = hit_test(rect, scene.size, pos) {
                        review.set_cursor(point);
                        review.handle(Key::Enter);
                    }
                } else if response.clicked() {
                    if let Some(point) = hit_test(rect, scene.size, pos) {
                        review.set_cursor(point);
                    }
                }
            }
        });

        if view.help {
            let mut close = false;
            let max_width = (ctx.content_rect().width() - 80.0).clamp(240.0, 520.0);
            // 帮助行数随功能增长；800×600 下必须完整可读，超高时在浮层内滚动。
            let max_body = (ctx.content_rect().height() - 110.0).max(160.0);
            let modal = instant_modal("review_help").show(ctx, |ui| {
                ui.set_max_width(max_width);
                ui.heading(self.lang.text("复盘帮助", "Review help"));
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .max_height(max_body)
                    .show(ui, |ui| {
                        for line in review_help_lines(self.lang) {
                            ui.add(egui::Label::new(RichText::new(*line).size(13.0)).wrap());
                        }
                    });
                ui.add_space(8.0);
                if ui.button(self.lang.text("关闭", "Close")).clicked() {
                    close = true;
                }
            });
            if modal.should_close() {
                close = true;
            }
            if close {
                review.handle(Key::Help);
            }
        }

        if let Some(exit) = self.review_exit_prompt {
            let mut action = None;
            let modal = instant_modal("review_close_prompt").show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.heading(l.review_close_title);
                ui.label(l.review_close_body);
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if crate::style::primary_button(ui, l.review_save_exit).clicked() {
                        action = Some(0_u8);
                    }
                    if ui.button(l.review_exit).clicked() {
                        action = Some(1);
                    }
                    if ui.button(l.review_cancel).clicked() {
                        action = Some(2);
                    }
                });
            });
            if modal.should_close() {
                action = Some(2);
            }
            match action {
                Some(0) => {
                    if let Some(path) = review_save_dialog(self.review_source.as_deref()) {
                        review.set_save_path(Some(path));
                        review.handle(Key::Save);
                        self.review_exit_prompt = None;
                        self.finish_review_exit(ctx, review, exit);
                    }
                }
                Some(1) => {
                    self.review_exit_prompt = None;
                    self.finish_review_exit(ctx, review, exit);
                }
                Some(2) => self.review_exit_prompt = None,
                Some(_) | None => {}
            }
        }

        if self.review_continue_prompt {
            let mut action = None;
            let index = review.index();
            let human = review.app().current_state().to_move();
            let color = match (self.lang, human) {
                (Language::Zh, Color::Black) => "黑方",
                (Language::Zh, Color::White) => "白方",
                (Language::En, Color::Black) => "Black",
                (Language::En, Color::White) => "White",
            };
            let body = match self.lang {
                Language::Zh => format!(
                    "将以第 {index} 手后的局面开始一局不限时的本地人机对弈，你执{color}。\
                     复盘中的未保存变化与注释不会带入。"
                ),
                Language::En => format!(
                    "Start an untimed local game from the position after move {index}; \
                     you play {color}. Unsaved variations and notes stay in the review."
                ),
            };
            let modal = instant_modal("review_continue_prompt").show(ctx, |ui| {
                ui.set_max_width(440.0);
                ui.heading(l.review_continue_title);
                ui.label(body);
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if crate::style::primary_button(ui, l.review_continue_start).clicked() {
                        action = Some(0_u8);
                    }
                    if ui.button(l.review_cancel).clicked() {
                        action = Some(1);
                    }
                });
            });
            if modal.should_close() {
                action = Some(1);
            }
            match action {
                Some(0) => match self.review_practice_request(review) {
                    Ok((config, state)) => {
                        self.review_continue_prompt = false;
                        self.review_practice_error = None;
                        self.launch_practice(config, state);
                    }
                    Err(err) => {
                        self.review_continue_prompt = false;
                        self.review_practice_error = Some(err);
                    }
                },
                Some(1) => self.review_continue_prompt = false,
                Some(_) | None => {}
            }
        }

        if let Some(err) = self.review_practice_error.clone() {
            let mut close = false;
            let modal = instant_modal("review_practice_error").show(ctx, |ui| {
                ui.set_max_width(440.0);
                ui.heading(l.review_continue_title);
                ui.label(err);
                ui.add_space(8.0);
                if ui.button(l.review_cancel).clicked() {
                    close = true;
                }
            });
            if modal.should_close() || close {
                self.review_practice_error = None;
            }
        }
    }

    /// 执行已确认的复盘退出：关窗口或返回到来的界面。
    fn finish_review_exit(
        &mut self,
        ctx: &egui::Context,
        review: &mut ReviewSession,
        exit: ReviewExit,
    ) {
        match exit {
            ReviewExit::Window => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ReviewExit::Leave => review.handle(Key::Quit),
        }
    }

    /// 棋谱库：浏览归档棋谱并进入复盘。
    fn record_ui(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let Some(record) = self.record.as_ref() else {
            return;
        };
        let l = self.lang.labels();
        let lang = self.lang;
        let mut back = false;
        egui::Panel::top("record_top").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button(format!("← {}", l.gallery_back)).clicked() {
                    back = true;
                }
                ui.separator();
                ui.label(RichText::new(l.record_title).strong());
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            // 战绩内容在 800×600 下会超出首屏；用固定轨道的滚动条提示还有
            // 对手表与错误类型，宽屏内容不足一屏时不占位置。
            let restore_visuals = Some(compact_scroll_bar(ui));
            egui::ScrollArea::vertical()
                .id_salt("record_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if let Some(visuals) = restore_visuals {
                        *ui.visuals_mut() = visuals;
                    }
                    if let Some(warning) = &record.warning {
                        ui.colored_label(WARNING, warning);
                        ui.add_space(6.0);
                    }
                    let profile = &record.profile;
                    if profile.games == 0
                        && profile.review_moves == 0
                        && profile.practice_attempts == 0
                    {
                        // 空档案也给出居中的说明，而不是左上角一行小字。
                        ui.add_space((ui.available_height() * 0.24).max(24.0));
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(l.record_empty).size(18.0).strong());
                            ui.add_space(8.0);
                            ui.label(RichText::new(l.record_empty_hint).color(crate::style::MUTED));
                        });
                        return;
                    }
                    if profile.games > 0 {
                        if ui.available_width() >= WIDE_LAYOUT_MIN_WIDTH {
                            // 宽屏左右分栏：左侧总览，右侧对手表，互不挤压。
                            ui.columns(2, |columns| {
                                record_summary_ui(&mut columns[0], profile, lang, l);
                                record_opponents_ui(&mut columns[1], profile, lang, l);
                            });
                        } else {
                            record_summary_ui(ui, profile, lang, l);
                            if !profile.opponents.is_empty() {
                                ui.add_space(8.0);
                                record_opponents_ui(ui, profile, lang, l);
                            }
                        }
                    } else {
                        record_summary_ui(ui, profile, lang, l);
                    }
                    record_errors_ui(ui, profile, lang, l);
                });
        });

        if back {
            self.record = None;
        }
    }

    fn gallery_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(mut gallery) = self.gallery.take() else {
            return;
        };
        let l = self.lang.labels();
        let mut back = false;
        let mut open_sgf = false;
        let mut reload = false;
        let mut selected: Option<String> = None;
        let mut pending_delete: Option<(String, String)> = None;

        egui::Panel::top("gallery_header")
            .exact_size(46.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(format!("← {}", l.gallery_back)).clicked() {
                        back = true;
                    }
                    ui.separator();
                    ui.label(RichText::new(l.gallery_title).strong());
                    if ui.button(l.gallery_open_sgf).clicked() {
                        open_sgf = true;
                    }
                    if ui.button(l.gallery_refresh).clicked() {
                        reload = true;
                    }
                });
            });

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.gallery_query)
                        .hint_text(l.gallery_search_hint)
                        .desired_width(220.0),
                );
                egui::ComboBox::from_id_salt("gallery_sort")
                    .selected_text(self.gallery_sort.label(self.lang))
                    .show_ui(ui, |ui| {
                        for sort in GallerySort::ALL {
                            ui.selectable_value(
                                &mut self.gallery_sort,
                                sort,
                                sort.label(self.lang),
                            );
                        }
                    });
                if !self.gallery_query.trim().is_empty() {
                    let shown = gallery_visible(
                        &gallery.entries,
                        &self.gallery_query,
                        self.gallery_sort,
                        self.lang,
                    )
                    .len();
                    ui.label(format!("{shown} / {}", gallery.entries.len()));
                }
            });
            ui.add_space(4.0);
            let visible = gallery_visible(
                &gallery.entries,
                &self.gallery_query,
                self.gallery_sort,
                self.lang,
            );
            let has_notices = gallery.error.is_some()
                || gallery.notice.is_some()
                || self.last_notice.is_some()
                || !gallery.warnings.is_empty()
                || !self.gallery_query.trim().is_empty();
            // 锁屏取证：直接对第一条可见棋谱弹出删除确认，按钮仍走真实路径。
            if self.auto_delete && self.gallery_delete.is_none() {
                if let Some(entry) = visible.first() {
                    self.gallery_delete =
                        Some((entry.id.clone(), gallery_meta(entry, self.lang, true)));
                    self.auto_delete = false;
                }
            }
            if gallery.entries.is_empty() && !has_notices {
                // 空库不该是左上角一行小字配一条满高滚动条：居中给出
                // 说明与打开入口，首次启动就知道下一步能做什么。
                ui.add_space((ui.available_height() * 0.22).max(24.0));
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(l.gallery_empty.trim_end_matches('。').trim_end_matches('.'))
                            .size(18.0)
                            .strong(),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new(l.gallery_empty_hint).color(crate::style::MUTED));
                    ui.add_space(16.0);
                    if ui.button(l.gallery_open_sgf).clicked() {
                        open_sgf = true;
                    }
                });
            } else {
                // 棋谱库条目多时必然溢出：常显滚动条，明确告诉用户下面还有内容。
                // 少量条目（≤8）或纯空库不显示空轨道。
                let force_bar = visible.len() > 8 || !gallery.warnings.is_empty();
                let restore_visuals = Some(compact_scroll_bar(ui));
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("gallery_scroll")
                    .auto_shrink([false, false]);
                if force_bar {
                    area = area.scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                    );
                }
                area.show(ui, |ui| {
                    if let Some(visuals) = restore_visuals.clone() {
                        *ui.visuals_mut() = visuals;
                    }
                    if let Some(error) = &gallery.error {
                        ui.colored_label(WARNING, error);
                    }
                    if let Some(notice) = &gallery.notice {
                        ui.label(notice);
                    }
                    if let Some(notice) = &self.last_notice {
                        ui.colored_label(notice_color(notice.level), &notice.text);
                    }
                    // 单文件读取失败压成一行摘要，完整路径与原因放到悬停提示；
                    // 目录级失败（读不到目录本身）仍直接显示。
                    let (file_warnings, other_warnings): (Vec<&String>, Vec<&String>) = gallery
                        .warnings
                        .iter()
                        .partition(|warning| warning.starts_with("skipping "));
                    if !file_warnings.is_empty() {
                        let summary = gallery_warning_summary(file_warnings.len(), self.lang);
                        let details = file_warnings
                            .iter()
                            .map(|warning| gallery_warning_detail(warning.as_str()))
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.colored_label(WARNING, summary).on_hover_text(details);
                    }
                    for warning in other_warnings {
                        ui.colored_label(WARNING, warning);
                    }
                    if gallery.entries.is_empty() {
                        ui.label(l.gallery_empty);
                    } else if visible.is_empty() {
                        ui.label(l.gallery_no_match);
                    }
                    for entry in visible {
                        let meta = gallery_meta(entry, self.lang, true);
                        ui.horizontal(|ui| {
                            // 先按右到左排按钮，再把摘要放进按钮左侧的剩余空间：
                            // 摘要行宽只按剩余宽度截断，长对手名不会再压到「复盘」
                            // 按钮文字上（此前摘要按整行测宽，与按钮重叠）。
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button(l.gallery_delete).clicked() {
                                        pending_delete = Some((
                                            entry.id.clone(),
                                            gallery_meta(entry, self.lang, false),
                                        ));
                                    }
                                    if ui.button(l.gallery_review).clicked() {
                                        selected = Some(entry.id.clone());
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(egui::Label::new(meta.as_str()).truncate())
                                                .on_hover_text(meta.as_str());
                                        },
                                    );
                                },
                            );
                        });
                        ui.separator();
                    }
                });
            }
        });

        if back {
            self.gallery = None;
            self.gallery_delete = None;
            self.gallery_query.clear();
            return;
        }
        if reload {
            gallery.reload();
        }
        if open_sgf {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("SGF", &["sgf"])
                .pick_file()
            {
                self.gallery = Some(gallery);
                self.open_review_file(path);
                return;
            }
        }
        if let Some(id) = selected {
            self.gallery = Some(gallery);
            self.open_archived_game(&id);
            return;
        }
        if let Some(pending) = pending_delete {
            self.gallery_delete = Some(pending);
        }
        if let Some((id, label)) = self.gallery_delete.clone() {
            let mut confirmed = false;
            let mut cancelled = ctx.input(|input| input.key_pressed(egui::Key::Escape));
            let modal = instant_modal("gallery_delete").show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.heading(l.gallery_delete);
                ui.label(l.gallery_delete_question);
                ui.label(RichText::new(label.as_str()).strong());
                ui.horizontal(|ui| {
                    if ui.button(l.confirm).clicked() {
                        confirmed = true;
                    }
                    if ui.button(l.cancel).clicked() {
                        cancelled = true;
                    }
                });
            });
            if confirmed {
                match library::remove(&gallery.dir, &id) {
                    Ok(path) => {
                        gallery.notice = Some(format!("{} {}", l.gallery_deleted, path.display()));
                        gallery.reload();
                    }
                    Err(err) => {
                        gallery.error = Some(format!("{}: {err}", l.gallery_delete_failed));
                    }
                }
                self.gallery_delete = None;
            } else if cancelled || modal.should_close() {
                self.gallery_delete = None;
            }
            self.gallery = Some(gallery);
            return;
        }
        self.gallery = Some(gallery);
    }

    fn open_archived_game(&mut self, id: &str) {
        let Some(dir) = self.gallery.as_ref().map(|gallery| gallery.dir.clone()) else {
            return;
        };
        match library::read(&dir, id) {
            Ok(game) => {
                self.open_review_text(game.text);
            }
            Err(err) => self.last_notice = Some(SessionNotice::warning(err)),
        }
    }

    /// 启动时直接打开命令行给出的棋谱；解析失败在设置页给出可行动提示。
    #[must_use]
    pub fn with_review_file(mut self, path: PathBuf) -> Self {
        self.open_review_file(path);
        self
    }

    /// 把拖入窗口的 SGF 打开为复盘；对局/复盘/棋谱库进行中不处理，避免丢失状态。
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let path = ctx.input(|input| {
            input.raw.dropped_files.iter().find_map(|file| {
                let path = file.path();
                (!path.as_os_str().is_empty()).then(|| path.to_path_buf())
            })
        });
        let Some(path) = path else {
            return;
        };
        if self.review.is_some()
            || self.record.is_some()
            || self.gallery.is_some()
            || self.session.is_some()
        {
            return;
        }
        if !is_sgf_path(&path) {
            self.last_notice = Some(SessionNotice::warning(match self.lang {
                Language::Zh => format!("只能打开 .sgf 棋谱：{}", path.display()),
                Language::En => format!("only .sgf game records can be opened: {}", path.display()),
            }));
            return;
        }
        self.open_review_file(path);
    }

    fn open_review_file(&mut self, path: PathBuf) {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                if self.open_review_text(text) {
                    self.review_source = Some(path);
                }
            }
            Err(err) => {
                self.last_notice = Some(SessionNotice::warning(match self.lang {
                    Language::Zh => format!("无法读取 {}：{err}", path.display()),
                    Language::En => format!("cannot read {}: {err}", path.display()),
                }));
            }
        }
    }

    /// 打开复盘文本；成功时返回 true。打开成功后默认「保存」沿用
    /// `review_source` 的原路径，只有磁盘文件入口会再覆盖它。
    fn open_review_text(&mut self, text: String) -> bool {
        match ReviewSession::load(&text, self.lang.app(), self.theme, true, None) {
            Ok(mut review) => {
                review.set_analysis_ms(self.review_seconds.saturating_mul(1_000));
                self.review = Some(review);
                self.review_source = None;
                self.review_move_list_offset = None;
                self.review_autoplay = false;
                self.review_comment.clear();
                self.review_comment_focus = false;
                self.review_focus_comment = false;
                self.review_tick = Instant::now();
                true
            }
            Err(err) => {
                self.last_notice = Some(SessionNotice::warning(match self.lang {
                    Language::Zh => format!("无法打开复盘：{err}"),
                    Language::En => format!("cannot open review: {err}"),
                }));
                false
            }
        }
    }

    /// 开始对局：先校配置，再在需要时弹三选一。
    fn begin_game(&mut self) {
        let config = {
            let Some(setup) = self.setup.as_mut() else {
                return;
            };
            setup.start_error = None;
            match setup.build_session_config_for(self.lang.app()) {
                Err(error) => {
                    setup.start_error = Some(error);
                    None
                }
                Ok(config) => {
                    if setup.health_prompt().is_some() {
                        setup.health_dialog = true;
                        setup.health_focus = true;
                        None
                    } else {
                        Some(config)
                    }
                }
            }
        };
        if let Some(config) = config {
            self.launch(config);
        }
    }

    /// 在后台准备引擎，成功后由 [`Self::poll_launch`] 建会话；保留设置页。
    fn launch(&mut self, config: SessionConfig) {
        if self.pending_launch.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let size = config.size;
        let komi = config.komi;
        let seed = config.seed;
        let opponent = config.opponent.clone();
        let english = config.lang == AppLanguage::En;
        // 引擎发现/启动可能较慢，绝不能占用界面线程。
        std::thread::spawn(move || {
            let prepared = engine_setup::prepare(size, komi, seed, opponent.as_deref(), english);
            // 用户取消后接收端已断开，发送失败直接丢弃结果。
            let _ = tx.send(prepared);
        });
        self.pending_launch = Some(PendingLaunch::New {
            rx,
            config,
            started: Instant::now(),
        });
    }

    /// 每帧非阻塞检查后台启动结果；准备完成才真正创建会话。
    fn poll_launch(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_launch.take() else {
            return;
        };
        match pending.rx().try_recv() {
            Ok(prepared) => match pending {
                PendingLaunch::New { config, .. } => self.finish_launch(config, prepared),
                PendingLaunch::Resume {
                    loaded,
                    lang,
                    theme,
                    coordinates,
                    ..
                } => self.finish_resume(*loaded, lang, theme, coordinates, prepared),
                PendingLaunch::Practice { config, state, .. } => {
                    self.finish_practice(config, *state, prepared)
                }
            },
            Err(TryRecvError::Empty) => {
                self.pending_launch = Some(pending);
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(TryRecvError::Disconnected) => {
                let message = self.lang.text(
                    "引擎准备线程意外退出，请重试",
                    "engine preparation thread stopped unexpectedly; please retry",
                );
                self.last_notice = Some(SessionNotice::warning(message));
            }
        }
    }

    /// 用后台准备好的引擎创建会话；成功后才持久化设置并离开设置页。
    fn finish_launch(&mut self, config: SessionConfig, prepared: PreparedEngines) {
        match GameSession::start_with_prepared(config, prepared) {
            Ok(mut session) => {
                if let Some(setup) = self.setup.as_ref() {
                    if let Err(err) = setup.persist() {
                        session.handle(Event::Notice(err));
                    }
                }
                self.last_notice = session.notices().last().cloned();
                self.seen_moves = 0;
                self.move_anim = None;
                self.last_stones.clear();
                self.capture_anim = None;
                self.session = Some(session);
                self.last_tick = Instant::now();
            }
            Err(err) => {
                let message = actionable_error(self.lang, &err);
                if let Some(setup) = self.setup.as_mut() {
                    setup.start_error = Some(message);
                }
            }
        }
    }

    /// 用后台准备好的引擎继续对局；失败时把原因留在继续卡片上。
    fn finish_resume(
        &mut self,
        loaded: LoadedAutosave,
        lang: AppLanguage,
        theme: AppTheme,
        coordinates: bool,
        prepared: PreparedEngines,
    ) {
        match GameSession::resume_with_prepared(loaded, lang, theme, coordinates, prepared) {
            Ok(mut session) => {
                if let Some(setup) = self.setup.as_ref() {
                    if let Err(err) = setup.persist() {
                        session.handle(Event::Notice(err));
                    }
                    session.set_show_winrate(setup.settings.show_winrate);
                }
                self.resume = None;
                self.last_notice = session.notices().last().cloned();
                self.seen_moves = 0;
                self.move_anim = None;
                self.last_stones.clear();
                self.capture_anim = None;
                self.session = Some(session);
                self.last_tick = Instant::now();
            }
            Err(err) => {
                if let Some(card) = self.resume.as_mut() {
                    card.error = Some(err);
                }
            }
        }
    }

    /// 从复盘局面继续对弈：后台准备引擎，成功后由 [`Self::poll_launch`] 进入对局。
    fn launch_practice(&mut self, config: SessionConfig, state: weiqi_core::GameState) {
        if self.pending_launch.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let size = config.size;
        let komi = config.komi;
        let seed = config.seed;
        let opponent = config.opponent.clone();
        let english = config.lang == AppLanguage::En;
        std::thread::spawn(move || {
            let prepared = engine_setup::prepare(size, komi, seed, opponent.as_deref(), english);
            let _ = tx.send(prepared);
        });
        self.pending_launch = Some(PendingLaunch::Practice {
            rx,
            config,
            state: Box::new(state),
            started: Instant::now(),
        });
    }

    /// 用后台准备好的引擎开始续弈；失败时把原因留在复盘弹窗里。
    fn finish_practice(
        &mut self,
        config: SessionConfig,
        state: weiqi_core::GameState,
        prepared: PreparedEngines,
    ) {
        match GameSession::practice_with_prepared(config, state, prepared) {
            Ok(mut session) => {
                if let Some(setup) = self.setup.as_ref() {
                    if let Err(err) = setup.persist() {
                        session.handle(Event::Notice(err));
                    }
                }
                self.review = None;
                self.review_continue_prompt = false;
                self.review_practice_error = None;
                self.review_autoplay = false;
                self.review_comment_focus = false;
                self.review_move_list_offset = None;
                self.last_notice = session.notices().last().cloned();
                self.seen_moves = 0;
                self.move_anim = None;
                self.last_stones.clear();
                self.capture_anim = None;
                self.session = Some(session);
                self.last_tick = Instant::now();
            }
            Err(err) => {
                self.review_continue_prompt = false;
                self.review_practice_error = Some(actionable_error(self.lang, &err));
            }
        }
    }

    /// 由复盘当前局面构造续弈请求：人类执当前行棋方、不限时、使用设置页选中的 AI 对手。
    fn review_practice_request(
        &self,
        review: &ReviewSession,
    ) -> Result<(SessionConfig, weiqi_core::GameState), String> {
        let state = review.app().current_state().clone();
        if state.result().is_some() || state.is_scoring() {
            return Err(self
                .lang
                .text(
                    "当前局面已结束，不能继续对弈",
                    "this position is already finished",
                )
                .to_owned());
        }
        if state.history().is_empty() && state.setup().is_empty() {
            return Err(self
                .lang
                .text(
                    "空棋盘无需续弈，请先前进到有棋子的局面",
                    "empty board: advance to a position with stones first",
                )
                .to_owned());
        }
        let setup = self.setup.as_ref().ok_or_else(|| {
            self.lang
                .text("设置尚未就绪，请返回设置页", "settings are not ready")
                .to_owned()
        })?;
        let opponent = setup.selected.clone().ok_or_else(|| {
            self.lang
                .text(
                    "请先在设置页选择一个 AI 对手",
                    "choose an AI opponent in settings first",
                )
                .to_owned()
        })?;
        let config = state.config();
        let session = SessionConfig {
            size: config.size,
            komi: config.komi,
            ruleset: config.ruleset,
            handicap: config.handicap,
            time_control: TimeControl::unlimited(),
            human: state.to_move(),
            opponent: Some(opponent),
            seed: 1,
            lang: self.lang.app(),
            theme: self.theme,
            coordinates: review.coordinates(),
            show_winrate: setup.settings.show_winrate,
        };
        Ok((session, state))
    }

    /// 启动准备中的遮罩；显示进度与说明，并允许取消。
    fn launch_modal(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_launch.as_ref() else {
            return;
        };
        let elapsed = pending.started().elapsed().as_secs_f32();
        let title = if pending.is_resume() {
            self.lang.text("正在恢复对局…", "Resuming game…")
        } else {
            self.lang.text("正在准备引擎…", "Preparing engine…")
        };
        let mut cancel = false;
        instant_modal("launch_pending").show(ctx, |ui| {
            ui.set_max_width((ctx.content_rect().width() - 80.0).clamp(240.0, 520.0));
            ui.heading(title);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add(
                    egui::Label::new(self.lang.text(
                        "首次启动 KataGo 可能需要几秒",
                        "Starting KataGo for the first time may take a few seconds",
                    ))
                    .wrap(),
                );
            });
            ui.add_space(4.0);
            ui.label(RichText::new(format!("{elapsed:.1}s")).size(12.0));
            ui.add_space(8.0);
            if ui.button(self.lang.text("取消", "Cancel")).clicked() {
                cancel = true;
            }
        });
        if cancel {
            // 丢弃线程结果；接收端断开后后台发送失败会被忽略。
            self.pending_launch = None;
        }
    }

    /// 从自动存档继续上一局；引擎准备放到后台，失败原因留在卡片上。
    fn resume_game(&mut self, loaded: LoadedAutosave) {
        if self.pending_launch.is_some() {
            return;
        }
        let (lang, theme, coordinates) = match self.setup.as_ref() {
            Some(setup) => (
                setup.settings.language,
                setup.settings.theme(),
                setup.settings.show_coordinates,
            ),
            None => (AppLanguage::default(), AppTheme::default(), true),
        };
        let size = loaded.config.size;
        let komi = loaded.config.komi;
        let opponent = loaded.opponent.clone();
        let english = lang == AppLanguage::En;
        let (tx, rx) = mpsc::channel();
        // 只把 prepare 放到后台；存档留在界面线程，收到引擎后再构造会话。
        std::thread::spawn(move || {
            let prepared = engine_setup::prepare(size, komi, 1, opponent.as_deref(), english);
            let _ = tx.send(prepared);
        });
        self.pending_launch = Some(PendingLaunch::Resume {
            rx,
            loaded: Box::new(loaded),
            lang,
            theme,
            coordinates,
            started: Instant::now(),
        });
    }

    /// 关闭窗口：对局中首次关闭写自动存档；重复调用不重复写。
    ///
    /// 返回是否处理了本次关闭（写入或已处理过）。
    pub fn on_close(&mut self) -> bool {
        if self.close_handled {
            return false;
        }
        self.close_handled = true;
        match self.session.as_mut() {
            Some(session) => {
                let handled = session.on_close();
                self.last_notice = session.notices().last().cloned();
                handled
            }
            None => false,
        }
    }

    /// 回到开局前设置页，并重新读取自动存档。
    fn enter_setup(&mut self) {
        let mut setup = SetupState::load();
        if self.forced_english {
            setup.settings.language = AppLanguage::En;
        }
        self.setup = Some(setup);
        self.resume = Some(resume_card(AutosaveFile::load()));
        self.opponent_modal = false;
        self.seen_moves = 0;
        self.move_anim = None;
        self.last_stones.clear();
        self.capture_anim = None;
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.maybe_take_screenshot(&ctx);
        self.maybe_auto_resume();
        self.maybe_auto_agree();
        self.maybe_auto_help();
        self.maybe_auto_coach();
        self.maybe_auto_perspective();
        self.maybe_auto_practice(&ctx);
        self.maybe_auto_variation(&ctx);
        self.maybe_auto_branch(&ctx);
        self.maybe_auto_move(&ctx);
        self.maybe_auto_hint(&ctx);
        self.maybe_auto_resign(&ctx);
        self.maybe_auto_resign_confirm(&ctx);
        self.maybe_auto_quality(&ctx);
        self.maybe_auto_undo(&ctx);
        self.verify_fonts_once(&ctx);
        self.handle_dropped_files(&ctx);
        self.clamp_window_placement(&ctx);
        self.track_window_size(&ctx);

        if ctx.input(|input| input.viewport().close_requested()) {
            self.persist_window_size();
            if self.review.is_some() && !self.allow_close {
                // 复盘可能有未保存的变化；取消本次关闭并询问用户。
                self.review_exit_prompt = Some(ReviewExit::Window);
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else {
                self.on_close();
            }
        }

        // 后台引擎准备完成时在这里建会话；未完成只轮询，不阻塞界面。
        self.poll_launch(&ctx);

        if self.review.is_some() {
            self.review_ui(ui, &ctx);
            return;
        }
        if self.record.is_some() {
            self.record_ui(ui, &ctx);
            return;
        }
        if self.gallery.is_some() {
            self.gallery_ui(ui, &ctx);
            return;
        }

        let mut session = self.session.take();
        let wants_setup = self.title_bar(ui, &mut session, &ctx);
        self.session = session;
        if wants_setup {
            // 先请求退出以写入自动存档，再回到设置页；首页的「继续上一局」立即可用。
            if let Some(mut session) = self.session.take() {
                if !session.request_quit() {
                    session.handle(Event::Key(Key::Cancel));
                    session.request_quit();
                }
            }
            self.enter_setup();
            self.last_notice = None;
        }

        if self.session.is_some() {
            self.game_ui(ui, &ctx);
        } else {
            if self.setup.is_none() {
                self.enter_setup();
            }
            self.setup_ui(ui, &ctx);
            self.launch_modal(&ctx);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // 窗内「退出」按钮、会话结束等路径都可能直接关闭视口；统一在这里
        // 落盘窗口尺寸，保证下次启动沿用。
        self.persist_window_size();
    }
}

/// 设置页产生的用户动作。
#[derive(Default)]
struct SetupOutcome {
    /// 打开等级说明弹窗。
    rank_help: bool,
    start: bool,
    resume: bool,
    gallery: bool,
    record: bool,
    engine_manager: bool,
    health: Option<HealthChoice>,
    language_changed: bool,
    theme_changed: bool,
    sound_changed: bool,
}

/// 战绩页数据：读取 `profile.json`；读取失败时显示警告与空统计。
struct RecordState {
    profile: Profile,
    warning: Option<String>,
}

impl RecordState {
    fn load() -> Self {
        let load = Profile::load();
        Self {
            profile: load.profile,
            warning: load.warning,
        }
    }
}

/// 百分比文案；没有可计算样本时按语言显示「无 / n/a」。
fn percent_text(rate: Option<f64>, lang: Language) -> String {
    rate.map_or_else(
        || String::from(lang.text("无", "n/a")),
        |rate| format!("{:.1}%", rate * 100.0),
    )
}

/// 数字后的计数词：英文在 1 时用单数，其余用复数；中文两种形式相同。
fn count_label(count: u64, lang: Language, one: &'static str, many: &'static str) -> &'static str {
    if lang == Language::En && count == 1 {
        one
    } else {
        many
    }
}

/// 复盘平均准确率：档案按 0–100 存百分数，直接加 `%`，不能再乘 100。
///
/// [`percent_text`] 接收 0–1 的比率（胜率），而 `Profile::average_accuracy`
/// 返回 0–100；此前复用前者会把 80.0 显示成 `8000.0%`。
fn accuracy_text(rate: Option<f64>, lang: Language) -> String {
    rate.map_or_else(
        || String::from(lang.text("无", "n/a")),
        |rate| format!("{rate:.1}%"),
    )
}

/// 把 `profile.json` 的稳定错误键换成当前语言标签；未知键原样显示。
fn error_label(key: &str, lang: Language) -> String {
    ErrorKind::from_key(key).map_or_else(
        || key.to_owned(),
        |kind| String::from(kind.label(lang.app())),
    )
}

/// 对手档位 id 的展示名；按界面语言取，找不到档位时退回 id。
///
/// 内置档位的名称本身已含棋力（`10 kyu`、`1 dan`），再追加 `(10k)` 只会
/// 重复；只有名称未提到等级时（如自定义引擎 `KataGo`）才补括号。
fn opponent_label(id: &str, lang: Language) -> String {
    BotCatalog::builtin()
        .get(id)
        .map_or_else(|| id.to_owned(), |profile| profile_label(profile, lang))
}

/// 单个档位的展示名；名称已含等级时不重复追加 `(rank)`。
///
/// `Maximum (Max)` 这类名称本身已带等级标记，再补 `(max)` 会变成
/// `Maximum (Max) (max)`；设置页摘要、续局卡与棋谱库共用这一条规则。
fn profile_label(profile: &BotProfile, lang: Language) -> String {
    let name = profile.display_name(lang == Language::En);
    let rank = profile.rank.to_string();
    if name_mentions_rank(name, &rank) {
        name.to_owned()
    } else {
        format!("{name} ({rank})")
    }
}

/// 名称是否已经包含某个段位标记（忽略空白与大小写）。
///
/// 用于避免 `10 kyu (10k)`、`1 dan (1d)` 这类重复；`初段` 与 `1d` 的
/// 文字不同，仍会补上括号，和棋谱库的展示保持一致。
fn name_mentions_rank(name: &str, rank: &str) -> bool {
    let compact: String = name
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    compact.contains(&rank.to_lowercase())
}

/// 把复盘分析标题的最后一段拆到第二行。
///
/// 客户端标题形如 `分析 · 扫描 12/161 · 曲线覆盖全部已分析节点`；侧栏
/// 只有约 330 pt，整串显示会把末尾一两个字折成孤行。这里只拆分 GUI 的
/// 展示：首行保留扫描/分析状态，末段（曲线覆盖说明）单独一行；没有分隔符
/// 的标题原样返回，TUI 仍消费客户端的单行标题。
#[must_use]
fn analysis_title_parts(title: &str) -> (&str, Option<&str>) {
    let title = title.trim();
    match title.rsplit_once(" · ") {
        Some((primary, note)) if !primary.is_empty() && !note.is_empty() => (primary, Some(note)),
        _ => (title, None),
    }
}

/// 复盘分析强度下拉框的选项文案：快、标准、深。
#[must_use]
fn review_depth_label(l: &'static crate::l10n::L10n, seconds: u32) -> &'static str {
    match seconds {
        1 => l.review_depth_quick,
        8 => l.review_depth_deep,
        _ => l.review_depth_standard,
    }
}

/// 复盘的 SGF 结果与日期摘要行；两者都缺失时返回 `None`。
#[must_use]
pub fn review_info_line(
    date: Option<&str>,
    result: Option<&str>,
    lang: Language,
) -> Option<String> {
    let date = date.map(str::trim).filter(|value| !value.is_empty());
    let result = result.map(str::trim).filter(|value| !value.is_empty());
    match (result, date) {
        (Some(result), Some(date)) => Some(format!("{} · {date}", gallery_result(result, lang))),
        (Some(result), None) => Some(gallery_result(result, lang)),
        (None, Some(date)) => Some(date.to_owned()),
        (None, None) => None,
    }
}

/// 把 SGF 的 `RE` 结果串（`B+R`、`W+3.5`、`0`）转成当前语言的展示文本。
///
/// 只识别标准写法；无法识别的 `RE` 原样返回，避免丢弃外部棋谱的信息。
#[must_use]
fn gallery_result(raw: &str, lang: Language) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::from("-");
    }
    let l = lang.labels();
    if raw == "0" || raw.eq_ignore_ascii_case("draw") || raw.eq_ignore_ascii_case("void") {
        return l.result_draw.to_owned();
    }
    let mut chars = raw.chars();
    let winner = match chars.next() {
        Some('B') => l.result_black,
        Some('W') => l.result_white,
        _ => return raw.to_owned(),
    };
    let Some(detail) = chars.as_str().strip_prefix('+') else {
        return raw.to_owned();
    };
    let suffix = |text: &'static str| match lang {
        Language::Zh => format!("{winner}{text}"),
        Language::En => format!("{winner} {text}"),
    };
    match detail {
        "R" | "Resign" => suffix(l.result_resign),
        "T" | "Time" => suffix(l.result_timeout),
        "F" | "Forfeit" => suffix(l.result_forfeit),
        _ => match detail.parse::<f32>() {
            Ok(diff) => match lang {
                Language::Zh => format!(
                    "{winner}{} {diff:.1} {}",
                    l.result_points, l.result_points_unit
                ),
                Language::En => format!(
                    "{winner} {} {diff:.1} {}",
                    l.result_points, l.result_points_unit
                ),
            },
            Err(_) => raw.to_owned(),
        },
    }
}

/// 绘制开局前设置页。
fn render_setup(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    setup: &mut SetupState,
    lang: Language,
    notice: Option<&SessionNotice>,
    resume: Option<&ResumeCard>,
    sound: &Sound,
) -> SetupOutcome {
    let mut outcome = SetupOutcome::default();
    let l = lang.labels();
    let narrow = ctx.content_rect().width() < WIDE_LAYOUT_MIN_WIDTH;
    let compact = ctx.content_rect().width() < COMPACT_MIN_WIDTH
        || ctx.content_rect().height() < COMPACT_MIN_HEIGHT;

    egui::Panel::top("setup_header")
        .exact_size(56.0)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("setup_header_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    ui.label(l.setup_intro);
                    if let Some(notice) = notice {
                        ui.colored_label(notice_color(notice.level), &notice.text);
                    }
                    if let Some(warning) = setup.warning_for(lang.app()) {
                        ui.colored_label(WARNING, warning);
                    }
                    ui.add_space(4.0);
                });
        });

    egui::Panel::bottom("setup_footer")
        .exact_size(setup_footer_height(
            resume.is_some_and(ResumeCard::is_visible),
        ))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("setup_footer_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if crate::style::primary_button(ui, l.start_game).clicked() {
                            outcome.start = true;
                        }
                        if ui.button(l.gallery_button).clicked() {
                            outcome.gallery = true;
                        }
                        if ui.button(l.record_button).clicked() {
                            outcome.record = true;
                        }
                        if ui.button(l.engine_manager_button).clicked() {
                            outcome.engine_manager = true;
                        }
                    });
                    if let Some(error) = &setup.start_error {
                        ui.colored_label(WARNING, error);
                    }
                    if let Some(card) = resume {
                        ui.separator();
                        draw_resume_card(ui, card, lang, &mut outcome, &setup.catalog);
                    }
                    ui.add_space(4.0);
                });
        });

    let (panel_width, panel_max_width) = setup_opponents_width(narrow);
    let mut opponents_panel = egui::Panel::left("setup_opponents")
        .default_size(panel_width)
        .resizable(true);
    if let Some(max_width) = panel_max_width {
        // 可拖拽的栏宽会被记住：从宽屏缩到 800 宽时仍保留 460，
        // 右侧设置列只剩约 300 pt，Japanese / White 等选项被水平裁切。
        // 窄屏强制夹到 300 pt，给设置列留下完整宽度。
        opponents_panel = opponents_panel.max_size(max_width);
    }
    opponents_panel.show(ui, |ui| {
        draw_filter(ui, setup, lang, &mut outcome);
        ui.separator();
        draw_engine_banner(ui, setup, lang, &mut outcome);
        draw_opponent_list(ui, setup, lang, compact);
    });

    egui::CentralPanel::default().show(ui, |ui| {
        // 小窗口（如 800×600）下设置项会超出可用高度，必须可滚动，否则「对手/引擎」被裁掉。
        let mut settings_scroll = egui::ScrollArea::vertical()
            .id_salt("setup_settings_scroll")
            .auto_shrink([false, false]);
        let mut restore_visuals = None;
        if compact {
            settings_scroll = settings_scroll
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);
            restore_visuals = Some(compact_scroll_bar(ui));
        }
        settings_scroll.show(ui, |ui| {
            if let Some(visuals) = restore_visuals.clone() {
                *ui.visuals_mut() = visuals;
            }
            draw_settings(ui, setup, lang, &mut outcome, sound, compact);
        });
    });

    if setup.health_dialog {
        draw_health_dialog(ctx, setup, lang, &mut outcome);
    }

    outcome
}

fn draw_resume_card(
    ui: &mut egui::Ui,
    card: &ResumeCard,
    lang: Language,
    outcome: &mut SetupOutcome,
    catalog: &BotCatalog,
) {
    if let Some(warning) = &card.warning {
        ui.colored_label(WARNING, warning);
    }
    // 只有读取警告（损坏/版本不符）时保留文件并只提示，不提供继续按钮。
    if card.loaded.is_none() && card.error.is_none() {
        return;
    }
    let l = lang.labels();
    ui.label(RichText::new(l.previous_game).strong());
    if let Some(error) = &card.error {
        ui.colored_label(WARNING, resume_error_text(lang, error));
        return;
    }
    let summary = card.summary_lines(lang, catalog).join(" · ");
    ui.add(egui::Label::new(RichText::new(summary).size(13.0)).wrap());
    let clicked = if card.can_resume() {
        crate::style::primary_button(ui, l.resume).clicked()
    } else {
        ui.add_enabled(false, egui::Button::new(l.resume)).clicked()
    };
    if clicked && card.can_resume() {
        outcome.resume = true;
    }
}

fn resume_error_text(lang: Language, error: &str) -> String {
    let l = lang.labels();
    format!("{}{error}{}", l.resume_error_prefix, l.resume_error_suffix)
}

/// 设置页档位筛选的计数行。
///
/// 中文「当前筛选: 全部 · 档位 40/40」符合中文语序；英文按英语习惯把
/// 数量放在名词前（`Filter: all · 40/40 opponents`），避免标签与数值
/// 之间缺少介词造成的生硬读法。
#[must_use]
pub fn filter_summary(lang: Language, filter: &str, count: usize, total: usize) -> String {
    let l = lang.labels();
    let needle = filter.trim();
    let label = if needle.is_empty() {
        l.all_lower
    } else {
        needle
    };
    match lang {
        Language::Zh => format!(
            "{}: {} · {} {count}/{total}",
            l.current_filter, label, l.profiles
        ),
        Language::En => format!(
            "{}: {} · {count}/{total} {}",
            l.current_filter, label, l.profiles
        ),
    }
}

fn draw_filter(
    ui: &mut egui::Ui,
    setup: &mut SetupState,
    lang: Language,
    outcome: &mut SetupOutcome,
) {
    let l = lang.labels();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(l.filter);
        ui.add(
            egui::TextEdit::singleline(&mut setup.filter)
                .hint_text(l.filter_hint)
                .desired_width(150.0),
        );
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button(l.all).clicked() {
            setup.filter.clear();
        }
        if ui.button(l.kyu).clicked() {
            setup.filter = String::from("k");
        }
        if ui.button(l.dan).clicked() {
            setup.filter = String::from("d");
        }
    });
    let count = setup.visible().len();
    let total = setup.statuses().len();
    ui.horizontal_wrapped(|ui| {
        ui.label(filter_summary(lang, &setup.filter, count, total));
        // 等级可信度说明：明确「估算」的依据与边界，不把估算包装成官方段位。
        if ui.small_button(l.rank_help_button).clicked() {
            outcome.rank_help = true;
        }
    });
    if crate::setup::filter_is_invalid(&setup.filter) {
        ui.colored_label(WARNING, l.invalid_filter);
    }
}

/// 顶部一次性提示：有档位需要外部引擎时给出管理入口，避免每行重复。
fn draw_engine_banner(
    ui: &mut egui::Ui,
    setup: &SetupState,
    lang: Language,
    outcome: &mut SetupOutcome,
) {
    let l = lang.labels();
    // Human SL 缺失只影响段位档，不挡开局；只有连 KataGo 都没有时才提示。
    if setup.availability.katago {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(l.engine_banner).size(12.0).color(WARNING));
        if ui.small_button(l.engine_row_import).clicked() {
            outcome.engine_manager = true;
        }
    });
    ui.add_space(4.0);
}

fn draw_opponent_list(ui: &mut egui::Ui, setup: &mut SetupState, lang: Language, compact: bool) {
    let l = lang.labels();
    let visible = setup.visible();
    let mut selected = setup.selected.clone();
    let mut hotseat = setup.hotseat;
    // 40 个档位在 820 高的窗口里也必然溢出：宽屏同样常显滚动条，
    // 否则底部半行被裁掉且没有任何「下面还有档位」的提示。
    let list = egui::ScrollArea::vertical()
        .id_salt("setup_opponent_scroll")
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);
    let restore_visuals = if compact {
        // 紧凑窗口把滚动条收窄，给档位名称留出宽度。
        Some(compact_scroll_bar(ui))
    } else {
        // 宽屏保留悬浮条，但默认浅色滑块贴着分栏线几乎看不见；
        // 改用次要墨色并提高静息透明度，不额外占据列表宽度。
        Some(muted_floating_scroll_bar(ui))
    };
    list.show(ui, |ui| {
        if let Some(visuals) = restore_visuals.clone() {
            *ui.visuals_mut() = visuals;
        }
        if visible.is_empty() {
            if setup.filter.trim().is_empty() {
                ui.label(l.no_profiles);
            } else {
                ui.label(format!("{} \"{}\"", l.no_profiles_for, setup.filter.trim()));
                if ui.small_button(l.clear_filter).clicked() {
                    setup.filter.clear();
                }
            }
        }
        for status in &visible {
            let checked = !hotseat && selected.as_deref() == Some(status.id.as_str());
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.radio(checked, "").clicked() {
                        selected = Some(status.id.clone());
                        hotseat = false;
                    }
                    // 先给可读名称，再给技术参数；名称本身已含棋力描述。
                    ui.label(
                        RichText::new(status.display_name(lang == Language::En))
                            .strong()
                            .size(15.0),
                    )
                    .on_hover_text(l.rank_estimate_hint);
                    let weak = ui.visuals().weak_text_color();
                    // 波浪号明确表示估算等级，悬停给出「非权威段位」说明。
                    ui.label(
                        RichText::new(format!("~{}", status.rank))
                            .size(12.0)
                            .color(weak),
                    )
                    .on_hover_text(l.rank_estimate_hint);
                    // 紧凑窗口只留名称、估算等级与可用性，换取一屏多看几档。
                    if !compact {
                        ui.label(
                            RichText::new(backend_label(&status.backend, lang))
                                .size(11.0)
                                .color(weak),
                        );
                        ui.label(RichText::new(budget_label(status)).size(11.0).color(weak));
                    }
                    if status.available {
                        ui.label(RichText::new(l.available).size(12.0).color(CURSOR));
                    } else {
                        let label = match status.backend {
                            Backend::HumanSl { .. } => l.needs_model,
                            _ => l.needs_engine,
                        };
                        let response = ui.label(RichText::new(label).size(12.0).color(WARNING));
                        if let Some(reason) = status.unavailable_reason(lang == Language::En) {
                            response.on_hover_text(reason);
                        }
                    }
                    // id 只作识别线索，缩到次要字号；紧凑窗口直接省略。
                    if !compact {
                        ui.label(RichText::new(&status.id).monospace().size(10.0).color(weak));
                    }
                });
            });
        }
    });
    if selected != setup.selected {
        setup.selected = selected;
    }
    setup.hotseat = hotseat;
}

fn draw_settings(
    ui: &mut egui::Ui,
    setup: &mut SetupState,
    lang: Language,
    outcome: &mut SetupOutcome,
    sound: &Sound,
    compact: bool,
) {
    let l = lang.labels();
    ui.add_space(4.0);
    ui.heading(l.game_settings);
    if !compact {
        // 紧凑高度下省掉说明行，把「执子/时间制」等实际设置留在首屏。
        ui.label(l.settings_hint);
    }
    ui.separator();

    egui::Grid::new("setup_settings")
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            ui.label(l.board_size);
            egui::ComboBox::from_id_salt("board_size")
                .selected_text(setup.settings.board_size.to_string())
                .show_ui(ui, |ui| {
                    for size in BOARD_SIZES {
                        ui.selectable_value(&mut setup.settings.board_size, size, size.to_string());
                    }
                });
            ui.end_row();

            ui.label(l.rules);
            ui.horizontal(|ui| {
                let previous = setup.settings.ruleset;
                let mut ruleset = previous;
                ui.selectable_value(&mut ruleset, Ruleset::Chinese, l.chinese_rules);
                ui.selectable_value(&mut ruleset, Ruleset::Japanese, l.japanese_rules);
                if ruleset != previous {
                    setup.settings.ruleset = ruleset;
                    let komi = setup.settings.komi;
                    if (komi - 7.5).abs() < f32::EPSILON || (komi - 6.5).abs() < f32::EPSILON {
                        setup.settings.komi = match ruleset {
                            Ruleset::Chinese => 7.5,
                            Ruleset::Japanese => 6.5,
                        };
                    }
                }
            });
            ui.end_row();

            ui.label(l.komi);
            ui.add(
                egui::DragValue::new(&mut setup.settings.komi)
                    .speed(0.5)
                    .range(MIN_KOMI..=MAX_KOMI)
                    .fixed_decimals(1),
            );
            ui.end_row();

            ui.label(l.handicap);
            ui.add(egui::DragValue::new(&mut setup.settings.handicap).range(0..=MAX_HANDICAP));
            ui.end_row();

            ui.label(l.playing_side);
            ui.horizontal(|ui| {
                let mut human = setup.settings.human_color;
                ui.selectable_value(&mut human, Color::Black, l.black_side);
                ui.selectable_value(&mut human, Color::White, l.white_side);
                setup.settings.human_color = human;
            });
            ui.end_row();

            ui.label(l.mode);
            ui.checkbox(&mut setup.hotseat, l.hotseat_mode);
            ui.end_row();

            ui.label(l.time_control);
            ui.horizontal(|ui| {
                let previous = setup.settings.time_system;
                let mut system = previous;
                egui::ComboBox::from_id_salt("time_system")
                    .selected_text(time_system_label(system, lang))
                    .show_ui(ui, |ui| {
                        for candidate in TIME_SYSTEMS {
                            ui.selectable_value(
                                &mut system,
                                candidate,
                                time_system_label(candidate, lang),
                            );
                        }
                    });
                if system != previous {
                    set_time_system(&mut setup.settings, system);
                }
            });
            ui.end_row();

            if setup.settings.time_system != TimeSystem::None {
                seconds_row(ui, l.main_time, &mut setup.settings.main_ms, 1..=86_400);
            }
            match setup.settings.time_system {
                TimeSystem::Byoyomi => {
                    seconds_row(
                        ui,
                        l.byoyomi_period,
                        &mut setup.settings.byoyomi_ms,
                        1..=3_600,
                    );
                    ui.label(l.byoyomi_periods);
                    let mut periods = setup.settings.periods.max(1);
                    if ui
                        .add(egui::DragValue::new(&mut periods).range(1..=99))
                        .changed()
                    {
                        setup.settings.periods = periods;
                    }
                    ui.end_row();
                }
                TimeSystem::Fischer => {
                    seconds_row(ui, l.increment, &mut setup.settings.increment_ms, 1..=600);
                }
                TimeSystem::Canadian => {
                    seconds_row(ui, l.period_time, &mut setup.settings.byoyomi_ms, 1..=3_600);
                    ui.label(l.stones_per_period);
                    let mut stones = setup.settings.canadian_stones.max(1);
                    if ui
                        .add(egui::DragValue::new(&mut stones).range(1..=500))
                        .changed()
                    {
                        setup.settings.canadian_stones = stones;
                    }
                    ui.end_row();
                }
                TimeSystem::None | TimeSystem::Absolute => {}
            }

            ui.label(l.language);
            ui.horizontal(|ui| {
                let mut language = setup.settings.language;
                // 英文界面不加载 CJK 字体，用 Latin 文案避免方框。
                let zh_label = language_toggle_label(language);
                ui.selectable_value(&mut language, AppLanguage::Zh, zh_label);
                ui.selectable_value(&mut language, AppLanguage::En, "English");
                if language != setup.settings.language {
                    setup.settings.language = language;
                    outcome.language_changed = true;
                }
            });
            ui.end_row();

            ui.label(l.coordinates);
            ui.checkbox(&mut setup.settings.show_coordinates, l.show_coordinates);
            ui.end_row();

            ui.label(l.sound);
            ui.horizontal(|ui| {
                let response = ui.add_enabled(
                    sound.error().is_none(),
                    egui::Checkbox::new(&mut setup.settings.sound, l.sound_enable),
                );
                if let Some(error) = sound.error() {
                    ui.colored_label(crate::style::MUTED, l.unavailable)
                        .on_hover_text(error.message(lang == Language::En));
                }
                if response.changed() {
                    outcome.sound_changed = true;
                }
            });
            ui.end_row();

            ui.label(l.theme);
            ui.horizontal(|ui| {
                let previous = setup.settings.theme();
                let mut theme = previous;
                ui.selectable_value(&mut theme, AppTheme::Default, l.theme_default);
                ui.selectable_value(&mut theme, AppTheme::HighContrast, l.theme_high_contrast);
                ui.selectable_value(&mut theme, AppTheme::NoColor, l.theme_no_color);
                if theme != previous {
                    setup.settings.theme = theme.key().to_owned();
                    outcome.theme_changed = true;
                }
            });
            ui.end_row();

            ui.label(l.opponent);
            ui.label(if setup.hotseat {
                l.hotseat.to_owned()
            } else {
                setup
                    .selected
                    .as_deref()
                    .map(|id| {
                        setup
                            .catalog
                            .get(id)
                            .map_or_else(|| id.to_owned(), |profile| profile_label(profile, lang))
                    })
                    .unwrap_or_else(|| l.no_opponent.to_owned())
            });
            ui.end_row();

            ui.label(l.engines);
            ui.label(format!(
                "KataGo: {} · Human SL: {}",
                availability_label(setup.availability.katago, lang),
                availability_label(setup.availability.human_sl, lang),
            ));
            ui.end_row();
        });
}

/// 引擎不可用提示的两行文案：请求档位（附带后端）与可降级的纯 Rust 档位。
///
/// 两个档位都按当前语言解析成展示名，弹窗里不再出现 `max`、`kyu_10k`
/// 这类内部 id；等级已写在展示名里（`最强（Max）`、`10 级`），不再追加括号。
fn health_prompt_text(
    catalog: &BotCatalog,
    prompt: &HealthPrompt,
    lang: Language,
) -> (String, String) {
    let l = lang.labels();
    let requested_name = catalog.get(&prompt.requested_id).map_or_else(
        || prompt.requested_id.clone(),
        |profile| profile.display_name(lang == Language::En).to_owned(),
    );
    let backend = prompt.requested_backend.trim();
    // 自定义引擎常直接以引擎名命名档位，再补后端就成了 `KataGo (KataGo)`。
    let requested = if backend.is_empty()
        || requested_name
            .to_lowercase()
            .contains(&backend.to_lowercase())
    {
        requested_name
    } else if lang == Language::Zh {
        format!("{requested_name}（{backend}）")
    } else {
        format!("{requested_name} ({backend})")
    };
    let fallback_name = catalog.get(&prompt.fallback_id).map_or_else(
        || prompt.fallback_id.clone(),
        |profile| profile.display_name(lang == Language::En).to_owned(),
    );
    let line = match lang {
        Language::Zh => format!("{requested}{}", l.needs_engine_sentence),
        Language::En => format!("{requested} {}", l.needs_engine_sentence),
    };
    (line, format!("{} {fallback_name}", l.fallback_prefix))
}

fn draw_health_dialog(
    ctx: &egui::Context,
    setup: &mut SetupState,
    lang: Language,
    outcome: &mut SetupOutcome,
) {
    let Some(prompt) = setup.health_prompt_for(lang.app()) else {
        setup.health_dialog = false;
        return;
    };
    let l = lang.labels();
    let (requested_line, fallback_line) = health_prompt_text(&setup.catalog, &prompt, lang);
    let focus_first = setup.health_focus;
    setup.health_focus = false;
    let max_width = (ctx.content_rect().width() - 80.0).clamp(240.0, 560.0);

    let modal = instant_modal("engine_health").show(ctx, |ui| {
        ui.set_max_width(max_width);
        ui.heading(l.health_title);
        ui.label(RichText::new(requested_line).strong());
        ui.add_space(6.0);
        ui.label(fallback_line);
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let setup_button = ui.button(l.engine_setup_title);
            if focus_first {
                setup_button.request_focus();
            }
            if setup_button.clicked() {
                outcome.health = Some(HealthChoice::EngineSetup);
            }
            if ui.button(l.use_pure_rust).clicked() {
                outcome.health = Some(HealthChoice::Degrade);
            }
            if ui.button(l.cancel).clicked() {
                outcome.health = Some(HealthChoice::Cancel);
            }
        });
    });
    if modal.should_close() {
        outcome.health = Some(HealthChoice::Cancel);
    }
}

fn seconds_row(
    ui: &mut egui::Ui,
    label: &str,
    millis: &mut u64,
    range: std::ops::RangeInclusive<u64>,
) {
    ui.label(label);
    let start = *range.start();
    let mut seconds = (*millis / 1_000).max(start);
    if ui
        .add(egui::DragValue::new(&mut seconds).range(range).suffix(" s"))
        .changed()
    {
        *millis = seconds * 1_000;
    }
    ui.end_row();
}

fn set_time_system(settings: &mut LocalSettings, system: TimeSystem) {
    let mut control = default_time_control(system);
    if system != TimeSystem::None && settings.main_ms > 0 {
        control.main = Duration::from_millis(settings.main_ms);
    }
    settings.set_time_control(control);
}

fn time_system_label(system: TimeSystem, lang: Language) -> &'static str {
    let l = lang.labels();
    match system {
        TimeSystem::None => l.time_unlimited,
        TimeSystem::Absolute => l.time_absolute,
        TimeSystem::Byoyomi => l.time_byoyomi,
        TimeSystem::Fischer => l.time_fischer,
        TimeSystem::Canadian => l.time_canadian,
    }
}

fn backend_label(backend: &Backend, lang: Language) -> &'static str {
    match backend {
        Backend::Heuristic { .. } => lang.text("纯 Rust", "Pure Rust"),
        Backend::KataGo { .. } => "KataGo",
        Backend::HumanSl { .. } => "Human SL",
    }
}

fn budget_label(status: &ProfileStatus) -> String {
    if status.budget.visits > 0 {
        format!("{} visits", status.budget.visits)
    } else {
        format!("{} ms", status.budget.time_ms)
    }
}

fn availability_label(available: bool, lang: Language) -> &'static str {
    let l = lang.labels();
    if available {
        l.available
    } else {
        l.unavailable
    }
}

/// 从只读视图生成棋盘渲染快照。
/// 从前后棋子快照算出被提走的棋子。
fn disappeared_stones(
    before: &[(weiqi_core::Point, Color)],
    after: &[(weiqi_core::Point, Color)],
) -> Vec<(weiqi_core::Point, Color)> {
    before
        .iter()
        .copied()
        .filter(|(point, _)| !after.iter().any(|(other, _)| other == point))
        .collect()
}

/// 把历史手数收敛为「仍在盘上的棋子」的手数标记。
///
/// 历史包含已被提掉的点，同一交叉点也可能被反复争夺；这里按落子顺序
/// 覆盖写入，只保留当前棋子所在点，并按坐标排序保证渲染确定。
fn stone_move_numbers(
    stones: &[(weiqi_core::Point, Color)],
    moves: &[(weiqi_core::Point, usize)],
) -> Vec<(weiqi_core::Point, usize)> {
    let live: std::collections::BTreeSet<_> = stones.iter().map(|(point, _)| *point).collect();
    let mut numbers = std::collections::BTreeMap::new();
    for &(point, number) in moves {
        if live.contains(&point) {
            numbers.insert(point, number);
        }
    }
    numbers.into_iter().collect()
}

/// 黑方胜率转整数百分比；非有限值按均势处理。
fn winrate_percent(black: f32) -> u8 {
    if !black.is_finite() {
        return 50;
    }
    (black.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// 形势卡的目差文案：正数黑优、负数白优、接近零为均势。
fn score_lead_text(score: f32, l: &crate::l10n::L10n) -> String {
    if !score.is_finite() || score.abs() < 0.05 {
        return String::from(l.winrate_even);
    }
    let side = if score > 0.0 {
        l.winrate_black
    } else {
        l.winrate_white
    };
    format!(
        "{side} {} {:.1} {}",
        l.winrate_leads,
        score.abs(),
        l.winrate_points
    )
}

/// 候选建议的一行文案：序号、坐标、黑方胜率与目差；无引擎数据时只给坐标。
fn candidate_summary(
    rank: u8,
    point: weiqi_core::Point,
    size: u8,
    winrate: Option<f32>,
    score: Option<f32>,
    to_move_black: bool,
) -> String {
    let mut text = format!(
        "{rank}  {}",
        weiqi_client::convert::point_label(point, size)
    );
    if let Some(winrate) = winrate.filter(|value| value.is_finite()) {
        let black = if to_move_black {
            winrate
        } else {
            1.0 - winrate
        };
        text.push_str(&format!("  {}%", winrate_percent(black)));
    }
    if let Some(score) = score.filter(|value| value.is_finite()) {
        let black = if to_move_black { score } else { -score };
        let black = if black.abs() < 0.05 { 0.0 } else { black };
        text.push_str(&format!("  {black:+.1}"));
    }
    text
}

fn scene_from_view(view: &ViewModel) -> BoardScene {
    BoardScene {
        size: view.board.size,
        stones: view.board.stones.clone(),
        last_move: view.board.last_move,
        coordinates: view.board.coordinates,
        dead: view.board.dead.clone(),
        candidates: view
            .board
            .candidates
            .iter()
            .map(|candidate| (candidate.point, candidate.rank))
            .collect(),
        territory: view.board.territory.clone(),
        cursor: view.board.cursor,
        move_numbers: stone_move_numbers(&view.board.stones, &view.board.move_numbers),
        marks: view.board.marks.clone(),
        show_move_numbers: view.board.show_move_numbers,
        ownership: view.board.ownership.clone(),
        preview: None,
        pop: None,
        fading: Vec::new(),
        variation: Vec::new(),
    }
}

/// 棋谱库的界面状态。
struct GalleryState {
    dir: PathBuf,
    entries: Vec<LibraryEntry>,
    warnings: Vec<String>,
    error: Option<String>,
    /// 最近一次操作的提示（如删除成功），不影响后续刷新。
    notice: Option<String>,
}

impl GalleryState {
    fn load() -> Self {
        match library::default_dir() {
            Ok(dir) => Self::load_from(dir),
            Err(err) => Self {
                dir: PathBuf::new(),
                entries: Vec::new(),
                warnings: Vec::new(),
                error: Some(err),
                notice: None,
            },
        }
    }

    fn load_from(dir: PathBuf) -> Self {
        let (entries, warnings) = library::list(&dir);
        Self {
            dir,
            entries,
            warnings,
            error: None,
            notice: None,
        }
    }

    fn reload(&mut self) {
        let (entries, warnings) = library::list(&self.dir);
        self.entries = entries;
        self.warnings = warnings;
        self.error = None;
    }
}

/// 复盘保存的默认目录与文件名：从磁盘打开的 SGF 沿用原目录与原文件名，
/// 其余入口（棋谱库、对局后复盘）生成带日期的文件名。
fn review_save_default(source: Option<&Path>, date: &str) -> (Option<PathBuf>, String) {
    match source {
        Some(path) => {
            let dir = path
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(Path::to_path_buf);
            let name = path.file_name().map_or_else(
                || format!("weiqi-{date}-review.sgf"),
                |name| name.to_string_lossy().into_owned(),
            );
            (dir, name)
        }
        None => (None, format!("weiqi-{date}-review.sgf")),
    }
}

/// 复盘保存对话框；取消返回 `None`。
fn review_save_dialog(source: Option<&Path>) -> Option<PathBuf> {
    let date = local_data::date_utc(local_data::now_unix());
    let (dir, name) = review_save_default(source, &date);
    let mut dialog = rfd::FileDialog::new().add_filter("SGF", &["sgf"]);
    if let Some(dir) = dir {
        dialog = dialog.set_directory(dir);
    }
    dialog.set_file_name(name).save_file()
}

/// 复盘帮助浮层的逐行键位说明；只列复盘界面实际实现的按键。
/// 设置页「等级说明」弹窗的文案：只陈述有证据的校准结果与边界。
fn rank_help_lines(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Zh => &[
            "等级是估算难度，不是官方段位；列表用 ~ 前缀提示。",
            "纯 Rust 档位（30k–10k）只有内部相对强弱：9 路自对弈相邻强档胜率 55%–67.5%，不代表人类段位。",
            "实测纯 Rust 对 50 visits KataGo 为 0/20 且全部触顶，因此不再尝试把纯 Rust 映射到人类段位。",
            "5k–5d 与 Max 需要 KataGo；Human SL 档位还需要 Human SL 模型，未安装时显示「需要模型」。",
            "Human SL 模型不随包分发，请从 KataGo 官方下载后通过「引擎…」导入。",
            "安装后档位遵循官方 Human SL 等级定义，仍不宣称等同权威人类段位；9 路未验证档位强弱，建议优先 19 路。",
            "方法与复现命令见 docs/calibration.md。",
        ],
        Language::En => &[
            "Ranks are estimated difficulty, not official ranks; the list marks them with a ~ prefix.",
            "Pure Rust profiles (30k–10k) are relative strength only: adjacent stronger profiles win 55%–67.5% in 9×9 self-play, which is not a human rank.",
            "Pure Rust lost 0/20 to a 50-visit KataGo, all hitting the move cap, so it is no longer mapped to human ranks.",
            "5k–5d and Max need KataGo; Human SL profiles also need the Human SL model and show Needs model without it.",
            "The Human SL model is not bundled; download it from KataGo and import it with the Engines… button.",
            "Once installed, profiles follow the official Human SL rank definitions but are not claimed to equal an authoritative human rank; rank ordering is unverified on 9×9, so prefer 19×19.",
            "See docs/calibration.md for the method and reproduction commands.",
        ],
    }
}

fn draw_rank_help(ctx: &egui::Context, lang: Language, open: &mut bool) {
    let mut close = false;
    let max_width = (ctx.content_rect().width() - 80.0).clamp(240.0, 560.0);
    let modal = instant_modal("rank_help").show(ctx, |ui| {
        ui.set_max_width(max_width);
        ui.heading(lang.labels().rank_help_title);
        ui.add_space(4.0);
        for line in rank_help_lines(lang) {
            ui.add(egui::Label::new(RichText::new(*line).size(13.0)).wrap());
        }
        ui.add_space(8.0);
        if ui.button(lang.text("关闭", "Close")).clicked() {
            close = true;
        }
    });
    if modal.should_close() || close {
        *open = false;
    }
}

fn review_help_lines(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Zh => &[
            "←/→  上一手 / 下一手",
            "Space  自动播放 / 暂停（末手自动停）",
            "Home/End  开局 / 末手",
            "Shift + 方向键  移动棋盘光标",
            "Enter  在光标处尝试变化",
            "悬停候选  在棋盘预览该变化",
            "右键 / Shift+点击  直接在落点试下变化",
            "[ / ]  切换兄弟分支",
            "Delete / Backspace  删除当前手及其后续变化",
            "U  撤销最近一次删除",
            "C  编辑当前手注释（Esc 退出输入）",
            "B  跳到最大失误手",
            "O  归属热图",
            "V  切换分析视角（黑/白）",
            "E  教练面板",
            "P  错题重练（Esc 退出重练）",
            "T  切换坐标",
            "M  显示/隐藏手数",
            "S  保存 SGF",
            "Q  退出复盘（未保存的变化会先确认）",
        ],
        Language::En => &[
            "left/right: previous / next move",
            "Space: auto play / pause (stops at the end)",
            "Home/End: start / end",
            "Shift+arrows: move the board cursor",
            "Enter: try a variation at the cursor",
            "Hover a candidate: preview its variation on the board",
            "Right-click / Shift+click: try a variation at that point",
            "[ / ]: switch sibling branch",
            "Delete / Backspace: delete this move and its later variations",
            "U: undo the last deletion",
            "C: edit this move's comment (Esc to leave)",
            "B: jump to the biggest loss",
            "O: ownership heatmap",
            "V: switch analysis viewpoint (Black/White)",
            "E: coach panel",
            "P: practice (Esc ends practice)",
            "T: toggle coordinates",
            "M: show or hide move numbers",
            "S: save SGF",
            "Q: exit review (confirms unsaved changes)",
        ],
    }
}

/// 把节点映射到横轴坐标；`total` 为总手数，保证长局曲线不被等距拉伸。
#[must_use]
pub fn curve_x(node: u32, total: usize, left: f32, width: f32) -> f32 {
    if total == 0 {
        return left + width * 0.5;
    }
    left + width * (node.min(total as u32) as f32 / total as f32)
}

/// 把节点序列按连续性切成若干段；缺失缓存的节点之间不画假线段。
#[must_use]
pub fn curve_runs(nodes: &[u32]) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    let mut start = 0;
    for index in 1..nodes.len() {
        if nodes[index] != nodes[index - 1].saturating_add(1) {
            runs.push(start..index);
            start = index;
        }
    }
    if !nodes.is_empty() {
        runs.push(start..nodes.len());
    }
    runs
}

/// 把横轴像素位置换算成手数；用于点击/拖拽曲线跳转。
#[must_use]
pub fn curve_node_at(x: f32, total: usize, left: f32, width: f32) -> usize {
    if total == 0 || !width.is_finite() || width <= 0.0 {
        return 0;
    }
    let ratio = ((x - left) / width).clamp(0.0, 1.0);
    (ratio * total as f32).round() as usize
}

/// 在缓存节点中查找当前手；该手尚未分析时返回 `None`。
#[must_use]
pub fn cached_value(nodes: &[u32], values: &[f32], node: usize) -> Option<f32> {
    let index = nodes.iter().position(|value| *value as usize == node)?;
    values.get(index).copied()
}

/// 悬停读数的纯文本：`42 · 51.3%`；该手未分析时只显示手数。
#[must_use]
pub fn winrate_readout(node: u32, value: Option<f32>) -> String {
    match value {
        Some(value) => format!("{node} · {:.1}%", value * 100.0),
        None => format!("{node}"),
    }
}

/// 目差曲线的悬停读数：`42 · B +2.1`；未分析时只显示手数。
#[must_use]
pub fn score_readout(node: u32, value: Option<f32>) -> String {
    match value {
        Some(value) => format!("{node} · {}", score_marker(value)),
        None => format!("{node}"),
    }
}

/// 画带底色的刻度标签，避免压在曲线上看不清。
fn draw_axis_label(
    ui: &egui::Ui,
    painter: &egui::Painter,
    pos: egui::Pos2,
    align: egui::Align2,
    text: &str,
) {
    let color = ui.visuals().weak_text_color();
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(10.0), color);
    let padding = egui::vec2(3.0, 1.0);
    let bg = align.anchor_size(pos, galley.size() + padding * 2.0);
    painter.rect_filled(bg, egui::CornerRadius::same(2), ui.visuals().window_fill());
    painter.galley(bg.min + padding, galley, color);
}

/// 在指针附近画悬停读数气泡，自动夹在图表内。
fn draw_hover_tag(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: egui::Rect,
    pointer: egui::Pos2,
    text: String,
    color: egui::Color32,
) {
    let galley = painter.layout_no_wrap(
        text,
        egui::FontId::proportional(11.0),
        ui.visuals().text_color(),
    );
    let padding = egui::vec2(6.0, 3.0);
    let size = galley.size() + padding * 2.0;
    let mut min = pointer + egui::vec2(12.0, -size.y - 8.0);
    min.x = min.x.clamp(
        rect.left() + 2.0,
        (rect.right() - size.x - 2.0).max(rect.left() + 2.0),
    );
    min.y = min.y.clamp(
        rect.top() + 2.0,
        (rect.bottom() - size.y - 2.0).max(rect.top() + 2.0),
    );
    let bg = egui::Rect::from_min_size(min, size);
    painter.rect_filled(bg, egui::CornerRadius::same(3), ui.visuals().window_fill());
    painter.rect_stroke(
        bg,
        egui::CornerRadius::same(3),
        egui::Stroke::new(0.5, ui.visuals().weak_text_color()),
        egui::StrokeKind::Inside,
    );
    painter.galley(bg.min + padding, galley, color);
}

/// 黑方胜率曲线；横轴为真实手数。返回点击/拖拽请求跳转的手数。
fn draw_winrate_curve(
    ui: &mut egui::Ui,
    curve: &[f32],
    nodes: &[u32],
    current: usize,
    total: usize,
    height: f32,
    palette: &Palette,
) -> Option<usize> {
    let width = ui.available_width().max(80.0);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(4),
        ui.visuals().extreme_bg_color,
    );
    let inner = rect.shrink2(egui::vec2(6.0, 12.0));
    let middle = inner.center().y;
    painter.line_segment(
        [
            egui::pos2(inner.left(), middle),
            egui::pos2(inner.right(), middle),
        ],
        egui::Stroke::new(0.5, ui.visuals().weak_text_color()),
    );
    let count = curve.len().min(nodes.len());
    for run in curve_runs(&nodes[..count]) {
        let points: Vec<egui::Pos2> = run
            .map(|index| {
                let x = curve_x(nodes[index], total, inner.left(), inner.width());
                let y = inner.bottom() - inner.height() * curve[index].clamp(0.0, 1.0);
                egui::pos2(x, y)
            })
            .collect();
        match points.len() {
            0 => {}
            1 => {
                painter.circle_filled(points[0], 1.5, palette.grid_line);
            }
            _ => {
                painter.add(egui::Shape::line(
                    points,
                    egui::Stroke::new(1.6, palette.grid_line),
                ));
            }
        }
    }
    let weak = ui.visuals().weak_text_color();
    let cursor_at_right = total > 0
        && curve_x(current as u32, total, inner.left(), inner.width()) > inner.right() - 40.0;
    let (label_x, align_top, align_middle, align_bottom) = if cursor_at_right {
        (
            inner.left() + 2.0,
            egui::Align2::LEFT_TOP,
            egui::Align2::LEFT_CENTER,
            egui::Align2::LEFT_BOTTOM,
        )
    } else {
        (
            rect.right() - 4.0,
            egui::Align2::RIGHT_TOP,
            egui::Align2::RIGHT_CENTER,
            egui::Align2::RIGHT_BOTTOM,
        )
    };
    draw_axis_label(
        ui,
        &painter,
        egui::pos2(label_x, inner.top()),
        align_top,
        "100%",
    );
    draw_axis_label(
        ui,
        &painter,
        egui::pos2(label_x, middle),
        align_middle,
        "50%",
    );
    draw_axis_label(
        ui,
        &painter,
        egui::pos2(label_x, inner.bottom()),
        align_bottom,
        "0%",
    );
    if total > 0 {
        let x = curve_x(current as u32, total, inner.left(), inner.width());
        painter.line_segment(
            [egui::pos2(x, inner.top()), egui::pos2(x, inner.bottom())],
            egui::Stroke::new(1.0, palette.last_move),
        );
        if let Some(value) = cached_value(nodes, curve, current) {
            let y = inner.bottom() - inner.height() * value.clamp(0.0, 1.0);
            painter.circle_filled(egui::pos2(x, y), 3.5, palette.last_move);
        }
    }
    if let Some(pointer) = response.hover_pos() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let node = curve_node_at(pointer.x, total, inner.left(), inner.width());
        let value = cached_value(nodes, curve, node);
        let x = curve_x(node as u32, total, inner.left(), inner.width());
        painter.line_segment(
            [egui::pos2(x, inner.top()), egui::pos2(x, inner.bottom())],
            egui::Stroke::new(0.5, weak),
        );
        if let Some(value) = value {
            let y = inner.bottom() - inner.height() * value.clamp(0.0, 1.0);
            painter.circle_stroke(
                egui::pos2(x, y),
                4.0,
                egui::Stroke::new(1.0, palette.last_move),
            );
        }
        draw_hover_tag(
            ui,
            &painter,
            rect,
            pointer,
            winrate_readout(node as u32, value),
            palette.last_move,
        );
    }
    if response.clicked() || response.dragged() {
        response
            .interact_pointer_pos()
            .map(|pos| curve_node_at(pos.x, total, inner.left(), inner.width()))
    } else {
        None
    }
}

/// 目差曲线的对称纵轴范围：按最大绝对值留边，至少 5 目并取整。
///
/// 以 0 为中轴时上下限必须对称，否则「黑方领先」的视觉高度会随数据漂移。
#[must_use]
pub fn score_curve_bound(curve: &[f32]) -> f32 {
    let max_abs = curve
        .iter()
        .filter(|value| value.is_finite())
        .fold(0.0_f32, |acc, value| acc.max(value.abs()));
    (max_abs * 1.2 + 1.0).max(5.0).ceil()
}

/// 把黑方视角目差映射为纵向坐标；`top`/`bottom` 是绘图区上下边界。
#[must_use]
pub fn score_curve_y(value: f32, bound: f32, top: f32, bottom: f32) -> f32 {
    let bound = bound.max(f32::EPSILON);
    let middle = (top + bottom) * 0.5;
    let half = (bottom - top) * 0.5;
    middle - value.clamp(-bound, bound) / bound * half
}

/// 当前目差的短标注：黑方领先 `B +3.2`，白方领先 `W +1.4`。
#[must_use]
pub fn score_marker(value: f32) -> String {
    if !value.is_finite() {
        return String::from("--");
    }
    if value >= 0.0 {
        format!("B +{value:.1}")
    } else {
        format!("W +{:.1}", -value)
    }
}

/// 启发分的短标注：正数表示黑方形势更好。
#[must_use]
pub fn heuristic_marker(value: f32) -> String {
    if value.is_finite() {
        format!("{value:+.1}")
    } else {
        String::from("--")
    }
}

/// 启发分曲线的悬停读数：`42 · +2.1`；未分析时只显示手数。
#[must_use]
pub fn heuristic_readout(node: u32, value: Option<f32>) -> String {
    match value {
        Some(value) => format!("{node} · {value:+.1}"),
        None => format!("{node}"),
    }
}

/// 目差曲线；横轴为真实手数，正值为黑方领先、负值为白方领先。
/// `heuristic` 为 `true` 时曲线表示启发分，悬停读数不再使用目差措辞。
/// 返回点击/拖拽请求跳转的手数。
// 绘图参数与 winrate 曲线同构，拆结构体会让调用点更难读。
#[allow(clippy::too_many_arguments)]
fn draw_score_curve(
    ui: &mut egui::Ui,
    curve: &[f32],
    nodes: &[u32],
    current: usize,
    total: usize,
    height: f32,
    palette: &Palette,
    heuristic: bool,
) -> Option<usize> {
    let width = ui.available_width().max(80.0);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(4),
        ui.visuals().extreme_bg_color,
    );
    let inner = rect.shrink2(egui::vec2(6.0, 16.0));
    let bound = score_curve_bound(curve);
    let middle = inner.center().y;
    painter.line_segment(
        [
            egui::pos2(inner.left(), middle),
            egui::pos2(inner.right(), middle),
        ],
        egui::Stroke::new(0.5, ui.visuals().weak_text_color()),
    );
    let count = curve.len().min(nodes.len());
    for run in curve_runs(&nodes[..count]) {
        let points: Vec<egui::Pos2> = run
            .map(|index| {
                let x = curve_x(nodes[index], total, inner.left(), inner.width());
                let y = score_curve_y(curve[index], bound, inner.top(), inner.bottom());
                egui::pos2(x, y)
            })
            .collect();
        match points.len() {
            0 => {}
            1 => {
                painter.circle_filled(points[0], 1.5, palette.grid_line);
            }
            _ => {
                painter.add(egui::Shape::line(
                    points,
                    egui::Stroke::new(1.6, palette.grid_line),
                ));
            }
        }
    }
    let weak = ui.visuals().weak_text_color();
    // 游标贴近右端时把刻度挪到左侧，避免压在红色游标线上。
    let cursor_at_right = total > 0
        && curve_x(current as u32, total, inner.left(), inner.width()) > inner.right() - 40.0;
    let (label_x, align) = if cursor_at_right {
        (inner.left() + 2.0, egui::Align2::LEFT_TOP)
    } else {
        (rect.right() - 4.0, egui::Align2::RIGHT_TOP)
    };
    let (label_x_bottom, align_bottom) = if cursor_at_right {
        (inner.left() + 2.0, egui::Align2::LEFT_BOTTOM)
    } else {
        (rect.right() - 4.0, egui::Align2::RIGHT_BOTTOM)
    };
    draw_axis_label(
        ui,
        &painter,
        egui::pos2(label_x, inner.top()),
        align,
        &format!("+{bound:.0}"),
    );
    draw_axis_label(
        ui,
        &painter,
        egui::pos2(label_x_bottom, inner.bottom()),
        align_bottom,
        &format!("-{bound:.0}"),
    );
    if total > 0 {
        let x = curve_x(current as u32, total, inner.left(), inner.width());
        painter.line_segment(
            [egui::pos2(x, inner.top()), egui::pos2(x, inner.bottom())],
            egui::Stroke::new(1.0, palette.last_move),
        );
        if let Some(value) = cached_value(nodes, curve, current) {
            let y = score_curve_y(value, bound, inner.top(), inner.bottom());
            painter.circle_filled(egui::pos2(x, y), 3.5, palette.last_move);
        }
    }
    if let Some(pointer) = response.hover_pos() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let node = curve_node_at(pointer.x, total, inner.left(), inner.width());
        let value = cached_value(nodes, curve, node);
        let x = curve_x(node as u32, total, inner.left(), inner.width());
        painter.line_segment(
            [egui::pos2(x, inner.top()), egui::pos2(x, inner.bottom())],
            egui::Stroke::new(0.5, weak),
        );
        if let Some(value) = value {
            let y = score_curve_y(value, bound, inner.top(), inner.bottom());
            painter.circle_stroke(
                egui::pos2(x, y),
                4.0,
                egui::Stroke::new(1.0, palette.last_move),
            );
        }
        let readout = if heuristic {
            heuristic_readout(node as u32, value)
        } else {
            score_readout(node as u32, value)
        };
        draw_hover_tag(ui, &painter, rect, pointer, readout, palette.last_move);
    }
    if response.clicked() || response.dragged() {
        response
            .interact_pointer_pos()
            .map(|pos| curve_node_at(pos.x, total, inner.left(), inner.width()))
    } else {
        None
    }
}

/// 让悬浮滚动条在静息态也清晰可见：滑块改用次要墨色，不画轨道。
///
/// 暖纸主题的默认悬浮滑块取自 `widgets.inactive.bg_fill`，静息时与背景
/// 几乎同色；在 300 pt 侧栏里用户看不出「下面还有内容」。这里只调整
/// 调用方 UI 的视觉，返回原视觉供内容区恢复，避免影响按钮/单选颜色。
fn muted_floating_scroll_bar(ui: &mut egui::Ui) -> egui::Visuals {
    ui.spacing_mut().scroll.dormant_handle_opacity = 0.7;
    let restore = ui.visuals().clone();
    ui.visuals_mut().widgets.inactive.bg_fill = crate::style::MUTED;
    ui.visuals_mut().widgets.hovered.bg_fill = crate::style::MUTED;
    ui.visuals_mut().widgets.active.bg_fill = crate::style::MUTED;
    restore
}

/// 为紧邻的 `ScrollArea` 启用常显滚动条：固定轨道、8 pt 宽、弱化灰滑块。
///
/// 返回原始 `Visuals`，调用方要在滚动内容闭包开头写回，避免滑块配色
/// 污染按钮与输入控件；滚动条本身在内容之后绘制，仍使用改后的视觉。
fn compact_scroll_bar(ui: &mut egui::Ui) -> egui::Visuals {
    ui.spacing_mut().scroll.floating = false;
    ui.spacing_mut().scroll.bar_width = 8.0;
    ui.spacing_mut().scroll.bar_inner_margin = 2.0;
    let restore = ui.visuals().clone();
    ui.visuals_mut().widgets.inactive.bg_fill = crate::style::MUTED;
    ui.visuals_mut().widgets.hovered.bg_fill = crate::style::MUTED;
    ui.visuals_mut().widgets.active.bg_fill = crate::style::MUTED;
    restore
}

/// 底栏紧凑元数据行：规则、贴目与手数合成一行，保证首屏可见。
#[must_use]
pub fn compact_meta_line(lang: AppLanguage, ruleset: Ruleset, komi: f32, moves: u32) -> String {
    let l = Language::from_app(lang).labels();
    format!(
        "{}: {} · {} {komi:.1} · {} {moves}",
        l.rules,
        i18n::ruleset(lang, ruleset),
        l.komi,
        l.moves
    )
}

/// 紧凑计分卡只保留局面摘要，去掉末尾的键位提示。
///
/// 侧栏计分面板的正文固定为「规则/提子、死子、预览」三行摘要，再接
/// 「方向键移动 / Enter 同意 / Esc 继续」三行键位提示；后者与顶部
/// 「快捷键与帮助」入口重复，300 pt 以内的底栏里省掉它们才能把
/// 「同意 / 继续对局」按钮留在首屏。行数少于 3 时原样返回，避免
/// 未来面板变短时误删正文。
#[must_use]
pub fn scoring_summary_lines(lines: &[String]) -> &[String] {
    const KEY_HINTS: usize = 3;
    let keep = if lines.len() > KEY_HINTS {
        lines.len() - KEY_HINTS
    } else {
        lines.len()
    };
    &lines[..keep]
}

fn player_row(
    ui: &mut egui::Ui,
    player: &weiqi_client::app_core::PlayerView,
    lang: AppLanguage,
    compact: bool,
) {
    let color = i18n::color(lang, player.color);
    // 热座时双方名字就是「黑方/白方」，不再重复一遍；AI/人类则保留名字。
    let mut title = if player.name.trim() == color {
        color.to_owned()
    } else {
        format!("{color} {}", player.name)
    };
    if let Some(rank) = &player.rank {
        // 展示名已含段位时不再追加 `(10k)`：英文界面不再出现
        // `White 10 kyu (10k)`；与棋谱库摘要使用同一去重规则。
        if !name_mentions_rank(&title, rank) {
            title.push_str(&format!(" ({rank})"));
        }
    }
    let weak = ui.visuals().weak_text_color();
    let stats = format!("{} {}", i18n::t(lang, "提子", "captures"), player.captures);
    let clock_color = if player.clock_low {
        WARNING
    } else if player.active {
        CURSOR
    } else {
        ui.visuals().text_color()
    };
    let clock_strong = player.active || player.clock_low;
    let clock_size = if compact { 13.0 } else { 17.0 };
    let mut clock_text = RichText::new(player.clock.as_str())
        .size(clock_size)
        .monospace()
        .color(clock_color);
    if clock_strong {
        clock_text = clock_text.strong();
    }
    let name_text = if player.active {
        RichText::new(title).color(CURSOR).strong()
    } else {
        RichText::new(title).strong()
    };
    if compact {
        // 紧凑模式把统计并到名字同一行，为首屏胜率与规则腾出高度。
        ui.horizontal_wrapped(|ui| {
            ui.label(name_text);
            if player.in_byoyomi {
                ui.label(
                    RichText::new(i18n::t(lang, "读秒", "byoyomi"))
                        .size(10.0)
                        .color(WARNING),
                );
            }
            ui.label(RichText::new(&stats).size(11.0).color(weak));
            if player.clock_percent.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(clock_text);
                });
            }
        });
        clock_bar(ui, player, 3.0);
    } else {
        ui.horizontal(|ui| {
            ui.label(name_text);
            if player.in_byoyomi {
                ui.label(
                    RichText::new(i18n::t(lang, "读秒", "byoyomi"))
                        .size(10.0)
                        .color(WARNING),
                );
            }
            if player.clock_percent.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(clock_text);
                });
            }
        });
        clock_bar(ui, player, 5.0);
        ui.label(RichText::new(&stats).size(11.0).color(weak));
    }
}

/// 单方剩余时间进度条：读秒/主时限按当前阶段比例填充，低时限用警示色。
fn clock_bar(ui: &mut egui::Ui, player: &weiqi_client::app_core::PlayerView, height: f32) {
    let Some(percent) = player.clock_percent else {
        return;
    };
    let width = ui.available_width();
    if width <= 0.0 {
        return;
    }
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let radius = height / 2.0;
    let track = ui.visuals().weak_text_color().gamma_multiply(0.22);
    ui.painter().rect_filled(rect, radius, track);
    let ratio = f32::from(percent) / 100.0;
    if ratio > 0.0 {
        let fill = if player.clock_low {
            WARNING
        } else if player.active {
            CURSOR
        } else {
            CURSOR.gamma_multiply(0.5)
        };
        let mut filled = rect;
        // 至少保留一个圆点的宽度，避免少量时间看起来像空的。
        filled.set_width((rect.width() * ratio).max(height));
        ui.painter().rect_filled(filled, radius, fill);
    }
}

/// 对局中的只读完整棋谱：多列、末手高亮，新落子自动贴底。
fn game_move_list(ui: &mut egui::Ui, list: &MoveList, highlight: egui::Color32) {
    ui.add_space(6.0);
    ui.label(RichText::new(list.title.trim()).strong());
    let row_height = GAME_MOVE_LIST_ROW_HEIGHT;
    let rows = game_move_list_rows(list.items.len());
    // 长局棋谱超出面板高度时，可见滑块提示可以向上回看。
    let restore_visuals = muted_floating_scroll_bar(ui);
    egui::ScrollArea::vertical()
        .id_salt("game_move_list")
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show_rows(ui, row_height, rows, |ui, range| {
            *ui.visuals_mut() = restore_visuals;
            let gaps = (GAME_MOVE_LIST_COLUMNS - 1) as f32 * 6.0;
            let cell = ((ui.available_width() - gaps) / GAME_MOVE_LIST_COLUMNS as f32).max(48.0);
            for row in range {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), row_height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_height(row_height);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        for column in 0..GAME_MOVE_LIST_COLUMNS {
                            let index = row * GAME_MOVE_LIST_COLUMNS + column;
                            match list.items.get(index) {
                                Some(item) => {
                                    let mut text = RichText::new(item.text.as_str()).size(11.5);
                                    if item.highlight {
                                        text = text.strong().color(highlight);
                                    }
                                    ui.add_sized(
                                        [cell, row_height],
                                        egui::Label::new(text).truncate(),
                                    );
                                }
                                None => {
                                    ui.add_space(cell);
                                }
                            }
                        }
                    },
                );
            }
        });
}

fn palette_for(theme: AppTheme) -> Palette {
    match theme {
        AppTheme::Default => ThemeMode::Default.palette(),
        AppTheme::HighContrast => ThemeMode::HighContrast.palette(),
        AppTheme::NoColor => ThemeMode::NoColor.palette(),
    }
}

/// GUI 帮助浮层的逐行键位说明；只列本 GUI 实际实现的按键。
#[must_use]
fn gui_help_lines(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Zh => &[
            "方向键：移动光标",
            "鼠标点击：点选交叉点，再次点击同一处落子",
            "Enter：确认落子 / 同意",
            "Esc：取消 / 关闭对话框",
            "P：停一手",
            "R：认输",
            "U：悔棋",
            "N：新局",
            "S：保存",
            "H：提示",
            "1 / 2 / 3：落候选点",
            "T：坐标显示",
            "M：显示/隐藏手数",
            "D：计分时标记死子",
            "空格：暂停/继续",
            "?：帮助",
            "Q：退出",
        ],
        Language::En => &[
            "Arrow keys: move the cursor",
            "Mouse click: select a point, click it again to play",
            "Enter: confirm the move / agree",
            "Esc: cancel / close the dialog",
            "P: pass",
            "R: resign",
            "U: undo",
            "N: new game",
            "S: save",
            "H: hint",
            "1 / 2 / 3: play a candidate",
            "T: toggle board coordinates",
            "M: show or hide move numbers",
            "D: mark dead stones while scoring",
            "Space: pause or resume",
            "?: open or close help",
            "Q: quit",
        ],
    }
}

/// GUI 侧栏第二行的紧凑键位提示；与 [`gui_help_lines`] 同源维护。
#[must_use]
fn gui_key_hint(lang: Language) -> &'static str {
    match lang {
        Language::Zh => {
            "方向键移动 · 点击落子 · Enter 确认 · Esc 取消 · P 停一手 · R 认输 · 空格 暂停 · U 悔棋 · N 新局 · S 保存 · H 提示 · 1/2/3 候选 · T 坐标 · M 手数 · D 死子 · ? 帮助 · Q 退出"
        }
        Language::En => {
            "arrows move · click to play · enter confirm · esc cancel · P pass · R resign · Space pause · U undo · N new game · S save · H hint · 1/2/3 candidate · T coordinates · M move numbers · D dead stones · ? help · Q quit"
        }
    }
}

fn actionable_error(lang: Language, error: &str) -> String {
    format!("{error}\n{}", lang.labels().error_hint)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use weiqi_ai::{AiConfig, AiLevel};
    use weiqi_client::app_core::App;
    use weiqi_client::app_local::LocalApp;
    use weiqi_core::{EndMode, GameConfig, GameState, Point, TimeControl};

    #[test]
    fn review_save_default_keeps_source_file_name() {
        // 从磁盘打开的复盘：保存对话框沿用原目录与原文件名，方便直接覆盖。
        let (dir, name) = review_save_default(Some(Path::new("games/record.sgf")), "2026-12-01");
        assert_eq!(dir.as_deref(), Some(Path::new("games")));
        assert_eq!(name, "record.sgf");

        // 棋谱库或对局后复盘没有来源文件：生成带日期的文件名。
        let (dir, name) = review_save_default(None, "2026-12-01");
        assert_eq!(dir, None);
        assert_eq!(name, "weiqi-2026-12-01-review.sgf");
    }

    #[test]
    fn sgf_paths_are_recognized_case_insensitively() {
        assert!(is_sgf_path(Path::new("game.sgf")));
        assert!(is_sgf_path(Path::new("GAME.SGF")));
        assert!(is_sgf_path(Path::new("dir/棋谱.Sgf")));
        assert!(!is_sgf_path(Path::new("game.sgf.txt")));
        assert!(!is_sgf_path(Path::new("game")));
    }

    #[test]
    fn compact_meta_line_keeps_rules_komi_and_moves_on_one_line() {
        assert_eq!(
            compact_meta_line(AppLanguage::Zh, Ruleset::Chinese, 7.5, 24),
            "规则: 中国规则（数子） · 贴目 7.5 · 手数 24"
        );
        assert_eq!(
            compact_meta_line(AppLanguage::En, Ruleset::Japanese, 6.5, 3),
            "Rules: Japanese territory · Komi 6.5 · Moves 3"
        );
        assert!(!compact_meta_line(AppLanguage::En, Ruleset::Chinese, 7.5, 1).contains('\n'));
    }

    #[test]
    fn filter_summary_orders_words_per_language() {
        assert_eq!(
            filter_summary(Language::Zh, "", 40, 40),
            "当前筛选: 全部 · 档位 40/40"
        );
        assert_eq!(
            filter_summary(Language::En, "", 40, 40),
            "Filter: all · 40/40 opponents"
        );
        assert_eq!(
            filter_summary(Language::Zh, " 15k ", 3, 40),
            "当前筛选: 15k · 档位 3/40"
        );
        assert_eq!(
            filter_summary(Language::En, " 15k ", 3, 40),
            "Filter: 15k · 3/40 opponents"
        );
    }

    #[test]
    fn narrow_setup_panel_is_capped_at_300() {
        assert_eq!(setup_opponents_width(true), (300.0, Some(300.0)));
        assert_eq!(setup_opponents_width(false), (460.0, None));
    }

    #[test]
    fn compact_scoring_keeps_summary_and_drops_key_hints() {
        let lines: Vec<String> = [
            "Chinese area · komi 7.5 · captures B 0 W 0",
            "dead stones B 0 · W 0",
            "preview B 1.0 : W 11.5 (W+)",
            "arrows move · d dead",
            "enter: agree",
            "esc: resume",
        ]
        .iter()
        .map(|line| (*line).to_owned())
        .collect();
        assert_eq!(scoring_summary_lines(&lines), &lines[..3]);
        // 面板变短时不能把正文也删掉。
        assert_eq!(scoring_summary_lines(&lines[..2]), &lines[..2]);
        assert!(scoring_summary_lines(&[]).is_empty());
    }

    #[test]
    fn disappeared_stones_returns_only_captured_points() {
        let a = (Point::new(1, 1), Color::Black);
        let b = (Point::new(2, 2), Color::White);
        let c = (Point::new(3, 3), Color::Black);
        let before = vec![a, b, c];
        let after = vec![a, c];
        assert_eq!(disappeared_stones(&before, &after), vec![b]);
        assert!(disappeared_stones(&before, &before).is_empty());
    }

    #[test]
    fn stone_move_numbers_keeps_live_stones_only() {
        let stones = vec![
            (Point::new(3, 3), Color::Black),
            (Point::new(5, 5), Color::White),
        ];
        let moves = vec![
            (Point::new(3, 3), 1),
            (Point::new(4, 4), 2),
            (Point::new(5, 5), 3),
            (Point::new(3, 3), 4),
        ];
        assert_eq!(
            stone_move_numbers(&stones, &moves),
            vec![(Point::new(3, 3), 4), (Point::new(5, 5), 3)],
            "被提点应过滤，同一交叉点只保留最新一手"
        );
    }

    #[test]
    fn stone_move_numbers_preserves_sorted_order() {
        let stones = vec![
            (Point::new(8, 2), Color::Black),
            (Point::new(1, 7), Color::White),
        ];
        let moves = vec![(Point::new(8, 2), 1), (Point::new(1, 7), 2)];
        assert_eq!(
            stone_move_numbers(&stones, &moves),
            vec![(Point::new(1, 7), 2), (Point::new(8, 2), 1)]
        );
    }

    #[test]
    fn score_curve_bound_leaves_room_and_has_floor() {
        assert_eq!(score_curve_bound(&[]), 5.0);
        assert_eq!(score_curve_bound(&[0.0, 0.0]), 5.0);
        assert_eq!(score_curve_bound(&[-12.0, 4.0]), 16.0);
        assert_eq!(score_curve_bound(&[30.0, -22.0]), 37.0);
        assert_eq!(score_curve_bound(&[f32::NAN, 7.0]), 10.0);
    }

    #[test]
    fn score_curve_y_is_centered_and_clamps() {
        let (top, bottom) = (100.0, 200.0);
        assert_eq!(score_curve_y(0.0, 10.0, top, bottom), 150.0);
        assert_eq!(score_curve_y(10.0, 10.0, top, bottom), 100.0);
        assert_eq!(score_curve_y(-10.0, 10.0, top, bottom), 200.0);
        assert_eq!(score_curve_y(99.0, 10.0, top, bottom), 100.0);
        assert_eq!(score_curve_y(-99.0, 10.0, top, bottom), 200.0);
        assert_eq!(score_curve_y(0.0, 0.0, top, bottom), 150.0);
    }

    #[test]
    fn score_marker_uses_black_and_white_notation() {
        assert_eq!(score_marker(3.24), "B +3.2");
        assert_eq!(score_marker(0.0), "B +0.0");
        assert_eq!(score_marker(-1.44), "W +1.4");
        assert_eq!(score_marker(f32::INFINITY), "--");
    }

    #[test]
    fn curve_mode_defaults_to_winrate() {
        assert_eq!(CurveMode::default(), CurveMode::Winrate);
    }

    #[test]
    fn curve_x_uses_real_move_numbers() {
        assert_eq!(curve_x(0, 100, 10.0, 200.0), 10.0);
        assert_eq!(curve_x(50, 100, 10.0, 200.0), 110.0);
        assert_eq!(curve_x(100, 100, 10.0, 200.0), 210.0);
        assert_eq!(curve_x(120, 100, 10.0, 200.0), 210.0);
        assert_eq!(curve_x(0, 0, 10.0, 200.0), 110.0);
        assert_eq!(curve_x(7, 0, 10.0, 200.0), 110.0);
    }

    #[test]
    fn curve_node_at_rounds_and_clamps() {
        assert_eq!(curve_node_at(10.0, 100, 10.0, 200.0), 0);
        assert_eq!(curve_node_at(110.0, 100, 10.0, 200.0), 50);
        assert_eq!(curve_node_at(112.0, 100, 10.0, 200.0), 51);
        assert_eq!(curve_node_at(210.0, 100, 10.0, 200.0), 100);
        assert_eq!(curve_node_at(999.0, 100, 10.0, 200.0), 100);
        assert_eq!(curve_node_at(-50.0, 100, 10.0, 200.0), 0);
        assert_eq!(curve_node_at(110.0, 0, 10.0, 200.0), 0);
        assert_eq!(curve_node_at(110.0, 100, 10.0, 0.0), 0);
    }

    #[test]
    fn curve_readouts_show_move_and_value() {
        assert_eq!(winrate_readout(42, Some(0.5134)), "42 · 51.3%");
        assert_eq!(winrate_readout(42, None), "42");
        assert_eq!(score_readout(42, Some(3.04)), "42 · B +3.0");
        assert_eq!(score_readout(42, Some(-2.14)), "42 · W +2.1");
        assert_eq!(score_readout(0, None), "0");
    }

    #[test]
    fn curve_runs_splits_cache_gaps() {
        assert!(curve_runs(&[]).is_empty());
        assert_eq!(curve_runs(&[5]), vec![0..1]);
        assert_eq!(curve_runs(&[0, 1, 2]), vec![0..3]);
        assert_eq!(curve_runs(&[0, 1, 4, 5, 6, 9]), vec![0..2, 2..5, 5..6]);
        // 重复节点也不当作连续段。
        assert_eq!(curve_runs(&[3, 3]), vec![0..1, 1..2]);
    }

    #[test]
    fn cached_value_maps_node_not_cache_index() {
        let nodes = [10, 11, 12];
        let values = [0.1, 0.2, 0.3];
        assert_eq!(cached_value(&nodes, &values, 11), Some(0.2));
        assert_eq!(cached_value(&nodes, &values, 10), Some(0.1));
        assert_eq!(cached_value(&nodes, &values, 3), None);
        assert_eq!(cached_value(&nodes, &values[..2], 12), None);
    }

    #[test]
    fn scene_from_view_maps_move_numbers_and_toggle() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Enter));
        let scene = scene_from_view(&app.view());
        assert!(!scene.show_move_numbers);
        assert_eq!(
            scene.move_numbers.len(),
            1,
            "手数数据始终映射，由开关决定是否绘制"
        );

        app.update(Event::Key(Key::ToggleMoveNumbers));
        let scene = scene_from_view(&app.view());
        assert!(scene.show_move_numbers);
        assert_eq!(scene.move_numbers.len(), 1);
        assert_eq!(scene.move_numbers[0].1, 1);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-gui-app-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config() -> GameConfig {
        GameConfig::with_komi(9, 7.5).expect("valid config")
    }

    fn hotseat() -> LocalApp {
        LocalApp::new(config())
    }

    fn ai_black() -> LocalApp {
        let config = config();
        LocalApp::with_ai_state(
            config.clone(),
            TimeControl::unlimited(),
            Some(AiConfig {
                level: AiLevel::Normal,
                seed: 7,
            }),
            Color::Black,
            GameState::new(config),
        )
    }

    #[test]
    fn human_turn_enables_board_and_actions() {
        let view = hotseat().view();
        let state = ui_state(&view, Color::Black, 0, false, false);
        assert!(state.can_play);
        assert!(state.can_pass);
        assert!(state.can_resign);
        assert!(state.can_hint);
        assert!(!state.can_undo, "没有棋谱时不能悔棋");
        assert!(!state.can_save, "没有棋谱时不能保存");
        assert!(!state.can_requeue);
        assert!(!state.thinking);
    }

    #[test]
    fn hotseat_opponent_turn_is_not_ai_thinking() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Pass));
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        assert_eq!(view.white.as_ref().map(|player| player.active), Some(true));
        let state = ui_state(&view, Color::Black, 1, false, false);
        assert!(!state.thinking, "热座对手仍是人类");
        assert!(state.can_play);
        assert!(state.can_undo);
    }

    #[test]
    fn ai_turn_disables_board_and_actions() {
        let mut app = ai_black();
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        let state = ui_state(&view, Color::Black, 1, true, false);
        assert!(state.thinking);
        assert!(!state.can_play);
        assert!(!state.can_pass);
        assert!(!state.can_resign);
        // 悔棋是例外：思考中仍可撤销刚落的一手（会作废在途请求）。
        assert!(state.can_undo);
        assert!(!state.can_hint);
        assert!(state.can_save, "有棋谱时可保存");
    }

    #[test]
    fn resign_key_enters_review_after_game_end() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Pass));
        app.update(Event::Key(Key::Enter));
        app.update(Event::Key(Key::Resign));
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        assert!(view.result.is_some());
        let state = ui_state(&view, Color::Black, 0, false, false);
        assert!(state.can_review);
        assert!(!state.can_resign, "终局后不再能认输");
        assert!(
            key_allowed(&state, Key::Resign, false),
            "终局后 R 应放行并交给复盘"
        );
    }

    #[test]
    fn open_dialog_disables_toolbar() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Pass));
        let view = app.view();
        assert!(view.dialog.is_some());
        let state = ui_state(&view, Color::Black, 0, false, false);
        assert!(!state.can_play);
        assert!(!state.can_pass);
        assert!(!state.can_resign);
        assert!(!state.can_undo);
        assert!(!state.can_hint);
        assert!(!state.can_save);
        assert!(!state.can_requeue);
    }

    /// AI 执黑、人类执白且尚未落子：轮到 AI 思考，手数为 0。
    fn ai_black_to_move() -> LocalApp {
        let config = config();
        LocalApp::with_ai_state(
            config.clone(),
            TimeControl::unlimited(),
            Some(AiConfig {
                level: AiLevel::Normal,
                seed: 7,
            }),
            Color::White,
            GameState::new(config),
        )
    }

    #[test]
    fn shortcuts_are_blocked_while_ai_thinks() {
        let app = ai_black_to_move();
        let view = app.view();
        let state = ui_state(&view, Color::White, 0, true, false);
        assert!(state.thinking, "轮 AI 且零手时应为思考中");
        for key in [Key::Hint, Key::Save, Key::Pass, Key::Resign, Key::Pause] {
            assert!(
                !key_allowed(&state, key, false),
                "{key:?} 在 AI 思考中应被拒绝"
            );
        }
        // 零手时没有可悔的棋；有历史时悔棋在思考中放开（见下一个测试）。
        assert!(!state.can_undo);
        // 方向/候选/坐标/退出不受限，保证仍能移动光标和退出。
        assert!(key_allowed(&state, Key::Quit, false));
        assert!(key_allowed(&state, Key::ToggleCoordinates, false));
        assert!(key_allowed(&state, Key::Candidate(1), false));
    }

    #[test]
    fn undo_stays_available_while_ai_thinks() {
        let app = ai_black_to_move();
        let view = app.view();
        // 人类刚下完一手、AI 正在应手：此时撤销应作废在途请求。
        let state = ui_state(&view, Color::White, 1, true, false);
        assert!(state.thinking, "轮到 AI 时应为思考中");
        assert!(state.can_undo, "思考中仍应允许悔棋");
        assert!(key_allowed(&state, Key::Undo, false));
        assert!(!state.can_play && !state.can_pass && !state.can_resign);
    }

    #[test]
    fn paused_state_disables_play_but_allows_resume_and_save() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        let state = ui_state(&view, Color::Black, 1, false, true);
        assert!(state.paused);
        assert!(state.can_pause, "暂停后必须能用同一键继续");
        assert!(!state.can_play && !state.can_pass && !state.can_undo && !state.can_hint);
        assert!(state.can_save, "暂停期间仍应允许保存");
        assert!(key_allowed(&state, Key::Pause, false));
        assert!(!key_allowed(&state, Key::Pass, false));
        assert!(!key_allowed(&state, Key::Hint, false));
    }

    #[test]
    fn save_shortcut_allowed_after_game_finished() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Resign));
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        assert!(view.result.is_some());
        let state = ui_state(&view, Color::Black, 0, false, false);
        assert!(
            key_allowed(&state, Key::Save, false),
            "终局后即使零手也应允许保存"
        );
    }

    #[test]
    fn help_shortcut_blocked_while_confirm_dialog_open() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Pass));
        let view = app.view();
        assert!(view.dialog.is_some());
        let state = ui_state(&view, Color::Black, 0, false, false);
        assert!(
            !key_allowed(&state, Key::Help, true),
            "确认框打开时 Help 应被拒绝"
        );
        assert!(key_allowed(&state, Key::Help, false));
    }

    #[test]
    fn palette_for_maps_no_color_theme() {
        assert_eq!(palette_for(AppTheme::Default), ThemeMode::Default.palette());
        assert_eq!(
            palette_for(AppTheme::HighContrast),
            ThemeMode::HighContrast.palette()
        );
        let no_color = palette_for(AppTheme::NoColor);
        assert_eq!(no_color, ThemeMode::NoColor.palette());
        assert_ne!(
            no_color,
            palette_for(AppTheme::Default),
            "无色主题不得回退到默认配色"
        );
    }

    #[test]
    fn finished_game_keeps_save_and_requeue() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Enter));
        app.update(Event::Key(Key::Resign));
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        assert!(view.result.is_some());
        let state = ui_state(&view, Color::Black, 1, false, false);
        assert!(!state.can_play);
        assert!(!state.can_pass);
        assert!(!state.can_resign);
        assert!(!state.can_undo);
        assert!(!state.can_hint);
        assert!(state.can_save);
        assert!(state.can_requeue);
        assert!(!state.thinking);
    }

    #[test]
    fn scoring_disables_actions_until_agreed() {
        let config = config().with_end_mode(EndMode::AgreeDeadStones);
        let mut app = LocalApp::new(config);
        app.update(Event::Key(Key::Pass));
        app.update(Event::Key(Key::Enter));
        app.update(Event::Key(Key::Pass));
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        assert!(view.scoring.is_some(), "双 Pass 后应进入计分");
        let state = ui_state(&view, Color::Black, 2, false, false);
        assert!(state.scoring, "计分阶段应在 UiState 标记");
        assert!(!state.can_pass);
        assert!(!state.can_resign);
        assert!(!state.can_undo);
        assert!(!state.can_hint);
        assert!(!state.can_requeue, "计分未确认前不算终局");
        assert!(state.can_save);
    }

    #[test]
    fn resign_before_any_move_still_allows_save_and_requeue() {
        let mut app = hotseat();
        app.update(Event::Key(Key::Resign));
        app.update(Event::Key(Key::Enter));
        let view = app.view();
        assert!(view.result.is_some());
        let state = ui_state(&view, Color::Black, 0, false, false);
        assert!(!state.scoring);
        assert!(state.can_save, "终局后即使零手也应允许保存");
        assert!(state.can_requeue);
        assert!(!state.can_pass);
        assert!(!state.can_resign);
        assert!(!state.can_undo);
        assert!(!state.can_hint);
        assert!(!state.thinking);
    }

    #[test]
    fn default_save_name_uses_date_and_sanitizes_components() {
        assert_eq!(
            default_save_name("2026-11-29", None),
            "weiqi-2026-11-29-vs-hotseat.sgf"
        );
        assert_eq!(
            default_save_name("2026-11-29", Some("kyu_10k")),
            "weiqi-2026-11-29-vs-kyu_10k.sgf"
        );
        assert_eq!(
            default_save_name("2026/11/29", Some("a:b/c")),
            "weiqi-2026-11-29-vs-a-b-c.sgf",
            "非法字符应被替换"
        );
        assert_eq!(
            default_save_name("2026:11:29", Some("")),
            "weiqi-2026-11-29-vs-hotseat.sgf",
            "空对手应回退为 hotseat"
        );
    }

    #[test]
    fn placement_leaves_window_that_already_fits() {
        let outer = egui::Rect::from_min_size(egui::pos2(120.0, 60.0), egui::vec2(1100.0, 820.0));
        assert_eq!(
            placement_correction(outer, egui::vec2(1707.0, 960.0)),
            egui::Vec2::ZERO
        );
        assert_eq!(
            placement_correction(outer, egui::Vec2::ZERO),
            egui::Vec2::ZERO,
            "显示器尺寸未知时不移动"
        );
    }

    #[test]
    fn window_size_fits_small_monitor() {
        let outer = egui::Rect::from_min_size(egui::pos2(177.0, 47.0), egui::vec2(1115.0, 857.0));
        let fitted = window_size_fit(outer, egui::vec2(1024.0, 600.0)).expect("应缩小窗口");
        assert_eq!(fitted, egui::vec2(992.0, 512.0));
        assert!(fitted.x <= 992.0 && fitted.y <= 512.0);
    }

    #[test]
    fn window_size_leaves_fitting_window_untouched() {
        let outer = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 700.0));
        assert!(window_size_fit(outer, egui::vec2(1707.0, 960.0)).is_none());
        assert!(window_size_fit(outer, egui::Vec2::ZERO).is_none());
    }

    #[test]
    fn remembered_window_size_skips_maximized_fullscreen_and_minimized() {
        let size = Some(egui::vec2(1200.0, 800.0));
        assert_eq!(remembered_window_size(size, false, false, false), size);
        assert_eq!(remembered_window_size(size, true, false, false), None);
        assert_eq!(remembered_window_size(size, false, true, false), None);
        assert_eq!(remembered_window_size(size, false, false, true), None);
    }

    #[test]
    fn remembered_window_size_rejects_degenerate_geometry() {
        assert_eq!(remembered_window_size(None, false, false, false), None);
        assert_eq!(
            remembered_window_size(Some(egui::vec2(0.0, 800.0)), false, false, false),
            None
        );
        assert_eq!(
            remembered_window_size(Some(egui::vec2(f32::INFINITY, 800.0)), false, false, false),
            None
        );
    }

    #[test]
    fn placement_moves_window_up_when_bottom_leaves_screen() {
        // 实测故障现场：1115×857 的窗口放在 y=177，底边 1034 越出 960 高屏幕。
        let outer = egui::Rect::from_min_size(egui::pos2(177.0, 177.0), egui::vec2(1115.0, 857.0));
        let delta = placement_correction(outer, egui::vec2(1707.0, 960.0));
        assert_eq!(delta.x, 0.0, "水平方向本就不越界");
        assert!(delta.y < 0.0, "应向上移动：{delta:?}");
        assert!(
            outer.max.y + delta.y <= 960.0 - WINDOW_BOTTOM_RESERVE,
            "移动后底边应避开预留区"
        );
        assert!(outer.min.y + delta.y >= 0.0, "不得移出屏幕顶部");
    }

    #[test]
    fn placement_never_moves_window_past_screen_origin() {
        let taller = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 2000.0));
        assert_eq!(
            placement_correction(taller, egui::vec2(1920.0, 1080.0)),
            egui::Vec2::ZERO,
            "窗口比屏幕还高时停在顶部，不产生负坐标"
        );
        let left = egui::Rect::from_min_size(egui::pos2(0.0, 10.0), egui::vec2(2000.0, 700.0));
        assert_eq!(
            placement_correction(left, egui::vec2(1920.0, 1080.0)).x,
            0.0,
            "左侧贴边时不再向左移动"
        );
    }

    #[test]
    fn placement_moves_window_left_when_right_leaves_screen() {
        let outer = egui::Rect::from_min_size(egui::pos2(900.0, 10.0), egui::vec2(1000.0, 700.0));
        let delta = placement_correction(outer, egui::vec2(1700.0, 960.0));
        assert_eq!(delta.x, -200.0);
        assert_eq!(delta.y, 0.0);
    }

    #[test]
    fn language_toggle_avoids_cjk_in_english_mode() {
        assert_eq!(language_toggle_label(AppLanguage::Zh), "中文");
        assert_eq!(
            language_toggle_label(AppLanguage::En),
            "Chinese",
            "英文模式不加载 CJK 字体，必须用 Latin 文案避免方框"
        );
    }

    #[test]
    fn notice_levels_pick_info_or_warning_color() {
        let info = SessionNotice::info("已归档为 20261130-01");
        let warning = SessionNotice::warning("归档失败");
        assert_eq!(notice_color(info.level), INFO);
        assert_eq!(notice_color(warning.level), WARNING);
        assert_ne!(
            notice_color(info.level),
            notice_color(warning.level),
            "成功提示不得与错误提示同色"
        );
    }

    #[test]
    fn layout_mode_covers_minimum_window_and_scaled_sizes() {
        assert_eq!(layout_mode(800.0, 600.0), LayoutMode::Compact);
        assert_eq!(layout_mode(1000.0, 750.0), LayoutMode::Wide, "125% 缩放");
        assert_eq!(layout_mode(1375.0, 1025.0), LayoutMode::Wide, "150% 缩放");
        assert_eq!(layout_mode(1100.0, 820.0), LayoutMode::Wide);
        assert_eq!(layout_mode(880.0, 800.0), LayoutMode::Narrow);
        assert_eq!(
            layout_mode(1000.0, 600.0),
            LayoutMode::Compact,
            "低高度压缩"
        );
    }

    #[test]
    fn move_list_uses_two_columns_with_partial_last_row() {
        assert_eq!(move_list_rows(0), 0);
        assert_eq!(move_list_rows(1), 1);
        assert_eq!(move_list_rows(2), 1);
        assert_eq!(move_list_rows(3), 2);
        assert_eq!(move_list_rows(24), 12);
        assert_eq!(move_list_rows(81), 41);
    }

    #[test]
    fn move_list_padding_supports_scrolling_last_row_to_top() {
        // 188 pt 视口 / 32 pt 行距：至少需要 ceil(5.875)+1 = 7 行空位，
        // 最后一行才能滚到顶边而不被钳制在行中间。
        assert_eq!(move_list_padding_rows(188.0, 32.0), 7);
        assert_eq!(move_list_padding_rows(0.0, 32.0), 0);
        assert_eq!(move_list_padding_rows(188.0, 0.0), 0);
        assert_eq!(move_list_padding_rows(32.0, 32.0), 2);
        // 空行高度足以覆盖视口：最后一行贴顶时仍有余量。
        let padding = move_list_padding_rows(188.0, 32.0) as f32;
        assert!(padding * 32.0 >= 188.0 + 32.0 - 8.0);
    }

    #[test]
    fn review_move_list_height_adapts_to_panel_and_content() {
        // 宽屏长棋谱：0.27 × 774 ≈ 209，封顶到 200；比旧上限少 20 pt，
        // 留给分析卡的走势图与候选，使宽屏首屏同时看到曲线与候选。
        assert_eq!(review_move_list_height(774.0, 12), 200.0);
        // 800×600 紧凑：栏高约 554，缩到 170，给信息区多留空间。
        assert_eq!(review_move_list_height(554.0, 12), 170.0);
        // 短棋谱按「标题 + 行数」收缩，不再留下大片空白。
        assert_eq!(review_move_list_height(774.0, 2), 120.0);
        assert_eq!(review_move_list_height(774.0, 1), 88.0);
        assert_eq!(
            review_move_list_height(774.0, 0),
            REVIEW_MOVE_LIST_MIN_HEIGHT
        );
        // 极矮窗口仍保证标题可用；非法输入回退宽屏上限。
        assert_eq!(review_move_list_height(300.0, 12), 170.0);
        assert_eq!(review_move_list_height(f32::NAN, 12), 200.0);
        assert!(review_move_list_height(900.0, 12) >= review_move_list_height(600.0, 12));
    }

    #[test]
    fn game_move_list_height_fits_24_moves_and_caps_long_games() {
        assert_eq!(game_move_list_rows(0), 0);
        assert_eq!(game_move_list_rows(1), 1);
        assert_eq!(game_move_list_rows(24), 6);
        assert_eq!(game_move_list_rows(25), 7);
        // 0 手不展示面板，但仍返回最小高度；24 手正好 6 行，完整可见。
        assert_eq!(game_move_list_height(0), GAME_MOVE_LIST_MIN_HEIGHT);
        assert!(game_move_list_height(24) > game_move_list_height(6));
        assert!(game_move_list_height(24) <= GAME_MOVE_LIST_MAX_HEIGHT);
        // 超过 24 手后高度封顶，由面板内部滚动。
        assert_eq!(game_move_list_height(200), GAME_MOVE_LIST_MAX_HEIGHT);
        // 40 手需要 10 行（304 pt），超出上限后由面板内部滚动。
        assert_eq!(game_move_list_height(40), GAME_MOVE_LIST_MAX_HEIGHT);
        assert!(game_move_list_height(24) < GAME_MOVE_LIST_MAX_HEIGHT);
    }

    #[test]
    fn gallery_search_filters_and_sorts_entries() {
        let entry =
            |id: &str, moves: usize, result: Option<&str>, opponent: Option<&str>| LibraryEntry {
                id: id.to_owned(),
                path: PathBuf::new(),
                size: 19,
                komi: 7.5,
                moves,
                result: result.map(str::to_owned),
                opponent: opponent.map(str::to_owned),
                played_at: id.to_owned(),
            };
        let entries = vec![
            entry("2026-11-29T10-00-00Z", 120, Some("B+R"), Some("KataGo")),
            entry(
                "2026-11-30T09-00-00Z",
                40,
                Some("W+3.5"),
                Some("Human SL 10 kyu"),
            ),
        ];

        assert_eq!(
            gallery_visible(&entries, "", GallerySort::Newest, Language::Zh).len(),
            2
        );
        let newest = gallery_visible(&entries, "  ", GallerySort::Newest, Language::Zh);
        assert_eq!(newest[0].id, "2026-11-30T09-00-00Z");
        let oldest = gallery_visible(&entries, "", GallerySort::Oldest, Language::Zh);
        assert_eq!(oldest[0].id, "2026-11-29T10-00-00Z");

        let kata = gallery_visible(&entries, "KATA", GallerySort::Newest, Language::Zh);
        assert_eq!(kata.len(), 1);
        assert_eq!(kata[0].opponent.as_deref(), Some("KataGo"));
        let localized = gallery_visible(&entries, "白方", GallerySort::Newest, Language::Zh);
        assert_eq!(localized.len(), 1, "本地化结果可搜索");
        assert!(
            gallery_visible(&entries, "黑方", GallerySort::Newest, Language::En).is_empty(),
            "查询按当前语言匹配结果串"
        );

        let most = gallery_visible(&entries, "", GallerySort::MostMoves, Language::Zh);
        assert_eq!(most[0].moves, 120);
        let fewest = gallery_visible(&entries, "", GallerySort::FewestMoves, Language::Zh);
        assert_eq!(fewest[0].moves, 40);
        assert!(
            gallery_visible(&entries, "不存在的对手", GallerySort::Newest, Language::Zh).is_empty()
        );
    }

    #[test]
    fn gallery_visible_matches_localized_opponent_name() {
        let entries = [LibraryEntry {
            id: String::from("2026-11-30T09-00-00Z"),
            path: PathBuf::new(),
            size: 19,
            komi: 7.5,
            moves: 100,
            result: None,
            opponent: Some(String::from("kyu_10k")),
            played_at: String::from("2026-11-30"),
        }];
        assert_eq!(
            gallery_visible(&entries, "10 级", GallerySort::Newest, Language::Zh).len(),
            1,
            "中文界面可按展示名搜索档位 id"
        );
        assert_eq!(
            gallery_visible(&entries, "kyu_10k", GallerySort::Newest, Language::En).len(),
            1,
            "原始 id 仍可搜索"
        );
    }

    #[test]
    fn gallery_meta_omits_missing_result_and_opponent() {
        let entry = |result: Option<&str>, opponent: Option<&str>| LibraryEntry {
            id: String::from("2026-11-30"),
            path: PathBuf::new(),
            size: 9,
            komi: 7.5,
            moves: 10,
            result: result.map(str::to_owned),
            opponent: opponent.map(str::to_owned),
            played_at: String::from("2026-11-30"),
        };
        assert_eq!(
            gallery_meta(&entry(Some("W+10.5"), None), Language::En, true),
            "2026-11-30 · 9x9 · 10 moves · White wins by 10.5 points",
            "热座对局没有对手，不应留下悬空的「· -」"
        );
        assert_eq!(
            gallery_meta(&entry(None, Some("  ")), Language::Zh, true),
            "2026-11-30 · 9x9 · 10 手",
            "空白对手与缺失结果都不占位"
        );
        assert_eq!(
            gallery_meta(&entry(Some("B+R"), Some("KataGo")), Language::Zh, false),
            "2026-11-30 · 9x9 · 黑方中盘胜 · KataGo",
            "删除确认不带手数"
        );
        // 没有 DT 的棋谱日期为空，行首不能留下悬空 `·`。
        let mut no_date = entry(Some("W+10.5"), None);
        no_date.played_at = String::new();
        assert_eq!(
            gallery_meta(&no_date, Language::En, true),
            "9x9 · 10 moves · White wins by 10.5 points"
        );
        // 本机存档的对手是档位 id；中文界面按档位名展示，未知姓名保持原样。
        assert_eq!(
            gallery_meta(&entry(Some("B+R"), Some("kyu_10k")), Language::Zh, true),
            "2026-11-30 · 9x9 · 10 手 · 黑方中盘胜 · 10 级 (10k)"
        );
        assert_eq!(
            gallery_meta(&entry(Some("B+R"), Some("Ke Jie")), Language::Zh, true),
            "2026-11-30 · 9x9 · 10 手 · 黑方中盘胜 · Ke Jie"
        );
    }

    #[test]
    fn review_autoplay_speed_cycles_and_scales_interval() {
        assert_eq!(review_autoplay_interval(100), Duration::from_millis(700));
        assert_eq!(review_autoplay_interval(50), Duration::from_millis(1_400));
        assert_eq!(review_autoplay_interval(200), Duration::from_millis(350));
        assert_eq!(next_review_speed(50), 100);
        assert_eq!(next_review_speed(100), 200);
        assert_eq!(next_review_speed(200), 50, "按钮应循环三档");
        assert_eq!(review_speed_label(50), "0.5×");
        assert_eq!(review_speed_label(100), "1×");
        assert_eq!(review_speed_label(200), "2×");
    }

    #[test]
    fn gallery_warning_detail_strips_absolute_path() {
        let warning = "skipping C:\\Users\\me\\AppData\\Roaming\\weiqi\\games\\broken.sgf: invalid SGF move at (3,4): point is already occupied";
        assert_eq!(
            gallery_warning_detail(warning),
            "broken.sgf: invalid SGF move at (3,4): point is already occupied",
            "列表内只留文件名与原因，完整路径放到悬停提示"
        );
        // 没有 `skipping` 前缀的目录级警告原样保留。
        assert_eq!(
            gallery_warning_detail("failed to read C:\\games: access denied"),
            "games: access denied"
        );
    }

    #[test]
    fn analysis_title_parts_splits_only_the_coverage_note() {
        assert_eq!(
            analysis_title_parts(" 分析 · 扫描 161/161 · 曲线覆盖全部已分析节点 "),
            ("分析 · 扫描 161/161", Some("曲线覆盖全部已分析节点"))
        );
        assert_eq!(
            analysis_title_parts(
                " Analysis · scan 6/6 · analyzing · curve covers all analyzed nodes "
            ),
            (
                "Analysis · scan 6/6 · analyzing",
                Some("curve covers all analyzed nodes")
            )
        );
        assert_eq!(
            analysis_title_parts(" 分析 · 扫描 3/5 · 启发分析不提供胜率曲线 "),
            ("分析 · 扫描 3/5", Some("启发分析不提供胜率曲线"))
        );
        assert_eq!(
            analysis_title_parts(" Analysis · scan 3/5 · heuristic analysis has no winrate curve "),
            (
                "Analysis · scan 3/5",
                Some("heuristic analysis has no winrate curve")
            )
        );
        assert_eq!(analysis_title_parts(" 分析 "), ("分析", None));
    }

    #[test]
    fn heuristic_marker_is_signed_and_neutral_without_data() {
        assert_eq!(heuristic_marker(16.02), "+16.0");
        assert_eq!(heuristic_marker(-3.5), "-3.5");
        assert_eq!(heuristic_marker(f32::NAN), "--");
        assert_eq!(heuristic_readout(4, Some(2.25)), "4 · +2.2");
        assert_eq!(heuristic_readout(4, None), "4");
    }

    #[test]
    fn gallery_warning_summary_is_localized_and_singular() {
        assert_eq!(
            gallery_warning_summary(1, Language::En),
            "1 archived game could not be read (hover for details)"
        );
        assert_eq!(
            gallery_warning_summary(2, Language::En),
            "2 archived games could not be read (hover for details)"
        );
        assert_eq!(
            gallery_warning_summary(2, Language::Zh),
            "2 个棋谱无法读取（悬停查看详情）"
        );
    }

    #[test]
    fn review_info_line_combines_result_and_date() {
        assert_eq!(
            review_info_line(Some("2026-10-01"), Some("W+R"), Language::Zh).as_deref(),
            Some("白方中盘胜 · 2026-10-01")
        );
        assert_eq!(
            review_info_line(Some("  "), Some("W+12"), Language::En).as_deref(),
            Some("White wins by 12.0 points"),
            "空白日期不占位"
        );
        assert_eq!(
            review_info_line(Some("2026-10-01"), Some("  "), Language::Zh).as_deref(),
            Some("2026-10-01")
        );
        assert!(review_info_line(None, None, Language::Zh).is_none());
        assert!(review_info_line(Some(""), Some(""), Language::En).is_none());
    }

    #[test]
    fn gallery_result_localizes_standard_sgf_results() {
        assert_eq!(gallery_result("W+R", Language::Zh), "白方中盘胜");
        assert_eq!(gallery_result("B+3.5", Language::Zh), "黑方胜 3.5 目");
        assert_eq!(gallery_result("0", Language::Zh), "和棋");
        assert_eq!(gallery_result("0", Language::En), "Draw");
        assert_eq!(gallery_result("W+T", Language::En), "White wins on time");
        assert_eq!(
            gallery_result("W+12", Language::En),
            "White wins by 12.0 points"
        );
        assert_eq!(gallery_result("B+?", Language::Zh), "B+?");
        assert_eq!(gallery_result("", Language::Zh), "-");
    }

    #[test]
    fn empty_resume_card_reserves_no_footer_space() {
        let card = ResumeCard {
            loaded: None,
            error: None,
            warning: None,
        };
        assert!(!card.is_visible());
    }

    #[test]
    fn enter_starts_only_without_focus_or_popup() {
        assert!(setup_enter_starts(false, false, false, true));
        assert!(!setup_enter_starts(false, false, false, false));
        assert!(
            !setup_enter_starts(true, false, false, true),
            "控件聚焦时不抢 Enter"
        );
        assert!(
            !setup_enter_starts(false, true, false, true),
            "文本输入时不抢 Enter"
        );
        assert!(
            !setup_enter_starts(false, false, true, true),
            "下拉弹层打开时不抢 Enter"
        );
    }

    #[test]
    fn footer_height_grows_to_fit_resume_card() {
        let plain = setup_footer_height(false);
        let resume = setup_footer_height(true);
        assert!(plain >= 90.0, "plain={plain}");
        assert!(
            resume - plain >= 80.0,
            "存档卡片需要额外标题、摘要与按钮：plain={plain} resume={resume}"
        );
    }

    #[test]
    fn board_margin_leaves_room_for_coordinate_labels() {
        for side in [300.0_f32, 420.0, 560.0, 900.0] {
            for size in [9_u8, 13, 19] {
                let margin = board_margin(side, size, true);
                let wood = (side - margin * 2.0).max(0.0);
                let step = wood / (f32::from(size - 1) + 2.0 * BOARD_EDGE_CELLS);
                let font = (step * 0.38).clamp(9.0, 18.0);
                assert!(
                    margin >= step * LABEL_GAP_CELLS + font,
                    "side={side} size={size} margin={margin} step={step}"
                );
            }
        }
    }

    #[test]
    fn compact_19_board_margin_leaves_room_for_grid_and_labels() {
        // 800×600 紧凑布局下棋盘可用边长约 420 px。
        let side = 420.0;
        let margin = board_margin(side, 19, true);
        let wood = side - margin * 2.0;
        let step = wood / (19.0 - 1.0 + 2.0 * BOARD_EDGE_CELLS);
        assert!(margin > 18.0, "margin={margin}");
        assert!(
            step * BOARD_EDGE_CELLS > step * 0.46 + 2.0,
            "木边必须放得下边上的棋子与末手标记"
        );
    }

    #[test]
    fn missing_cjk_font_always_falls_back_to_english() {
        assert_eq!(
            effective_language(Language::Zh, Language::Zh, true),
            Language::Zh
        );
        assert_eq!(
            effective_language(Language::Zh, Language::Zh, false),
            Language::En,
            "无中文字体时不得进入中文模式，避免方框乱码"
        );
        assert_eq!(
            effective_language(Language::En, Language::Zh, true),
            Language::En,
            "--lang en 必须全英文"
        );
        assert_eq!(
            effective_language(Language::Zh, Language::En, true),
            Language::En,
            "已保存英文设置时保持英文"
        );
    }

    #[test]
    fn view_text_follows_language_for_status_dialog_result_and_scoring() {
        let mut app = LocalApp::new(config());
        let zh = app.view();
        assert_eq!(zh.lang, AppLanguage::Zh, "默认语言应为中文");
        assert!(
            zh.status.lines[0].contains("行棋"),
            "{}",
            zh.status.lines[0]
        );

        app.update(Event::Key(Key::Pass));
        let zh_dialog = app.view().dialog.expect("应弹出 Pass 确认框");
        assert!(zh_dialog.title.contains("停一手"), "{}", zh_dialog.title);
        app.update(Event::Key(Key::Cancel));

        app.set_language(AppLanguage::En);
        let en = app.view();
        assert!(
            en.status.lines[0].contains("to move"),
            "{}",
            en.status.lines[0]
        );
        assert_ne!(zh.status.lines[0], en.status.lines[0], "状态栏应随语言变化");

        app.update(Event::Key(Key::Pass));
        let en_dialog = app.view().dialog.expect("应弹出 Pass 确认框");
        assert_eq!(en_dialog.title.trim(), "Pass");

        let mut app = LocalApp::new(config());
        app.update(Event::Key(Key::Resign));
        app.update(Event::Key(Key::Enter));
        let zh_result = app.view().result.expect("认输后应有结果面板");
        assert_eq!(zh_result.title.trim(), "结果");
        app.set_language(AppLanguage::En);
        let en_result = app.view().result.expect("认输后应有结果面板");
        assert_eq!(en_result.title.trim(), "Result");
        assert_ne!(zh_result.lines[0], en_result.lines[0], "结果文案应本地化");

        let config = config().with_end_mode(EndMode::AgreeDeadStones);
        let mut app = LocalApp::new(config);
        app.update(Event::Key(Key::Pass));
        app.update(Event::Key(Key::Enter));
        app.update(Event::Key(Key::Pass));
        app.update(Event::Key(Key::Enter));
        let zh_scoring = app.view().scoring.expect("双 Pass 后应进入计分");
        assert_eq!(zh_scoring.title.trim(), "计分");
        app.set_language(AppLanguage::En);
        let en_scoring = app.view().scoring.expect("双 Pass 后应进入计分");
        assert_eq!(en_scoring.title.trim(), "Scoring");
        assert!(
            !en_scoring.lines.iter().any(|line| line.contains("死子")),
            "英文计分面板不得残留中文：{:?}",
            en_scoring.lines
        );
    }

    #[test]
    fn corrupt_autosave_disables_continue_card() {
        let dir = TempDir::new("corrupt-autosave");
        let path = dir.path().join("autosave.json");
        std::fs::write(&path, b"{not json").expect("write corrupt autosave");

        let load = AutosaveFile::load_from(&path);
        assert!(load.saved.is_none(), "损坏存档不应被解析");
        assert!(load.warning.is_some(), "损坏存档应给出警告");

        let card = resume_card(load);
        assert!(!card.can_resume(), "损坏存档不得启用继续");
        assert!(card.loaded.is_none());
        assert!(card.error.is_none(), "读取损坏只给警告，不伪造恢复错误");
        assert!(card.warning.is_some());
    }

    #[test]
    fn gui_help_lists_only_gui_keys() {
        for lang in [Language::Zh, Language::En] {
            let lines = gui_help_lines(lang);
            assert!(!lines.is_empty(), "{lang:?} 帮助内容不能为空");
            let joined = lines.join("\n");
            let lower = joined.to_lowercase();
            for forbidden in ["coords", "复盘", "c 坐标"] {
                assert!(
                    !lower.contains(forbidden),
                    "{lang:?} 帮助不应出现未实现键位：{forbidden}"
                );
            }
            for key in [
                "P", "R", "U", "N", "S", "H", "1", "2", "3", "T", "M", "D", "?", "Q",
            ] {
                assert!(joined.contains(key), "{lang:?} 帮助缺少 {key} 的说明");
            }
        }
        let zh = gui_help_lines(Language::Zh).join("\n");
        assert!(zh.contains("保存") && zh.contains("悔棋") && zh.contains("提示"));
        assert!(zh.contains("手数") && zh.contains("死子") && zh.contains("空格"));
        let en = gui_help_lines(Language::En).join("\n").to_lowercase();
        assert!(en.contains("save") && en.contains("undo") && en.contains("hint"));
        assert!(en.contains("move numbers") && en.contains("dead") && en.contains("space"));
    }

    #[test]
    fn gui_key_hint_avoids_unimplemented_keys() {
        for lang in [Language::Zh, Language::En] {
            let hint = gui_key_hint(lang);
            assert!(!hint.is_empty(), "{lang:?} 侧栏提示不能为空");
            let lower = hint.to_lowercase();
            for forbidden in ["coords", "复盘", "c 坐标"] {
                assert!(
                    !lower.contains(forbidden),
                    "{lang:?} 侧栏提示不应出现未实现键位：{forbidden}"
                );
            }
            for key in [
                "P", "R", "U", "N", "S", "H", "1", "2", "3", "T", "M", "D", "?", "Q",
            ] {
                assert!(hint.contains(key), "{lang:?} 侧栏提示缺少 {key}");
            }
        }
        let zh = gui_key_hint(Language::Zh);
        assert!(zh.contains("保存") && zh.contains("悔棋") && zh.contains("提示"));
        assert!(zh.contains("手数") && zh.contains("死子") && zh.contains("空格"));
        let en = gui_key_hint(Language::En).to_lowercase();
        assert!(en.contains("save") && en.contains("undo") && en.contains("hint"));
        assert!(en.contains("move numbers") && en.contains("dead") && en.contains("space"));
    }

    #[test]
    fn review_help_lists_only_review_keys() {
        for lang in [Language::Zh, Language::En] {
            let lines = review_help_lines(lang);
            assert!(!lines.is_empty(), "{lang:?} 复盘帮助不能为空");
            let joined = lines.join("\n");
            for key in [
                "Q", "Enter", "O", "V", "E", "P", "S", "B", "T", "M", "C", "Delete", "U", "Space",
            ] {
                assert!(joined.contains(key), "{lang:?} 复盘帮助缺少 {key}");
            }
        }
    }

    #[test]
    fn gallery_loads_empty_directory_without_error() {
        let dir = TempDir::new("gallery-empty");
        let gallery = GalleryState::load_from(dir.path().to_path_buf());
        assert!(gallery.error.is_none());
        assert!(gallery.entries.is_empty());
        assert!(gallery.warnings.is_empty());
    }

    #[test]
    fn percent_and_error_labels_are_stable() {
        assert_eq!(percent_text(Some(0.636), Language::Zh), "63.6%");
        assert_eq!(percent_text(None, Language::Zh), "无");
        assert_eq!(percent_text(None, Language::En), "n/a");
        assert_eq!(error_label("self_atari", Language::Zh), "自打吃");
        assert_eq!(error_label("future_kind", Language::En), "future_kind");
        assert!(opponent_label("kyu_10k", Language::Zh).contains("10 级"));
        assert_eq!(
            opponent_label("kyu_10k", Language::En),
            "10 kyu",
            "名称已含等级时不再追加 (10k)"
        );
        assert!(!opponent_label("kyu_10k", Language::En).contains('级'));
        assert_eq!(
            opponent_label("custom-engine", Language::En),
            "custom-engine",
            "未知 id 退回原名"
        );
        assert!(name_mentions_rank("White 10 kyu", "10k"));
        assert!(name_mentions_rank("10 Kyu", "10k"), "应忽略大小写与空白");
        assert!(!name_mentions_rank("White 10 kyu", "1d"));
        assert!(
            !name_mentions_rank("10 级", "10k"),
            "中文单位与 id 记法不同，仍保留 (10k) 以便对照"
        );
        let catalog = BotCatalog::builtin();
        assert_eq!(
            profile_label(catalog.get("max").expect("内置 max 档位"), Language::En),
            "Maximum (Max)",
            "名称已含 (Max)，不再追加 (max)"
        );
        assert_eq!(
            profile_label(
                catalog.get("beginner_30k").expect("内置 30k 档位"),
                Language::En
            ),
            "Beginner 30 kyu",
            "名称已含 30 kyu，不再追加 (30k)"
        );
    }

    #[test]
    fn engine_prompt_uses_display_names_instead_of_ids() {
        let catalog = BotCatalog::builtin();
        let prompt = HealthPrompt {
            requested_id: String::from("max"),
            requested_backend: String::from("KataGo"),
            fallback_id: String::from("kyu_10k"),
        };
        let (en, fallback_en) = health_prompt_text(&catalog, &prompt, Language::En);
        assert_eq!(
            en,
            "Maximum (Max) (KataGo) needs an external engine, but none is available."
        );
        assert_eq!(fallback_en, "You can use pure-Rust 10 kyu");
        let (zh, fallback_zh) = health_prompt_text(&catalog, &prompt, Language::Zh);
        assert_eq!(zh, "最强（Max）（KataGo）需要外部引擎，但当前不可用。");
        assert_eq!(fallback_zh, "可改用纯 Rust 档位 10 级");
        assert!(!en.contains("max ("), "不应以内部 id 打头");
        assert!(!fallback_en.contains("kyu_10k"), "降级档位也应是展示名");
    }

    #[test]
    fn record_opponents_sort_by_games_then_id() {
        let mut profile = Profile::default();
        profile.opponents.insert(
            "kyu_10k".to_owned(),
            OpponentStats {
                games: 3,
                wins: 2,
                losses: 1,
                draws: 0,
            },
        );
        profile.opponents.insert(
            "dan_1d".to_owned(),
            OpponentStats {
                games: 9,
                wins: 4,
                losses: 5,
                draws: 0,
            },
        );
        profile.opponents.insert(
            "kyu_5k".to_owned(),
            OpponentStats {
                games: 3,
                wins: 1,
                losses: 2,
                draws: 0,
            },
        );
        let rows = record_opponent_rows(&profile);
        let order: Vec<&str> = rows.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            order,
            ["dan_1d", "kyu_10k", "kyu_5k"],
            "局数多的在前，同局数按 id 升序"
        );
    }

    #[test]
    fn record_win_rate_ignores_draws_and_empty_history() {
        assert_eq!(record_win_rate(0, 0), None);
        assert_eq!(record_win_rate(0, 3), Some(0.0));
        assert_eq!(record_win_rate(3, 1), Some(0.75));
    }

    #[test]
    fn record_counts_and_accuracy_are_formatted() {
        let l = Language::En.labels();
        assert_eq!(
            count_label(1, Language::En, l.record_draw_one, l.record_draws),
            "draw"
        );
        assert_eq!(
            count_label(2, Language::En, l.record_draw_one, l.record_draws),
            "draws"
        );
        let zh = Language::Zh.labels();
        assert_eq!(
            count_label(1, Language::Zh, zh.record_draw_one, zh.record_draws),
            "平"
        );
        assert_eq!(
            count_label(3, Language::Zh, zh.record_draw_one, zh.record_draws),
            "平"
        );
        assert_eq!(
            accuracy_text(Some(80.0), Language::En),
            "80.0%",
            "0–100 的准确率不得再乘 100"
        );
        assert_eq!(accuracy_text(None, Language::Zh), "无");
    }

    #[test]
    fn gallery_reload_keeps_directory_and_notice() {
        let dir = TempDir::new("gallery-reload");
        let mut gallery = GalleryState::load_from(dir.path().to_path_buf());
        gallery.notice = Some(String::from("deleted"));
        gallery.reload();
        assert_eq!(gallery.dir, dir.path(), "刷新不得把目录重置为默认值");
        assert_eq!(
            gallery.notice.as_deref(),
            Some("deleted"),
            "刷新不得清空删除提示"
        );
    }

    #[test]
    fn scene_copies_ownership_to_board_snapshot() {
        let mut view = LocalApp::new(config()).view();
        view.board.ownership = vec![0.5; 81];
        let scene = scene_from_view(&view);
        assert_eq!(scene.ownership.len(), 81);
        assert!(scene.ownership.iter().all(|value| *value == 0.5));
    }

    #[test]
    fn winrate_percent_rounds_and_clamps() {
        assert_eq!(winrate_percent(0.0), 0);
        assert_eq!(winrate_percent(0.5), 50);
        assert_eq!(winrate_percent(0.571), 57);
        assert_eq!(winrate_percent(0.999), 100);
        assert_eq!(winrate_percent(1.4), 100);
        assert_eq!(winrate_percent(-0.2), 0);
        assert_eq!(winrate_percent(f32::NAN), 50);
    }

    #[test]
    fn candidate_summary_uses_black_perspective() {
        let point = weiqi_core::Point::new(3, 15);
        assert_eq!(
            candidate_summary(1, point, 19, Some(0.57), Some(2.34), true),
            "1  D4  57%  +2.3"
        );
        let white = candidate_summary(2, point, 19, Some(0.43), Some(-2.34), false);
        assert!(white.contains("57%"), "{white}");
        assert!(white.contains("+2.3"), "{white}");
        assert_eq!(candidate_summary(3, point, 19, None, None, true), "3  D4");
        assert!(candidate_summary(3, point, 19, None, Some(-0.0), false).ends_with("+0.0"));
    }

    #[test]
    fn score_lead_text_marks_side_and_even() {
        let zh = Language::Zh.labels();
        let en = Language::En.labels();
        assert!(score_lead_text(2.44, zh).contains('黑'));
        assert!(score_lead_text(2.44, zh).contains("2.4"));
        assert!(score_lead_text(-1.34, en).contains("White"));
        assert!(score_lead_text(-1.34, en).contains("1.3"));
        assert_eq!(score_lead_text(0.01, en), en.winrate_even);
        assert_eq!(score_lead_text(f32::NAN, zh), zh.winrate_even);
    }
}
