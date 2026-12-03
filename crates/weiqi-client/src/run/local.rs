//! `weiqi local`：本地对局启动、AI 编排与对局循环。

use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use anyhow::{Result, bail};
use weiqi_ai::{AiConfig, AiLevel};
use weiqi_bot::{
    Backend, BotCatalog, BotEngine, BotPlan, BotProfile, EngineAvailability, ProfileStatus, Rank,
    plan_for,
};
use weiqi_client::app_core::{
    App, Effect, EngineEvent, EngineKind, Event, FinishedGame, Language, Theme,
};
use weiqi_client::app_local::LocalApp;
use weiqi_client::autosave;
use weiqi_client::engine_config;
use weiqi_client::engine_service::EngineService;
use weiqi_client::fallback_engine::FallbackEngine;
use weiqi_client::i18n;
use weiqi_client::library::{self, ArchiveMeta};
use weiqi_client::local::StrongestBackend;
use weiqi_client::local_data;
use weiqi_client::local_settings::LocalSettings;
use weiqi_client::profile::{Outcome, Profile};
use weiqi_client::ui;
use weiqi_core::sgf::{GameMetadata, GameRecord};
use weiqi_core::{Color, EndMode, GameConfig, GameState, TimeControl, handicap_points};
use weiqi_engine::{Budget, Engine, EngineError};

use crate::cli::{
    AiLevelArg, HumanColorArg, LangArg, RulesetArg, ThemeArg, TimeSystemArg,
    resolve_local_time_control,
};
use crate::run::engine::load_store;
use crate::run::{
    SessionEvent, TerminalGuard, default_save_path, ensure_external_support, gtp_engine,
    new_terminal, read_session_event, setup_wizard, welcome_message,
};

/// `weiqi local` 的参数集合；避免把十余个字段逐个下传。
pub(crate) struct LocalArgs {
    pub(crate) size: Option<u8>,
    pub(crate) komi: Option<f32>,
    pub(crate) main_time: Option<u32>,
    pub(crate) byoyomi: Option<u32>,
    pub(crate) periods: Option<u32>,
    pub(crate) time_system: Option<TimeSystemArg>,
    pub(crate) increment: Option<u32>,
    pub(crate) stones_per_period: Option<u32>,
    pub(crate) ruleset: Option<RulesetArg>,
    pub(crate) handicap: Option<u8>,
    pub(crate) theme: Option<ThemeArg>,
    pub(crate) ai: bool,
    pub(crate) ai_level: AiLevelArg,
    pub(crate) ai_seed: u64,
    pub(crate) opponent: Option<String>,
    pub(crate) list_opponents: bool,
    pub(crate) select_opponent: bool,
    pub(crate) rank: Option<String>,
    pub(crate) human_color: HumanColorArg,
    pub(crate) save: Option<PathBuf>,
    pub(crate) engine_cmd: Vec<String>,
    pub(crate) continue_game: bool,
    pub(crate) lang: Option<LangArg>,
    pub(crate) no_welcome: bool,
    pub(crate) reset_settings: bool,
}

/// 本地对局入口：`--continue` 走存档恢复，否则按 CLI/最近设置新建对局。
pub(crate) fn run_local_command(mut args: LocalArgs) -> Result<()> {
    if args.list_opponents {
        return print_opponents();
    }
    let rank_filter = resolve_rank_filter(args.rank.as_deref(), args.select_opponent)?;
    if args.continue_game {
        return run_local_continued(&args);
    }
    if args.reset_settings {
        reset_local_settings()?;
    }
    let explicit_setup = args.size.is_some()
        || args.komi.is_some()
        || args.ai
        || args.opponent.is_some()
        || !args.engine_cmd.is_empty()
        || args.ruleset.is_some()
        || args.handicap.is_some()
        || args.time_system.is_some()
        || args.main_time.is_some()
        || args.byoyomi.is_some()
        || args.periods.is_some()
        || args.increment.is_some()
        || args.stones_per_period.is_some()
        || args.select_opponent;
    let settings_exist = LocalSettings::default_path().is_ok_and(|path| path.exists());
    let language = args.lang.map_or_else(
        || LocalSettings::load().settings.language,
        LangArg::language,
    );
    // 选择发生在首启向导之前；`--select-opponent` 视为显式设置，不再弹向导。
    if args.select_opponent {
        if !setup_wizard::can_interact() {
            bail!(i18n::t(
                language,
                "`--select-opponent` 需要交互式终端；请改用 `weiqi local --list-opponents` 查看档位，或 `weiqi local --opponent <id>` 直接指定。",
                "`--select-opponent` needs an interactive terminal; use `weiqi local --list-opponents` to inspect profiles, or pass `weiqi local --opponent <id>`."
            ));
        }
        let Some(id) = select_opponent_interactive(rank_filter, language)? else {
            return Ok(());
        };
        args.opponent = Some(id);
        args.ai = true;
        args.engine_cmd.clear();
    }
    let mut wizard_ran = false;
    if !settings_exist && !args.no_welcome && !explicit_setup && setup_wizard::can_interact() {
        wizard_ran = true;
        if let Some(choices) = setup_wizard::run(language)? {
            if let Err(err) = setup_wizard::persist(&choices) {
                eprintln!("warning: failed to save first-run settings: {err}");
            }
            if choices.opponent.is_some() {
                args.ai = true;
            }
        }
    }
    let loaded = LocalSettings::load();
    if !wizard_ran {
        if let Some(welcome) = welcome_message(settings_exist, args.no_welcome, language) {
            print!("{welcome}");
        }
    }
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
    }
    let resolved = resolve_local_settings(
        args.size,
        args.komi,
        args.ai,
        args.ai_level,
        args.opponent.as_deref(),
        &args.engine_cmd,
        &loaded.settings,
    );
    // 进入 TUI 前完成健康检查；选「设置」或「取消」时不开始对局。
    if let Some(id) = resolved.opponent.as_deref() {
        if !preflight_opponent(id, language)? {
            return Ok(());
        }
    }
    let time_control = local_time_control(&args, &loaded.settings)?;
    let ruleset = args
        .ruleset
        .map_or(loaded.settings.ruleset, RulesetArg::ruleset);
    let handicap = args.handicap.unwrap_or(loaded.settings.handicap);
    let theme = args
        .theme
        .map_or_else(|| loaded.settings.theme(), ThemeArg::theme);
    let config = GameConfig::with_komi(resolved.size, resolved.komi)?
        .with_ruleset(ruleset)
        .with_handicap(handicap)
        .with_end_mode(EndMode::AgreeDeadStones);
    let state = local_state(&config)?;
    let mut setup = prepare_local_setup(
        config.size,
        config.komi,
        args.ai_level,
        args.ai_seed,
        args.ai,
        &args.engine_cmd,
        resolved.opponent.clone(),
    )?;
    if let Some(warning) = loaded.warning.clone() {
        setup.notices.push(warning);
    }
    // 仅在引擎/对局准备成功后写回最近设置，失败启动不污染配置。
    persist_local_settings(
        &loaded.settings,
        &config,
        time_control,
        language,
        theme,
        resolved.persist_opponent,
        setup.last_engine.clone(),
        loaded.settings.show_coordinates,
    );
    let mut app = LocalApp::with_ai_state(
        config,
        time_control,
        setup.ai,
        args.human_color.color(),
        state,
    );
    app.set_coordinates(loaded.settings.show_coordinates);
    app.set_language(language);
    app.set_theme(theme);
    let outcome = run_local_session(app, setup, args.save, true, false)?;
    run_review_after(outcome, language, theme)
}

