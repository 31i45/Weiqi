//! 首启向导：首次运行时收集棋盘、对手、时间制与规则，写入 `settings.json`。
//!
//! 向导只负责产生选项并持久化；真正开局仍走 [`crate::run::local::run_local_command`]
//! 的既有解析路径。纯文本界面在进入 TUI 前运行，80×24 内可用；
//! `Esc` 在任何一步都表示「跳过，用默认直接开始」，不会阻塞首次对局。

use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use anyhow::{Context, Result};
use ratatui::crossterm::event::{self as term_event, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::text::Line;
use weiqi_bot::{Backend, BotCatalog, EngineAvailability, ProfileStatus};
use weiqi_client::app_core::Language;
use weiqi_client::i18n::{self, t};
use weiqi_client::local_settings::LocalSettings;
use weiqi_core::{Ruleset, TimeControl};

use crate::run::engine::load_store;

/// 向导可选的棋盘尺寸（合法本地尺寸中的奇数档）。
const BOARD_SIZES: [u8; 8] = [5, 7, 9, 11, 13, 15, 17, 19];
/// 默认选中 19 路。
const DEFAULT_BOARD_INDEX: usize = BOARD_SIZES.len() - 1;

/// 时间制预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimePreset {
    Unlimited,
    Absolute,
    Byoyomi,
    Fischer,
}

const TIME_PRESETS: [TimePreset; 4] = [
    TimePreset::Unlimited,
    TimePreset::Absolute,
    TimePreset::Byoyomi,
    TimePreset::Fischer,
];

impl TimePreset {
    fn control(self) -> TimeControl {
        match self {
            Self::Unlimited => TimeControl::unlimited(),
            Self::Absolute => TimeControl::absolute(Duration::from_secs(600)),
            Self::Byoyomi => {
                TimeControl::byoyomi(Duration::from_secs(600), Duration::from_secs(30), 3)
            }
            Self::Fischer => TimeControl::fischer(Duration::from_secs(300), Duration::from_secs(5)),
        }
    }

    fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Unlimited => t(lang, "不限时", "unlimited"),
            Self::Absolute => t(lang, "绝对限时 10 分钟", "absolute 10 min"),
            Self::Byoyomi => t(
                lang,
                "读秒 10 分钟 + 30 秒 × 3",
                "byoyomi 10 min + 30 s × 3",
            ),
            Self::Fischer => t(lang, "Fischer 5 分钟 + 5 秒/手", "Fischer 5 min + 5 s/move"),
        }
    }
}

/// 向导步骤。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Board,
    Opponent,
    Time,
    Rules,
    Confirm,
}

impl Step {
    const fn next(self) -> Self {
        match self {
            Self::Board => Self::Opponent,
            Self::Opponent => Self::Time,
            Self::Time => Self::Rules,
            Self::Rules | Self::Confirm => Self::Confirm,
        }
    }

    const fn number(self) -> usize {
        match self {
            Self::Board => 1,
            Self::Opponent => 2,
            Self::Time => 3,
            Self::Rules => 4,
            Self::Confirm => 5,
        }
    }
}

/// 一个可选对手；`id == None` 表示热座（双人同屏）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpponentChoice {
    pub(crate) id: Option<String>,
    pub(crate) label: String,
}

/// 向导确认后的选项；实际对局据此写入设置并继续解析。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WizardChoices {
    pub(crate) size: u8,
    pub(crate) komi: f32,
    pub(crate) ruleset: Ruleset,
    pub(crate) time_control: TimeControl,
    pub(crate) opponent: Option<String>,
    pub(crate) language: Language,
}

impl WizardChoices {
    /// 把选择合并进设置；时间制按实际参数写回。
    pub(crate) fn apply_to(&self, settings: &mut LocalSettings) {
        settings.board_size = self.size;
        settings.komi = self.komi;
        settings.ruleset = self.ruleset;
        settings.set_time_control(self.time_control);
        settings.language = self.language;
        settings.last_opponent = self.opponent.clone();
    }
}

