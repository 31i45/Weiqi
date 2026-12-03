//! 开局前的档位选择与对局设置。
//!
//! 这里只放纯逻辑：读取设置与引擎可用性、按等级筛选档位、校验并构造
//! [`SessionConfig`]、持久化设置与引擎可用性三选一。界面绘制在 `app`。

use std::path::Path;
use std::time::Duration;

use weiqi_bot::{Backend, BotCatalog, EngineAvailability, ProfileStatus, Rank, plan_for};
use weiqi_client::app_core::Language as AppLanguage;
use weiqi_client::engine_config::EngineStore;
use weiqi_client::local_settings::{LocalSettings, MAX_HANDICAP};
use weiqi_core::{GameConfig, TimeControl, TimeSystem, handicap_points};

use crate::session::SessionConfig;

/// 设置界面可选的时间制及其默认值。
///
/// 切换时间制时用 [`LocalSettings::set_time_control`] 写入，避免另造时间模型。
#[must_use]
pub fn default_time_control(system: TimeSystem) -> TimeControl {
    match system {
        TimeSystem::None => TimeControl::unlimited(),
        TimeSystem::Absolute => TimeControl::absolute(Duration::from_secs(600)),
        TimeSystem::Byoyomi => {
            TimeControl::byoyomi(Duration::from_secs(600), Duration::from_secs(30), 3)
        }
        TimeSystem::Fischer => {
            TimeControl::fischer(Duration::from_secs(300), Duration::from_secs(5))
        }
        TimeSystem::Canadian => {
            TimeControl::canadian(Duration::from_secs(600), Duration::from_secs(60), 10)
        }
    }
}

/// 小棋盘允许的最大让子数。
///
/// 5 路棋盘最多 4 子；7 路及以上沿用 [`MAX_HANDICAP`]。
const fn max_handicap_for(size: u8) -> u8 {
    if size < 7 { 4 } else { MAX_HANDICAP }
}

/// 需要外部引擎的档位提示：请求档位与可降级到的纯 Rust 档位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthPrompt {
    /// 用户选择的档位 id。
    pub requested_id: String,
    /// 请求档位的后端展示名。
    pub requested_backend: String,
    /// 可降级到的纯 Rust 档位 id。
    pub fallback_id: String,
}

/// 健康检查三选一。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthChoice {
    /// 展开引擎设置指引。
    EngineSetup,
    /// 改用纯 Rust 降级档位并开局。
    Degrade,
    /// 关闭对话框，不开局。
    Cancel,
}

/// 开局前的设置状态。
pub struct SetupState {
    /// 当前编辑中的设置；开始对局或切换语言/主题时写回磁盘。
    pub settings: LocalSettings,
    /// 内置档位目录。
    pub catalog: BotCatalog,
    /// 当前引擎可用性。
    pub availability: EngineAvailability,
    /// 选中的档位 id；可用性或筛选变化时保持选择。
    pub selected: Option<String>,
    /// 热座：双人同屏轮流落子，不使用 AI 对手。
    pub hotseat: bool,
    /// 等级筛选文本。
    pub filter: String,
    /// 阻止开局的配置错误。
    pub start_error: Option<String>,
    /// 是否需要展示引擎不可用的三选一对话框。
    pub health_dialog: bool,
    /// 对话框刚打开时把键盘焦点移到首个按钮，保证纯键盘可操作。
    pub health_focus: bool,
    /// `settings.json` 的恢复警告。
    pub settings_warning: Option<String>,
    /// `engines.json` 的恢复警告。
    pub engine_warning: Option<String>,
}

impl SetupState {
    /// 读取设置与引擎可用性，并给出默认选中档位。
    #[must_use]
    pub fn load() -> Self {
        let loaded = LocalSettings::load();
        // 与 TUI 一致：显式 engines.json 优先，其次合并 exe/配置目录的随包清单。
        let engine = EngineStore::load_with_sidecar();
        let mut state = Self::with_engine_state(
            loaded.settings,
            BotCatalog::builtin(),
            engine.store.availability(),
        );
        state.settings_warning = loaded.warning;
        state.engine_warning = engine.warning;
        state
    }