/// `--reset-settings`：删除 `settings.json`，让首启向导在本次启动重新出现。
fn reset_local_settings() -> Result<()> {
    let path = LocalSettings::default_path().map_err(|err| anyhow::anyhow!(err))?;
    match std::fs::remove_file(&path) {
        Ok(()) => println!("reset local settings: {}", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => bail!("failed to remove {}: {err}", path.display()),
    }
    Ok(())
}

/// 根据设置/CLI 解析本地时间制；无任何时间参数时沿用设置。
pub(crate) fn local_time_control(
    args: &LocalArgs,
    settings: &LocalSettings,
) -> Result<TimeControl> {
    let explicit = args.time_system.is_some()
        || args.main_time.is_some()
        || args.byoyomi.is_some()
        || args.periods.is_some()
        || args.increment.is_some()
        || args.stones_per_period.is_some();
    if !explicit {
        return Ok(settings.time_control());
    }
    resolve_local_time_control(
        args.main_time.unwrap_or(0),
        args.byoyomi.unwrap_or(0),
        args.periods.unwrap_or(0),
        args.time_system,
        args.increment.unwrap_or(0),
        args.stones_per_period.unwrap_or(0),
    )
}

/// 按配置构造初始局面；让子局在星位摆黑子并由白先。
pub(crate) fn local_state(config: &GameConfig) -> Result<GameState> {
    if config.handicap == 0 {
        return Ok(GameState::new(config.clone()));
    }
    let stones = handicap_points(config.size, config.handicap);
    if stones.is_empty() {
        bail!(
            "handicap {} is not supported on a {}x{} board",
            config.handicap,
            config.size,
            config.size
        );
    }
    GameState::new_with_setup(config.clone(), &stones, &[], Color::White)
        .map_err(|err| anyhow::anyhow!("cannot place handicap stones: {err}"))
}

/// 从自动存档恢复并继续本地对局。
pub(crate) fn run_local_continued(args: &LocalArgs) -> Result<()> {
    if args.size.is_some()
        || args.komi.is_some()
        || args.main_time.is_some()
        || args.byoyomi.is_some()
        || args.periods.is_some()
        || args.time_system.is_some()
        || args.increment.is_some()
        || args.stones_per_period.is_some()
        || args.ruleset.is_some()
        || args.handicap.is_some()
        || args.opponent.is_some()
        || args.ai
        || !args.engine_cmd.is_empty()
    {
        eprintln!(
            "warning: --continue restores the saved board, clocks and opponent; board/opponent/time flags are ignored"
        );
    }
    let loaded = autosave::AutosaveFile::load();
    let mut notices = Vec::new();
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
        notices.push(warning.clone());
    }
    let Some(saved) = loaded.saved else {
        bail!("no saved game to continue; start one with `weiqi local --opponent <id>`");
    };
    let saved = saved
        .restore()
        .map_err(|err| anyhow::anyhow!("cannot continue saved game: {err}"))?;

    let mut setup = match saved.opponent.as_deref() {
        Some(id) => match prepare_local_setup(
            saved.config.size,
            saved.config.komi,
            args.ai_level,
            args.ai_seed,
            true,
            &[],
            Some(id.to_owned()),
        ) {
            Ok(setup) => setup,
            Err(err) => {
                let warning =
                    format!("saved opponent '{id}' unavailable ({err}); continuing hot-seat");
                eprintln!("warning: {warning}");
                notices.push(warning);
                prepare_local_setup(
                    saved.config.size,
                    saved.config.komi,
                    args.ai_level,
                    args.ai_seed,
                    false,
                    &[],
                    None,
                )?
            }
        },
        None => prepare_local_setup(
            saved.config.size,
            saved.config.komi,
            args.ai_level,
            args.ai_seed,
            false,
            &[],
            None,
        )?,
    };

    let loaded_settings = LocalSettings::load();
    if let Some(warning) = &loaded_settings.warning {
        eprintln!("warning: {warning}");
        notices.push(warning.clone());
    }
    let language = args
        .lang
        .map_or(loaded_settings.settings.language, LangArg::language);
    let theme = args
        .theme
        .map_or_else(|| loaded_settings.settings.theme(), ThemeArg::theme);
    persist_local_settings(
        &loaded_settings.settings,
        &saved.config,
        saved.control,
        language,
        theme,
        saved.opponent.clone(),
        setup.last_engine.clone(),
        loaded_settings.settings.show_coordinates,
    );
    let mut app = LocalApp::resume(
        saved.config,
        saved.control,
        setup.ai,
        saved.human,
        saved.game,
        saved.clock,
    );
    app.set_coordinates(loaded_settings.settings.show_coordinates);
    app.set_language(language);
    app.set_theme(theme);
    setup.notices.splice(0..0, notices);
    let outcome = run_local_session(app, setup, args.save.clone(), true, false)?;
    run_review_after(outcome, language, theme)
}

/// 纯 Rust 提示档位：热座与无分析引擎时兜底。
pub(crate) const HINT_PROFILE_ID: &str = "kyu_10k";

/// 本地对局启动前解析好的引擎与对手标签。
pub(crate) struct LocalSetup {
    pub(crate) ai: Option<AiConfig>,
    pub(crate) move_engine: Option<Box<dyn Engine + Send>>,
    pub(crate) hint_engine: Option<Box<dyn Engine + Send>>,
    pub(crate) opponent_label: Option<String>,
    /// 对手展示名与估算等级（球员栏使用）。
    pub(crate) opponent_name: Option<String>,
    pub(crate) opponent_rank: Option<String>,
    /// 实际使用的对手档位 id（降级后为生效档位）；热座为 `None`。
    pub(crate) opponent_id: Option<String>,
    /// 走子请求预算；来自生效档位，热座使用默认值。
    pub(crate) move_budget: Budget,
    /// 包装引擎首次回退时的通知，供主循环转成状态栏提示。
    pub(crate) fallback_notices: Receiver<String>,
    /// 启动阶段需要进入状态栏的降级/回退说明。
    pub(crate) notices: Vec<String>,
    /// 实际使用的外部引擎记录名；纯 Rust/热座为 `None`。
    pub(crate) last_engine: Option<String>,
    /// 状态栏常驻的当前最强后端。
    pub(crate) strongest: Option<StrongestBackend>,
}

/// 本地对局启动参数：显式 CLI > 最近设置 > 默认（19 路 / 7.5 贴目）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedLocalSettings {
    /// 生效的棋盘尺寸。
    pub(crate) size: u8,
    /// 生效的贴目。
    pub(crate) komi: f32,
    /// 传给对局编排的档位 id；`None` 表示沿用旧版 `--ai` 或热座路径。
    pub(crate) opponent: Option<String>,
    /// 启动成功后写回的最近对手；`None` 表示保留已保存的对手。
    pub(crate) persist_opponent: Option<String>,
}

/// 合并 CLI 参数与已保存设置。
///
/// 棋盘尺寸与贴目按「显式 CLI > 设置 > 默认」解析；仅在 `--ai` 且未显式给
/// `--opponent` 时恢复最近对手，避免热座对局因设置而意外开启 AI。
pub(crate) fn resolve_local_settings(
    cli_size: Option<u8>,
    cli_komi: Option<f32>,
    ai: bool,
    ai_level: AiLevelArg,
    explicit_opponent: Option<&str>,
    engine_cmd: &[String],
    settings: &LocalSettings,
) -> ResolvedLocalSettings {
    let size = cli_size.unwrap_or(settings.board_size);
    let komi = cli_komi.unwrap_or(settings.komi);
    let ai_active = ai || !engine_cmd.is_empty() || explicit_opponent.is_some();
    let restored = if ai {
        settings.last_opponent.clone()
    } else {
        None
    };
    let opponent = match explicit_opponent {
        Some(id) => Some(id.to_owned()),
        None => restored.clone(),
    };
    let persist_opponent = if let Some(id) = explicit_opponent {
        Some(id.to_owned())
    } else if ai_active {
        Some(restored.unwrap_or_else(|| legacy_profile_id(ai_level).to_owned()))
    } else {
        None
    };
    ResolvedLocalSettings {
        size,
        komi,
        opponent,
        persist_opponent,
    }
}

/// 保存本次本地设置；失败只警告，不阻止对局。
///
/// 只在引擎/对局准备成功后调用，确保启动失败不会覆盖最近设置。
#[allow(clippy::too_many_arguments)]
pub(crate) fn persist_local_settings(
    previous: &LocalSettings,
    config: &GameConfig,
    time_control: TimeControl,
    language: Language,
    theme: Theme,
    opponent: Option<String>,
    engine: Option<String>,
    coordinates: bool,
) {
    let mut settings = previous.clone();
    settings.board_size = config.size;
    settings.komi = config.komi;
    settings.ruleset = config.ruleset;
    settings.handicap = config.handicap;
    settings.show_coordinates = coordinates;
    settings.language = language;
    settings.theme = String::from(theme.key());
    settings.set_time_control(time_control);
    if let Some(opponent) = opponent {
        settings.last_opponent = Some(opponent);
    }
    if let Some(engine) = engine {
        settings.last_engine = Some(engine);
    }
    if let Err(err) = settings.save() {
        eprintln!("warning: failed to save local settings: {err}");
    }
}