/// 向导最终结果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WizardOutcome {
    Start(WizardChoices),
    Skip,
}

/// 向导按键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WizardKey {
    Up,
    Down,
    Enter,
    Cancel,
}

/// 纯状态机；渲染与终端读取在 [`run`] 中完成。
#[derive(Debug, Clone)]
pub(crate) struct Wizard {
    pub(crate) lang: Language,
    pub(crate) step: Step,
    board_index: usize,
    opponent_index: usize,
    time_index: usize,
    rules_index: usize,
    opponents: Vec<OpponentChoice>,
    pub(crate) outcome: Option<WizardOutcome>,
}

impl Wizard {
    /// 用给定对手列表创建向导；默认选中第一个 AI 档位，没有则热座。
    pub(crate) fn new(lang: Language, opponents: Vec<OpponentChoice>) -> Self {
        let opponent_index = usize::from(opponents.len() > 1);
        Self {
            lang,
            step: Step::Board,
            board_index: DEFAULT_BOARD_INDEX,
            opponent_index,
            time_index: 0,
            rules_index: 0,
            opponents,
            outcome: None,
        }
    }

    /// 处理一次按键；确认或取消后把结果写入 `outcome`。
    pub(crate) fn apply(&mut self, key: WizardKey) {
        if self.outcome.is_some() {
            return;
        }
        match key {
            WizardKey::Cancel => self.outcome = Some(WizardOutcome::Skip),
            WizardKey::Up => self.move_selection(-1),
            WizardKey::Down => self.move_selection(1),
            WizardKey::Enter => match self.step {
                Step::Confirm => {
                    self.outcome = Some(WizardOutcome::Start(self.choices()));
                }
                step => self.step = step.next(),
            },
        }
    }

    fn move_selection(&mut self, delta: i32) {
        let (index, len) = match self.step {
            Step::Board => (&mut self.board_index, BOARD_SIZES.len()),
            Step::Opponent => (&mut self.opponent_index, self.opponents.len().max(1)),
            Step::Time => (&mut self.time_index, TIME_PRESETS.len()),
            Step::Rules => (&mut self.rules_index, 2),
            Step::Confirm => return,
        };
        let len = len as i32;
        *index = (*index as i32 + delta).rem_euclid(len) as usize;
    }

    /// 当前选择；仅在确认步骤读取对手，避免空列表越界。
    pub(crate) fn choices(&self) -> WizardChoices {
        let size = BOARD_SIZES[self.board_index];
        let ruleset = if self.rules_index == 0 {
            Ruleset::Chinese
        } else {
            Ruleset::Japanese
        };
        WizardChoices {
            size,
            komi: default_komi(ruleset),
            ruleset,
            time_control: TIME_PRESETS[self.time_index].control(),
            opponent: self
                .opponents
                .get(self.opponent_index)
                .and_then(|choice| choice.id.clone()),
            language: self.lang,
        }
    }

    fn selected_opponent(&self) -> &str {
        self.opponents.get(self.opponent_index).map_or_else(
            || t(self.lang, "热座（双人同屏）", "hot seat (two players)"),
            |choice| choice.label.as_str(),
        )
    }
}

/// 按规则给出常用贴目。
const fn default_komi(ruleset: Ruleset) -> f32 {
    match ruleset {
        Ruleset::Chinese => 7.5,
        Ruleset::Japanese => 6.5,
    }
}

/// 终端是否可交互；非 TTY（管道/CI）时跳过向导，避免阻塞。
#[must_use]
pub(crate) fn can_interact() -> bool {
    io::stdin().is_terminal()
}

