//! 本地设置：`settings.json` 的读写与恢复。
//!
//! 持久化本地对局最近使用的规则、时间制、棋盘、语言、主题与引擎等设置，
//! 不涉及账号、遥测或网络。写入采用同目录临时文件 + 重命名；非法 JSON 会先
//! 备份为 `.bak`，再以默认值继续，避免阻止启动。字段非法（如超出 5–19 的
//! 棋盘、未知规则/主题）时按字段回退默认值并给出警告。
//!
//! v1 文件缺少规则/时间/语言/主题等字段时按默认值迁移为 v2；旧版 9/13/19
//! 尺寸保持不变，同时接受 5–19 的本地尺寸。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use weiqi_core::{Color, Ruleset, TimeControl, TimeSystem};

use crate::app_core::{Language, Theme};

/// 设置文件格式版本。
pub const SETTINGS_VERSION: u32 = 2;
/// 设置文件名。
pub const SETTINGS_FILE: &str = "settings.json";
/// 覆盖配置目录的环境变量（与 `engines.json` 一致）。
pub const CONFIG_DIR_ENV: &str = "WEIQI_CONFIG_DIR";
/// 默认棋盘尺寸。
pub const DEFAULT_BOARD_SIZE: u8 = 19;
/// 本地允许的最小棋盘尺寸。
pub const MIN_BOARD_SIZE: u8 = 5;
/// 本地允许的最大棋盘尺寸。
pub const MAX_BOARD_SIZE: u8 = 19;
/// 默认贴目。
pub const DEFAULT_KOMI: f32 = 7.5;
/// 允许的最小贴目。
pub const MIN_KOMI: f32 = -100.0;
/// 允许的最大贴目。
pub const MAX_KOMI: f32 = 100.0;
/// 默认是否显示棋盘坐标。
pub const DEFAULT_SHOW_COORDINATES: bool = true;
/// 默认是否播放落子音效。
pub const DEFAULT_SOUND: bool = true;
/// 默认是否在对局中显示实时胜率。
pub const DEFAULT_SHOW_WINRATE: bool = false;
/// 默认复盘分析强度（秒）。
pub const DEFAULT_REVIEW_SECONDS: u32 = 3;
/// 可选的复盘分析强度（秒）：快、标准、深。
pub const REVIEW_SECONDS_CHOICES: [u32; 3] = [1, 3, 8];
/// 默认复盘自动播放速度（百分比）。
pub const DEFAULT_REVIEW_SPEED: u32 = 100;
/// 可选的复盘自动播放速度（百分比）：慢、常速、快。
pub const REVIEW_SPEED_CHOICES: [u32; 3] = [50, 100, 200];
/// 默认执子颜色。
pub const DEFAULT_HUMAN_COLOR: Color = Color::Black;
/// 允许的最大让子数。
pub const MAX_HANDICAP: u8 = 9;
/// 默认窗口逻辑宽度。
pub const DEFAULT_WINDOW_WIDTH: f32 = 1100.0;
/// 默认窗口逻辑高度。
pub const DEFAULT_WINDOW_HEIGHT: f32 = 820.0;
/// 允许的最小窗口宽度（与 GUI 的最小内尺寸一致）。
pub const MIN_WINDOW_WIDTH: f32 = 800.0;
/// 允许的最小窗口高度（与 GUI 的最小内尺寸一致）。
pub const MIN_WINDOW_HEIGHT: f32 = 600.0;
/// 允许的最大窗口宽度；只用于拦截明显异常的手写值。
pub const MAX_WINDOW_WIDTH: f32 = 10_000.0;
/// 允许的最大窗口高度；只用于拦截明显异常的手写值。
pub const MAX_WINDOW_HEIGHT: f32 = 10_000.0;
/// 默认主题。
pub const DEFAULT_THEME: &str = "default";
/// 高对比主题。
pub const HIGH_CONTRAST_THEME: &str = "high-contrast";
/// 无色主题。
pub const NO_COLOR_THEME: &str = "no-color";
/// 允许的主题。
pub const THEMES: [&str; 3] = [DEFAULT_THEME, HIGH_CONTRAST_THEME, NO_COLOR_THEME];

/// `settings.json` 顶层结构：本地对局最近使用的设置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawLocalSettings")]
pub struct LocalSettings {
    /// 文件格式版本。
    pub version: u32,
    /// 最近使用的对手档位 id；热座对局不会覆盖。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_opponent: Option<String>,
    /// 最近使用的棋盘尺寸（5–19）。
    #[serde(default = "default_board_size")]
    pub board_size: u8,
    /// 最近使用的贴目。
    #[serde(default = "default_komi")]
    pub komi: f32,
    /// 是否在棋盘四周显示坐标；旧文件缺少该字段时默认开启。
    #[serde(default = "default_show_coordinates")]
    pub show_coordinates: bool,
    /// 是否播放落子音效；旧文件缺少该字段时默认开启。
    #[serde(default = "default_sound")]
    pub sound: bool,
    /// 是否在对局中显示实时胜率；旧文件缺少该字段时默认关闭。
    #[serde(default = "default_show_winrate")]
    pub show_winrate: bool,
    /// 复盘分析强度（秒）；只提供快/标准/深三档，旧文件缺少该字段时用标准。
    #[serde(default = "default_review_seconds")]
    pub review_seconds: u32,
    /// 复盘自动播放速度（百分比）；只提供慢/常速/快三档。
    #[serde(default = "default_review_speed")]
    pub review_speed: u32,
    /// 人类执子颜色（`black`/`white`）；旧文件缺少该字段时默认执黑。
    #[serde(serialize_with = "color_serde::serialize")]
    pub human_color: Color,
    /// 最近使用的规则（序列化为 `chinese`/`japanese`）。
    #[serde(serialize_with = "ruleset_serde::serialize")]
    pub ruleset: Ruleset,
    /// 最近使用的时间制。
    #[serde(serialize_with = "time_system_serde::serialize")]
    pub time_system: TimeSystem,
    /// 主时限（毫秒）；0 表示不限时。
    #[serde(default)]
    pub main_ms: u64,
    /// 读秒周期 / 加拿大制周期（毫秒）。
    #[serde(default)]
    pub byoyomi_ms: u64,
    /// 读秒次数（仅读秒制）。
    #[serde(default)]
    pub periods: u32,
    /// Fischer 每手加秒（毫秒）。
    #[serde(default)]
    pub increment_ms: u64,
    /// 加拿大制每周期手数。
    #[serde(default)]
    pub canadian_stones: u32,
    /// 最近使用的让子数（0 表示分先）。
    #[serde(default)]
    pub handicap: u8,
    /// 界面语言（`zh`/`en`）。
    #[serde(default)]
    pub language: Language,
    /// 主题：`default` / `high-contrast` / `no-color`。
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 最近成功使用的引擎记录名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_engine: Option<String>,
    /// GUI 上次关闭时的窗口逻辑宽度；`None` 表示使用默认尺寸。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gui_window_width: Option<f32>,
    /// GUI 上次关闭时的窗口逻辑高度；`None` 表示使用默认尺寸。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gui_window_height: Option<f32>,
}