/// 解析 `--opponent` / 旧版 `--ai` 参数，准备走子与提示引擎。
///
/// 档位不可用或启动失败时降级到纯 Rust 档位；提示引擎缺失时回退
/// [`HINT_PROFILE_ID`]，保证本地 `h` 始终可用。
pub(crate) fn prepare_local_setup(
    size: u8,
    komi: f32,
    ai_level: AiLevelArg,
    seed: u64,
    ai: bool,
    engine_cmd: &[String],
    opponent: Option<String>,
) -> Result<LocalSetup> {
    let store = load_store();
    let catalog = BotCatalog::builtin();
    let availability = store.availability();
    let strongest = Some(strongest_backend(availability));
    let hint_profile = builtin_profile(&catalog, HINT_PROFILE_ID)?;
    // 走子与提示两个包装引擎共用同一通知通道，主循环统一排空。
    let (notice_tx, notice_rx) = mpsc::channel();
    let mut notices = Vec::new();

    if let Some(id) = opponent {
        if !engine_cmd.is_empty() {
            startup_warning(
                &mut notices,
                "--opponent takes precedence; ignoring --engine-cmd",
            );
        }
        let mut plan = resolve_opponent(&catalog, &id, availability)?;
        if let Some(reason) = &plan.reason {
            startup_warning(&mut notices, reason.clone());
        }
        let move_engine =
            match engine_config::prepare_engine(&plan.profile, &store, size, komi, seed) {
                Ok(engine) => engine,
                Err(err) => {
                    startup_warning(&mut notices, err);
                    let fallback = resolve_opponent(
                        &catalog,
                        &id,
                        EngineAvailability {
                            katago: false,
                            human_sl: false,
                        },
                    )?;
                    if let Some(reason) = &fallback.reason {
                        startup_warning(&mut notices, reason.clone());
                    }
                    let engine =
                        engine_config::prepare_engine(&fallback.profile, &store, size, komi, seed)
                            .map_err(|err| {
                                anyhow::anyhow!("failed to start fallback opponent: {err}")
                            })?;
                    plan = fallback;
                    engine
                }
            };
        let move_engine = if plan.profile.requires_engine() {
            with_fallback(
                move_engine,
                &catalog,
                &plan.profile.id,
                opponent_label(&plan.profile, plan.reason.as_deref()),
                seed,
                Some(notice_tx.clone()),
            )?
        } else {
            move_engine
        };
        let hint_engine: Box<dyn Engine + Send> = if plan.profile.requires_engine() {
            match engine_config::prepare_analysis_engine(&plan.profile, &store, size, komi) {
                Ok(engine) => with_fallback(
                    engine,
                    &catalog,
                    &plan.profile.id,
                    opponent_label(&plan.profile, plan.reason.as_deref()),
                    seed,
                    Some(notice_tx.clone()),
                )?,
                Err(err) => {
                    startup_warning(
                        &mut notices,
                        format!("hint engine unavailable ({err}); using pure-Rust hints"),
                    );
                    bot_hint_engine(&hint_profile, seed)
                }
            }
        } else {
            bot_hint_engine(&hint_profile, seed)
        };
        let last_engine = store
            .enabled_record(&plan.profile.backend)
            .filter(|_| plan.profile.requires_engine())
            .map(|record| record.name.clone());
        return Ok(LocalSetup {
            ai: Some(AiConfig {
                level: AiLevel::Normal,
                seed,
            }),
            move_engine: Some(move_engine),
            hint_engine: Some(hint_engine),
            opponent_label: Some(opponent_label(&plan.profile, plan.reason.as_deref())),
            opponent_name: Some(plan.profile.name.clone()),
            opponent_rank: Some(plan.profile.rank.to_string()),
            opponent_id: Some(plan.profile.id.clone()),
            move_budget: plan.profile.budget,
            fallback_notices: notice_rx,
            notices,
            last_engine,
            strongest,
        });
    }

    // 旧版 `--ai` / `--ai-level` / `--engine-cmd`：映射到内置纯 Rust 档位。
    if ai || !engine_cmd.is_empty() {
        ensure_external_support(engine_cmd, "--engine-cmd")?;
        let profile = builtin_profile(&catalog, legacy_profile_id(ai_level))?;
        let (move_engine, label) = if engine_cmd.is_empty() {
            (
                Box::new(BotEngine::new(profile.clone(), seed)) as Box<dyn Engine + Send>,
                opponent_label(&profile, None),
            )
        } else {
            match gtp_engine(engine_cmd, size, komi) {
                Ok(engine) => (
                    with_fallback(
                        engine,
                        &catalog,
                        &profile.id,
                        format!("{} (gtp)", profile.id),
                        seed,
                        Some(notice_tx.clone()),
                    )?,
                    format!("{} ({}, gtp)", profile.id, profile.rank),
                ),
                Err(err) => {
                    startup_warning(
                        &mut notices,
                        format!("external engine unavailable ({err}); using {}", profile.id),
                    );
                    let reason = format!("external engine unavailable: {err}");
                    (
                        Box::new(BotEngine::new(profile.clone(), seed)) as Box<dyn Engine + Send>,
                        opponent_label(&profile, Some(&reason)),
                    )
                }
            }
        };
        return Ok(LocalSetup {
            ai: Some(AiConfig {
                level: ai_level.level(),
                seed,
            }),
            move_engine: Some(move_engine),
            hint_engine: Some(bot_hint_engine(&hint_profile, seed)),
            opponent_label: Some(label),
            opponent_name: Some(profile.name.clone()),
            opponent_rank: Some(profile.rank.to_string()),
            opponent_id: Some(profile.id.clone()),
            move_budget: profile.budget,
            fallback_notices: notice_rx,
            notices,
            last_engine: None,
            strongest,
        });
    }

    // 热座：没有走子引擎，但提示仍用纯 Rust 档位。
    Ok(LocalSetup {
        ai: None,
        move_engine: None,
        hint_engine: Some(bot_hint_engine(&hint_profile, seed)),
        opponent_label: None,
        opponent_name: None,
        opponent_rank: None,
        opponent_id: None,
        move_budget: Budget::default(),
        fallback_notices: notice_rx,
        notices,
        last_engine: None,
        strongest,
    })
}

/// 当前可用后端的「最强」标签；纯 Rust 始终可用。
pub(crate) fn strongest_backend(availability: EngineAvailability) -> StrongestBackend {
    if availability.katago {
        StrongestBackend::KataGo
    } else if availability.human_sl {
        StrongestBackend::HumanSl
    } else {
        StrongestBackend::PureRust
    }
}

/// 对局前健康检查提示：请求档位需要外部引擎但当前不可用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HealthPrompt {
    /// 用户请求的档位。
    pub(crate) requested_id: String,
    pub(crate) requested_rank: String,
    pub(crate) requested_backend: String,
    /// 当前会自动降级到的纯 Rust 档位。
    pub(crate) fallback_id: String,
    pub(crate) fallback_rank: String,
}

/// 健康检查三选一。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HealthChoice {
    /// 设置/导入引擎后重新开始。
    Setup,
    /// 降级到可用纯 Rust 档位继续。
    Degrade,
    /// 取消对局。
    Cancel,
}

/// 纯决策：请求档位不可用时返回提示；可用或未知档位返回 `None`。
pub(crate) fn health_prompt(
    catalog: &BotCatalog,
    requested_id: &str,
    availability: EngineAvailability,
) -> Option<HealthPrompt> {
    let plan = plan_for(catalog, requested_id, availability)?;
    let degraded_id = plan.degraded_from.as_ref()?;
    let requested = catalog.get(degraded_id)?;
    Some(HealthPrompt {
        requested_id: requested.id.clone(),
        requested_rank: requested.rank.to_string(),
        requested_backend: backend_label(&requested.backend).to_owned(),
        fallback_id: plan.profile.id.clone(),
        fallback_rank: plan.profile.rank.to_string(),
    })
}

/// 纯决策：解析交互输入；空行与 `2` 表示降级。
pub(crate) fn parse_health_choice(input: &str) -> Option<HealthChoice> {
    match input.trim() {
        "1" | "s" | "S" => Some(HealthChoice::Setup),
        "" | "2" | "d" | "D" => Some(HealthChoice::Degrade),
        "3" | "c" | "C" => Some(HealthChoice::Cancel),
        _ => None,
    }
}

/// 进入 TUI 前完成健康检查；返回 `false` 表示不开始对局。
///
/// 非 TTY（管道/CI）保持既有行为：自动降级，不阻塞。
fn preflight_opponent(requested_id: &str, lang: Language) -> Result<bool> {
    let store = load_store();
    let catalog = BotCatalog::builtin();
    let Some(prompt) = health_prompt(&catalog, requested_id, store.availability()) else {
        return Ok(true);
    };
    if !setup_wizard::can_interact() {
        return Ok(true);
    }
    match lang {
        Language::Zh => {
            println!(
                "对局前健康检查：对手 {}（{}，{}）需要外部引擎，但当前不可用。",
                prompt.requested_id, prompt.requested_rank, prompt.requested_backend
            );
            println!("  1) 设置/导入引擎后重新开始");
            println!(
                "  2) 降级到纯 Rust 档位 {}（{}）继续",
                prompt.fallback_id, prompt.fallback_rank
            );
            println!("  3) 取消对局");
        }
        Language::En => {
            println!(
                "pre-game health check: opponent {} ({}, {}) needs an external engine, but none is available.",
                prompt.requested_id, prompt.requested_rank, prompt.requested_backend
            );
            println!("  1) set up/import an engine, then start again");
            println!(
                "  2) degrade to pure-Rust {} ({}) and continue",
                prompt.fallback_id, prompt.fallback_rank
            );
            println!("  3) cancel");
        }
    }
    loop {
        print!(
            "{} ",
            i18n::t(
                lang,
                "选择 [1/2/3]（回车 = 降级）:",
                "choose [1/2/3] (Enter = degrade):"
            )
        );
        io::stdout().flush()?;
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            return Ok(false);
        }
        if let Some(choice) = parse_health_choice(&line) {
            return Ok(match choice {
                HealthChoice::Degrade => true,
                HealthChoice::Setup => {
                    print_health_setup_guidance(lang, &prompt);
                    false
                }
                HealthChoice::Cancel => {
                    println!("{}", i18n::t(lang, "已取消对局。", "game cancelled."));
                    false
                }
            });
        }
        println!(
            "{}",
            i18n::t(
                lang,
                "输入无效，请输入 1、2 或 3。",
                "invalid choice; enter 1, 2 or 3."
            )
        );
    }
}

/// 选「设置」时打印可执行指引，然后让用户重新开始。
fn print_health_setup_guidance(lang: Language, prompt: &HealthPrompt) {
    match lang {
        Language::Zh => println!("需要 {}。可执行：", prompt.requested_backend),
        Language::En => println!("{} is required. Options:", prompt.requested_backend),
    }
    println!("  weiqi engine discover");
    println!("  weiqi engine setup --from-dir <dir>");
    println!("  weiqi engine setup --url <https-url> --sha256 <hex> --name <name>");
    crate::run::engine::print_download_instructions();
    match lang {
        Language::Zh => println!(
            "完成后重新开始：weiqi local --opponent {}",
            prompt.requested_id
        ),
        Language::En => println!(
            "then restart: weiqi local --opponent {}",
            prompt.requested_id
        ),
    }
}

/// 启动阶段警告：同时写到 stderr 并记入状态栏通知。
pub(crate) fn startup_warning(notices: &mut Vec<String>, message: impl Into<String>) {
    let message = message.into();
    eprintln!("warning: {message}");
    notices.push(message);
}

/// 旧版难度到内置档位的兼容映射。
pub(crate) fn legacy_profile_id(level: AiLevelArg) -> &'static str {
    match level {
        AiLevelArg::Easy => "beginner_25k",
        AiLevelArg::Normal => "novice_20k",
        AiLevelArg::Hard => "kyu_10k",
    }
}

/// 按可用性解析对手档位，未知 id 返回可操作错误。
pub(crate) fn resolve_opponent(
    catalog: &BotCatalog,
    id: &str,
    availability: EngineAvailability,
) -> Result<BotPlan> {
    plan_for(catalog, id, availability).ok_or_else(|| {
        anyhow::anyhow!("unknown opponent '{id}'; run `weiqi local --list-opponents`")
    })
}