/// 运行首启向导；取消或不可交互时返回 `None`。
pub(crate) fn run(lang: Language) -> Result<Option<WizardChoices>> {
    if !can_interact() {
        return Ok(None);
    }
    let mut wizard = Wizard::new(lang, opponent_choices(lang, load_store().availability()));
    let _guard = RawModeGuard::enable()?;
    loop {
        draw(&wizard)?;
        if let Some(key) = read_key()? {
            wizard.apply(key);
        }
        match wizard.outcome.clone() {
            Some(WizardOutcome::Skip) => return Ok(None),
            Some(WizardOutcome::Start(choices)) => return Ok(Some(choices)),
            None => {}
        }
    }
}

/// 把向导选择写入 `settings.json`；失败只返回可读原因。
pub(crate) fn persist(choices: &WizardChoices) -> Result<(), String> {
    let mut settings = LocalSettings::load().settings;
    choices.apply_to(&mut settings);
    settings.save()
}

/// 内置档位中挑出适合首启展示的对手（热座 + 少量有代表性的档位）。
fn opponent_choices(lang: Language, availability: EngineAvailability) -> Vec<OpponentChoice> {
    let catalog = BotCatalog::builtin();
    let statuses = catalog.statuses(availability);
    let mut choices = vec![OpponentChoice {
        id: None,
        label: t(lang, "热座（双人同屏）", "hot seat (two players)").to_owned(),
    }];
    for id in [
        "novice_20k",
        "kyu_10k",
        "kyu_5k",
        "human_10k",
        "dan_1d",
        "max",
    ] {
        let Some(status) = statuses.iter().find(|status| status.id == id) else {
            continue;
        };
        choices.push(OpponentChoice {
            id: Some(status.id.clone()),
            label: opponent_line(lang, status),
        });
    }
    choices
}

/// 对手单行说明：`id · rank · backend · 可用/需引擎`。
fn opponent_line(lang: Language, status: &ProfileStatus) -> String {
    let available = if status.available {
        t(lang, "可用", "available")
    } else {
        unavailable_label(lang, &status.backend)
    };
    format!(
        "{} · {} · {} · {}",
        status.id,
        status.rank,
        backend_label(lang, &status.backend),
        available
    )
}

fn backend_label(lang: Language, backend: &Backend) -> &'static str {
    match backend {
        Backend::Heuristic { .. } => t(lang, "纯 Rust", "pure Rust"),
        Backend::KataGo { .. } => "KataGo",
        Backend::HumanSl { .. } => "Human SL",
    }
}

fn unavailable_label(lang: Language, backend: &Backend) -> &'static str {
    match backend {
        Backend::Heuristic { .. } => t(lang, "不可用", "unavailable"),
        Backend::KataGo { .. } => t(
            lang,
            "需配置引擎（weiqi engine setup）",
            "needs engine (weiqi engine setup)",
        ),
        Backend::HumanSl { .. } => t(lang, "需配置 Human SL 模型", "needs Human SL model"),
    }
}

/// 终端原始模式守卫；退出时恢复并清屏。
struct RawModeGuard;

impl RawModeGuard {
    fn enable() -> Result<Self> {
        enable_raw_mode().context("failed to enable raw mode for the setup wizard")?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = stdout.write_all(b"\x1b[2J\x1b[H");
        let _ = stdout.flush();
    }
}

/// 读取一次按键；非按键事件（如窗口缩放）返回 `None`。
fn read_key() -> Result<Option<WizardKey>> {
    match term_event::read()? {
        Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
            Ok(map_key(key.code, key.modifiers))
        }
        _ => Ok(None),
    }
}

fn map_key(code: KeyCode, modifiers: KeyModifiers) -> Option<WizardKey> {
    if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
        return Some(WizardKey::Cancel);
    }
    match code {
        KeyCode::Up | KeyCode::Char('k') => Some(WizardKey::Up),
        KeyCode::Down | KeyCode::Char('j') => Some(WizardKey::Down),
        KeyCode::Enter => Some(WizardKey::Enter),
        KeyCode::Esc | KeyCode::Char('q') => Some(WizardKey::Cancel),
        _ => None,
    }
}