/// 反序列化影子结构：把可能出现在旧文件/手写文件里的自由字符串先归一化，
/// 再转换到强类型字段，保证未知值按字段回退而不是整份文件失效。
#[derive(Debug, Deserialize)]
struct RawLocalSettings {
    #[serde(default)]
    last_opponent: Option<String>,
    #[serde(default = "default_board_size")]
    board_size: u8,
    #[serde(default = "default_komi")]
    komi: f32,
    #[serde(default = "default_show_coordinates")]
    show_coordinates: bool,
    #[serde(default = "default_sound")]
    sound: bool,
    #[serde(default = "default_show_winrate")]
    show_winrate: bool,
    #[serde(default = "default_review_seconds")]
    review_seconds: u32,
    #[serde(default = "default_review_speed")]
    review_speed: u32,
    #[serde(default = "default_human_color_key")]
    human_color: String,
    #[serde(default)]
    ruleset: String,
    #[serde(default)]
    time_system: String,
    #[serde(default)]
    main_ms: u64,
    #[serde(default)]
    byoyomi_ms: u64,
    #[serde(default)]
    periods: u32,
    #[serde(default)]
    increment_ms: u64,
    #[serde(default)]
    canadian_stones: u32,
    #[serde(default)]
    handicap: u8,
    #[serde(default)]
    language: Language,
    #[serde(default = "default_theme")]
    theme: String,
    #[serde(default)]
    last_engine: Option<String>,
    #[serde(default)]
    gui_window_width: Option<f32>,
    #[serde(default)]
    gui_window_height: Option<f32>,
}

impl From<RawLocalSettings> for LocalSettings {
    fn from(raw: RawLocalSettings) -> Self {
        Self {
            version: SETTINGS_VERSION,
            last_opponent: raw.last_opponent,
            board_size: raw.board_size,
            komi: raw.komi,
            show_coordinates: raw.show_coordinates,
            sound: raw.sound,
            show_winrate: raw.show_winrate,
            review_seconds: raw.review_seconds,
            review_speed: raw.review_speed,
            human_color: color_from_key(&raw.human_color).unwrap_or(DEFAULT_HUMAN_COLOR),
            ruleset: ruleset_from_key(&raw.ruleset).unwrap_or_default(),
            time_system: time_system_from_key(&raw.time_system).unwrap_or_default(),
            main_ms: raw.main_ms,
            byoyomi_ms: raw.byoyomi_ms,
            periods: raw.periods,
            increment_ms: raw.increment_ms,
            canadian_stones: raw.canadian_stones,
            handicap: raw.handicap,
            language: raw.language,
            theme: raw.theme,
            last_engine: raw.last_engine,
            gui_window_width: raw.gui_window_width,
            gui_window_height: raw.gui_window_height,
        }
    }
}

impl Default for LocalSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            last_opponent: None,
            board_size: DEFAULT_BOARD_SIZE,
            komi: DEFAULT_KOMI,
            show_coordinates: DEFAULT_SHOW_COORDINATES,
            sound: DEFAULT_SOUND,
            show_winrate: DEFAULT_SHOW_WINRATE,
            review_seconds: DEFAULT_REVIEW_SECONDS,
            review_speed: DEFAULT_REVIEW_SPEED,
            human_color: DEFAULT_HUMAN_COLOR,
            ruleset: Ruleset::default(),
            time_system: TimeSystem::default(),
            main_ms: 0,
            byoyomi_ms: 0,
            periods: 0,
            increment_ms: 0,
            canadian_stones: 0,
            handicap: 0,
            language: Language::default(),
            theme: String::from(DEFAULT_THEME),
            last_engine: None,
            gui_window_width: None,
            gui_window_height: None,
        }
    }
}

/// 读取结果：设置与可选的恢复警告。
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsLoad {
    /// 解析出的设置；缺失或损坏时为默认值。
    pub settings: LocalSettings,
    /// 需要向用户展示的警告（目录不可用、文件损坏、字段回退等）。
    pub warning: Option<String>,
}