pub(crate) fn builtin_profile(catalog: &BotCatalog, id: &str) -> Result<BotProfile> {
    catalog
        .get(id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("missing builtin opponent '{id}'"))
}

pub(crate) fn bot_hint_engine(profile: &BotProfile, seed: u64) -> Box<dyn Engine + Send> {
    Box::new(BotEngine::new(profile.clone(), seed))
}

/// 为主引擎包一层纯 Rust 兜底；兜底档位取 `id` 最近的纯 Rust 档位。
///
/// 只包装启动成功的外部引擎（KataGo / Human SL / 旧版 GTP）；启动失败仍走
/// 调用方已有的降级路径。
pub(crate) fn with_fallback(
    primary: Box<dyn Engine + Send>,
    catalog: &BotCatalog,
    id: &str,
    label: String,
    seed: u64,
    notice: Option<Sender<String>>,
) -> Result<Box<dyn Engine + Send>> {
    let fallback = plan_for(
        catalog,
        id,
        EngineAvailability {
            katago: false,
            human_sl: false,
        },
    )
    .map(|plan| plan.profile)
    .ok_or_else(|| anyhow::anyhow!("missing pure-Rust fallback for '{id}'"))?;
    let engine = match notice {
        Some(notice) => {
            FallbackEngine::new_with_notice(primary, BotEngine::new(fallback, seed), label, notice)
        }
        None => FallbackEngine::new(primary, BotEngine::new(fallback, seed), label),
    };
    Ok(Box::new(engine))
}

pub(crate) fn backend_label(backend: &Backend) -> &'static str {
    match backend {
        Backend::Heuristic { .. } => "heuristic",
        Backend::KataGo { .. } => "katago",
        Backend::HumanSl { .. } => "human-sl",
    }
}

/// 状态栏标签：`id (rank, backend)`；降级时追加 `| degraded: <原因>`。
///
/// 降级原因只在 TUI 状态栏第一行展示，避免进入备用屏幕后警告不可见；
/// 正常路径传入 `None` 时不出现 `degraded` 字样。
pub(crate) fn opponent_label(profile: &BotProfile, degraded_reason: Option<&str>) -> String {
    let mut label = format!(
        "{} ({}, {})",
        profile.id,
        profile.rank,
        backend_label(&profile.backend)
    );
    if let Some(reason) = degraded_reason {
        label.push_str(&format!(" | degraded: {reason}"));
    }
    label
}

/// `--list-opponents` 表头；`EST RANK` 明确为估算等级。
pub(crate) fn opponents_header() -> String {
    format!(
        "{:<16} {:<10} {:<14} STATUS\nEST RANK 为估算等级（estimated），实际棋力取决于所配置的引擎与模型。",
        "ID", "EST RANK", "BACKEND"
    )
}

/// 打印内置档位表后退出。
pub(crate) fn print_opponents() -> Result<()> {
    let store = load_store();
    let catalog = BotCatalog::builtin();
    print!("{}", opponents_table(&catalog, store.availability()));
    Ok(())
}

/// 档位表文本（含表头），打印与测试共用同一格式。
pub(crate) fn opponents_table(catalog: &BotCatalog, availability: EngineAvailability) -> String {
    let mut table = opponents_header();
    table.push('\n');
    for profile in catalog.all() {
        let status = if profile.backend.is_available(availability) {
            "available"
        } else {
            "needs engine"
        };
        // `Rank` 的 `Display` 不处理宽度，先转成字符串保证与表头对齐。
        let rank = profile.rank.to_string();
        table.push_str(&format!(
            "{:<16} {:<10} {:<14} {}\n",
            profile.id,
            rank,
            backend_label(&profile.backend),
            status
        ));
    }
    table
}

/// 档位选择器的等级筛选：全部级位、全部段位或某个具体估算等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RankFilter {
    /// 所有级位（`Rank::Value` 为负）。
    Kyu,
    /// 所有段位（`Rank::Value` 为正）。
    Dan,
    /// 特定估算等级，如 `15k`、`5d`、`max`。
    Exact(Rank),
}

impl RankFilter {
    /// 估算等级是否满足该筛选。
    pub(crate) fn matches(self, rank: Rank) -> bool {
        match self {
            Self::Kyu => matches!(rank, Rank::Value(value) if value < 0),
            Self::Dan => matches!(rank, Rank::Value(value) if value > 0),
            Self::Exact(target) => rank == target,
        }
    }

    /// 筛选条件的展示文本，如 `k`、`d`、`15k`、`max`。
    pub(crate) fn label(self) -> String {
        match self {
            Self::Kyu => String::from("k"),
            Self::Dan => String::from("d"),
            Self::Exact(rank) => rank.to_string(),
        }
    }
}

/// 解析 `15k`、`5d`、`max`、`k`（全部级位）、`d`（全部段位）。
pub(crate) fn parse_rank_filter(input: &str) -> Option<RankFilter> {
    match input.trim() {
        "k" | "K" => Some(RankFilter::Kyu),
        "d" | "D" => Some(RankFilter::Dan),
        token => Rank::from_token(token).map(RankFilter::Exact),
    }
}

/// 校验 `--rank` 与 `--select-opponent` 的搭配并解析筛选。
pub(crate) fn resolve_rank_filter(
    rank: Option<&str>,
    select_opponent: bool,
) -> Result<Option<RankFilter>> {
    let Some(raw) = rank else {
        return Ok(None);
    };
    if !select_opponent {
        bail!(
            "`--rank` only applies with `--select-opponent`; try `weiqi local --select-opponent --rank {raw}` or `weiqi local --opponent <id>`"
        );
    }
    parse_rank_filter(raw).map(Some).ok_or_else(|| {
        anyhow::anyhow!("invalid rank filter '{raw}'; expected 15k, 5d, k, d or max")
    })
}

/// 按筛选保留档位；`None` 表示不过滤。
pub(crate) fn filter_statuses(
    statuses: &[ProfileStatus],
    filter: Option<RankFilter>,
) -> Vec<&ProfileStatus> {
    statuses
        .iter()
        .filter(|status| filter.is_none_or(|filter| filter.matches(status.rank)))
        .collect()
}

fn budget_value(value: Option<u32>) -> String {
    value.map_or_else(|| String::from("-"), |value| value.to_string())
}

/// 预算展示：纯 Rust 显示 `level=...`，外部引擎显示 `visits=... time=...ms`。
pub(crate) fn budget_label(status: &ProfileStatus) -> String {
    match &status.backend {
        Backend::Heuristic { level } => format!("level={level:?}"),
        Backend::KataGo {
            visits, time_ms, ..
        }
        | Backend::HumanSl {
            visits, time_ms, ..
        } => {
            format!(
                "visits={} time={}ms",
                budget_value(*visits),
                budget_value(*time_ms)
            )
        }
    }
}

/// 选择器的一次输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SelectorInput {
    /// 1-based 序号。
    Index(usize),
    /// 档位 id。
    Id(String),
    /// 重新筛选。
    Filter(RankFilter),
    /// 空行或 `q`：取消对局。
    Cancel,
}

/// 解析选择器输入；序号越界或其他非法输入返回 `None`。
pub(crate) fn parse_selector_input(input: &str, count: usize) -> Option<SelectorInput> {
    let token = input.trim();
    if token.is_empty() || token.eq_ignore_ascii_case("q") {
        return Some(SelectorInput::Cancel);
    }
    if let Ok(index) = token.parse::<usize>() {
        return (1..=count)
            .contains(&index)
            .then_some(SelectorInput::Index(index));
    }
    // `max` 同时是档位 id，优先按 id 处理；筛选不接受 `max` 的交互输入。
    if token.eq_ignore_ascii_case("max") {
        return Some(SelectorInput::Id(token.to_owned()));
    }
    if let Some(filter) = parse_rank_filter(token) {
        return Some(SelectorInput::Filter(filter));
    }
    if token
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Some(SelectorInput::Id(token.to_owned()));
    }
    None
}

/// 文本的终端显示宽度；中文等宽字符按 2 列计。
fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

/// 右侧补空格到指定显示宽度；超宽不截断，原样返回。
fn pad_display(text: &str, width: usize) -> String {
    let current = display_width(text);
    if current >= width {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + (width - current));
    out.push_str(text);
    for _ in 0..(width - current) {
        out.push(' ');
    }
    out
}

/// 当前筛选展示行：`筛选: 全部（N 个档位）` / `filter: all (N profiles)`。
fn filter_line(filter: Option<RankFilter>, count: usize, lang: Language) -> String {
    let label = filter.map_or_else(
        || i18n::t(lang, "全部", "all").to_owned(),
        RankFilter::label,
    );
    match lang {
        Language::Zh => format!("筛选: {label}（{count} 个档位）"),
        Language::En => format!("filter: {label} ({count} profiles)"),
    }
}