    /// 用显式设置与引擎快照构造状态；测试可注入而不读进程级配置。
    fn with_engine_state(
        settings: LocalSettings,
        catalog: BotCatalog,
        availability: EngineAvailability,
    ) -> Self {
        let statuses = catalog.statuses(availability);
        let selected = default_selection(&statuses, &settings);
        Self {
            settings,
            catalog,
            availability,
            selected,
            hotseat: false,
            filter: String::new(),
            start_error: None,
            health_dialog: false,
            health_focus: false,
            settings_warning: None,
            engine_warning: None,
        }
    }

    /// 全部档位快照。
    #[must_use]
    pub fn statuses(&self) -> Vec<ProfileStatus> {
        self.catalog.statuses(self.availability)
    }

    /// 按当前筛选可见的档位快照。
    #[must_use]
    pub fn visible(&self) -> Vec<ProfileStatus> {
        self.statuses()
            .into_iter()
            .filter(|status| matches_filter(&status.rank.to_string(), &self.filter))
            .collect()
    }

    /// 合并设置与引擎的恢复警告（中文分隔符）。
    #[must_use]
    pub fn warning(&self) -> Option<String> {
        self.warning_for(AppLanguage::Zh)
    }

    /// 按界面语言合并设置与引擎的恢复警告。
    #[must_use]
    pub fn warning_for(&self, lang: AppLanguage) -> Option<String> {
        let parts: Vec<&str> = [
            self.settings_warning.as_deref(),
            self.engine_warning.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .collect();
        if parts.is_empty() {
            None
        } else {
            let separator = match lang {
                AppLanguage::Zh => "；",
                AppLanguage::En => "; ",
            };
            Some(parts.join(separator))
        }
    }

    /// 重新读取引擎配置并刷新可用性；对话框随之关闭或保留。
    pub fn reload_engines(&mut self) {
        let loaded = EngineStore::load_with_sidecar();
        self.availability = loaded.store.availability();
        self.engine_warning = loaded.warning;
        if self.selected.is_none() {
            self.selected = default_selection(&self.statuses(), &self.settings);
        }
        if self.health_prompt().is_none() {
            self.health_dialog = false;
            self.start_error = None;
        }
    }

    /// 校验设置并构造开局配置（中文错误）。
    ///
    /// # Errors
    ///
    /// 字段越界、让子无法摆放或 [`GameConfig`] 拒绝时返回可读原因。
    pub fn build_session_config(&self) -> Result<SessionConfig, String> {
        self.build_session_config_for(AppLanguage::Zh)
    }

    /// 按界面语言构造开局配置，让非法组合的错误与当前语言一致。
    ///
    /// # Errors
    ///
    /// 字段越界、让子无法摆放或 [`GameConfig`] 拒绝时返回可读原因。
    pub fn build_session_config_for(&self, lang: AppLanguage) -> Result<SessionConfig, String> {
        let settings = &self.settings;
        settings.validate()?;
        if settings.handicap > 0 {
            let points = handicap_points(settings.board_size, settings.handicap);
            if points.is_empty()
                || points.len() < usize::from(settings.handicap)
                || settings.handicap > max_handicap_for(settings.board_size)
            {
                return Err(match lang {
                    AppLanguage::Zh => format!(
                        "{} 路棋盘不支持 {} 子让子",
                        settings.board_size, settings.handicap
                    ),
                    AppLanguage::En => format!(
                        "{}x{} board does not support {} handicap stones",
                        settings.board_size, settings.board_size, settings.handicap
                    ),
                });
            }
        }
        let _config = GameConfig::with_komi(settings.board_size, settings.komi)
            .map_err(|err| err.to_string())?
            .with_ruleset(settings.ruleset)
            .with_handicap(settings.handicap);
        Ok(SessionConfig {
            size: settings.board_size,
            komi: settings.komi,
            ruleset: settings.ruleset,
            handicap: settings.handicap,
            time_control: settings.time_control(),
            human: settings.human_color,
            opponent: if self.hotseat {
                None
            } else {
                self.selected.clone()
            },
            seed: 1,
            lang: settings.language,
            theme: settings.theme(),
            coordinates: settings.show_coordinates,
            show_winrate: settings.show_winrate,
        })
    }

    /// 写回当前档位与全部设置；原子写由 [`LocalSettings::save`] 完成。
    ///
    /// # Errors
    ///
    /// 设置非法或写入失败时返回可读原因。
    pub fn persist(&self) -> Result<(), String> {
        self.snapshot().save()
    }

    /// 与 [`Self::persist`] 相同，但写入指定路径；便于测试往返。
    ///
    /// # Errors
    ///
    /// 设置非法或写入失败时返回可读原因。
    pub fn persist_to(&self, path: &Path) -> Result<(), String> {
        self.snapshot().save_to(path)
    }

    /// 只写设置本身（语言/主题即时生效），不改变磁盘上的 `last_opponent`。
    ///
    /// # Errors
    ///
    /// 设置非法或写入失败时返回可读原因。
    pub fn persist_immediate(&self) -> Result<(), String> {
        self.settings.save()
    }

    /// 选中的档位需要引擎且当前不可用时返回提示（中文后端名）。
    #[must_use]
    pub fn health_prompt(&self) -> Option<HealthPrompt> {
        self.health_prompt_for(AppLanguage::Zh)
    }

    /// 按界面语言返回引擎不可用提示。
    #[must_use]
    pub fn health_prompt_for(&self, lang: AppLanguage) -> Option<HealthPrompt> {
        if self.hotseat {
            return None;
        }
        let selected = self.selected.as_deref()?;
        let plan = plan_for(&self.catalog, selected, self.availability)?;
        let requested_id = plan.degraded_from?;
        let requested = self.catalog.get(&requested_id)?;
        Some(HealthPrompt {
            requested_id: requested.id.clone(),
            requested_backend: backend_name(&requested.backend, lang).to_owned(),
            fallback_id: plan.profile.id,
        })
    }

    /// 处理三选一；选择降级时返回可直接开局的配置。
    pub fn apply_choice(&mut self, choice: HealthChoice) -> Option<SessionConfig> {
        match choice {
            // 界面收到该选择时直接打开引擎管理弹窗；状态机只负责关闭对话框。
            HealthChoice::EngineSetup => {
                self.health_dialog = false;
                None
            }
            HealthChoice::Degrade => {
                let fallback_id = self.health_prompt()?.fallback_id;
                self.selected = Some(fallback_id);
                self.health_dialog = false;
                self.start_error = None;
                self.build_session_config().ok()
            }
            HealthChoice::Cancel => {
                self.health_dialog = false;
                None
            }
        }
    }

    fn snapshot(&self) -> LocalSettings {
        let mut settings = self.settings.clone();
        settings.last_opponent = self.selected.clone();
        settings
    }
}

/// 纯决策：请求档位不可用时返回降级提示；可用或未知档位返回 `None`。
#[must_use]
pub fn health_for(statuses: &[ProfileStatus], selected: &str) -> Option<HealthPrompt> {
    let requested = statuses.iter().find(|status| status.id == selected)?;
    if requested.available {
        return None;
    }
    let fallback = nearest_heuristic(statuses, requested.rank)?;
    Some(HealthPrompt {
        requested_id: requested.id.clone(),
        requested_backend: backend_name(&requested.backend, AppLanguage::Zh).to_owned(),
        fallback_id: fallback.id.clone(),
    })
}

/// 等级是否匹配筛选：空/`all` 全部，`15k`/`5d` 精确，`k`/`d` 按后缀。
///
/// 大小写不敏感；无法识别的输入视为「不筛选」并返回 `true`，由界面提示。
#[must_use]
pub fn matches_filter(rank: &str, filter: &str) -> bool {
    let filter = filter.trim().to_ascii_lowercase();
    if filter.is_empty() || !valid_filter(&filter) {
        return true;
    }
    let rank = rank.trim().to_ascii_lowercase();
    match filter.as_str() {
        "all" => true,
        "k" => rank.ends_with('k'),
        "d" => rank.ends_with('d'),
        _ => rank == filter,
    }
}

/// 筛选文本是否无法识别（非空且不是 `all`/`k`/`d`/等级）。
#[must_use]
pub fn filter_is_invalid(filter: &str) -> bool {
    let filter = filter.trim().to_ascii_lowercase();
    !filter.is_empty() && !valid_filter(&filter)
}

fn valid_filter(filter: &str) -> bool {
    filter == "all" || filter == "k" || filter == "d" || Rank::from_token(filter).is_some()
}

fn default_selection(statuses: &[ProfileStatus], settings: &LocalSettings) -> Option<String> {
    if let Some(id) = &settings.last_opponent {
        if statuses.iter().any(|status| &status.id == id) {
            return Some(id.clone());
        }
    }
    statuses
        .iter()
        .find(|status| status.available && matches!(status.backend, Backend::Heuristic { .. }))
        .map(|status| status.id.clone())
}

/// 至少可用的最近纯 Rust 档位：优先更低档，其次更高档。
fn nearest_heuristic(statuses: &[ProfileStatus], target: Rank) -> Option<&ProfileStatus> {
    let target_value = rank_value(target);
    statuses
        .iter()
        .filter(|status| status.available && matches!(status.backend, Backend::Heuristic { .. }))
        .min_by_key(|status| {
            let value = rank_value(status.rank);
            let (side, distance) = if value <= target_value {
                (0, target_value - value)
            } else {
                (1, value - target_value)
            };
            (side, distance, value)
        })
}

const fn rank_value(rank: Rank) -> i32 {
    match rank {
        Rank::Value(value) => value as i32,
        Rank::Max => i32::MAX / 2,
    }
}

fn backend_name(backend: &Backend, lang: AppLanguage) -> &'static str {
    match backend {
        Backend::Heuristic { .. } => match lang {
            AppLanguage::Zh => "纯 Rust",
            AppLanguage::En => "Pure Rust",
        },
        Backend::KataGo { .. } => "KataGo",
        Backend::HumanSl { .. } => "KataGo Human SL",
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use weiqi_client::app_core::Language;
    use weiqi_client::local_settings::MAX_KOMI;
    use weiqi_core::Color;
    use weiqi_core::Ruleset;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-gui-setup-{tag}-{}-{:?}",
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

    fn no_engine() -> EngineAvailability {
        EngineAvailability {
            katago: false,
            human_sl: false,
        }
    }

    fn all_engine() -> EngineAvailability {
        EngineAvailability {
            katago: true,
            human_sl: true,
        }
    }

    fn state(settings: LocalSettings, availability: EngineAvailability) -> SetupState {
        SetupState::with_engine_state(settings, BotCatalog::builtin(), availability)
    }

    #[test]
    fn filter_matches_levels() {
        assert!(matches_filter("15k", ""), "空筛选显示全部");
        assert!(matches_filter("15k", "all"), "all 显示全部");
        assert!(matches_filter("15k", "15k"), "精确等级匹配");
        assert!(!matches_filter("10k", "15k"), "其它等级不匹配");
        assert!(matches_filter("5d", "5d"), "段位精确匹配");
        assert!(matches_filter("30k", "k"), "k 匹配全部级位");
        assert!(matches_filter("5d", "d"), "d 匹配全部段位");
        assert!(!matches_filter("5d", "k"), "段位不匹配 k");
        assert!(!matches_filter("30k", "d"), "级位不匹配 d");
        assert!(matches_filter("15K", "15k"), "档位大小写不敏感");
        assert!(matches_filter("15k", "15K"), "筛选大小写不敏感");
        assert!(matches_filter("5d", "bogus"), "非法筛选不筛选");
        assert!(matches_filter("5d", "0k"), "非法等级不筛选");
        assert!(filter_is_invalid("bogus"));
        assert!(filter_is_invalid("0k"));
        assert!(!filter_is_invalid(""));
        assert!(!filter_is_invalid("all"));
        assert!(!filter_is_invalid("15k"));
        assert!(!filter_is_invalid("d"));
    }

    #[test]
    fn visible_matches_filter_count() {
        for filter in ["", "15k", "5d", "k", "d", "all"] {
            let mut setup = state(LocalSettings::default(), no_engine());
            setup.filter = String::from(filter);
            let expected = BotCatalog::builtin()
                .statuses(no_engine())
                .iter()
                .filter(|status| matches_filter(&status.rank.to_string(), filter))
                .count();
            let visible = setup.visible();
            assert_eq!(visible.len(), expected, "筛选 {filter} 数量不一致");
            assert!(
                visible
                    .iter()
                    .all(|status| matches_filter(&status.rank.to_string(), filter)),
                "筛选 {filter} 结果必须全部匹配"
            );
        }
        let setup = state(LocalSettings::default(), no_engine());
        assert_eq!(
            setup.visible().len(),
            setup.statuses().len(),
            "空筛选显示全部"
        );
    }

    #[test]
    fn build_session_config_accepts_legal_board() {
        let settings = LocalSettings {
            board_size: 9,
            komi: 7.5,
            ..LocalSettings::default()
        };
        let mut setup = state(settings, no_engine());
        setup.selected = Some(String::from("kyu_10k"));
        let config = setup.build_session_config().expect("9 路设置应合法");
        assert_eq!(config.size, 9);
        assert!((config.komi - 7.5).abs() < f32::EPSILON);
        assert_eq!(config.ruleset, Ruleset::Chinese);
        assert_eq!(config.handicap, 0);
        assert_eq!(config.human, Color::Black);
        assert_eq!(config.seed, 1);
        assert_eq!(config.opponent.as_deref(), Some("kyu_10k"));
        assert_eq!(config.lang, Language::Zh);
    }

    #[test]
    fn hotseat_config_has_no_opponent_and_skips_health_prompt() {
        let mut setup = state(LocalSettings::default(), no_engine());
        setup.selected = Some(String::from("dan_1d"));
        assert!(setup.health_prompt().is_some(), "KataGo 档位应触发降级提示");
        setup.hotseat = true;
        let config = setup.build_session_config().expect("热座配置应合法");
        assert_eq!(config.opponent, None, "热座不得携带 AI 对手");
        assert!(
            setup.health_prompt().is_none(),
            "热座不依赖引擎，不应弹降级提示"
        );
    }

    #[test]
    fn build_session_config_uses_selected_side() {
        let settings = LocalSettings {
            human_color: Color::White,
            ..LocalSettings::default()
        };
        let mut setup = state(settings, no_engine());
        setup.selected = Some(String::from("kyu_10k"));
        let config = setup.build_session_config().expect("执白设置应合法");
        assert_eq!(config.human, Color::White);
    }

    #[test]
    fn build_session_config_rejects_impossible_handicap() {
        let settings = LocalSettings {
            board_size: 5,
            handicap: 9,
            ..LocalSettings::default()
        };
        let setup = state(settings, no_engine());
        let error = setup.build_session_config().expect_err("5 路 9 子应被阻止");
        assert!(error.contains("让子"), "{error}");
    }

    #[test]
    fn build_session_config_rejects_invalid_komi() {
        let settings = LocalSettings {
            komi: f32::NAN,
            ..LocalSettings::default()
        };
        let error = state(settings, no_engine())
            .build_session_config()
            .expect_err("NaN 贴目应被阻止");
        assert!(error.to_ascii_lowercase().contains("komi"), "{error}");

        let settings = LocalSettings {
            komi: MAX_KOMI + 1.0,
            ..LocalSettings::default()
        };
        assert!(
            state(settings, no_engine()).build_session_config().is_err(),
            "越界贴目应被阻止"
        );
    }

    #[test]
    fn health_for_reports_degraded_target_only_when_unavailable() {
        let statuses = BotCatalog::builtin().statuses(no_engine());
        let prompt = health_for(&statuses, "dan_1d").expect("不可用 KataGo 档位应有提示");
        assert_eq!(prompt.requested_id, "dan_1d");
        assert_eq!(prompt.fallback_id, "kyu_10k");
        assert!(health_for(&statuses, "kyu_10k").is_none(), "可用档位不提示");
        assert!(health_for(&statuses, "missing").is_none(), "未知档位不提示");

        let available = BotCatalog::builtin().statuses(all_engine());
        assert!(
            health_for(&available, "dan_1d").is_none(),
            "引擎可用时不提示"
        );
    }

    #[test]
    fn degrade_choice_returns_fallback_config() {
        let mut setup = state(LocalSettings::default(), no_engine());
        setup.selected = Some(String::from("dan_1d"));
        assert_eq!(
            setup.health_prompt().map(|p| p.fallback_id),
            Some(String::from("kyu_10k"))
        );

        let config = setup
            .apply_choice(HealthChoice::Degrade)
            .expect("降级应返回可开局配置");
        assert_eq!(config.opponent.as_deref(), Some("kyu_10k"));
        assert_eq!(setup.selected.as_deref(), Some("kyu_10k"));
        assert!(!setup.health_dialog);
    }

    #[test]
    fn persist_roundtrips_through_temp_path() {
        let dir = TempDir::new("persist");
        let path = dir.path().join("settings.json");
        let settings = LocalSettings {
            board_size: 13,
            komi: 5.5,
            ..LocalSettings::default()
        };
        let mut setup = state(settings, no_engine());
        setup.selected = Some(String::from("kyu_10k"));

        setup.persist_to(&path).expect("persist");
        let loaded = LocalSettings::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.settings.last_opponent.as_deref(), Some("kyu_10k"));
        assert_eq!(loaded.settings.board_size, 13);
        assert!((loaded.settings.komi - 5.5).abs() < f32::EPSILON);
    }