impl LocalSettings {
    /// 默认配置文件路径：`$WEIQI_CONFIG_DIR/settings.json`，否则平台配置目录。
    ///
    /// # Errors
    ///
    /// 平台没有约定配置目录时返回可读错误。
    pub fn default_path() -> Result<PathBuf, String> {
        if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV) {
            if !dir.is_empty() {
                return Ok(settings_file(Path::new(&dir)));
            }
        }
        weiqi_identity::config_dir()
            .map(|dir| settings_file(&dir))
            .map_err(|err| err.to_string())
    }

    /// 从默认路径读取；缺失返回默认设置。
    #[must_use]
    pub fn load() -> SettingsLoad {
        match Self::default_path() {
            Ok(path) => Self::load_from(&path),
            Err(err) => SettingsLoad {
                settings: Self::default(),
                warning: Some(format!("cannot resolve local settings directory: {err}")),
            },
        }
    }

    /// 从指定路径读取；非法 JSON（语法错误）备份为 `.bak` 后返回默认设置。
    ///
    /// 合法 JSON 按字段容错解析：单字段类型错误只回退该字段；越界的棋盘/
    /// 贴目/让子、未知规则/时间制/语言/主题也按字段回退默认值并给出警告；
    /// v1 文件迁移为 v2。
    #[must_use]
    pub fn load_from(path: &Path) -> SettingsLoad {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return SettingsLoad {
                    settings: Self::default(),
                    warning: None,
                };
            }
            Err(err) => {
                return SettingsLoad {
                    settings: Self::default(),
                    warning: Some(format!("failed to read {}: {err}", path.display())),
                };
            }
        };
        let value = match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => value,
            Err(err) => {
                let backup = backup_path(path);
                let warning = match std::fs::rename(path, &backup) {
                    Ok(()) => format!(
                        "invalid local settings {}, backed up to {}: {err}",
                        path.display(),
                        backup.display()
                    ),
                    Err(rename_err) => format!(
                        "invalid local settings {}: {err}; failed to back up: {rename_err}",
                        path.display()
                    ),
                };
                return SettingsLoad {
                    settings: Self::default(),
                    warning: Some(warning),
                };
            }
        };

        let (mut settings, mut notes) = from_tolerant_value(&value);
        notes.extend(sanitize(&mut settings));
        // 规则/时间制/语言/主题在解析时已被归一化；仍记录一次提示，
        // 让用户知道手写设置被纠正。
        notes.extend(raw_field_notes(&bytes));
        notes.sort();
        notes.dedup();
        SettingsLoad {
            settings,
            warning: if notes.is_empty() {
                None
            } else {
                Some(format!(
                    "invalid local settings {}: {}",
                    path.display(),
                    notes.join("; ")
                ))
            },
        }
    }

    /// 校验后写入默认路径。
    ///
    /// # Errors
    ///
    /// 设置非法或写入失败时返回可读错误。
    pub fn save(&self) -> Result<(), String> {
        let path = Self::default_path()?;
        self.save_to(&path)
    }

    /// 校验后用临时文件 + 重命名原子写入指定路径。
    ///
    /// # Errors
    ///
    /// 设置非法、目录不可创建或写入失败时返回可读错误。
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let data = serde_json::to_vec_pretty(self).map_err(|err| err.to_string())?;
        let dir = path
            .parent()
            .ok_or_else(|| format!("invalid local settings path '{}'", path.display()))?;
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("failed to create {}: {err}", dir.display()))?;
        let tmp = dir.join(format!(".{SETTINGS_FILE}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, &data)
            .map_err(|err| format!("failed to write {}: {err}", tmp.display()))?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("failed to write {}: {err}", path.display()));
        }
        Ok(())
    }

    /// 校验棋盘、贴目、让子、规则、时间制、主题与语言。
    ///
    /// # Errors
    ///
    /// 任一字段越界或不自洽时返回可读原因。
    pub fn validate(&self) -> Result<(), String> {
        if !valid_board_size(self.board_size) {
            return Err(format!(
                "board size must be within {MIN_BOARD_SIZE}..={MAX_BOARD_SIZE}, got {}",
                self.board_size
            ));
        }
        if !valid_komi(self.komi) {
            return Err(format!(
                "komi must be finite and within {MIN_KOMI}..={MAX_KOMI}, got {}",
                self.komi
            ));
        }
        if self.handicap > MAX_HANDICAP {
            return Err(format!(
                "handicap must be within 0..={MAX_HANDICAP}, got {}",
                self.handicap
            ));
        }
        if !valid_theme(&self.theme) {
            return Err(format!(
                "theme must be one of {}, got '{}'",
                THEMES.join("/"),
                self.theme
            ));
        }
        if !REVIEW_SECONDS_CHOICES.contains(&self.review_seconds) {
            return Err(format!(
                "review analysis must be one of {REVIEW_SECONDS_CHOICES:?} seconds, got {}",
                self.review_seconds
            ));
        }
        if !REVIEW_SPEED_CHOICES.contains(&self.review_speed) {
            return Err(format!(
                "review speed must be one of {REVIEW_SPEED_CHOICES:?} percent, got {}",
                self.review_speed
            ));
        }
        if (self.gui_window_width.is_some() || self.gui_window_height.is_some())
            && self.window_size().is_none()
        {
            return Err(String::from(
                "gui window size needs both finite width/height within allowed range",
            ));
        }
        self.time_error()
    }

    /// GUI 上次保存的窗口逻辑尺寸；缺失或非法时返回 `None`（使用默认尺寸）。
    #[must_use]
    pub fn window_size(&self) -> Option<(f32, f32)> {
        let (width, height) = (self.gui_window_width?, self.gui_window_height?);
        if window_dimension_valid(width, MIN_WINDOW_WIDTH, MAX_WINDOW_WIDTH)
            && window_dimension_valid(height, MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT)
        {
            Some((width, height))
        } else {
            None
        }
    }

    /// 记录 GUI 窗口逻辑尺寸：取整并钳制到允许范围；非有限数则清除。
    pub fn set_window_size(&mut self, width: f32, height: f32) {
        if !width.is_finite() || !height.is_finite() {
            self.gui_window_width = None;
            self.gui_window_height = None;
            return;
        }
        self.gui_window_width = Some(width.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_WIDTH).round());
        self.gui_window_height = Some(height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT).round());
    }

    /// 由设置构造时间制；非法组合已被 [`Self::validate`] 拦截。
    #[must_use]
    pub fn time_control(&self) -> TimeControl {
        let main = Duration::from_millis(self.main_ms);
        match self.time_system {
            TimeSystem::None => TimeControl::unlimited(),
            TimeSystem::Absolute => TimeControl::absolute(main),
            TimeSystem::Byoyomi => {
                TimeControl::byoyomi(main, Duration::from_millis(self.byoyomi_ms), self.periods)
            }
            TimeSystem::Fischer => {
                TimeControl::fischer(main, Duration::from_millis(self.increment_ms))
            }
            TimeSystem::Canadian => TimeControl::canadian(
                main,
                Duration::from_millis(self.byoyomi_ms),
                self.canadian_stones,
            ),
        }
    }

    /// 用实际生效的时间制覆盖设置中的时间字段。
    pub fn set_time_control(&mut self, control: TimeControl) {
        let control = control.normalized();
        self.clear_time();
        self.time_system = control.system;
        self.main_ms = millis(control.main);
        match control.system {
            TimeSystem::None | TimeSystem::Absolute => {}
            TimeSystem::Byoyomi => {
                self.byoyomi_ms = millis(control.byoyomi);
                self.periods = control.periods;
            }
            TimeSystem::Fischer => {
                self.increment_ms = millis(control.byoyomi);
            }
            TimeSystem::Canadian => {
                self.byoyomi_ms = millis(control.byoyomi);
                self.canadian_stones = control.periods;
            }
        }
    }

    /// 主时限为零时清空全部时间字段；未显式指定时间制时按已有字段推断。
    pub fn normalize_time(&mut self) {
        if self.main_ms == 0 {
            self.clear_time();
            return;
        }
        if self.time_system != TimeSystem::None {
            return;
        }
        self.time_system = if self.increment_ms > 0 {
            TimeSystem::Fischer
        } else if self.byoyomi_ms > 0 {
            if self.canadian_stones > 0 && self.periods == 0 {
                TimeSystem::Canadian
            } else {
                TimeSystem::Byoyomi
            }
        } else {
            TimeSystem::Absolute
        };
    }

    /// 清空时间字段并回到不限时。
    pub fn clear_time(&mut self) {
        self.time_system = TimeSystem::None;
        self.main_ms = 0;
        self.byoyomi_ms = 0;
        self.periods = 0;
        self.increment_ms = 0;
        self.canadian_stones = 0;
    }

    /// 主题枚举；未知值回退默认。
    #[must_use]
    pub fn theme(&self) -> Theme {
        Theme::from_key(&self.theme).unwrap_or_default()
    }

    /// 时间字段是否与时间制自洽。
    fn time_error(&self) -> Result<(), String> {
        let zero = self.main_ms == 0
            && self.byoyomi_ms == 0
            && self.periods == 0
            && self.increment_ms == 0
            && self.canadian_stones == 0;
        match self.time_system {
            TimeSystem::None => {
                if zero {
                    Ok(())
                } else {
                    Err(String::from(
                        "unlimited time must not carry main/byoyomi/increment values",
                    ))
                }
            }
            TimeSystem::Absolute => {
                if self.main_ms > 0
                    && self.byoyomi_ms == 0
                    && self.periods == 0
                    && self.increment_ms == 0
                    && self.canadian_stones == 0
                {
                    Ok(())
                } else {
                    Err(String::from(
                        "absolute time requires main > 0 and no byoyomi/increment",
                    ))
                }
            }
            TimeSystem::Byoyomi => {
                if self.main_ms > 0
                    && self.byoyomi_ms > 0
                    && self.periods > 0
                    && self.increment_ms == 0
                    && self.canadian_stones == 0
                {
                    Ok(())
                } else {
                    Err(String::from(
                        "byoyomi requires main/byoyomi/periods > 0 and no increment",
                    ))
                }
            }
            TimeSystem::Fischer => {
                if self.main_ms > 0
                    && self.increment_ms > 0
                    && self.byoyomi_ms == 0
                    && self.periods == 0
                    && self.canadian_stones == 0
                {
                    Ok(())
                } else {
                    Err(String::from(
                        "fischer requires main/increment > 0 and no byoyomi",
                    ))
                }
            }
            TimeSystem::Canadian => {
                if self.main_ms > 0
                    && self.byoyomi_ms > 0
                    && self.canadian_stones > 0
                    && self.periods == 0
                    && self.increment_ms == 0
                {
                    Ok(())
                } else {
                    Err(String::from(
                        "canadian requires main/byoyomi/canadian stones > 0",
                    ))
                }
            }
        }
    }
}