/// 渲染选择器列表；等级列明确标注为估算值，按显示宽度对齐中英文档位名。
pub(crate) fn render_selector(
    statuses: &[&ProfileStatus],
    filter: Option<RankFilter>,
    lang: Language,
) -> String {
    let mut out = filter_line(filter, statuses.len(), lang);
    out.push('\n');
    let index_header = i18n::t(lang, "序", "No.");
    out.push_str(&format!(
        "{}{}) {} {} {} {} {} {}\n",
        " ".repeat(3usize.saturating_sub(display_width(index_header))),
        index_header,
        pad_display(i18n::t(lang, "ID", "ID"), 16),
        pad_display(i18n::t(lang, "名称", "NAME"), 18),
        pad_display(
            i18n::t(lang, "估算等级(estimated)", "EST RANK (estimated)"),
            20
        ),
        pad_display(i18n::t(lang, "后端", "BACKEND"), 11),
        pad_display(i18n::t(lang, "预算", "BUDGET"), 26),
        i18n::t(lang, "可用性", "STATUS"),
    ));
    if statuses.is_empty() {
        out.push_str(i18n::t(
            lang,
            "  （没有匹配的档位；试试 15k、5d、k 或 d）\n",
            "  (no matching profiles; try 15k, 5d, k or d)\n",
        ));
    }
    for (index, status) in statuses.iter().enumerate() {
        let availability = if status.available {
            i18n::t(lang, "可用", "available").to_owned()
        } else {
            format!(
                "{}: {}",
                i18n::t(lang, "需要引擎 needs engine", "needs engine"),
                status.degradation_reason.as_deref().unwrap_or("-")
            )
        };
        out.push_str(&format!(
            "{:>3}) {} {} {} {} {} {}\n",
            index + 1,
            pad_display(&status.id, 16),
            pad_display(status.display_name(lang == Language::En), 18),
            pad_display(&status.rank.to_string(), 20),
            pad_display(backend_label(&status.backend), 11),
            pad_display(&budget_label(status), 26),
            availability
        ));
    }
    out.push_str(i18n::t(
        lang,
        "输入序号或档位 id 选择；输入 15k/5d/k/d 重新筛选；回车或 q 取消。\n",
        "enter a number or profile id; 15k/5d/k/d re-filters; Enter or q cancels.\n",
    ));
    out
}

/// 选中不可用档位时给出可行动警告；健康检查/启动阶段仍会照常降级。
fn warn_unavailable(status: &ProfileStatus, lang: Language) {
    if status.available {
        return;
    }
    let reason = status.degradation_reason.as_deref().unwrap_or("-");
    let message = match lang {
        Language::Zh => format!(
            "警告：档位 {} 当前不可用（{reason}）；将在对局前健康检查或启动时自动降级。",
            status.id
        ),
        Language::En => format!(
            "warning: opponent {} is unavailable ({reason}); it will degrade during the pre-game health check or startup.",
            status.id
        ),
    };
    println!("{message}");
}

/// 交互式档位选择；返回 `Some(id)` 选中，`None` 取消。
fn select_opponent_interactive(
    mut filter: Option<RankFilter>,
    lang: Language,
) -> Result<Option<String>> {
    let store = load_store();
    let statuses = BotCatalog::builtin().statuses(store.availability());
    loop {
        let visible = filter_statuses(&statuses, filter);
        print!("{}", render_selector(&visible, filter, lang));
        print!("{}", i18n::t(lang, "选择: ", "select: "));
        io::stdout().flush()?;
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            return Ok(None);
        }
        match parse_selector_input(&line, visible.len()) {
            Some(SelectorInput::Cancel) => {
                println!("{}", i18n::t(lang, "已取消对局。", "game cancelled."));
                return Ok(None);
            }
            Some(SelectorInput::Filter(next)) => filter = Some(next),
            Some(SelectorInput::Index(index)) => {
                let status = visible[index - 1];
                warn_unavailable(status, lang);
                return Ok(Some(status.id.clone()));
            }
            Some(SelectorInput::Id(id)) => {
                let Some(status) = statuses.iter().find(|status| status.id == id) else {
                    println!(
                        "{}",
                        i18n::t(
                            lang,
                            "没有该档位 id，请重试。",
                            "unknown profile id; try again."
                        )
                    );
                    continue;
                };
                warn_unavailable(status, lang);
                return Ok(Some(status.id.clone()));
            }
            None => println!(
                "{}",
                i18n::t(
                    lang,
                    "输入无效，请输入序号、档位 id 或 15k/5d/k/d。",
                    "invalid input; enter a number, profile id or 15k/5d/k/d."
                )
            ),
        }
    }
}

/// 结果页复盘的载荷：棋谱、元数据、归档路径与可复用的分析引擎。
pub(crate) struct ReviewOutcome {
    pub record: GameRecord,
    pub metadata: GameMetadata,
    /// 已归档的 SGF 路径；复盘优先读取它，缺失时用内存棋谱。
    pub archived: Option<PathBuf>,
    /// 复用对局中的提示/分析引擎；`None` 时复盘进入导航模式。
    pub analysis: Option<EngineService>,
}

/// 本地会话结束方式。
pub(crate) enum LocalOutcome {
    /// 用户退出。
    Quit,
    /// 结果页按 `r`：复盘刚结束的这局棋。
    Review(Box<ReviewOutcome>),
}

/// 本地会话的持久化上下文：自动存档路径、对手与执子颜色。
pub(crate) struct LocalTrace {
    autosave_path: Option<PathBuf>,
    opponent_id: Option<String>,
    human: Color,
    /// 已归档的会话序号；`n` 再来一局后序号递增，可再次归档。
    finished: Option<u64>,
    /// 本会话已归档的 SGF 路径；结果页复盘优先读取它。
    archived: Option<PathBuf>,
    /// 是否归档棋谱、更新档案与写自动存档；练习/错题重试为 `false`。
    persist: bool,
}

/// 执行本地对局的副作用；返回会话结束方式（退出或复盘）。
///
/// `Analyze` 投递到提示服务，`Genmove` 投递到走子服务；对应服务缺失时
/// 立即回填 `Unavailable`，避免应用一直等待而卡死。自动存档与终局归档
/// 在每次状态变化后由本函数写入磁盘。
pub(crate) fn drain_local(
    app: &mut LocalApp,
    effects: Vec<Effect>,
    move_service: Option<&EngineService>,
    hint_service: Option<&EngineService>,
    trace: &mut LocalTrace,
) -> Option<LocalOutcome> {
    let mut outcome = None;
    let mut queue: VecDeque<Effect> = effects.into();
    while let Some(effect) = queue.pop_front() {
        match effect {
            Effect::Quit => {
                outcome.get_or_insert(LocalOutcome::Quit);
            }
            Effect::Send(_) => {}
            Effect::SaveSgf {
                path,
                record,
                metadata,
            } => {
                let mut metadata = metadata;
                if metadata.date.is_none() {
                    metadata.date = Some(local_data::date_utc(local_data::now_unix()));
                }
                let error = local_data::write_atomic(
                    &path,
                    weiqi_core::sgf::write_with_metadata(&record, &metadata).as_bytes(),
                )
                .err();
                queue.extend(app.update(Event::SaveCompleted { path, error }));
            }
            Effect::SaveSgfTree { .. } => {
                // 本地对局只产生线性 SaveSgf；树保存用于复盘。
            }
            Effect::Autosave(snapshot) => {
                if !trace.persist {
                    continue;
                }
                let Some(path) = trace.autosave_path.as_deref() else {
                    continue;
                };
                if let Err(err) = autosave::save_to(path, &snapshot, local_data::now_unix()) {
                    queue.extend(app.update(Event::Notice(format!("autosave failed: {err}"))));
                }
            }
            Effect::LocalFinished(finished) => {
                if trace.finished == Some(finished.session) {
                    continue;
                }
                trace.finished = Some(finished.session);
                if !trace.persist {
                    let result =
                        library::result_string(finished.winner, finished.reason, &finished.score);
                    queue
                        .extend(app.update(Event::Notice(format!("practice finished | {result}"))));
                    continue;
                }
                handle_finished_game(app, &finished, trace, &mut queue);
                if let Some(path) = trace.autosave_path.as_deref() {
                    if let Err(err) = autosave::AutosaveFile::delete(path) {
                        eprintln!("warning: {err}");
                    }
                }
            }
            Effect::ReviewRequest { record, metadata } => {
                outcome.get_or_insert_with(|| {
                    LocalOutcome::Review(Box::new(ReviewOutcome {
                        record,
                        metadata,
                        archived: trace.archived.clone(),
                        analysis: None,
                    }))
                });
            }
            Effect::Engine(request) => {
                let service = match request.kind {
                    EngineKind::Genmove => move_service,
                    EngineKind::Analyze | EngineKind::AnalyzeBatch => hint_service,
                };
                if let Some(service) = service {
                    service.submit(request);
                } else {
                    queue.extend(app.update(Event::Engine(EngineEvent {
                        id: request.id,
                        result: Err(EngineError::Unavailable),
                    })));
                }
            }
        }
    }
    outcome
}

/// 归档终局棋谱，并在有人机对手时更新本机档案。
pub(crate) fn handle_finished_game(
    app: &mut LocalApp,
    finished: &FinishedGame,
    trace: &mut LocalTrace,
    queue: &mut VecDeque<Effect>,
) {
    let now = local_data::now_unix();
    let result = library::result_string(finished.winner, finished.reason, &finished.score);
    let dir = match library::default_dir() {
        Ok(dir) => dir,
        Err(err) => {
            queue.extend(app.update(Event::Notice(format!("failed to archive game: {err}"))));
            return;
        }
    };
    let meta = ArchiveMeta {
        human: trace.human,
        opponent: trace.opponent_id.as_deref(),
        result: Some(&result),
        played_at: now,
    };
    match library::archive(&dir, &finished.record, &meta) {
        Ok(entry) => {
            trace.archived = Some(entry.path.clone());
            if let Some(opponent) = trace.opponent_id.as_deref() {
                record_profile(opponent, outcome_for(finished.winner, trace.human), now);
                queue.extend(app.update(Event::Notice(format!(
                    "game archived as {} | vs {opponent} {result}",
                    entry.id
                ))));
            } else {
                queue.extend(app.update(Event::Notice(format!(
                    "game archived as {} | {result}",
                    entry.id
                ))));
            }
        }
        Err(err) => {
            queue.extend(app.update(Event::Notice(format!("failed to archive game: {err}"))));
        }
    }
}