/// 渲染当前步骤并回到屏幕左上角。
fn draw(wizard: &Wizard) -> Result<()> {
    let (columns, _) = ratatui::crossterm::terminal::size().unwrap_or((80, 24));
    let width = usize::from(columns.max(40));
    let lang = wizard.lang;
    let mut lines = Vec::new();
    lines.push(format!(
        "weiqi {} · {}/5",
        t(lang, "首次设置", "first-run setup"),
        wizard.step.number()
    ));
    lines.push(String::new());

    match wizard.step {
        Step::Board => {
            lines.push(
                t(
                    lang,
                    "棋盘尺寸  ↑/↓ 选择 · Enter 下一步 · Esc 跳过（用默认直接开始）",
                    "Board size  ↑/↓ select · Enter next · Esc skip (start with defaults)",
                )
                .to_owned(),
            );
            lines.push(String::new());
            for (index, size) in BOARD_SIZES.iter().enumerate() {
                let label = if lang == Language::Zh {
                    format!("{size} 路")
                } else {
                    format!("{size}×{size}")
                };
                push_option(&mut lines, index == wizard.board_index, &label, width);
            }
        }
        Step::Opponent => {
            lines.push(
                t(
                    lang,
                    "对手  ↑/↓ 选择 · Enter 下一步 · Esc 跳过（用默认直接开始）",
                    "Opponent  ↑/↓ select · Enter next · Esc skip (start with defaults)",
                )
                .to_owned(),
            );
            lines.push(String::new());
            for (index, choice) in wizard.opponents.iter().enumerate() {
                push_option(
                    &mut lines,
                    index == wizard.opponent_index,
                    &choice.label,
                    width,
                );
            }
        }
        Step::Time => {
            lines.push(
                t(
                    lang,
                    "时间制  ↑/↓ 选择 · Enter 下一步 · Esc 跳过（用默认直接开始）",
                    "Time control  ↑/↓ select · Enter next · Esc skip (start with defaults)",
                )
                .to_owned(),
            );
            lines.push(String::new());
            for (index, preset) in TIME_PRESETS.iter().enumerate() {
                push_option(
                    &mut lines,
                    index == wizard.time_index,
                    preset.label(lang),
                    width,
                );
            }
        }
        Step::Rules => {
            lines.push(
                t(
                    lang,
                    "计分规则  ↑/↓ 选择 · Enter 下一步 · Esc 跳过（用默认直接开始）",
                    "Scoring  ↑/↓ select · Enter next · Esc skip (start with defaults)",
                )
                .to_owned(),
            );
            lines.push(String::new());
            for (index, ruleset) in [Ruleset::Chinese, Ruleset::Japanese].iter().enumerate() {
                let label = format!(
                    "{} · {} {:.1}",
                    i18n::ruleset(lang, *ruleset),
                    t(lang, "贴目", "komi"),
                    default_komi(*ruleset)
                );
                push_option(&mut lines, index == wizard.rules_index, &label, width);
            }
        }
        Step::Confirm => {
            let choices = wizard.choices();
            lines.push(
                t(
                    lang,
                    "准备开始  Enter 开始对局 · Esc 跳过（用默认直接开始）",
                    "Ready  Enter start · Esc skip (start with defaults)",
                )
                .to_owned(),
            );
            lines.push(String::new());
            lines.push(format!(
                "{:<8} {}×{}",
                t(lang, "棋盘", "Board"),
                choices.size,
                choices.size
            ));
            lines.push(format!(
                "{:<8} {}",
                t(lang, "对手", "Opponent"),
                wizard.selected_opponent()
            ));
            lines.push(format!(
                "{:<8} {}",
                t(lang, "时间", "Time"),
                TIME_PRESETS[wizard.time_index].label(lang)
            ));
            lines.push(format!(
                "{:<8} {} · {} {:.1}",
                t(lang, "规则", "Rules"),
                i18n::ruleset(lang, choices.ruleset),
                t(lang, "贴目", "komi"),
                choices.komi
            ));
            lines.push(format!(
                "{:<8} {}",
                t(lang, "语言", "Language"),
                match lang {
                    Language::Zh => "中文",
                    Language::En => "English",
                }
            ));
        }
    }

    let mut out = String::from("\x1b[2J\x1b[H");
    for line in lines {
        out.push_str(&fit(&line, width));
        out.push_str("\r\n");
    }
    let mut stdout = io::stdout();
    stdout.write_all(out.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

/// 选中项用 `>` 与反显标记；取消反显后不参与宽度计算。
fn push_option(lines: &mut Vec<String>, selected: bool, text: &str, width: usize) {
    let prefix = if selected { "> " } else { "  " };
    let fitted = fit(&format!("{prefix}{text}"), width);
    if selected {
        lines.push(format!("\x1b[7m{fitted}\x1b[0m"));
    } else {
        lines.push(fitted);
    }
}

/// 按显示宽度截断（中文按双宽），避免窄终端换行破坏布局。
fn fit(text: &str, width: usize) -> String {
    let limit = width.saturating_sub(1);
    if Line::from(text).width() <= limit {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let char_width = Line::from(ch.to_string()).width();
        if used + char_width + 3 > limit {
            break;
        }
        out.push(ch);
        used += char_width;
    }
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opponents() -> Vec<OpponentChoice> {
        vec![
            OpponentChoice {
                id: None,
                label: String::from("hot seat"),
            },
            OpponentChoice {
                id: Some(String::from("novice_20k")),
                label: String::from("novice_20k · 20k · pure Rust · available"),
            },
        ]
    }

    fn wizard() -> Wizard {
        Wizard::new(Language::Zh, opponents())
    }

    #[test]
    fn defaults_to_19_and_ai_opponent() {
        let wizard = wizard();
        assert_eq!(wizard.step, Step::Board);
        let choices = wizard.choices();
        assert_eq!(choices.size, 19);
        assert!((choices.komi - 7.5).abs() < f32::EPSILON);
        assert_eq!(choices.ruleset, Ruleset::Chinese);
        assert_eq!(choices.time_control, TimeControl::unlimited());
        assert_eq!(choices.opponent.as_deref(), Some("novice_20k"));
        assert_eq!(choices.language, Language::Zh);
    }

    #[test]
    fn enter_walks_all_steps_and_starts() {
        let mut wizard = wizard();
        for expected in [Step::Opponent, Step::Time, Step::Rules, Step::Confirm] {
            wizard.apply(WizardKey::Enter);
            assert_eq!(wizard.step, expected);
        }
        wizard.apply(WizardKey::Enter);
        let Some(WizardOutcome::Start(choices)) = wizard.outcome else {
            panic!("expected start");
        };
        assert_eq!(choices.size, 19);
        assert_eq!(choices.opponent.as_deref(), Some("novice_20k"));
    }

    #[test]
    fn cancel_skips_at_every_step() {
        for step in [
            Step::Board,
            Step::Opponent,
            Step::Time,
            Step::Rules,
            Step::Confirm,
        ] {
            let mut wizard = wizard();
            while wizard.step != step {
                wizard.apply(WizardKey::Enter);
            }
            wizard.apply(WizardKey::Cancel);
            assert_eq!(wizard.outcome, Some(WizardOutcome::Skip));
            // 已结束后再按 Enter 不应改变结果。
            wizard.apply(WizardKey::Enter);
            assert_eq!(wizard.outcome, Some(WizardOutcome::Skip));
        }
    }

    #[test]
    fn selection_wraps_and_updates_choices() {
        let mut wizard = wizard();
        // 19 路按下键回到 5 路。
        wizard.apply(WizardKey::Down);
        assert_eq!(wizard.choices().size, 5);
        wizard.apply(WizardKey::Up);
        assert_eq!(wizard.choices().size, 19);

        // 对手从 AI 切到热座，再上移到 AI。
        wizard.apply(WizardKey::Enter);
        assert_eq!(wizard.step, Step::Opponent);
        wizard.apply(WizardKey::Down);
        assert_eq!(wizard.choices().opponent, None);
        wizard.apply(WizardKey::Up);
        assert_eq!(wizard.choices().opponent.as_deref(), Some("novice_20k"));
    }

    #[test]
    fn japanese_rules_and_byoyomi_flow_into_choices() {
        let mut wizard = wizard();
        wizard.apply(WizardKey::Enter); // 对手
        wizard.apply(WizardKey::Enter); // 时间
        wizard.apply(WizardKey::Down);
        wizard.apply(WizardKey::Down);
        assert_eq!(
            wizard.choices().time_control,
            TimeControl::byoyomi(Duration::from_secs(600), Duration::from_secs(30), 3)
        );
        wizard.apply(WizardKey::Enter); // 规则
        wizard.apply(WizardKey::Down);
        let choices = wizard.choices();
        assert_eq!(choices.ruleset, Ruleset::Japanese);
        assert!((choices.komi - 6.5).abs() < f32::EPSILON);
    }

    #[test]
    fn choices_apply_to_settings() {
        let mut wizard = wizard();
        wizard.apply(WizardKey::Down); // 5 路
        wizard.apply(WizardKey::Enter);
        wizard.apply(WizardKey::Down); // 热座
        wizard.apply(WizardKey::Enter);
        wizard.apply(WizardKey::Down); // 绝对限时
        wizard.apply(WizardKey::Enter);
        wizard.apply(WizardKey::Down); // 日本规则
        let choices = wizard.choices();

        let mut settings = LocalSettings::default();
        choices.apply_to(&mut settings);
        assert_eq!(settings.board_size, 5);
        assert!((settings.komi - 6.5).abs() < f32::EPSILON);
        assert_eq!(settings.ruleset, Ruleset::Japanese);
        assert_eq!(settings.time_system, weiqi_core::TimeSystem::Absolute);
        assert_eq!(settings.main_ms, 600_000);
        assert_eq!(settings.last_opponent, None);
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn unavailable_engine_is_marked() {
        let status = ProfileStatus {
            id: String::from("kyu_5k"),
            name: String::from("5 级"),
            name_en: String::from("5 kyu"),
            rank: weiqi_bot::Rank::Value(-5),
            backend: Backend::KataGo {
                visits: Some(50),
                time_ms: Some(1_000),
                playout_doubling: None,
            },
            budget: weiqi_engine::Budget::default(),
            available: false,
            degradation_reason: Some(String::from("KataGo 引擎不可用")),
            degradation_reason_en: Some(String::from("KataGo engine unavailable")),
        };
        let line = opponent_line(Language::Zh, &status);
        assert!(line.contains("KataGo"), "{line}");
        assert!(line.contains("需配置引擎"), "{line}");
    }

    #[test]
    fn fit_truncates_wide_text() {
        let text = "热座（双人同屏）与很长的说明文字";
        let fitted = fit(text, 12);
        assert!(Line::from(fitted.as_str()).width() <= 12);
        assert!(fitted.ends_with("..."));
        assert_eq!(fit("short", 20), "short");
    }

    #[test]
    fn maps_wizard_keys() {
        assert_eq!(
            map_key(KeyCode::Up, KeyModifiers::NONE),
            Some(WizardKey::Up)
        );
        assert_eq!(
            map_key(KeyCode::Char('j'), KeyModifiers::NONE),
            Some(WizardKey::Down)
        );
        assert_eq!(
            map_key(KeyCode::Enter, KeyModifiers::NONE),
            Some(WizardKey::Enter)
        );
        assert_eq!(
            map_key(KeyCode::Esc, KeyModifiers::NONE),
            Some(WizardKey::Cancel)
        );
        assert_eq!(
            map_key(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(WizardKey::Cancel)
        );
        assert_eq!(map_key(KeyCode::Char('x'), KeyModifiers::NONE), None);
    }
}