/// 按字段容错解析合法 JSON：单个字段类型错误只回退该字段，并记录说明。
///
/// 缺失字段按默认值处理且不产生警告（与旧文件迁移一致）；类型错误或非对象
/// 顶层结构只影响对应字段，不会导致整份设置失效。
fn from_tolerant_value(value: &Value) -> (LocalSettings, Vec<String>) {
    let Some(object) = value.as_object() else {
        return (
            LocalSettings::default(),
            vec![String::from("expected a JSON object; using defaults")],
        );
    };

    let mut notes = Vec::new();
    let ruleset = string_field(object, "ruleset", &mut notes)
        .as_deref()
        .and_then(ruleset_from_key)
        .unwrap_or_default();
    let time_system = string_field(object, "time_system", &mut notes)
        .as_deref()
        .and_then(time_system_from_key)
        .unwrap_or_default();
    let language = string_field(object, "language", &mut notes)
        .as_deref()
        .and_then(Language::from_key)
        .unwrap_or_default();
    let theme = string_field(object, "theme", &mut notes).unwrap_or_else(default_theme);
    let human_color = string_field(object, "human_color", &mut notes)
        .as_deref()
        .and_then(color_from_key)
        .unwrap_or(DEFAULT_HUMAN_COLOR);

    let settings = LocalSettings {
        version: SETTINGS_VERSION,
        last_opponent: tolerant_field(object, "last_opponent", None, &mut notes),
        board_size: tolerant_field(object, "board_size", DEFAULT_BOARD_SIZE, &mut notes),
        komi: tolerant_field(object, "komi", DEFAULT_KOMI, &mut notes),
        show_coordinates: tolerant_field(
            object,
            "show_coordinates",
            DEFAULT_SHOW_COORDINATES,
            &mut notes,
        ),
        sound: tolerant_field(object, "sound", DEFAULT_SOUND, &mut notes),
        show_winrate: tolerant_field(object, "show_winrate", DEFAULT_SHOW_WINRATE, &mut notes),
        review_seconds: tolerant_field(
            object,
            "review_seconds",
            DEFAULT_REVIEW_SECONDS,
            &mut notes,
        ),
        review_speed: tolerant_field(object, "review_speed", DEFAULT_REVIEW_SPEED, &mut notes),
        human_color,
        ruleset,
        time_system,
        main_ms: tolerant_field(object, "main_ms", 0, &mut notes),
        byoyomi_ms: tolerant_field(object, "byoyomi_ms", 0, &mut notes),
        periods: tolerant_field(object, "periods", 0, &mut notes),
        increment_ms: tolerant_field(object, "increment_ms", 0, &mut notes),
        canadian_stones: tolerant_field(object, "canadian_stones", 0, &mut notes),
        handicap: tolerant_field(object, "handicap", 0, &mut notes),
        language,
        theme,
        last_engine: tolerant_field(object, "last_engine", None, &mut notes),
        gui_window_width: tolerant_field(object, "gui_window_width", None, &mut notes),
        gui_window_height: tolerant_field(object, "gui_window_height", None, &mut notes),
    };
    (settings, notes)
}

/// 取强类型字段；缺失用默认值，类型不匹配回退默认并记录说明。
fn tolerant_field<T: serde::de::DeserializeOwned>(
    object: &Map<String, Value>,
    field: &str,
    default: T,
    notes: &mut Vec<String>,
) -> T {
    match object.get(field) {
        Some(value) => match serde_json::from_value::<T>(value.clone()) {
            Ok(parsed) => parsed,
            Err(_) => {
                notes.push(format!("invalid {field}; using default"));
                default
            }
        },
        None => default,
    }
}

/// 取字符串字段；缺失返回 `None`，类型不匹配回退 `None` 并记录说明。
fn string_field(
    object: &Map<String, Value>,
    field: &str,
    notes: &mut Vec<String>,
) -> Option<String> {
    match object.get(field) {
        Some(Value::String(raw)) => Some(raw.clone()),
        Some(_) => {
            notes.push(format!("invalid {field}; using default"));
            None
        }
        None => None,
    }
}