/// 把人类视角的胜负写入本机档案；失败只警告。
pub(crate) fn record_profile(opponent: &str, outcome: Outcome, at: u64) {
    let loaded = Profile::load();
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
    }
    let mut profile = loaded.profile;
    profile.record(Some(opponent), outcome, at);
    if let Err(err) = profile.save() {
        eprintln!("warning: failed to save profile: {err}");
    }
}

pub(crate) fn outcome_for(winner: Option<Color>, human: Color) -> Outcome {
    match winner {
        None => Outcome::Draw,
        Some(color) if color == human => Outcome::Win,
        Some(_) => Outcome::Loss,
    }
}

/// 启动通知的字符上限，避免长降级原因挤占状态栏。
pub(crate) const NOTICE_MAX_CHARS: usize = 240;

/// 合并启动阶段的降级/回退说明，并截断到状态栏可读长度。
pub(crate) fn bounded_notice(notices: &[String]) -> Option<String> {
    let joined = notices
        .iter()
        .filter(|notice| !notice.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ");
    if joined.is_empty() {
        return None;
    }
    if joined.chars().count() <= NOTICE_MAX_CHARS {
        return Some(joined);
    }
    let mut truncated: String = joined.chars().take(NOTICE_MAX_CHARS - 1).collect();
    truncated.push('…');
    Some(truncated)
}

/// 把对局里的提示/分析引擎交给复盘结果。
fn attach_analysis(outcome: LocalOutcome, analysis: Option<EngineService>) -> LocalOutcome {
    match outcome {
        LocalOutcome::Review(mut review) => {
            review.analysis = analysis;
            LocalOutcome::Review(review)
        }
        LocalOutcome::Quit => LocalOutcome::Quit,
    }
}

/// 结果页复盘：优先读取已归档 SGF，缺失时用内存棋谱；不重复归档。
pub(crate) fn run_review_after(
    outcome: Option<LocalOutcome>,
    lang: Language,
    theme: Theme,
) -> Result<()> {
    let Some(LocalOutcome::Review(review)) = outcome else {
        return Ok(());
    };
    let ReviewOutcome {
        record,
        metadata,
        archived,
        analysis,
    } = *review;
    let text = archived
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_else(|| {
            let mut metadata = metadata;
            if metadata.date.is_none() {
                metadata.date = Some(local_data::date_utc(local_data::now_unix()));
            }
            weiqi_core::sgf::write_with_metadata(&record, &metadata)
        });
    crate::run::review::run_review_with_service(&text, analysis, lang, theme, Vec::new())
}

pub(crate) fn run_local_session(
    mut app: LocalApp,
    setup: LocalSetup,
    save: Option<PathBuf>,
    persist: bool,
    show_help: bool,
) -> Result<Option<LocalOutcome>> {
    app.set_save_path(Some(save.unwrap_or_else(default_save_path)));
    app.set_move_budget(setup.move_budget);
    app.set_opponent_profile(setup.opponent_name.clone(), setup.opponent_rank.clone());
    app.set_strongest_backend(setup.strongest);
    if let Some(label) = setup.opponent_label {
        app.set_opponent_label(label);
    }
    if show_help {
        app.show_help();
    }
    if let Some(notice) = bounded_notice(&setup.notices) {
        app.update(Event::Notice(notice));
    }
    let opponent_id = setup.opponent_id.clone();
    app.set_opponent_id(opponent_id.clone());
    let human = app.human_color();
    let fallback_notices = setup.fallback_notices;

    let move_service = setup.move_engine.map(EngineService::spawn);
    let hint_service = setup.hint_engine.map(EngineService::spawn);
    let autosave_path = if persist {
        match autosave::AutosaveFile::default_path() {
            Ok(path) => Some(path),
            Err(err) => {
                eprintln!("warning: autosave disabled: {err}");
                None
            }
        }
    } else {
        None
    };
    let mut trace = LocalTrace {
        autosave_path,
        opponent_id,
        human,
        finished: None,
        archived: None,
        persist,
    };

    let _guard = TerminalGuard::enter_with_mouse()?;
    let mut terminal = new_terminal()?;

    let outcome = 'session: loop {
        // 引擎回退通知来自后台线程：非阻塞排空，转成状态栏提示。
        while let Ok(message) = fallback_notices.try_recv() {
            let effects = app.update(Event::Notice(message));
            if let Some(outcome) = drain_local(
                &mut app,
                effects,
                move_service.as_ref(),
                hint_service.as_ref(),
                &mut trace,
            ) {
                break 'session outcome;
            }
        }
        let effects = app.update(Event::Tick(Instant::now()));
        if let Some(outcome) = drain_local(
            &mut app,
            effects,
            move_service.as_ref(),
            hint_service.as_ref(),
            &mut trace,
        ) {
            break 'session outcome;
        }
        for service in [move_service.as_ref(), hint_service.as_ref()]
            .into_iter()
            .flatten()
        {
            while let Some(event) = service.try_recv() {
                let effects = app.update(Event::Engine(event));
                if let Some(outcome) = drain_local(
                    &mut app,
                    effects,
                    move_service.as_ref(),
                    hint_service.as_ref(),
                    &mut trace,
                ) {
                    break 'session outcome;
                }
            }
        }
        terminal.draw(|frame| ui::render(frame, &app.view()))?;

        let Some(event) = read_session_event()? else {
            continue;
        };
        let effects = match event {
            SessionEvent::Key(key) => app.update(Event::Key(key)),
            SessionEvent::Click { column, row } => {
                let size = terminal.size()?;
                let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
                let Some(point) = ui::board_hit_test(area, &app.view(), column, row) else {
                    continue;
                };
                app.update(Event::Click(point))
            }
        };
        if let Some(outcome) = drain_local(
            &mut app,
            effects,
            move_service.as_ref(),
            hint_service.as_ref(),
            &mut trace,
        ) {
            break 'session outcome;
        }
    };
    Ok(Some(attach_analysis(outcome, hint_service)))
}

#[cfg(test)]
mod tests {
    use weiqi_client::app_core::Key;
    use weiqi_core::Move;

    use super::*;
    #[test]
    fn outcome_maps_human_perspective() {
        assert_eq!(outcome_for(None, Color::Black), Outcome::Draw);
        assert_eq!(outcome_for(Some(Color::Black), Color::Black), Outcome::Win);
        assert_eq!(outcome_for(Some(Color::White), Color::Black), Outcome::Loss);
    }

