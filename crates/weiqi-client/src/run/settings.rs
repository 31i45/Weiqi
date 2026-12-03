//! `weiqi settings`：查看与原子修改本地设置。

use anyhow::{Result, bail};
use weiqi_bot::BotCatalog;
use weiqi_client::app_core::Language;
use weiqi_client::autosave;
use weiqi_client::engine_config::{self, EngineStore};
use weiqi_client::library;
use weiqi_client::local_data;
use weiqi_client::local_settings::LocalSettings;
use weiqi_client::profile;
use weiqi_core::{Ruleset, TimeSystem};

use crate::cli::{LangArg, RulesetArg, SettingsCommands, ThemeArg, TimeSystemArg, ToggleArg};
use crate::run::welcome_message;

/// `weiqi settings set` 的改动集合。
#[derive(Debug, Default)]
pub(crate) struct SettingsChanges {
    size: Option<u8>,
    komi: Option<f32>,
    opponent: Option<String>,
    coordinates: Option<ToggleArg>,
    ruleset: Option<RulesetArg>,
    handicap: Option<u8>,
    time_system: Option<TimeSystemArg>,
    main_time: Option<u32>,
    byoyomi: Option<u32>,
    periods: Option<u32>,
    increment: Option<u32>,
    stones_per_period: Option<u32>,
    language: Option<LangArg>,
    theme: Option<ThemeArg>,
    engine: Option<String>,
}

impl SettingsChanges {
    fn is_empty(&self) -> bool {
        self.size.is_none()
            && self.komi.is_none()
            && self.opponent.is_none()
            && self.coordinates.is_none()
            && self.ruleset.is_none()
            && self.handicap.is_none()
            && self.time_system.is_none()
            && self.main_time.is_none()
            && self.byoyomi.is_none()
            && self.periods.is_none()
            && self.increment.is_none()
            && self.stones_per_period.is_none()
            && self.language.is_none()
            && self.theme.is_none()
            && self.engine.is_none()
    }
}

/// 执行 `weiqi settings`：查看或修改本地设置。
pub(crate) fn run_settings(command: SettingsCommands) -> Result<()> {
    match command {
        SettingsCommands::Show { no_welcome } => settings_show(no_welcome),
        SettingsCommands::Reset { no_wizard, lang } => settings_reset(no_wizard, lang),
        SettingsCommands::Set {
            size,
            komi,
            opponent,
            coordinates,
            ruleset,
            handicap,
            time_system,
            main_time,
            byoyomi,
            periods,
            increment,
            stones_per_period,
            language,
            theme,
            engine,
        } => settings_set(SettingsChanges {
            size,
            komi,
            opponent,
            coordinates,
            ruleset,
            handicap,
            time_system,
            main_time,
            byoyomi,
            periods,
            increment,
            stones_per_period,
            language,
            theme,
            engine,
        }),
    }
}

/// `weiqi settings reset`：删除设置，并可选地重新运行首启向导。
fn settings_reset(no_wizard: bool, lang: Option<LangArg>) -> Result<()> {
    let path = LocalSettings::default_path().map_err(|err| anyhow::anyhow!(err))?;
    match std::fs::remove_file(&path) {
        Ok(()) => println!("removed {}", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            println!("no settings file at {}", path.display());
        }
        Err(err) => bail!("failed to remove {}: {err}", path.display()),
    }
    if no_wizard || !super::setup_wizard::can_interact() {
        return Ok(());
    }
    let language = lang.map_or(Language::Zh, LangArg::language);
    if let Some(choices) = super::setup_wizard::run(language)? {
        super::setup_wizard::persist(&choices).map_err(|err| anyhow::anyhow!(err))?;
        println!("saved {}", path.display());
    }
    Ok(())
}

pub(crate) fn ruleset_label(ruleset: Ruleset) -> &'static str {
    match ruleset {
        Ruleset::Chinese => "chinese",
        Ruleset::Japanese => "japanese",
    }
}

/// 时间制的单行摘要。
pub(crate) fn time_summary(settings: &LocalSettings) -> String {
    match settings.time_system {
        TimeSystem::None => String::from("unlimited"),
        TimeSystem::Absolute => format!("absolute {}s", settings.main_ms / 1_000),
        TimeSystem::Byoyomi => format!(
            "byoyomi main {}s + {}s x {}",
            settings.main_ms / 1_000,
            settings.byoyomi_ms / 1_000,
            settings.periods
        ),
        TimeSystem::Fischer => format!(
            "fischer main {}s + {}s/move",
            settings.main_ms / 1_000,
            settings.increment_ms / 1_000
        ),
        TimeSystem::Canadian => format!(
            "canadian main {}s + {}s / {} stones",
            settings.main_ms / 1_000,
            settings.byoyomi_ms / 1_000,
            settings.canadian_stones
        ),
    }
}