/// 按字段回退非法值，返回需要展示的说明。
fn sanitize(settings: &mut LocalSettings) -> Vec<String> {
    let mut notes = Vec::new();
    if !valid_board_size(settings.board_size) {
        notes.push(format!(
            "board size {} is outside {MIN_BOARD_SIZE}..={MAX_BOARD_SIZE}; using {DEFAULT_BOARD_SIZE}",
            settings.board_size
        ));
        settings.board_size = DEFAULT_BOARD_SIZE;
    }
    if !valid_komi(settings.komi) {
        notes.push(format!(
            "komi {} is not finite within {MIN_KOMI}..={MAX_KOMI}; using {DEFAULT_KOMI}",
            settings.komi
        ));
        settings.komi = DEFAULT_KOMI;
    }
    if settings.handicap > MAX_HANDICAP {
        notes.push(format!(
            "handicap {} is outside 0..={MAX_HANDICAP}; using 0",
            settings.handicap
        ));
        settings.handicap = 0;
    }
    if !valid_theme(&settings.theme) {
        notes.push(format!(
            "theme '{}' is not one of {}; using '{DEFAULT_THEME}'",
            settings.theme,
            THEMES.join("/")
        ));
        settings.theme = String::from(DEFAULT_THEME);
    }
    notes.extend(sanitize_window_size(settings));
    notes.extend(sanitize_review_seconds(settings));
    notes.extend(sanitize_review_speed(settings));
    settings.normalize_time();
    if let Err(reason) = settings.time_error() {
        notes.push(format!("invalid time settings ({reason}); using unlimited"));
        settings.clear_time();
    }
    settings.version = SETTINGS_VERSION;
    notes
}

/// 从原始 JSON 文本提取被归一化的字段提示。
///
/// 反序列化影子结构会把未知值静默映射为默认值，这里补一次提示；解析失败时
/// 返回空列表（调用方已按损坏文件处理）。
fn raw_field_notes(bytes: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return Vec::new();
    };
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    match object.get("ruleset").and_then(Value::as_str) {
        Some(raw) if ruleset_from_key(raw).is_none() => notes.push(format!(
            "ruleset '{raw}' is not chinese/japanese; using 'chinese'"
        )),
        Some(_) | None => {}
    }
    match object.get("time_system").and_then(Value::as_str) {
        Some(raw) if time_system_from_key(raw).is_none() => {
            notes.push(format!("time system '{raw}' is unknown; using 'none'"))
        }
        Some(_) | None => {}
    }
    match object.get("language").and_then(Value::as_str) {
        Some(raw) if Language::from_key(raw).is_none() => {
            notes.push(format!("language '{raw}' is not zh/en; using 'zh'"));
        }
        Some(_) | None => {}
    }
    match object.get("theme").and_then(Value::as_str) {
        Some(raw) if !valid_theme(raw) => notes.push(format!(
            "theme '{raw}' is not one of {}; using '{DEFAULT_THEME}'",
            THEMES.join("/")
        )),
        Some(_) | None => {}
    }
    match object.get("human_color").and_then(Value::as_str) {
        Some(raw) if color_from_key(raw).is_none() => notes.push(format!(
            "human color '{raw}' is not black/white; using 'black'"
        )),
        Some(_) | None => {}
    }
    notes
}

fn valid_board_size(size: u8) -> bool {
    (MIN_BOARD_SIZE..=MAX_BOARD_SIZE).contains(&size)
}

/// 窗口尺寸只作为启动提示：两个字段齐全且为有限数时才保留；
/// 越界值钳制到允许范围（并取整），缺失或非有限数整体丢弃。
fn sanitize_window_size(settings: &mut LocalSettings) -> Vec<String> {
    let mut notes = Vec::new();
    let (width, height) = match (settings.gui_window_width, settings.gui_window_height) {
        (None, None) => return notes,
        (Some(width), Some(height)) => (width, height),
        _ => {
            notes.push(String::from(
                "gui window size needs both width and height; using default window size",
            ));
            settings.gui_window_width = None;
            settings.gui_window_height = None;
            return notes;
        }
    };
    if !width.is_finite() || !height.is_finite() {
        notes.push(String::from(
            "gui window size is not finite; using default window size",
        ));
        settings.gui_window_width = None;
        settings.gui_window_height = None;
        return notes;
    }
    let clamped = (
        width.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_WIDTH).round(),
        height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT).round(),
    );
    if clamped != (width, height) {
        notes.push(format!(
            "gui window size {width}x{height} is outside {MIN_WINDOW_WIDTH}x{MIN_WINDOW_HEIGHT}..={MAX_WINDOW_WIDTH}x{MAX_WINDOW_HEIGHT}; clamped to {}x{}",
            clamped.0, clamped.1
        ));
    }
    settings.gui_window_width = Some(clamped.0);
    settings.gui_window_height = Some(clamped.1);
    notes
}

fn valid_komi(komi: f32) -> bool {
    komi.is_finite() && (MIN_KOMI..=MAX_KOMI).contains(&komi)
}

/// 复盘分析强度只提供三档；手写/旧值吸附到最近的档位，避免设置页出现空选。
fn sanitize_review_seconds(settings: &mut LocalSettings) -> Vec<String> {
    let Some(nearest) = snap_to_choices(
        settings.review_seconds,
        &REVIEW_SECONDS_CHOICES,
        DEFAULT_REVIEW_SECONDS,
    ) else {
        return Vec::new();
    };
    let requested = settings.review_seconds;
    settings.review_seconds = nearest;
    vec![format!(
        "review analysis {requested}s is not one of {REVIEW_SECONDS_CHOICES:?}; using {nearest}s"
    )]
}

/// 复盘自动播放速度同样只提供三档；非法值吸附到最近档位。
fn sanitize_review_speed(settings: &mut LocalSettings) -> Vec<String> {
    let Some(nearest) = snap_to_choices(
        settings.review_speed,
        &REVIEW_SPEED_CHOICES,
        DEFAULT_REVIEW_SPEED,
    ) else {
        return Vec::new();
    };
    let requested = settings.review_speed;
    settings.review_speed = nearest;
    vec![format!(
        "review speed {requested}% is not one of {REVIEW_SPEED_CHOICES:?}; using {nearest}%"
    )]
}

/// 返回吸附后的档位；值已在档位集合中时返回 `None`。
fn snap_to_choices(value: u32, choices: &[u32], default: u32) -> Option<u32> {
    if choices.contains(&value) {
        return None;
    }
    Some(
        choices
            .iter()
            .copied()
            .min_by_key(|choice| choice.abs_diff(value))
            .unwrap_or(default),
    )
}

fn window_dimension_valid(value: f32, min: f32, max: f32) -> bool {
    value.is_finite() && (min..=max).contains(&value)
}

/// 主题字符串是否受支持。
#[must_use]
pub fn valid_theme(theme: &str) -> bool {
    THEMES.contains(&theme)
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

const fn default_board_size() -> u8 {
    DEFAULT_BOARD_SIZE
}

const fn default_komi() -> f32 {
    DEFAULT_KOMI
}

const fn default_show_coordinates() -> bool {
    DEFAULT_SHOW_COORDINATES
}

const fn default_sound() -> bool {
    DEFAULT_SOUND
}

const fn default_show_winrate() -> bool {
    DEFAULT_SHOW_WINRATE
}

const fn default_review_seconds() -> u32 {
    DEFAULT_REVIEW_SECONDS
}

const fn default_review_speed() -> u32 {
    DEFAULT_REVIEW_SPEED
}

fn default_human_color_key() -> String {
    String::from(color_key(DEFAULT_HUMAN_COLOR))
}

/// 执子颜色的持久化键。
fn color_key(color: Color) -> &'static str {
    match color {
        Color::Black => "black",
        Color::White => "white",
    }
}