    #[test]
    fn default_selection_prefers_last_opponent_then_pure_rust() {
        let statuses = BotCatalog::builtin().statuses(no_engine());

        let settings = LocalSettings {
            last_opponent: Some(String::from("dan_1d")),
            ..LocalSettings::default()
        };
        let setup = state(settings, no_engine());
        assert_eq!(setup.selected.as_deref(), Some("dan_1d"), "保留最近档位");

        let settings = LocalSettings {
            last_opponent: Some(String::from("missing")),
            ..LocalSettings::default()
        };
        let setup = state(settings, no_engine());
        let expected = statuses
            .iter()
            .find(|status| status.available && matches!(status.backend, Backend::Heuristic { .. }))
            .map(|status| status.id.clone());
        assert_eq!(setup.selected, expected);
        assert_eq!(setup.selected.as_deref(), Some("beginner_30k"));
    }

    #[test]
    fn time_system_defaults_stay_valid() {
        for system in [
            TimeSystem::None,
            TimeSystem::Absolute,
            TimeSystem::Byoyomi,
            TimeSystem::Fischer,
            TimeSystem::Canadian,
        ] {
            let mut settings = LocalSettings::default();
            settings.set_time_control(default_time_control(system));
            assert_eq!(settings.time_system, system, "{system:?}");
            assert!(settings.validate().is_ok(), "{system:?} 默认值应合法");
        }
    }
}