/// 打印设置与本地数据位置；缺失文件按默认值展示。
pub(crate) fn settings_show(no_welcome: bool) -> Result<()> {
    let path = LocalSettings::default_path().map_err(|err| anyhow::anyhow!(err))?;
    let exists = path.exists();
    let loaded = LocalSettings::load();
    if let Some(welcome) = welcome_message(exists, no_welcome, loaded.settings.language) {
        print!("{welcome}");
    }
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
    }
    let settings = &loaded.settings;
    println!("settings: {}", path.display());
    println!("version: {}", settings.version);
    println!(
        "engines: {}",
        EngineStore::default_path().map_or_else(
            |_| String::from(engine_config::ENGINES_FILE),
            |path| path.display().to_string()
        )
    );
    println!(
        "board: {}x{} · komi {:.1} · handicap {}",
        settings.board_size, settings.board_size, settings.komi, settings.handicap
    );
    println!("rules: {}", ruleset_label(settings.ruleset));
    println!("time: {}", time_summary(settings));
    println!(
        "time fields: main {}ms · byoyomi {}ms · periods {} · increment {}ms · canadian {} stones",
        settings.main_ms,
        settings.byoyomi_ms,
        settings.periods,
        settings.increment_ms,
        settings.canadian_stones
    );
    println!("language: {}", settings.language.key());
    println!("theme: {}", settings.theme);
    println!(
        "opponent: {}",
        settings.last_opponent.as_deref().unwrap_or("-")
    );
    println!("engine: {}", settings.last_engine.as_deref().unwrap_or("-"));
    println!(
        "coordinates: {}",
        if settings.show_coordinates {
            "on"
        } else {
            "off"
        }
    );
    match local_data::data_dir() {
        Ok(dir) => {
            let games = dir.join(local_data::GAMES_DIR);
            let (entries, warnings) = library::list(&games);
            for warning in warnings {
                eprintln!("warning: {warning}");
            }
            println!("library: {} ({} archived)", games.display(), entries.len());
            println!("profile: {}", dir.join(profile::PROFILE_FILE).display());
            println!("autosave: {}", dir.join(autosave::AUTOSAVE_FILE).display());
        }
        Err(err) => println!("data: unavailable ({err})"),
    }
    Ok(())
}

/// 修改设置并原子保存；无任何参数时拒绝，避免无意义写入。
pub(crate) fn settings_set(changes: SettingsChanges) -> Result<()> {
    if changes.is_empty() {
        bail!(
            "nothing to change; pass --size/--komi/--opponent/--coordinates/--ruleset/--handicap/--time-system/--language/--theme/--engine"
        );
    }
    let loaded = LocalSettings::load();
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
    }
    let settings = apply_settings_changes(loaded.settings, changes)?;
    settings.save().map_err(|err| anyhow::anyhow!(err))?;
    let path = LocalSettings::default_path().map_err(|err| anyhow::anyhow!(err))?;
    println!("saved {}", path.display());
    println!(
        "board: {}x{} · komi {:.1} · handicap {} · rules {} · time {}",
        settings.board_size,
        settings.board_size,
        settings.komi,
        settings.handicap,
        ruleset_label(settings.ruleset),
        time_summary(&settings)
    );
    println!(
        "language {} · theme {} · opponent {} · engine {} · coordinates {}",
        settings.language.key(),
        settings.theme,
        settings.last_opponent.as_deref().unwrap_or("-"),
        settings.last_engine.as_deref().unwrap_or("-"),
        if settings.show_coordinates {
            "on"
        } else {
            "off"
        }
    );
    Ok(())
}