/// 从 `black`/`white` 解析执子颜色；未知值返回 `None`。
fn color_from_key(key: &str) -> Option<Color> {
    match key.trim().to_ascii_lowercase().as_str() {
        "black" | "b" => Some(Color::Black),
        "white" | "w" => Some(Color::White),
        _ => None,
    }
}

fn default_theme() -> String {
    String::from(DEFAULT_THEME)
}

fn settings_file(dir: &Path) -> PathBuf {
    dir.join(SETTINGS_FILE)
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn ruleset_key(ruleset: Ruleset) -> &'static str {
    match ruleset {
        Ruleset::Chinese => "chinese",
        Ruleset::Japanese => "japanese",
    }
}

fn ruleset_from_key(key: &str) -> Option<Ruleset> {
    match key {
        "chinese" => Some(Ruleset::Chinese),
        "japanese" => Some(Ruleset::Japanese),
        _ => None,
    }
}

fn time_system_key(system: TimeSystem) -> &'static str {
    match system {
        TimeSystem::None => "none",
        TimeSystem::Absolute => "absolute",
        TimeSystem::Byoyomi => "byoyomi",
        TimeSystem::Fischer => "fischer",
        TimeSystem::Canadian => "canadian",
    }
}

fn time_system_from_key(key: &str) -> Option<TimeSystem> {
    match key {
        "none" | "unlimited" => Some(TimeSystem::None),
        "absolute" => Some(TimeSystem::Absolute),
        "byoyomi" => Some(TimeSystem::Byoyomi),
        "fischer" => Some(TimeSystem::Fischer),
        "canadian" => Some(TimeSystem::Canadian),
        _ => None,
    }
}

mod ruleset_serde {
    use serde::Serializer;
    use weiqi_core::Ruleset;

    pub fn serialize<S: Serializer>(value: &Ruleset, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(super::ruleset_key(*value))
    }
}

mod color_serde {
    use serde::Serializer;
    use weiqi_core::Color;

    pub fn serialize<S: Serializer>(value: &Color, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(super::color_key(*value))
    }
}

mod time_system_serde {
    use serde::Serializer;
    use weiqi_core::TimeSystem;

    pub fn serialize<S: Serializer>(value: &TimeSystem, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(super::time_system_key(*value))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-local-settings-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn defaults_are_stable() {
        let settings = LocalSettings::default();
        assert_eq!(settings.version, SETTINGS_VERSION);
        assert_eq!(settings.last_opponent, None);
        assert_eq!(settings.board_size, DEFAULT_BOARD_SIZE);
        assert!((settings.komi - DEFAULT_KOMI).abs() < f32::EPSILON);
        assert!(settings.show_coordinates);
        assert!(settings.sound, "落子音效默认开启");
        assert!(!settings.show_winrate, "实时胜率默认关闭");
        assert_eq!(
            settings.review_seconds, DEFAULT_REVIEW_SECONDS,
            "复盘分析默认标准强度"
        );
        assert_eq!(
            settings.review_speed, DEFAULT_REVIEW_SPEED,
            "复盘播放默认常速"
        );
        assert_eq!(settings.human_color, Color::Black, "默认执黑");
        assert_eq!(settings.ruleset, Ruleset::Chinese);
        assert_eq!(settings.time_system, TimeSystem::None);
        assert_eq!(settings.language, Language::Zh);
        assert_eq!(settings.theme, DEFAULT_THEME);
        assert_eq!(settings.last_engine, None);
        assert_eq!(settings.window_size(), None);
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn default_path_uses_settings_json() {
        if let Ok(path) = LocalSettings::default_path() {
            assert_eq!(
                path.file_name().and_then(|name| name.to_str()),
                Some(SETTINGS_FILE)
            );
        }
        assert_eq!(
            settings_file(Path::new("config")),
            PathBuf::from("config").join(SETTINGS_FILE)
        );
    }

    #[test]
    fn missing_file_loads_defaults_without_warning() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings, LocalSettings::default());
        assert_eq!(loaded.warning, None);
        assert!(!path.exists(), "loading must not create settings");
    }

    #[test]
    fn save_roundtrips_settings_atomically() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let expected = LocalSettings {
            version: SETTINGS_VERSION,
            last_opponent: Some(String::from("novice_20k")),
            board_size: 13,
            komi: 5.5,
            show_coordinates: false,
            show_winrate: true,
            ruleset: Ruleset::Japanese,
            time_system: TimeSystem::Fischer,
            main_ms: 300_000,
            increment_ms: 5_000,
            language: Language::En,
            theme: String::from(HIGH_CONTRAST_THEME),
            ..LocalSettings::default()
        };