    #[test]
    fn drain_local_writes_autosave_before_quitting() {
        let dir = std::env::temp_dir().join(format!(
            "weiqi-main-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("autosave.json");

        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        app.set_opponent_id(Some(String::from("novice_20k")));
        app.move_cursor(-4, -4);
        app.update(Event::Key(Key::Enter));

        let mut trace = LocalTrace {
            autosave_path: Some(path.clone()),
            opponent_id: Some(String::from("novice_20k")),
            human: Color::Black,
            finished: None,
            archived: None,
            persist: true,
        };
        let effects = app.update(Event::Key(Key::Quit));
        assert!(matches!(effects.first(), Some(Effect::Quit)));
        assert!(matches!(
            drain_local(&mut app, effects, None, None, &mut trace),
            Some(LocalOutcome::Quit)
        ));

        let loaded = autosave::AutosaveFile::load_from(&path);
        let restored = loaded.saved.expect("autosave").restore().expect("restore");
        assert_eq!(restored.game.move_number(), 1);
        assert_eq!(restored.opponent.as_deref(), Some("novice_20k"));
        assert_eq!(restored.human, Color::Black);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn legacy_ai_levels_map_to_builtin_profiles() {
        assert_eq!(legacy_profile_id(AiLevelArg::Easy), "beginner_25k");
        assert_eq!(legacy_profile_id(AiLevelArg::Normal), "novice_20k");
        assert_eq!(legacy_profile_id(AiLevelArg::Hard), "kyu_10k");
    }

    fn stored_settings(size: u8, komi: f32, last_opponent: Option<&str>) -> LocalSettings {
        LocalSettings {
            version: weiqi_client::local_settings::SETTINGS_VERSION,
            last_opponent: last_opponent.map(str::to_owned),
            board_size: size,
            komi,
            show_coordinates: true,
            ..LocalSettings::default()
        }
    }

    #[test]
    fn welcome_only_for_fresh_install_and_suppressible() {
        let zh = welcome_message(false, false, Language::Zh).expect("fresh install shows welcome");
        assert!(zh.contains("1) 选择棋盘与对手"), "{zh}");
        assert!(zh.contains("2) 按键"), "{zh}");
        assert!(zh.contains("3) 强引擎"), "{zh}");
        let en = welcome_message(false, false, Language::En).expect("english welcome");
        assert!(en.contains("Welcome to weiqi"), "{en}");
        assert!(en.contains("3) Strong engine"), "{en}");
        assert_eq!(
            welcome_message(true, false, Language::Zh),
            None,
            "existing settings"
        );
        assert_eq!(
            welcome_message(false, true, Language::Zh),
            None,
            "--no-welcome"
        );
    }

    #[test]
    fn local_state_places_handicap_stones() {
        let config = GameConfig::with_komi(9, 5.5)
            .expect("config")
            .with_handicap(2);
        let state = local_state(&config).expect("handicap state");
        assert_eq!(state.setup().len(), 2);
        assert!(
            state
                .setup()
                .iter()
                .all(|(_, color)| *color == Color::Black)
        );
    }

    #[test]
    fn bounded_notice_merges_and_truncates() {
        assert_eq!(bounded_notice(&[]), None);
        assert_eq!(bounded_notice(&[String::from("  ")]), None);
        assert_eq!(
            bounded_notice(&[
                String::from("engine degraded"),
                String::from("settings reset")
            ]),
            Some(String::from("engine degraded · settings reset"))
        );
        let long = "x".repeat(NOTICE_MAX_CHARS + 50);
        let notice = bounded_notice(&[long]).expect("bounded");
        assert_eq!(notice.chars().count(), NOTICE_MAX_CHARS);
        assert!(notice.ends_with('…'));
    }

    #[test]
    fn resolve_local_settings_defaults_without_history() {
        let settings = LocalSettings::default();
        let resolved =
            resolve_local_settings(None, None, false, AiLevelArg::Normal, None, &[], &settings);
        assert_eq!(resolved.size, 19);
        assert!((resolved.komi - 7.5).abs() < f32::EPSILON);
        assert_eq!(resolved.opponent, None);
        assert_eq!(resolved.persist_opponent, None);
    }

    #[test]
    fn resolve_local_settings_prefers_cli_over_stored_values() {
        let settings = stored_settings(13, 5.5, Some("novice_20k"));
        let resolved = resolve_local_settings(
            Some(9),
            Some(6.5),
            false,
            AiLevelArg::Normal,
            None,
            &[],
            &settings,
        );
        assert_eq!(resolved.size, 9);
        assert!((resolved.komi - 6.5).abs() < f32::EPSILON);
        assert_eq!(resolved.opponent, None);
        assert_eq!(resolved.persist_opponent, None);
    }

    #[test]
    fn resolve_local_settings_restores_stored_board_settings() {
        let settings = stored_settings(13, 5.5, None);
        let resolved =
            resolve_local_settings(None, None, false, AiLevelArg::Normal, None, &[], &settings);
        assert_eq!(resolved.size, 13);
        assert!((resolved.komi - 5.5).abs() < f32::EPSILON);
    }

    #[test]
    fn ai_without_opponent_restores_last_opponent() {
        let settings = stored_settings(19, 7.5, Some("kyu_10k"));
        let resolved =
            resolve_local_settings(None, None, true, AiLevelArg::Normal, None, &[], &settings);
        assert_eq!(resolved.opponent.as_deref(), Some("kyu_10k"));
        assert_eq!(resolved.persist_opponent.as_deref(), Some("kyu_10k"));
    }

    #[test]
    fn ai_without_history_persists_legacy_profile() {
        let settings = stored_settings(19, 7.5, None);
        let resolved =
            resolve_local_settings(None, None, true, AiLevelArg::Hard, None, &[], &settings);
        assert_eq!(resolved.opponent, None);
        assert_eq!(resolved.persist_opponent.as_deref(), Some("kyu_10k"));
    }

    #[test]
    fn explicit_opponent_overrides_stored_opponent() {
        let settings = stored_settings(19, 7.5, Some("kyu_10k"));
        let resolved = resolve_local_settings(
            None,
            None,
            true,
            AiLevelArg::Normal,
            Some("dan_1d"),
            &[],
            &settings,
        );
        assert_eq!(resolved.opponent.as_deref(), Some("dan_1d"));
        assert_eq!(resolved.persist_opponent.as_deref(), Some("dan_1d"));
    }

    #[test]
    fn hot_seat_does_not_restore_or_overwrite_opponent() {
        let settings = stored_settings(13, 5.5, Some("dan_1d"));
        let resolved =
            resolve_local_settings(None, None, false, AiLevelArg::Normal, None, &[], &settings);
        assert_eq!(resolved.opponent, None);
        assert_eq!(resolved.persist_opponent, None);
    }

    #[test]
    fn engine_cmd_does_not_restore_opponent() {
        let settings = stored_settings(19, 7.5, Some("dan_1d"));
        let command = vec![String::from("katago"), String::from("gtp")];
        let resolved = resolve_local_settings(
            None,
            None,
            false,
            AiLevelArg::Normal,
            None,
            &command,
            &settings,
        );
        assert_eq!(resolved.opponent, None);
        assert_eq!(resolved.persist_opponent.as_deref(), Some("novice_20k"));
    }

    #[test]
    fn opponent_plan_degrades_without_engines() {
        let catalog = BotCatalog::builtin();
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let plan = resolve_opponent(&catalog, "dan_3d", none).expect("known opponent");
        assert_eq!(plan.profile.id, "kyu_10k");
        assert_eq!(plan.degraded_from.as_deref(), Some("dan_3d"));
        assert!(plan.reason.is_some());

        let direct = resolve_opponent(&catalog, "novice_20k", none).expect("known opponent");
        assert_eq!(direct.profile.id, "novice_20k");
        assert!(direct.degraded_from.is_none());

        assert!(resolve_opponent(&catalog, "missing", none).is_err());
    }

    #[test]
    fn health_prompt_only_when_requested_engine_is_missing() {
        let catalog = BotCatalog::builtin();
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let prompt = health_prompt(&catalog, "dan_3d", none).expect("dan_3d needs KataGo");
        assert_eq!(prompt.requested_id, "dan_3d");
        assert_eq!(prompt.requested_backend, "katago");
        assert_eq!(prompt.fallback_id, "kyu_10k");
        assert_eq!(
            health_prompt(&catalog, "novice_20k", none),
            None,
            "pure-Rust profiles never prompt"
        );
        assert_eq!(
            health_prompt(&catalog, "missing", none),
            None,
            "unknown ids keep the existing actionable error"
        );
    }

    #[test]
    fn parse_health_choice_covers_menu() {
        assert_eq!(parse_health_choice("1"), Some(HealthChoice::Setup));
        assert_eq!(parse_health_choice(" s "), Some(HealthChoice::Setup));
        assert_eq!(parse_health_choice("2"), Some(HealthChoice::Degrade));
        assert_eq!(parse_health_choice(""), Some(HealthChoice::Degrade));
        assert_eq!(parse_health_choice("3"), Some(HealthChoice::Cancel));
        assert_eq!(parse_health_choice("C"), Some(HealthChoice::Cancel));
        assert_eq!(parse_health_choice("x"), None);
    }

    #[test]
    fn strongest_backend_prefers_katago_then_human_sl() {
        assert_eq!(
            strongest_backend(EngineAvailability {
                katago: true,
                human_sl: true,
            }),
            StrongestBackend::KataGo
        );
        assert_eq!(
            strongest_backend(EngineAvailability {
                katago: false,
                human_sl: true,
            }),
            StrongestBackend::HumanSl
        );
        assert_eq!(
            strongest_backend(EngineAvailability {
                katago: false,
                human_sl: false,
            }),
            StrongestBackend::PureRust
        );
    }

    #[test]
    fn opponent_label_includes_rank_and_backend() {
        let catalog = BotCatalog::builtin();
        let plan = resolve_opponent(
            &catalog,
            "novice_20k",
            EngineAvailability {
                katago: false,
                human_sl: false,
            },
        )
        .expect("known opponent");
        assert_eq!(
            opponent_label(&plan.profile, None),
            "novice_20k (20k, heuristic)"
        );
    }

    #[test]
    fn opponent_label_appends_degraded_reason() {
        let catalog = BotCatalog::builtin();
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let plan = resolve_opponent(&catalog, "dan_1d", none).expect("known opponent");
        let label = opponent_label(&plan.profile, plan.reason.as_deref());
        assert!(!opponent_label(&plan.profile, None).contains("degraded"));
        assert!(label.contains("degraded:"), "{label}");
        assert!(
            label.contains(plan.reason.as_deref().expect("reason")),
            "{label}"
        );

        let direct = resolve_opponent(&catalog, "novice_20k", none).expect("known opponent");
        assert!(
            !opponent_label(&direct.profile, direct.reason.as_deref()).contains("degraded"),
            "正常路径不应出现 degraded"
        );
    }

    #[test]
    fn opponents_header_marks_estimated_rank() {
        let header = opponents_header();
        assert!(header.contains("EST RANK"), "{header}");
        assert!(header.contains("估算"), "{header}");
    }

    #[test]
    fn opponents_table_marks_above_10k_as_needs_engine() {
        let catalog = BotCatalog::builtin();
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let table = opponents_table(&catalog, none);
        let line = |id: &str| {
            table
                .lines()
                .find(|line| line.starts_with(&format!("{id} ")))
                .unwrap_or_else(|| panic!("missing opponent row: {id}"))
        };
        assert!(
            line("kyu_10k").ends_with("available"),
            "纯 Rust 上限 10k 应可用: {}",
            line("kyu_10k")
        );
        assert!(
            line("kyu_5k").ends_with("needs engine"),
            "kyu_5k 及以上应标记 needs engine: {}",
            line("kyu_5k")
        );
    }

    #[test]
    fn wraps_kata_and_human_profiles_with_rust_fallback() {
        use weiqi_engine::MockEngine;

        let catalog = BotCatalog::builtin();
        let state = GameState::new(GameConfig::with_komi(9, 7.5).expect("config"));
        for id in ["dan_1d", "human_1d"] {
            let profile = builtin_profile(&catalog, id).expect("builtin profile");
            assert!(profile.requires_engine(), "{id} 应需要外部引擎");
            let label = opponent_label(&profile, None);
            // 主引擎无排队结果 → 视为不可用，包装后仍应走子/分析。
            let mut engine =
                with_fallback(Box::new(MockEngine::new()), &catalog, id, label, 7, None)
                    .expect("wrapped engine");
            match engine.genmove(&state, Budget::default()) {
                Ok(Move::Play(point)) => assert!(state.legal_moves().contains(&point)),
                Ok(other) => panic!("{id}: unexpected {other:?}"),
                Err(err) => panic!("{id}: fallback move failed: {err}"),
            }
            assert!(
                engine.analyze(&state, Budget::default()).is_ok(),
                "{id}: fallback analysis failed"
            );
        }
    }

    #[test]
    fn fallback_profile_is_nearest_pure_rust() {
        let catalog = BotCatalog::builtin();
        // KataGo/Human SL 档位都应解析到纯 Rust 档位（通常是 kyu_10k）。
        for id in ["dan_1d", "human_1d", "max"] {
            let fallback = plan_for(
                &catalog,
                id,
                EngineAvailability {
                    katago: false,
                    human_sl: false,
                },
            )
            .expect("fallback plan")
            .profile;
            assert!(!fallback.requires_engine(), "{id} 兜底应是纯 Rust 档位");
            assert_eq!(fallback.id, "kyu_10k", "{id}");
        }
    }

    #[test]
    fn profile_budget_reaches_plan() {
        let catalog = BotCatalog::builtin();
        let available = EngineAvailability {
            katago: true,
            human_sl: true,
        };
        for (id, time_ms) in [("max", 10_000_u32), ("dan_5d", 4_000), ("kyu_10k", 1_000)] {
            let plan = plan_for(&catalog, id, available).expect("plan");
            assert_eq!(plan.profile.budget.time_ms, time_ms, "{id}");
        }
    }

    #[test]
    fn drain_local_writes_save_with_metadata() {
        let dir = std::env::temp_dir().join(format!(
            "weiqi-main-save-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("game.sgf");

        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        app.move_cursor(-4, -4);
        app.update(Event::Key(Key::Enter));
        let record = weiqi_core::sgf::from_state(app.game());
        let metadata = weiqi_core::sgf::GameMetadata {
            date: None,
            result: Some(String::from("B+R")),
            black_name: Some(String::from("Human")),
            white_name: Some(String::from("kyu_10k")),
        };
        let mut trace = LocalTrace {
            autosave_path: None,
            opponent_id: None,
            human: Color::Black,
            finished: None,
            archived: None,
            persist: false,
        };
        assert!(
            drain_local(
                &mut app,
                vec![Effect::SaveSgf {
                    path: path.clone(),
                    record,
                    metadata,
                }],
                None,
                None,
                &mut trace,
            )
            .is_none()
        );

        let text = std::fs::read_to_string(&path).expect("read saved sgf");
        std::fs::remove_dir_all(&dir).expect("cleanup");
        let (_, meta) = weiqi_sgf::parse_with_metadata(&text).expect("parse saved sgf");
        assert_eq!(meta.result.as_deref(), Some("B+R"));
        assert_eq!(meta.black_name.as_deref(), Some("Human"));
        assert_eq!(meta.white_name.as_deref(), Some("kyu_10k"));
        assert!(meta.date.is_some(), "main must fill the save date");
    }

    fn all_available_statuses() -> Vec<ProfileStatus> {
        BotCatalog::builtin().statuses(EngineAvailability {
            katago: true,
            human_sl: true,
        })
    }

    #[test]
    fn rank_filter_exact_matches_15k_and_5d() {
        let statuses = all_available_statuses();
        let fifteen = filter_statuses(&statuses, Some(RankFilter::Exact(Rank::Value(-15))));
        assert!(fifteen.iter().any(|status| status.id == "kyu_15k"));
        assert!(fifteen.iter().all(|status| status.rank == Rank::Value(-15)));

        let five_d = filter_statuses(&statuses, Some(RankFilter::Exact(Rank::Value(5))));
        assert!(five_d.iter().any(|status| status.id == "dan_5d"));
        assert!(five_d.iter().all(|status| status.rank == Rank::Value(5)));
    }

    #[test]
    fn rank_filter_categories_cover_kyu_and_dan() {
        let statuses = all_available_statuses();
        let kyu = filter_statuses(&statuses, Some(RankFilter::Kyu));
        assert!(!kyu.is_empty());
        assert!(
            kyu.iter()
                .all(|status| matches!(status.rank, Rank::Value(value) if value < 0))
        );

        let dan = filter_statuses(&statuses, Some(RankFilter::Dan));
        assert!(!dan.is_empty());
        assert!(
            dan.iter()
                .all(|status| matches!(status.rank, Rank::Value(value) if value > 0))
        );
        assert!(
            dan.iter().all(|status| status.rank != Rank::Max),
            "max 不属于段位类别"
        );
    }

    #[test]
    fn parse_rank_filter_rejects_unknown_forms() {
        assert_eq!(
            parse_rank_filter("15k"),
            Some(RankFilter::Exact(Rank::Value(-15)))
        );
        assert_eq!(
            parse_rank_filter("5d"),
            Some(RankFilter::Exact(Rank::Value(5)))
        );
        assert_eq!(parse_rank_filter("max"), Some(RankFilter::Exact(Rank::Max)));
        assert_eq!(parse_rank_filter("k"), Some(RankFilter::Kyu));
        assert_eq!(parse_rank_filter("D"), Some(RankFilter::Dan));
        assert_eq!(parse_rank_filter("bogus"), None);
        assert_eq!(parse_rank_filter("10x"), None);
        assert_eq!(parse_rank_filter(""), None);
    }

    #[test]
    fn parse_selector_input_handles_one_based_index_and_bounds() {
        assert_eq!(parse_selector_input("1", 3), Some(SelectorInput::Index(1)));
        assert_eq!(
            parse_selector_input(" 3 ", 3),
            Some(SelectorInput::Index(3))
        );
        assert_eq!(parse_selector_input("0", 3), None, "序号从 1 开始");
        assert_eq!(parse_selector_input("4", 3), None, "越界序号无效");
        assert_eq!(parse_selector_input("1", 0), None);
    }

    #[test]
    fn parse_selector_input_handles_id_filter_and_cancel() {
        assert_eq!(
            parse_selector_input("dan_1d", 10),
            Some(SelectorInput::Id(String::from("dan_1d")))
        );
        assert_eq!(
            parse_selector_input("max", 10),
            Some(SelectorInput::Id(String::from("max")))
        );
        assert_eq!(
            parse_selector_input("15k", 10),
            Some(SelectorInput::Filter(RankFilter::Exact(Rank::Value(-15))))
        );
        assert_eq!(
            parse_selector_input("k", 10),
            Some(SelectorInput::Filter(RankFilter::Kyu))
        );
        assert_eq!(parse_selector_input("", 10), Some(SelectorInput::Cancel));
        assert_eq!(parse_selector_input("  ", 10), Some(SelectorInput::Cancel));
        assert_eq!(parse_selector_input("Q", 10), Some(SelectorInput::Cancel));
        assert_eq!(parse_selector_input("@@", 10), None);
    }

    #[test]
    fn render_selector_shows_estimated_rank_budget_and_degradation() {
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let statuses = BotCatalog::builtin().statuses(none);
        let filter = Some(RankFilter::Exact(Rank::Value(1)));
        let visible = filter_statuses(&statuses, filter);
        let text = render_selector(&visible, filter, Language::Zh);
        assert!(text.contains("estimated"), "{text}");
        assert!(text.contains("dan_1d"), "{text}");
        assert!(text.contains("needs engine"), "{text}");
        assert!(text.contains("KataGo 引擎不可用"), "{text}");
        assert!(text.contains("visits=800 time=2000ms"), "{text}");

        let filter = Some(RankFilter::Exact(Rank::Value(-10)));
        let heuristic = filter_statuses(&statuses, filter);
        let text = render_selector(&heuristic, filter, Language::En);
        assert!(text.contains("level=Hard"), "{text}");
        assert!(text.contains("available"), "{text}");
    }

    #[test]
    fn render_selector_aligns_mixed_cjk_and_ascii_names() {
        fn column_of(line: &str, needle: &str) -> usize {
            let byte = line.find(needle).expect(needle);
            display_width(&line[..byte])
        }

        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let statuses = BotCatalog::builtin().statuses(none);
        let picked: Vec<&ProfileStatus> = statuses
            .iter()
            .filter(|status| matches!(status.id.as_str(), "beginner_30k" | "dan_1d"))
            .collect();
        assert_eq!(picked.len(), 2, "需要中文名与 ASCII 名两个档位");

        let text = render_selector(&picked, None, Language::Zh);
        let header = text
            .lines()
            .find(|line| line.contains("后端"))
            .expect("表头");
        let backend_column = column_of(header, "后端");
        let budget_column = column_of(header, "预算");

        for status in &picked {
            let line = text
                .lines()
                .find(|line| line.contains(&status.id))
                .expect("数据行");
            assert_eq!(
                column_of(line, backend_label(&status.backend)),
                backend_column,
                "后端列错位: {line}"
            );
            assert_eq!(
                column_of(line, &budget_label(status)),
                budget_column,
                "预算列错位: {line}"
            );
        }
    }

    #[test]
    fn render_selector_shows_current_filter() {
        let statuses = all_available_statuses();
        let filter = Some(RankFilter::Exact(Rank::Value(-15)));
        let visible = filter_statuses(&statuses, filter);
        let text = render_selector(&visible, filter, Language::Zh);
        assert!(text.contains("筛选: 15k"), "{text}");
        assert!(
            text.contains(&format!("（{} 个档位）", visible.len())),
            "{text}"
        );

        let text = render_selector(&visible, None, Language::Zh);
        assert!(text.contains("筛选: 全部"), "{text}");

        let text = render_selector(&visible, None, Language::En);
        assert!(text.contains("filter: all"), "{text}");
    }

    #[test]
    fn rank_requires_select_opponent_and_rejects_unknown_filter() {
        assert!(resolve_rank_filter(Some("15k"), false).is_err());
        assert_eq!(
            resolve_rank_filter(Some("15k"), true).expect("valid filter"),
            Some(RankFilter::Exact(Rank::Value(-15)))
        );
        assert_eq!(resolve_rank_filter(None, false).expect("no filter"), None);
        assert!(resolve_rank_filter(Some("bogus"), true).is_err());
    }
}