/// 合并命令行改动并校验；对手必须是内置档位 id。
pub(crate) fn apply_settings_changes(
    mut settings: LocalSettings,
    changes: SettingsChanges,
) -> Result<LocalSettings> {
    if let Some(size) = changes.size {
        settings.board_size = size;
    }
    if let Some(komi) = changes.komi {
        settings.komi = komi;
    }
    if let Some(opponent) = changes.opponent {
        let id = opponent.trim();
        if id.is_empty() {
            bail!("--opponent must not be empty");
        }
        let catalog = BotCatalog::builtin();
        if catalog.get(id).is_none() {
            let known = catalog
                .all()
                .iter()
                .map(|profile| profile.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            bail!("unknown opponent '{id}'; known: {known}");
        }
        settings.last_opponent = Some(id.to_owned());
    }
    if let Some(coordinates) = changes.coordinates {
        settings.show_coordinates = coordinates.enabled();
    }
    if let Some(ruleset) = changes.ruleset {
        settings.ruleset = ruleset.ruleset();
    }
    if let Some(handicap) = changes.handicap {
        settings.handicap = handicap;
    }
    if let Some(language) = changes.language {
        settings.language = language.language();
    }
    if let Some(theme) = changes.theme {
        settings.theme = String::from(theme.theme().key());
    }
    if let Some(engine) = changes.engine {
        let engine = engine.trim();
        if engine.is_empty() {
            bail!("--engine must not be empty");
        }
        settings.last_engine = Some(engine.to_owned());
    }
    let time_touched = changes.time_system.is_some()
        || changes.main_time.is_some()
        || changes.byoyomi.is_some()
        || changes.periods.is_some()
        || changes.increment.is_some()
        || changes.stones_per_period.is_some();
    if time_touched {
        if let Some(system) = changes.time_system {
            settings.clear_time();
            settings.time_system = system.system();
        }
        if let Some(main) = changes.main_time {
            settings.main_ms = u64::from(main) * 1_000;
        }
        if let Some(byoyomi) = changes.byoyomi {
            settings.byoyomi_ms = u64::from(byoyomi) * 1_000;
        }
        if let Some(periods) = changes.periods {
            settings.periods = periods;
        }
        if let Some(increment) = changes.increment {
            settings.increment_ms = u64::from(increment) * 1_000;
        }
        if let Some(stones) = changes.stones_per_period {
            settings.canadian_stones = stones;
        }
        settings.normalize_time();
    }
    settings.validate().map_err(|err| anyhow::anyhow!(err))?;
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use weiqi_client::app_core::Language;

    use super::*;
    #[test]
    fn apply_settings_changes_validates_and_merges() {
        let settings = LocalSettings::default();
        let updated = apply_settings_changes(
            settings.clone(),
            SettingsChanges {
                size: Some(13),
                komi: Some(5.5),
                opponent: Some(String::from("novice_20k")),
                coordinates: Some(ToggleArg::Off),
                ruleset: Some(RulesetArg::Japanese),
                handicap: Some(2),
                main_time: Some(300),
                increment: Some(5),
                language: Some(LangArg::En),
                theme: Some(ThemeArg::NoColor),
                engine: Some(String::from("katago")),
                ..SettingsChanges::default()
            },
        )
        .expect("valid changes");
        assert_eq!(updated.board_size, 13);
        assert!((updated.komi - 5.5).abs() < f32::EPSILON);
        assert_eq!(updated.last_opponent.as_deref(), Some("novice_20k"));
        assert!(!updated.show_coordinates);
        assert_eq!(updated.ruleset, Ruleset::Japanese);
        assert_eq!(updated.handicap, 2);
        assert_eq!(updated.time_system, TimeSystem::Fischer);
        assert_eq!(updated.main_ms, 300_000);
        assert_eq!(updated.increment_ms, 5_000);
        assert_eq!(updated.language, Language::En);
        assert_eq!(updated.theme, "no-color");
        assert_eq!(updated.last_engine.as_deref(), Some("katago"));

        assert!(
            apply_settings_changes(
                settings.clone(),
                SettingsChanges {
                    komi: Some(200.0),
                    ..SettingsChanges::default()
                }
            )
            .is_err()
        );
        assert!(
            apply_settings_changes(
                settings.clone(),
                SettingsChanges {
                    komi: Some(f32::NAN),
                    ..SettingsChanges::default()
                }
            )
            .is_err()
        );
        assert!(
            apply_settings_changes(
                settings.clone(),
                SettingsChanges {
                    opponent: Some(String::from("nope")),
                    ..SettingsChanges::default()
                }
            )
            .is_err()
        );
        assert!(
            apply_settings_changes(
                settings,
                SettingsChanges {
                    opponent: Some(String::from("  ")),
                    ..SettingsChanges::default()
                }
            )
            .is_err()
        );
    }
}