        expected.save_to(&path).expect("save");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings, expected);
        assert_eq!(loaded.warning, None);

        let leftovers: Vec<PathBuf> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn serialized_schema_is_stable() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let settings = LocalSettings {
            last_opponent: Some(String::from("dan_1d")),
            board_size: 9,
            komi: 6.5,
            ruleset: Ruleset::Japanese,
            time_system: TimeSystem::Fischer,
            main_ms: 300_000,
            increment_ms: 5_000,
            handicap: 2,
            language: Language::En,
            theme: String::from(NO_COLOR_THEME),
            last_engine: Some(String::from("katago")),
            ..LocalSettings::default()
        };
        settings.save_to(&path).expect("save");

        let raw = std::fs::read_to_string(&path).expect("read settings");
        let value: Value = serde_json::from_str(&raw).expect("parse settings");
        assert_eq!(value["version"], 2);
        assert_eq!(value["ruleset"], "japanese");
        assert_eq!(value["time_system"], "fischer");
        assert_eq!(value["main_ms"], 300_000);
        assert_eq!(value["handicap"], 2);
        assert_eq!(value["language"], "en");
        assert_eq!(value["theme"], "no-color");
        assert_eq!(value["last_engine"], "katago");
        assert_eq!(value["human_color"], "black");
        assert_eq!(value["review_seconds"], 3);
        assert_eq!(value["review_speed"], 100);
    }

    #[test]
    fn review_seconds_roundtrips_and_snaps_to_choices() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let settings = LocalSettings {
            review_seconds: 8,
            ..LocalSettings::default()
        };
        settings.save_to(&path).expect("save deep review");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.settings.review_seconds, 8);

        std::fs::write(&path, br#"{"review_seconds":6}"#).expect("write hand-edited value");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings.review_seconds, 8, "6s 应吸附到最近的 8s");
        assert!(
            loaded
                .warning
                .unwrap_or_default()
                .contains("review analysis"),
            "手写的非档位值应提示"
        );

        let invalid = LocalSettings {
            review_seconds: 5,
            ..LocalSettings::default()
        };
        assert!(invalid.validate().is_err(), "设置页只能写入三档之一");
    }

    #[test]
    fn review_speed_roundtrips_and_snaps_to_choices() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let settings = LocalSettings {
            review_speed: 200,
            ..LocalSettings::default()
        };
        settings.save_to(&path).expect("save fast review");
        assert_eq!(LocalSettings::load_from(&path).settings.review_speed, 200);

        std::fs::write(&path, br#"{"review_speed":120}"#).expect("write hand-edited value");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(
            loaded.settings.review_speed, 100,
            "120% 应吸附到最近的 100%"
        );
        assert!(loaded.warning.unwrap_or_default().contains("review speed"));

        let invalid = LocalSettings {
            review_speed: 150,
            ..LocalSettings::default()
        };
        assert!(invalid.validate().is_err(), "播放速度只能写入三档之一");
    }

    #[test]
    fn window_size_roundtrips_and_clamps_to_allowed_range() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let mut settings = LocalSettings::default();
        assert_eq!(settings.window_size(), None, "默认不记录窗口尺寸");
        settings.set_window_size(1234.4, 900.6);
        assert_eq!(settings.window_size(), Some((1234.0, 901.0)), "尺寸应取整");
        settings.save_to(&path).expect("save window size");

        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read settings"))
                .expect("parse settings");
        assert_eq!(raw["gui_window_width"], 1234.0);
        assert_eq!(raw["gui_window_height"], 901.0);

        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.settings.window_size(), Some((1234.0, 901.0)));

        std::fs::write(
            &path,
            br#"{"gui_window_width":100.0,"gui_window_height":20000.0}"#,
        )
        .expect("write out-of-range window size");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(
            loaded.settings.window_size(),
            Some((MIN_WINDOW_WIDTH, MAX_WINDOW_HEIGHT))
        );
        assert!(
            loaded.warning.unwrap_or_default().contains("clamped"),
            "越界窗口尺寸应钳制并提示"
        );
    }

    #[test]
    fn window_size_requires_both_fields_and_finite_values() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(&path, br#"{"gui_window_width":1024.0}"#).expect("write half window size");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings.window_size(), None);
        assert!(
            loaded
                .warning
                .unwrap_or_default()
                .contains("both width and height"),
            "只写一个维度应提示并回退默认窗口"
        );

        let mut settings = LocalSettings::default();
        settings.set_window_size(f32::NAN, 900.0);
        assert_eq!(settings.window_size(), None, "非有限数应清除");

        settings.gui_window_width = Some(1024.0);
        assert!(settings.validate().is_err(), "残缺窗口尺寸不能写入");
    }

    #[test]
    fn human_color_roundtrips_and_rejects_unknown() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let settings = LocalSettings {
            human_color: Color::White,
            ..LocalSettings::default()
        };
        settings.save_to(&path).expect("save");
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read settings"))
                .expect("parse settings");
        assert_eq!(raw["human_color"], "white");

        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.settings.human_color, Color::White);

        std::fs::write(&path, br#"{"human_color":"green"}"#).expect("write invalid color");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings.human_color, Color::Black);
        assert!(
            loaded.warning.unwrap_or_default().contains("human color"),
            "未知执子颜色应提示并回退执黑"
        );
    }

    #[test]
    fn v1_settings_migrate_to_v2_with_defaults() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(
            &path,
            br#"{"version":1,"last_opponent":"dan_1d","board_size":13,"komi":5.5,"show_coordinates":false}"#,
        )
        .expect("write v1 settings");

        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.warning, None);
        let settings = loaded.settings;
        assert_eq!(settings.version, SETTINGS_VERSION);
        assert_eq!(settings.board_size, 13);
        assert!((settings.komi - 5.5).abs() < f32::EPSILON);
        assert_eq!(settings.last_opponent.as_deref(), Some("dan_1d"));
        assert_eq!(settings.ruleset, Ruleset::Chinese);
        assert_eq!(settings.time_system, TimeSystem::None);
        assert_eq!(settings.language, Language::Zh);
        assert_eq!(settings.theme, DEFAULT_THEME);
        assert_eq!(settings.handicap, 0);
    }

    #[test]
    fn invalid_json_is_backed_up() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(&path, b"{ not json").expect("write corrupt settings");

        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings, LocalSettings::default());
        let warning = loaded.warning.expect("warning");
        assert!(warning.contains("backed up"), "{warning}");
        assert!(!path.exists(), "corrupt file should be moved away");
        let backup = dir.path().join(format!("{SETTINGS_FILE}.bak"));
        assert_eq!(
            std::fs::read(backup).expect("backup"),
            b"{ not json".to_vec()
        );
    }

    #[test]
    fn invalid_fields_fall_back_to_defaults() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(
            &path,
            br#"{"version":2,"last_opponent":"dan_1d","board_size":30,"komi":200.0,"ruleset":"korean","time_system":"bogus","handicap":10,"language":"fr","theme":"neon"}"#,
        )
        .expect("write settings");

        let loaded = LocalSettings::load_from(&path);
        let settings = &loaded.settings;
        assert_eq!(settings.board_size, DEFAULT_BOARD_SIZE);
        assert!((settings.komi - DEFAULT_KOMI).abs() < f32::EPSILON);
        assert_eq!(settings.last_opponent.as_deref(), Some("dan_1d"));
        assert_eq!(settings.ruleset, Ruleset::Chinese);
        assert_eq!(settings.time_system, TimeSystem::None);
        assert_eq!(settings.handicap, 0);
        assert_eq!(settings.language, Language::Zh);
        assert_eq!(settings.theme, DEFAULT_THEME);
        let warning = loaded.warning.expect("warning");
        assert!(warning.contains("board size 30"), "{warning}");
        assert!(warning.contains("ruleset 'korean'"), "{warning}");
        assert!(warning.contains("theme 'neon'"), "{warning}");
        assert!(path.exists(), "field fallback must not back up the file");
    }

    #[test]
    fn accepts_local_board_sizes_five_to_nineteen() {
        let dir = TestDir::new();
        for size in [5_u8, 7, 9, 11, 13, 15, 19] {
            let path = dir.path().join(format!("{SETTINGS_FILE}.{size}"));
            let settings = LocalSettings {
                board_size: size,
                ..LocalSettings::default()
            };
            settings.save_to(&path).expect("save valid size");
            let loaded = LocalSettings::load_from(&path);
            assert_eq!(loaded.settings.board_size, size, "{size}");
            assert_eq!(loaded.warning, None, "{size}");
        }
        let invalid = LocalSettings {
            board_size: 20,
            ..LocalSettings::default()
        };
        assert!(invalid.validate().is_err());
        let invalid = LocalSettings {
            board_size: 4,
            ..LocalSettings::default()
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn japanese_fischer_roundtrips() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        let expected = LocalSettings {
            ruleset: Ruleset::Japanese,
            time_system: TimeSystem::Fischer,
            main_ms: 60_000,
            increment_ms: 5_000,
            ..LocalSettings::default()
        };
        expected.save_to(&path).expect("save");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings, expected);
        assert_eq!(
            loaded.settings.time_control(),
            TimeControl::fischer(Duration::from_secs(60), Duration::from_secs(5))
        );
    }

    #[test]
    fn handicap_validation_covers_zero_to_nine() {
        assert!(
            LocalSettings {
                handicap: 0,
                ..LocalSettings::default()
            }
            .validate()
            .is_ok()
        );
        assert!(
            LocalSettings {
                handicap: 9,
                ..LocalSettings::default()
            }
            .validate()
            .is_ok()
        );
        assert!(
            LocalSettings {
                handicap: 10,
                ..LocalSettings::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn theme_and_time_validation_reject_invalid_values() {
        let invalid_theme = LocalSettings {
            theme: String::from("neon"),
            ..LocalSettings::default()
        };
        assert!(invalid_theme.validate().is_err());

        let incomplete = LocalSettings {
            time_system: TimeSystem::Byoyomi,
            main_ms: 60_000,
            ..LocalSettings::default()
        };
        assert!(
            incomplete.validate().is_err(),
            "byoyomi needs period/periods"
        );

        let settings = LocalSettings {
            time_system: TimeSystem::Byoyomi,
            main_ms: 60_000,
            byoyomi_ms: 30_000,
            periods: 3,
            ..LocalSettings::default()
        };
        assert!(settings.validate().is_ok());
        assert_eq!(
            settings.time_control(),
            TimeControl::byoyomi(Duration::from_secs(60), Duration::from_secs(30), 3)
        );
    }

    #[test]
    fn normalize_infers_system_from_fields() {
        let mut settings = LocalSettings {
            main_ms: 600_000,
            ..LocalSettings::default()
        };
        settings.normalize_time();
        assert_eq!(settings.time_system, TimeSystem::Absolute);

        let mut settings = LocalSettings {
            main_ms: 600_000,
            increment_ms: 5_000,
            ..LocalSettings::default()
        };
        settings.normalize_time();
        assert_eq!(settings.time_system, TimeSystem::Fischer);

        let mut settings = LocalSettings {
            main_ms: 0,
            byoyomi_ms: 30_000,
            ..LocalSettings::default()
        };
        settings.normalize_time();
        assert_eq!(settings.time_system, TimeSystem::None);
        assert_eq!(settings.byoyomi_ms, 0);
    }

    #[test]
    fn negative_out_of_range_komi_falls_back() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(&path, br#"{"board_size":19,"komi":-150.0}"#).expect("write settings");

        let loaded = LocalSettings::load_from(&path);
        assert!((loaded.settings.komi - DEFAULT_KOMI).abs() < f32::EPSILON);
        assert!(loaded.warning.is_some());
    }

    #[test]
    fn validation_enforces_ranges() {
        let mut settings = LocalSettings::default();
        assert!(settings.validate().is_ok());

        settings.board_size = 10;
        assert!(settings.validate().is_ok(), "10 路是合法本地尺寸");
        settings.board_size = 20;
        assert!(settings.validate().is_err());
        settings.board_size = 19;

        settings.komi = 101.0;
        assert!(settings.validate().is_err());
        settings.komi = -100.5;
        assert!(settings.validate().is_err());
        settings.komi = f32::NAN;
        assert!(settings.validate().is_err());
        settings.komi = f32::INFINITY;
        assert!(settings.validate().is_err());
        settings.komi = MAX_KOMI;
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn save_rejects_invalid_settings() {
        let dir = TestDir::new();
        let settings = LocalSettings {
            board_size: 4,
            ..LocalSettings::default()
        };
        assert!(settings.save_to(&dir.path().join(SETTINGS_FILE)).is_err());
    }

    #[test]
    fn missing_fields_use_defaults() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(&path, b"{}").expect("write settings");

        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.settings, LocalSettings::default());
        assert_eq!(loaded.warning, None);
    }

    #[test]
    fn old_settings_without_coordinates_default_to_visible() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(&path, br#"{"version":1,"board_size":13,"komi":5.5}"#)
            .expect("write settings");

        let loaded = LocalSettings::load_from(&path);
        assert!(loaded.settings.show_coordinates);
        assert!(!loaded.settings.show_winrate, "旧文件缺字段时实时胜率关闭");
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.settings.version, SETTINGS_VERSION);
    }

    #[test]
    fn field_type_errors_fall_back_individually_without_backup() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(
            &path,
            br#"{"version":2,"board_size":"19","komi":6.5,"language":"en","theme":"high-contrast","handicap":3}"#,
        )
        .expect("write settings");

        let loaded = LocalSettings::load_from(&path);
        let settings = &loaded.settings;
        assert!((settings.komi - 6.5).abs() < f32::EPSILON);
        assert_eq!(settings.language, Language::En);
        assert_eq!(settings.theme, HIGH_CONTRAST_THEME);
        assert_eq!(settings.handicap, 3);
        assert_eq!(settings.board_size, DEFAULT_BOARD_SIZE);
        let warning = loaded.warning.expect("warning");
        assert!(warning.contains("board_size"), "{warning}");
        assert!(path.exists(), "field fallback must not move the file away");
        assert!(!dir.path().join(format!("{SETTINGS_FILE}.bak")).exists());
    }

    #[test]
    fn field_type_error_keeps_normalized_fields() {
        let dir = TestDir::new();
        let path = dir.path().join(SETTINGS_FILE);
        std::fs::write(
            &path,
            br#"{"komi":"bad","ruleset":"japanese","language":"zh"}"#,
        )
        .expect("write settings");

        let loaded = LocalSettings::load_from(&path);
        let settings = &loaded.settings;
        assert!((settings.komi - DEFAULT_KOMI).abs() < f32::EPSILON);
        assert_eq!(settings.ruleset, Ruleset::Japanese);
        assert_eq!(settings.language, Language::Zh);
        let warning = loaded.warning.expect("warning");
        assert!(warning.contains("komi"), "{warning}");
    }
}
