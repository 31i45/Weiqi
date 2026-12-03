//! GUI 会话适配层：把 [`LocalApp`] 的 `Event`/`Effect` 接到文件与后台引擎。
//!
//! 这里只复刻 TUI `run::local` 的薄胶水：规则、计分、AI、存档格式全部由
//! `weiqi-client` 提供，GUI 不重复实现。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use weiqi_ai::{AiConfig, AiLevel};
use weiqi_client::app_core::{
    App, Effect, EngineEvent, EngineKind, EnginePurpose, EngineRequest, EngineResponse, Event,
    FinishedGame, Key, Language, Theme, ViewModel,
};
use weiqi_client::app_local::LocalApp;
use weiqi_client::engine_service::EngineService;
use weiqi_client::local::StrongestBackend;
use weiqi_client::local_settings::LocalSettings;
use weiqi_client::profile::{Outcome, Profile};
use weiqi_client::{autosave, library, local_data};
use weiqi_core::{
    Color, EndMode, GameConfig, GameMetadata, GameRecord, GameState, Point, Ruleset, TimeControl,
    handicap_points,
};
use weiqi_engine::{Budget, EngineError};

use crate::engine_setup::{self, PreparedEngines};

/// 启动阶段通知的字符上限，避免长降级原因挤占界面。
pub const NOTICE_MAX_CHARS: usize = 240;
/// 单次事件排空的最大副作用数，防止异常循环卡死界面。
const MAX_EFFECT_STEPS: usize = 512;
/// 会话保留的提示条数。
const MAX_NOTICES: usize = 64;

/// 提示级别：成功/中性信息与需要玩家注意的问题分开配色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    /// 操作成功或中性说明（归档成功、换对手完成等）。
    Info,
    /// 失败、降级或需要玩家确认的问题。
    Warning,
}

/// 一条带级别的会话提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNotice {
    pub text: String,
    pub level: NoticeLevel,
}

impl SessionNotice {
    /// 成功或中性提示。
    #[must_use]
    pub fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            level: NoticeLevel::Info,
        }
    }

    /// 失败、降级或需要确认的提示。
    #[must_use]
    pub fn warning(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            level: NoticeLevel::Warning,
        }
    }
}
/// 死子建议的搜索预算：归属图在 200 visits 已足够稳定。
const DEAD_SUGGESTION_BUDGET: Budget = Budget {
    visits: 200,
    time_ms: 2_000,
    threads: 1,
};

/// 对局中实时胜率的搜索预算：每手一次，必须足够轻。
const LIVE_EVAL_BUDGET: Budget = Budget {
    visits: 60,
    time_ms: 800,
    threads: 1,
};

/// 实时分析的请求 id 起点；`LocalApp` 从 0 递增，二者不会相撞。
const LIVE_EVAL_ID_BASE: u64 = 1 << 63;

/// 局面键：手数 + 行棋方 + Zobrist，用于丢弃悔棋/新局后的过期胜率。
type EvalPosition = (u32, Color, u64);

/// 尚未分析过的局面键。
const NO_EVAL_POSITION: EvalPosition = (u32::MAX, Color::Black, 0);

/// 计分阶段死子建议的后台分析结果。
enum DeadSuggestion {
    /// 外部引擎归属图分析成功；空集合表示无需标记。
    Stones(BTreeSet<Point>),
    /// 无外部引擎或引擎未返回归属图时的本地保守建议。
    Local(BTreeSet<Point>),
    /// 引擎分析失败。
    Failed(String),
}

/// 新建一局本地对局所需的设置。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    pub size: u8,
    pub komi: f32,
    pub ruleset: Ruleset,
    pub handicap: u8,
    pub time_control: TimeControl,
    pub human: Color,
    pub opponent: Option<String>,
    pub seed: u64,
    pub lang: Language,
    pub theme: Theme,
    pub coordinates: bool,
    /// 是否在对局中显示实时胜率。
    pub show_winrate: bool,
}

impl SessionConfig {
    /// 从最近设置构造：种子 1、对手沿用 `last_opponent`、执子沿用上次选择。
    #[must_use]
    pub fn from_settings(settings: &LocalSettings) -> Self {
        Self {
            size: settings.board_size,
            komi: settings.komi,
            ruleset: settings.ruleset,
            handicap: settings.handicap,
            time_control: settings.time_control(),
            human: settings.human_color,
            opponent: settings.last_opponent.clone(),
            seed: 1,
            lang: settings.language,
            theme: settings.theme(),
            coordinates: settings.show_coordinates,
            show_winrate: settings.show_winrate,
        }
    }
}

/// 继续对局时解析好的服务与对手展示信息。
struct ResumedEngines {
    move_service: Option<EngineService>,
    hint_service: Option<EngineService>,
    fallback_notices: Receiver<String>,
    notices: Vec<String>,
    opponent_label: Option<String>,
    opponent_name: Option<String>,
    opponent_rank: Option<String>,
    opponent_id: Option<String>,
    move_budget: Budget,
    strongest: StrongestBackend,
    analysis_external: bool,
}

/// 一局本地人机/热座对局及其后台服务。
pub struct GameSession {
    app: LocalApp,
    move_service: Option<EngineService>,
    hint_service: Option<EngineService>,
    fallback_notices: Receiver<String>,
    autosave_path: Option<PathBuf>,
    archive_dir: Option<PathBuf>,
    opponent_id: Option<String>,
    human: Color,
    /// 已归档的会话序号；再来一局后序号递增，可再次归档。
    finished: Option<u64>,
    should_quit: bool,
    /// 关闭窗口时已写过自动存档，避免重复写盘。
    close_autosaved: bool,
    /// 界面语言，用于本地化会话自己的提示。
    lang: Language,
    notices: Vec<SessionNotice>,
    /// 刚刚由 Enter 关闭确认框；吞掉紧随其后的重复 Enter，避免同帧二次执行。
    confirm_latch: bool,
    /// 终局后由 `LocalApp` 产生的复盘请求；GUI 据此切换到复盘界面。
    pending_review: Option<(GameRecord, GameMetadata)>,
    /// 计分阶段的死子建议分析；进行中或结果待收取。
    dead_suggestion: Option<Receiver<DeadSuggestion>>,
    /// 引擎随机种子；更换对手时沿用，保证同一局可复现。
    seed: u64,
    /// 后台更换对手的准备任务；完成前继续用旧对手。
    opponent_switch: Option<Receiver<PreparedEngines>>,
    /// 是否显示实时胜率。
    show_winrate: bool,
    /// 提示引擎是否由外部分析引擎提供；纯 Rust 无法给出真实胜率。
    analysis_external: bool,
    /// 最近一次成功分析的黑方胜率。
    eval_black: Option<f32>,
    /// 最近一次成功分析的黑方目差（正数黑优）。
    eval_black_score: Option<f32>,
    /// 分析对应的局面键：(手数, 行棋方, Zobrist)；不同即过期。
    eval_position: EvalPosition,
    /// 已投递、尚未回填的实时分析：id → 局面键。
    eval_pending: BTreeMap<u64, EvalPosition>,
    /// 下一个实时分析请求 id。
    next_eval_id: u64,
}

impl GameSession {
    /// 按设置新建对局；引擎问题只会降级并写入提示。
    ///
    /// # Errors
    ///
    /// 棋盘尺寸/贴目非法或让子无法摆到该棋盘时返回可读错误。
    pub fn start(cfg: SessionConfig) -> Result<Self, String> {
        let prepared = engine_setup::prepare(
            cfg.size,
            cfg.komi,
            cfg.seed,
            cfg.opponent.as_deref(),
            cfg.lang == Language::En,
        );
        Self::start_with_prepared(cfg, prepared)
    }

    /// 用已在后台准备好的引擎构造会话；不阻塞界面线程。
    ///
    /// # Errors
    ///
    /// 棋盘尺寸/贴目非法或让子无法摆到该棋盘时返回可读错误。
    pub(crate) fn start_with_prepared(
        cfg: SessionConfig,
        prepared: PreparedEngines,
    ) -> Result<Self, String> {
        let config = GameConfig::with_komi(cfg.size, cfg.komi)
            .map_err(|err| err.to_string())?
            .with_ruleset(cfg.ruleset)
            .with_handicap(cfg.handicap)
            .with_end_mode(EndMode::AgreeDeadStones);
        let state = initial_state(&config, cfg.lang)?;

        let human = cfg.human;
        let ai = prepared.opponent_id.as_ref().map(|_| AiConfig {
            level: AiLevel::Normal,
            seed: cfg.seed,
        });
        let mut app = LocalApp::with_ai_state(config, cfg.time_control, ai, human, state);
        app.set_coordinates(cfg.coordinates);
        app.set_language(cfg.lang);
        app.set_theme(cfg.theme);
        app.set_move_budget(prepared.move_budget);
        let opponent_name = prepared
            .opponent_id
            .as_deref()
            .and_then(|id| localized_profile_name(id, cfg.lang))
            .or_else(|| prepared.opponent_name.clone());
        app.set_opponent_profile(opponent_name, prepared.opponent_rank.clone());
        app.set_opponent_id(prepared.opponent_id.clone());
        app.set_strongest_backend(Some(prepared.strongest));
        app.set_save_path(Some(default_save_path()));
        if let Some(label) = prepared.opponent_label.clone() {
            app.set_opponent_label(label);
        }

        let winrate_ready = prepared.analysis_external && prepared.hint_engine.is_some();
        let PreparedEngines {
            move_engine,
            hint_engine,
            analysis_external,
            notices,
            fallback_notices,
            opponent_id,
            ..
        } = prepared;

        let autosave_path = autosave::AutosaveFile::default_path().ok();
        let archive_dir = library::default_dir().ok();
        let mut session = Self {
            app,
            move_service: move_engine.map(EngineService::spawn),
            hint_service: hint_engine.map(EngineService::spawn),
            fallback_notices,
            autosave_path,
            archive_dir,
            opponent_id,
            human,
            finished: None,
            should_quit: false,
            close_autosaved: false,
            lang: cfg.lang,
            notices: Vec::new(),
            confirm_latch: false,
            pending_review: None,
            dead_suggestion: None,
            seed: cfg.seed,
            opponent_switch: None,
            show_winrate: cfg.show_winrate && winrate_ready,
            analysis_external,
            eval_black: None,
            eval_black_score: None,
            eval_position: NO_EVAL_POSITION,
            eval_pending: BTreeMap::new(),
            next_eval_id: LIVE_EVAL_ID_BASE,
        };
        if let Some(notice) = bounded_notice(&notices) {
            session.handle(Event::Notice(notice));
        }
        Ok(session)
    }

    /// 从复盘局面继续对弈：当前行棋方由玩家执子，不限时。
    ///
    /// 复盘导入的 SGF 可能使用「立即终局」，这里统一重建为 GUI 的
    /// 死子确认终局，保证双 Pass 后的计分流程一致。
    ///
    /// # Errors
    /// 局面无法按同一落子历史重建时返回可读原因。
    pub(crate) fn practice_with_prepared(
        cfg: SessionConfig,
        state: GameState,
        prepared: PreparedEngines,
    ) -> Result<Self, String> {
        let mut config = state.config().clone();
        config.end_mode = EndMode::AgreeDeadStones;
        let record = GameRecord {
            config: config.clone(),
            moves: state.history().to_vec(),
            setup: state.setup().to_vec(),
            to_move: state.initial_to_move(),
        };
        let state = GameState::replay_record(&record).map_err(|err| err.to_string())?;
        let human = state.to_move();
        let message = match cfg.lang {
            Language::Zh => format!("从第 {} 手继续对弈", state.move_number()),
            Language::En => format!("playing on from move {}", state.move_number()),
        };
        let ai = prepared.opponent_id.as_ref().map(|_| AiConfig {
            level: AiLevel::Normal,
            seed: cfg.seed,
        });
        let mut app = LocalApp::practice(config, ai, human, state, message);
        app.set_coordinates(cfg.coordinates);
        app.set_language(cfg.lang);
        app.set_theme(cfg.theme);
        app.set_move_budget(prepared.move_budget);
        let opponent_name = prepared
            .opponent_id
            .as_deref()
            .and_then(|id| localized_profile_name(id, cfg.lang))
            .or_else(|| prepared.opponent_name.clone());
        app.set_opponent_profile(opponent_name, prepared.opponent_rank.clone());
        app.set_opponent_id(prepared.opponent_id.clone());
        app.set_strongest_backend(Some(prepared.strongest));
        app.set_save_path(Some(default_save_path()));
        if let Some(label) = prepared.opponent_label.clone() {
            app.set_opponent_label(label);
        }

        let winrate_ready = prepared.analysis_external && prepared.hint_engine.is_some();
        let PreparedEngines {
            move_engine,
            hint_engine,
            analysis_external,
            notices,
            fallback_notices,
            opponent_id,
            ..
        } = prepared;

        let mut session = Self {
            app,
            move_service: move_engine.map(EngineService::spawn),
            hint_service: hint_engine.map(EngineService::spawn),
            fallback_notices,
            autosave_path: autosave::AutosaveFile::default_path().ok(),
            archive_dir: library::default_dir().ok(),
            opponent_id,
            human,
            finished: None,
            should_quit: false,
            close_autosaved: false,
            lang: cfg.lang,
            notices: Vec::new(),
            confirm_latch: false,
            pending_review: None,
            dead_suggestion: None,
            seed: cfg.seed,
            opponent_switch: None,
            show_winrate: cfg.show_winrate && winrate_ready,
            analysis_external,
            eval_black: None,
            eval_black_score: None,
            eval_position: NO_EVAL_POSITION,
            eval_pending: BTreeMap::new(),
            next_eval_id: LIVE_EVAL_ID_BASE,
        };
        if let Some(notice) = bounded_notice(&notices) {
            session.handle(Event::Notice(notice));
        }
        Ok(session)
    }

    /// 测试注入用的无引擎构造，避免读写进程级配置目录。
    #[cfg(test)]
    pub(crate) fn start_headless(
        app: LocalApp,
        move_service: Option<EngineService>,
        hint_service: Option<EngineService>,
        autosave_path: Option<PathBuf>,
        archive_dir: Option<PathBuf>,
        opponent_id: Option<String>,
        human: Color,
    ) -> Self {
        let (_tx, fallback_notices) = std::sync::mpsc::channel();
        let lang = app.view().lang;
        Self {
            app,
            move_service,
            hint_service,
            fallback_notices,
            autosave_path,
            archive_dir,
            opponent_id,
            human,
            finished: None,
            should_quit: false,
            close_autosaved: false,
            lang,
            notices: Vec::new(),
            confirm_latch: false,
            pending_review: None,
            dead_suggestion: None,
            seed: 1,
            opponent_switch: None,
            show_winrate: false,
            analysis_external: false,
            eval_black: None,
            eval_black_score: None,
            eval_position: NO_EVAL_POSITION,
            eval_pending: BTreeMap::new(),
            next_eval_id: LIVE_EVAL_ID_BASE,
        }
    }

    /// 从自动存档继续对局；引擎不可用只会降级并写入提示。
    ///
    /// # Errors
    ///
    /// 存档局面已终局或引擎准备后仍无法构造会话时返回可读原因。
    pub fn resume_autosave(
        loaded: autosave::LoadedAutosave,
        lang: Language,
        theme: Theme,
        coordinates: bool,
    ) -> Result<Self, String> {
        let prepared = engine_setup::prepare(
            loaded.config.size,
            loaded.config.komi,
            1,
            loaded.opponent.as_deref(),
            lang == Language::En,
        );
        Self::resume_with_prepared(loaded, lang, theme, coordinates, prepared)
    }

    /// 用已在后台准备好的引擎继续对局；不阻塞界面线程。
    ///
    /// # Errors
    ///
    /// 存档局面已终局或引擎准备后仍无法构造会话时返回可读原因。
    pub(crate) fn resume_with_prepared(
        loaded: autosave::LoadedAutosave,
        lang: Language,
        theme: Theme,
        coordinates: bool,
        prepared: PreparedEngines,
    ) -> Result<Self, String> {
        let engines = ResumedEngines {
            move_service: prepared.move_engine.map(EngineService::spawn),
            hint_service: prepared.hint_engine.map(EngineService::spawn),
            fallback_notices: prepared.fallback_notices,
            notices: prepared.notices,
            opponent_label: prepared.opponent_label,
            opponent_name: prepared.opponent_name,
            opponent_rank: prepared.opponent_rank,
            opponent_id: prepared.opponent_id,
            move_budget: prepared.move_budget,
            strongest: prepared.strongest,
            analysis_external: prepared.analysis_external,
        };
        Self::resume_with(
            loaded,
            lang,
            theme,
            coordinates,
            engines,
            autosave::AutosaveFile::default_path().ok(),
            library::default_dir().ok(),
        )
    }

    /// 测试注入用的继续构造：走子/提示服务与存档路径均可指定。
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resume_headless(
        loaded: autosave::LoadedAutosave,
        lang: Language,
        theme: Theme,
        coordinates: bool,
        move_service: Option<EngineService>,
        hint_service: Option<EngineService>,
        autosave_path: Option<PathBuf>,
        archive_dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        let (_tx, fallback_notices) = std::sync::mpsc::channel();
        let opponent_id = loaded.opponent.clone();
        let engines = ResumedEngines {
            move_service,
            hint_service,
            fallback_notices,
            notices: Vec::new(),
            opponent_label: opponent_id.clone(),
            opponent_name: opponent_id.clone(),
            opponent_rank: None,
            opponent_id,
            move_budget: Budget::default(),
            strongest: StrongestBackend::PureRust,
            analysis_external: false,
        };
        Self::resume_with(
            loaded,
            lang,
            theme,
            coordinates,
            engines,
            autosave_path,
            archive_dir,
        )
    }

    fn resume_with(
        loaded: autosave::LoadedAutosave,
        lang: Language,
        theme: Theme,
        coordinates: bool,
        engines: ResumedEngines,
        autosave_path: Option<PathBuf>,
        archive_dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        if loaded.game.result().is_some() {
            return Err(String::from(match lang {
                Language::Zh => "存档中的对局已经结束",
                Language::En => "saved game is already finished",
            }));
        }
        let human = loaded.human;
        let ai = engines.opponent_id.as_ref().map(|_| AiConfig {
            level: AiLevel::Normal,
            seed: 1,
        });
        let mut app = LocalApp::resume(
            loaded.config,
            loaded.control,
            ai,
            human,
            loaded.game,
            loaded.clock,
        );
        app.set_coordinates(coordinates);
        app.set_language(lang);
        app.set_theme(theme);
        app.set_move_budget(engines.move_budget);
        let opponent_name = engines
            .opponent_id
            .as_deref()
            .and_then(|id| localized_profile_name(id, lang))
            .or_else(|| engines.opponent_name.clone());
        app.set_opponent_profile(opponent_name, engines.opponent_rank.clone());
        app.set_opponent_id(engines.opponent_id.clone());
        app.set_strongest_backend(Some(engines.strongest));
        app.set_save_path(Some(default_save_path()));
        if let Some(label) = engines.opponent_label.clone() {
            app.set_opponent_label(label);
        }

        let ResumedEngines {
            move_service,
            hint_service,
            fallback_notices,
            notices,
            opponent_id,
            analysis_external,
            ..
        } = engines;
        let mut session = Self {
            app,
            move_service,
            hint_service,
            fallback_notices,
            autosave_path,
            archive_dir,
            opponent_id,
            human,
            finished: None,
            should_quit: false,
            close_autosaved: false,
            lang,
            notices: Vec::new(),
            confirm_latch: false,
            pending_review: None,
            dead_suggestion: None,
            seed: 1,
            opponent_switch: None,
            show_winrate: false,
            analysis_external,
            eval_black: None,
            eval_black_score: None,
            eval_position: NO_EVAL_POSITION,
            eval_pending: BTreeMap::new(),
            next_eval_id: LIVE_EVAL_ID_BASE,
        };
        if let Some(notice) = bounded_notice(&notices) {
            session.handle(Event::Notice(notice));
        }
        Ok(session)
    }

    /// 处理一个输入，并排空其副作用。
    ///
    /// 确认框被 Enter 关闭后，紧接的重复 Enter 会被吞掉：界面可能在同一帧
    /// 同时收到按钮点击与回车，重复执行会把「确认 Pass」变成「再落一手」。
    /// 其它任何事件（Tick、点击、其他按键）都会解除该保护。
    pub fn handle(&mut self, event: Event) {
        let enter = matches!(&event, Event::Key(Key::Enter));
        if enter {
            if self.confirm_latch {
                self.confirm_latch = false;
                return;
            }
        } else {
            self.confirm_latch = false;
        }
        if let Event::Notice(message) = &event {
            // `LocalApp` 的提示都是失败/降级原因；成功提示走 [`Self::note`]。
            self.push_notice(message.clone(), NoticeLevel::Warning);
        }
        let dialog_before = enter && self.app.view().dialog.is_some();
        let effects = self.app.update(event);
        self.drain(effects);
        if dialog_before && self.app.view().dialog.is_none() {
            self.confirm_latch = true;
        }
    }

    /// 棋盘点击；封装 `LocalApp` 的「先移动光标、再点同点落子」语义。
    ///
    /// 计分阶段点击本身就会「移动光标并切换该点死子」，因此只能发送一次，
    /// 否则第二次点击会把刚标记的死子又取消。普通阶段的落子仍保留双击语义。
    pub fn click(&mut self, point: Point) {
        if self.app.is_scoring() {
            self.handle(Event::Click(point));
            return;
        }
        for event in crate::input::click_events(self.app.cursor(), point) {
            self.handle(event);
        }
    }

    /// 推进时钟并处理 AI 回合，顺带检查是否需要更新实时胜率。
    pub fn tick(&mut self, now: Instant) {
        self.handle(Event::Tick(now));
        self.maybe_request_eval();
    }

    /// 非阻塞排空回退通知与两个引擎服务；有事件返回 `true`。
    pub fn poll_engines(&mut self) -> bool {
        let mut any = false;
        let mut notices = Vec::new();
        while let Ok(message) = self.fallback_notices.try_recv() {
            any = true;
            notices.push(message);
        }
        let mut events = Vec::new();
        for service in [self.move_service.as_ref(), self.hint_service.as_ref()]
            .into_iter()
            .flatten()
        {
            while let Some(event) = service.try_recv() {
                any = true;
                events.push(event);
            }
        }
        let mut app_events = Vec::new();
        for event in events {
            if let Some(key) = self.eval_pending.remove(&event.id) {
                self.apply_live_eval(event, key);
            } else {
                app_events.push(event);
            }
        }
        for message in notices {
            self.handle(Event::Notice(message));
        }
        for event in app_events {
            self.handle(Event::Engine(event));
        }
        any
    }

    /// 只读视图。
    #[must_use]
    pub fn view(&self) -> ViewModel {
        self.app.view()
    }

    /// 实时胜率开关当前是否打开。
    #[must_use]
    pub fn show_winrate_enabled(&self) -> bool {
        self.show_winrate
    }

    /// 当前是否有外部分析引擎可给出真实胜率。
    #[must_use]
    pub fn winrate_available(&self) -> bool {
        self.analysis_external && self.hint_service.is_some()
    }

    /// 当前局面的黑方胜率（`0..=1`）；无结果或过期时为 `None`。
    #[must_use]
    pub fn black_winrate(&self) -> Option<f32> {
        if !self.show_winrate || !self.winrate_available() || self.opponent_switch.is_some() {
            return None;
        }
        if self.eval_position != self.eval_key() {
            return None;
        }
        self.eval_black
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 1.0))
    }

    /// 当前局面的黑方目差（正数黑优）；无结果或过期时为 `None`。
    #[must_use]
    pub fn black_score_lead(&self) -> Option<f32> {
        if !self.show_winrate || !self.winrate_available() || self.opponent_switch.is_some() {
            return None;
        }
        if self.eval_position != self.eval_key() {
            return None;
        }
        self.eval_black_score.filter(|value| value.is_finite())
    }

    /// 当前局面是否已投递实时分析、尚未回填。
    #[must_use]
    pub fn winrate_pending(&self) -> bool {
        if !self.show_winrate || !self.winrate_available() {
            return false;
        }
        let key = self.eval_key();
        self.eval_pending.values().any(|pending| *pending == key)
    }

    /// 打开或关闭实时胜率；关闭时立即丢弃旧结果。
    pub fn set_show_winrate(&mut self, show: bool) {
        let show = show && self.winrate_available();
        if self.show_winrate == show {
            if show {
                self.maybe_request_eval();
            }
            return;
        }
        self.show_winrate = show;
        self.eval_black = None;
        self.eval_black_score = None;
        self.eval_position = NO_EVAL_POSITION;
        self.eval_pending.clear();
        if show {
            self.maybe_request_eval();
        }
    }

    /// 当前局面的完整键：手数、行棋方、Zobrist。
    fn eval_key(&self) -> EvalPosition {
        let game = self.app.game();
        (game.move_number(), game.to_move(), game.zobrist())
    }

    /// 在需要时投递一次低预算分析；不阻塞、不重复请求同一局面。
    fn maybe_request_eval(&mut self) {
        if !self.show_winrate
            || !self.winrate_available()
            || self.opponent_switch.is_some()
            || self.app.is_scoring()
            || self.app.view().result.is_some()
        {
            return;
        }
        let key = self.eval_key();
        if self.eval_position == key || self.eval_pending.values().any(|pending| *pending == key) {
            return;
        }
        // 提示优先：提示在途时不抢占同一个分析队列。
        if self.app.hint_pending() {
            return;
        }
        let Some(service) = self.hint_service.as_ref() else {
            return;
        };
        let id = self.next_eval_id;
        self.next_eval_id = self.next_eval_id.wrapping_add(1);
        service.submit(EngineRequest {
            id,
            kind: EngineKind::Analyze,
            purpose: EnginePurpose::Hint,
            profile: None,
            states: vec![self.app.game().clone()],
            budget: LIVE_EVAL_BUDGET,
        });
        self.eval_pending.insert(id, key);
    }

    /// 收取实时分析结果；只接受与当前局面完全一致的结果。
    fn apply_live_eval(&mut self, event: EngineEvent, key: EvalPosition) {
        if self.eval_key() != key {
            return;
        }
        self.eval_position = key;
        let (winrate, score) = match event.result {
            Ok(EngineResponse::Analysis(analysis))
                if analysis.winrate.is_finite()
                    && analysis
                        .candidates
                        .iter()
                        .any(|candidate| candidate.visits > 0) =>
            {
                (
                    Some(black_winrate_from(analysis.winrate, key.1)),
                    analysis
                        .score_lead
                        .is_finite()
                        .then(|| black_score_from(analysis.score_lead, key.1)),
                )
            }
            _ => (None, None),
        };
        self.eval_black = winrate;
        self.eval_black_score = score;
    }

    /// 是否正在等待死子建议。
    #[must_use]
    pub fn dead_suggestion_pending(&self) -> bool {
        self.dead_suggestion.is_some()
    }

    /// 请求用 KataGo 归属图建议死子；仅在计分阶段且未在分析时启动。
    ///
    /// 返回是否真的启动了分析。没有外部引擎时不会启动，并在收取结果时提示。
    pub fn request_dead_suggestion(&mut self) -> bool {
        if !self.app.is_scoring() || self.dead_suggestion.is_some() {
            return false;
        }
        let state = self.app.game().clone();
        let stones = self.app.stones();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(analyze_dead_stones(state, &stones));
        });
        self.dead_suggestion = Some(rx);
        true
    }

    /// 非阻塞收取后台死子建议；有结果或线程退出返回 `true`。
    pub fn poll_dead_suggestion(&mut self) -> bool {
        let Some(rx) = self.dead_suggestion.take() else {
            return false;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.apply_dead_suggestion(result);
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.dead_suggestion = Some(rx);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let message = String::from(
                    self.text("死子分析线程已退出", "dead-stone analysis thread exited"),
                );
                self.handle(Event::Notice(message));
                true
            }
        }
    }

    /// 清除计分阶段的全部死子标记；返回清除的数量。
    pub fn clear_dead_stones(&mut self) -> usize {
        let count = self.app.dead_stones().len();
        if count == 0 {
            return 0;
        }
        self.app.set_dead_stones(&BTreeSet::new());
        let message = match self.lang {
            Language::Zh => format!("已清除 {count} 颗死子标记"),
            Language::En => format!("cleared {count} dead-stone marks"),
        };
        self.handle(Event::Notice(message));
        count
    }

    /// 是否正在后台准备新的对手。
    #[must_use]
    pub fn opponent_switch_pending(&self) -> bool {
        self.opponent_switch.is_some()
    }

    /// 对局中更换对手；后台准备引擎，完成后无缝换人。
    ///
    /// 终局后或已有切换任务时返回 `false`。
    pub fn request_opponent_switch(&mut self, profile_id: &str) -> bool {
        if self.opponent_switch.is_some() || self.app.view().result.is_some() {
            return false;
        }
        let size = self.app.game().config().size;
        let komi = self.app.game().config().komi;
        let seed = self.seed;
        let requested = profile_id.to_owned();
        let english = self.lang == Language::En;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(engine_setup::prepare(
                size,
                komi,
                seed,
                Some(&requested),
                english,
            ));
        });
        self.opponent_switch = Some(rx);
        true
    }

    /// 非阻塞收取换对手结果；完成换人或线程退出返回 `true`。
    pub fn poll_opponent_switch(&mut self) -> bool {
        let Some(rx) = self.opponent_switch.take() else {
            return false;
        };
        match rx.try_recv() {
            Ok(prepared) => {
                self.apply_opponent_switch(prepared);
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.opponent_switch = Some(rx);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let message = String::from(self.text(
                    "换对手失败：准备线程已退出",
                    "opponent change failed: preparation thread exited",
                ));
                self.handle(Event::Notice(message));
                true
            }
        }
    }

    /// 原子换上新对手的引擎与展示信息；旧引擎与进行中的请求一并作废。
    fn apply_opponent_switch(&mut self, prepared: PreparedEngines) {
        let PreparedEngines {
            move_engine,
            hint_engine,
            analysis_external,
            notices,
            fallback_notices,
            opponent_label,
            opponent_name,
            opponent_rank,
            opponent_id,
            move_budget,
            strongest,
        } = prepared;
        self.move_service = move_engine.map(EngineService::spawn);
        self.hint_service = hint_engine.map(EngineService::spawn);
        self.analysis_external = analysis_external;
        self.eval_black = None;
        self.eval_black_score = None;
        self.eval_position = NO_EVAL_POSITION;
        self.eval_pending.clear();
        self.fallback_notices = fallback_notices;
        self.opponent_id = opponent_id.clone();
        self.app.set_ai(opponent_id.as_ref().map(|_| AiConfig {
            level: AiLevel::Normal,
            seed: self.seed,
        }));
        let localized_name = opponent_id
            .as_deref()
            .and_then(|id| localized_profile_name(id, self.lang))
            .or(opponent_name.clone());
        self.app
            .set_opponent_profile(localized_name.clone(), opponent_rank);
        self.app.set_opponent_id(opponent_id);
        self.app.set_move_budget(move_budget);
        self.app.set_strongest_backend(Some(strongest));
        if let Some(label) = opponent_label {
            self.app.set_opponent_label(label);
        }
        for notice in notices {
            self.handle(Event::Notice(notice));
        }
        let name = localized_name.unwrap_or_else(|| String::from(self.text("热座", "Hotseat")));
        let message = match self.lang {
            Language::Zh => format!("已换为 {name}"),
            Language::En => format!("opponent switched to {name}"),
        };
        self.note(message, NoticeLevel::Info);
        // 新对手若轮到行棋，立即开始思考；同时按新引擎能力重估胜率。
        self.handle(Event::Tick(Instant::now()));
        self.maybe_request_eval();
    }

    /// 把后台结果写入计分标记；离开计分阶段后结果直接丢弃。
    fn apply_dead_suggestion(&mut self, result: DeadSuggestion) {
        if !self.app.is_scoring() {
            return;
        }
        match result {
            DeadSuggestion::Stones(stones) => {
                let count = self.app.set_dead_stones(&stones);
                let message = match self.lang {
                    Language::Zh => {
                        if count == 0 {
                            String::from("引擎判断没有需要标记的死子")
                        } else {
                            format!("已按引擎建议标记 {count} 颗死子")
                        }
                    }
                    Language::En => {
                        if count == 0 {
                            String::from("the engine found no dead stones")
                        } else {
                            format!("marked {count} dead stones from engine suggestion")
                        }
                    }
                };
                self.note(message, NoticeLevel::Info);
            }
            DeadSuggestion::Local(stones) => {
                let count = self.app.set_dead_stones(&stones);
                let message = match self.lang {
                    Language::Zh => {
                        if count == 0 {
                            String::from("本地保守建议未发现可判死的棋块")
                        } else {
                            format!("本地保守建议标记 {count} 颗死子（无眼且被围，请确认）")
                        }
                    }
                    Language::En => {
                        if count == 0 {
                            String::from("the conservative local check found no dead stones")
                        } else {
                            format!(
                                "marked {count} dead stones locally (no eyes, enclosed); please confirm"
                            )
                        }
                    }
                };
                self.note(message, NoticeLevel::Info);
            }
            DeadSuggestion::Failed(err) => {
                let message = match self.lang {
                    Language::Zh => format!("死子建议失败：{err}"),
                    Language::En => format!("dead-stone suggestion failed: {err}"),
                };
                self.note(message, NoticeLevel::Warning);
            }
        }
    }

    /// 底层应用；GUI 读取规则、手数与提示文案。
    #[must_use]
    pub fn app(&self) -> &LocalApp {
        &self.app
    }

    /// 人类执子颜色。
    #[must_use]
    pub fn human_color(&self) -> Color {
        self.human
    }

    /// 是否存在 AI 对手；热座为 `false`。
    #[must_use]
    pub fn has_ai(&self) -> bool {
        self.opponent_id.is_some()
    }

    /// AI 已思考的秒数；没有进行中的引擎请求时为 `None`。
    #[must_use]
    pub fn thinking_elapsed_secs(&self) -> Option<f64> {
        self.app.thinking_elapsed_secs()
    }

    /// 当前已走手数。
    #[must_use]
    pub fn move_count(&self) -> u32 {
        self.app.game().move_number()
    }

    /// 取走终局后产生的复盘请求。
    pub fn take_review_request(&mut self) -> Option<(GameRecord, GameMetadata)> {
        self.pending_review.take()
    }

    /// 是否已请求退出。
    #[must_use]
    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// 请求退出并触发自动存档；返回是否已经退出。
    pub fn request_quit(&mut self) -> bool {
        self.handle(Event::Key(Key::Quit));
        self.should_quit
    }

    /// 关闭窗口：首次调用写入自动存档，重复调用不再写盘。
    ///
    /// 有确认框时先取消再退出，避免 `Key::Quit` 被确认状态吞掉而丢失存档。
    pub fn on_close(&mut self) -> bool {
        if self.close_autosaved || self.should_quit {
            return false;
        }
        self.close_autosaved = true;
        if !self.request_quit() {
            self.handle(Event::Key(Key::Cancel));
            self.request_quit();
        }
        true
    }

    /// 当前对手档位 id；热座为 `None`。
    #[must_use]
    pub fn opponent_id(&self) -> Option<&str> {
        self.opponent_id.as_deref()
    }

    /// 设置保存对话框选中的 SGF 路径；确认保存时由既有副作用写盘。
    pub fn set_save_path(&mut self, path: Option<PathBuf>) {
        self.app.set_save_path(path);
    }

    /// 最近启动/运行提示；界面只需展示最后一条。
    #[must_use]
    pub fn notices(&self) -> &[SessionNotice] {
        &self.notices
    }

    /// 切换界面语言；字体缺失时由 GUI 在启动阶段调用。
    ///
    /// 对手展示名按稳定 id 重新解析，保证中英文即时切换；存档仍只存 id。
    pub fn set_language(&mut self, lang: Language) {
        self.lang = lang;
        self.app.set_language(lang);
        let Some(id) = self.opponent_id.clone() else {
            return;
        };
        let Some(name) = localized_profile_name(&id, lang) else {
            return;
        };
        let view = self.app.view();
        let opponent_rank = if self.human == Color::Black {
            view.white.and_then(|player| player.rank)
        } else {
            view.black.and_then(|player| player.rank)
        };
        self.app.set_opponent_profile(Some(name), opponent_rank);
    }

    /// 切换配色主题；高对比开关由对局侧栏触发。
    pub fn set_theme(&mut self, theme: Theme) {
        self.app.set_theme(theme);
    }

    fn text(&self, zh: &'static str, en: &'static str) -> &'static str {
        match self.lang {
            Language::Zh => zh,
            Language::En => en,
        }
    }

    fn push_notice(&mut self, message: String, level: NoticeLevel) {
        if message.trim().is_empty() {
            return;
        }
        if self.notices.len() >= MAX_NOTICES {
            self.notices.remove(0);
        }
        self.notices.push(SessionNotice {
            text: message,
            level,
        });
    }

    /// 记录一条提示并立即写入 `LocalApp` 状态栏。
    fn note(&mut self, message: String, level: NoticeLevel) {
        self.push_notice(message.clone(), level);
        let effects = self.app.update(Event::Notice(message));
        self.drain(effects);
    }

    /// 把提示同时记入会话与 `LocalApp` 状态栏（用于正在排空的副作用链）。
    fn emit_notice(&mut self, queue: &mut VecDeque<Effect>, message: String, level: NoticeLevel) {
        self.push_notice(message.clone(), level);
        queue.extend(self.app.update(Event::Notice(message)));
    }

    fn drain(&mut self, effects: Vec<Effect>) {
        let mut queue: VecDeque<Effect> = effects.into();
        let mut steps = 0usize;
        while let Some(effect) = queue.pop_front() {
            steps += 1;
            if steps > MAX_EFFECT_STEPS {
                self.emit_notice(
                    &mut queue,
                    String::from(self.text(
                        "内部错误：副作用过多，已停止本次更新",
                        "internal: too many effects; stopping this update",
                    )),
                    NoticeLevel::Warning,
                );
                break;
            }
            match effect {
                Effect::Quit => self.should_quit = true,
                Effect::Send(_) | Effect::SaveSgfTree { .. } => {}
                Effect::SaveSgf {
                    path,
                    record,
                    metadata,
                } => {
                    let mut metadata = metadata;
                    if metadata.date.is_none() {
                        metadata.date = Some(local_data::date_utc(local_data::now_unix()));
                    }
                    let text = weiqi_core::sgf::write_with_metadata(&record, &metadata);
                    let error = local_data::write_atomic(&path, text.as_bytes()).err();
                    let effects = self.app.update(Event::SaveCompleted { path, error });
                    queue.extend(effects);
                }
                Effect::Autosave(snapshot) => {
                    let Some(path) = self.autosave_path.clone() else {
                        continue;
                    };
                    if let Err(err) = autosave::save_to(&path, &snapshot, local_data::now_unix()) {
                        let message = match self.lang {
                            Language::Zh => format!("自动存档失败：{err}"),
                            Language::En => format!("autosave failed: {err}"),
                        };
                        self.emit_notice(&mut queue, message, NoticeLevel::Warning);
                    }
                }
                Effect::LocalFinished(finished) => {
                    if self.finished == Some(finished.session) {
                        continue;
                    }
                    self.finished = Some(finished.session);
                    let archived = self.archive_finished(&finished, &mut queue);
                    if !archived {
                        // 归档失败时保留自动存档，避免对局同时失去归档与存档。
                        let message = match self.lang {
                            Language::Zh => String::from("归档未完成，自动存档已保留"),
                            Language::En => String::from("archive failed, autosave kept"),
                        };
                        self.emit_notice(&mut queue, message, NoticeLevel::Warning);
                    } else if let Some(path) = self.autosave_path.clone() {
                        if let Err(err) = autosave::AutosaveFile::delete(&path) {
                            let message = match self.lang {
                                Language::Zh => format!("警告：{err}"),
                                Language::En => format!("warning: {err}"),
                            };
                            self.emit_notice(&mut queue, message, NoticeLevel::Warning);
                        }
                    }
                }
                Effect::ReviewRequest { record, metadata } => {
                    self.pending_review = Some((record, metadata));
                }
                Effect::Engine(request) => {
                    let service = match request.kind {
                        EngineKind::Genmove => self.move_service.as_ref(),
                        EngineKind::Analyze | EngineKind::AnalyzeBatch => {
                            self.hint_service.as_ref()
                        }
                    };
                    if let Some(service) = service {
                        service.submit(request);
                    } else {
                        let effects = self.app.update(Event::Engine(EngineEvent {
                            id: request.id,
                            result: Err(EngineError::Unavailable),
                        }));
                        queue.extend(effects);
                    }
                }
            }
        }
    }

    /// 归档刚结束的对局；成功返回 `true`。
    ///
    /// 归档目录被禁用或写入失败时返回 `false`，调用方据此保留自动存档。
    fn archive_finished(&mut self, finished: &FinishedGame, queue: &mut VecDeque<Effect>) -> bool {
        let now = local_data::now_unix();
        let result = library::result_string(finished.winner, finished.reason, &finished.score);
        let dir = self.archive_dir.clone();
        let Some(dir) = dir else {
            self.emit_notice(
                queue,
                String::from(self.text("归档已禁用", "archive disabled")),
                NoticeLevel::Warning,
            );
            return false;
        };
        let opponent = self.opponent_id.clone();
        let meta = library::ArchiveMeta {
            human: self.human,
            opponent: opponent.as_deref(),
            result: Some(&result),
            played_at: now,
        };
        match library::archive(&dir, &finished.record, &meta) {
            Ok(entry) => {
                if let Some(opponent) = opponent {
                    record_profile(&opponent, outcome_for(finished.winner, self.human), now);
                    // 归档元数据仍存稳定 id；提示按当前语言显示可读名称。
                    let display = localized_profile_name(&opponent, self.lang)
                        .unwrap_or_else(|| opponent.clone());
                    let message = match self.lang {
                        Language::Zh => format!("已归档为 {} | 对 {display} {result}", entry.id),
                        Language::En => {
                            format!("game archived as {} | vs {display} {result}", entry.id)
                        }
                    };
                    self.emit_notice(queue, message, NoticeLevel::Info);
                } else {
                    let message = match self.lang {
                        Language::Zh => format!("已归档为 {} | {result}", entry.id),
                        Language::En => format!("game archived as {} | {result}", entry.id),
                    };
                    self.emit_notice(queue, message, NoticeLevel::Info);
                }
                true
            }
            Err(err) => {
                let message = match self.lang {
                    Language::Zh => format!("归档对局失败：{err}"),
                    Language::En => format!("failed to archive game: {err}"),
                };
                self.emit_notice(queue, message, NoticeLevel::Warning);
                false
            }
        }
    }
}

/// 按配置构造初始局面；让子局在星位摆黑子并由白先。
fn initial_state(config: &GameConfig, lang: Language) -> Result<GameState, String> {
    if config.handicap == 0 {
        return Ok(GameState::new(config.clone()));
    }
    let stones = handicap_points(config.size, config.handicap);
    if stones.is_empty() {
        return Err(match lang {
            Language::Zh => format!("{} 路棋盘不支持 {} 子让子", config.size, config.handicap),
            Language::En => format!(
                "handicap {} is not supported on a {}x{} board",
                config.handicap, config.size, config.size
            ),
        });
    }
    GameState::new_with_setup(config.clone(), &stones, &[], Color::White).map_err(
        |err| match lang {
            Language::Zh => format!("无法摆放让子：{err}"),
            Language::En => format!("cannot place handicap stones: {err}"),
        },
    )
}

fn default_save_path() -> PathBuf {
    PathBuf::from(format!("weiqi-{}.sgf", local_data::now_unix()))
}

/// 用最强的外部分析引擎给当前局面的死子建议。
///
/// 有 KataGo 归属图时优先使用；没有外部引擎时退回
/// [`DeadSuggestion::Local`] 的保守本地提议，绝不让按钮变成死键。
fn analyze_dead_stones(state: GameState, stones: &[(Point, Color)]) -> DeadSuggestion {
    analyze_dead_stones_with(
        engine_setup::prepare_review_analysis(state.config().size, state.config().komi),
        &state,
        stones,
    )
}

/// 用已准备好的分析引擎给出死子建议；拆开便于用真实引擎做集成测试。
fn analyze_dead_stones_with(
    prepared: engine_setup::ReviewAnalysis,
    state: &GameState,
    stones: &[(Point, Color)],
) -> DeadSuggestion {
    if !prepared.external {
        return DeadSuggestion::Local(state.suggest_dead_stones());
    }
    let Some(mut engine) = prepared.engine else {
        return DeadSuggestion::Local(state.suggest_dead_stones());
    };
    match engine.analyze(state, DEAD_SUGGESTION_BUDGET) {
        Ok(analysis) if analysis.ownership.is_empty() => {
            DeadSuggestion::Local(state.suggest_dead_stones())
        }
        Ok(analysis) => DeadSuggestion::Stones(dead_from_ownership(
            stones,
            state.config().size,
            state.to_move(),
            &analysis.ownership,
        )),
        Err(err) => DeadSuggestion::Failed(err.to_string()),
    }
}

/// 把行棋方视角目差换算成黑方视角（正数黑优）。
fn black_score_from(score_lead: f32, to_move: Color) -> f32 {
    if to_move == Color::Black {
        score_lead
    } else {
        -score_lead
    }
}

/// 把行棋方视角胜率换算成黑方视角，并钳制到 `0..=1`。
fn black_winrate_from(winrate: f32, to_move: Color) -> f32 {
    let subjective = winrate.clamp(0.0, 1.0);
    if to_move == Color::Black {
        subjective
    } else {
        1.0 - subjective
    }
}

/// 从归属图挑出明显属于对方的棋子。
///
/// KataGo 归属以行棋方为正；这里先转成黑正白负，再判黑子 `<-0.5`、白子 `>0.5`。
fn dead_from_ownership(
    stones: &[(Point, Color)],
    size: u8,
    to_move: Color,
    ownership: &[f32],
) -> BTreeSet<Point> {
    let size_usize = usize::from(size);
    let mut dead = BTreeSet::new();
    if size_usize == 0 || ownership.len() != size_usize * size_usize {
        return dead;
    }
    let perspective = if to_move == Color::Black { 1.0 } else { -1.0 };
    for &(point, color) in stones {
        if point.x >= size || point.y >= size {
            continue;
        }
        let index = usize::from(point.y) * size_usize + usize::from(point.x);
        let value = ownership[index] * perspective;
        let opponent_owns = match color {
            Color::Black => value < -0.5,
            Color::White => value > 0.5,
        };
        if opponent_owns {
            dead.insert(point);
        }
    }
    dead
}

/// 合并启动阶段的降级/回退说明，并截断到界面可读长度。
#[must_use]
pub fn bounded_notice(notices: &[String]) -> Option<String> {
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

fn record_profile(opponent: &str, outcome: Outcome, at: u64) {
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

fn outcome_for(winner: Option<Color>, human: Color) -> Outcome {
    match winner {
        None => Outcome::Draw,
        Some(color) if color == human => Outcome::Win,
        Some(_) => Outcome::Loss,
    }
}

/// 按界面语言取内置档位展示名；自定义引擎等未知 id 返回 `None`。
fn localized_profile_name(id: &str, lang: Language) -> Option<String> {
    weiqi_bot::BotCatalog::builtin()
        .get(id)
        .map(|profile| profile.display_name(lang == Language::En).to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use weiqi_ai::HeuristicEngine;
    use weiqi_bot::{BotCatalog, BotEngine};
    use weiqi_client::app_core::{Event, Language, Theme};
    use weiqi_core::{GameConfig, Move, Point, TimeControl};
    use weiqi_engine::{Analysis, Candidate, Engine};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-gui-session-{tag}-{}-{:?}",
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

    fn ai_app() -> LocalApp {
        ai_app_as(Color::Black)
    }

    fn ai_app_as(human: Color) -> LocalApp {
        let config = config();
        LocalApp::with_ai_state(
            config.clone(),
            TimeControl::unlimited(),
            Some(AiConfig {
                level: AiLevel::Normal,
                seed: 7,
            }),
            human,
            GameState::new(config),
        )
    }

    fn heuristic_service() -> EngineService {
        EngineService::spawn(Box::new(HeuristicEngine::new(AiConfig {
            level: AiLevel::Normal,
            seed: 7,
        })))
    }

    /// 纯 Rust 提示引擎：分析结果给出前 3 个候选，不依赖外部引擎。
    fn hint_service() -> EngineService {
        let profile = BotCatalog::builtin()
            .get("kyu_10k")
            .cloned()
            .expect("builtin kyu_10k profile");
        EngineService::spawn(Box::new(BotEngine::new(profile, 7)))
    }

    /// 固定胜率/目差的假分析引擎；只实现 `analyze`，用于验证实时胜率链路。
    struct FixedAnalysis {
        winrate: f32,
        score: f32,
    }

    impl Engine for FixedAnalysis {
        fn genmove(&mut self, _: &GameState, _: Budget) -> Result<Move, EngineError> {
            Err(EngineError::Unavailable)
        }

        fn analyze(&mut self, _: &GameState, _: Budget) -> Result<Analysis, EngineError> {
            Ok(Analysis {
                winrate: self.winrate,
                score_lead: self.score,
                candidates: vec![Candidate {
                    point: Point::new(0, 0),
                    visits: 60,
                    winrate: self.winrate,
                    score_lead: self.score,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            })
        }
    }

    fn live_eval_session(winrate: f32, external: bool) -> GameSession {
        live_eval_session_with(winrate, 0.0, external)
    }

    fn live_eval_session_with(winrate: f32, score: f32, external: bool) -> GameSession {
        let mut cfg = session_config(Some("kyu_10k"));
        cfg.show_winrate = true;
        let mut prepared = prepared_profile("kyu_10k");
        prepared.hint_engine = Some(Box::new(FixedAnalysis { winrate, score }));
        prepared.analysis_external = external;
        GameSession::start_with_prepared(cfg, prepared).expect("start with prepared")
    }

    fn analysis_event(winrate: f32) -> EngineEvent {
        analysis_event_with(winrate, 0.0)
    }

    fn analysis_event_with(winrate: f32, score: f32) -> EngineEvent {
        EngineEvent {
            id: 1,
            result: Ok(EngineResponse::Analysis(Analysis {
                winrate,
                score_lead: score,
                candidates: vec![Candidate {
                    point: Point::new(0, 0),
                    visits: 60,
                    winrate,
                    score_lead: score,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            })),
        }
    }

    fn hotseat_session(hint: Option<EngineService>) -> GameSession {
        GameSession::start_headless(
            LocalApp::new(config()),
            None,
            hint,
            None,
            None,
            None,
            Color::Black,
        )
    }

    /// 轮询后台引擎直到条件满足或超时。
    fn poll_until(
        session: &mut GameSession,
        timeout: Duration,
        mut done: impl FnMut(&GameSession) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        while !done(session) && Instant::now() < deadline {
            session.poll_engines();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn finished_game_keeps_review_request_for_gui() {
        let mut session = hotseat_session(None);
        session.click(Point::new(4, 4));
        session.handle(Event::Key(Key::Resign));
        session.handle(Event::Key(Key::Enter));
        assert!(session.app().view().result.is_some(), "认输后应显示结果页");

        session.handle(Event::Key(Key::Resign));
        let (record, metadata) = session
            .take_review_request()
            .expect("结果页按 R 应产生复盘请求");
        assert_eq!(record.config.size, 9);
        assert_eq!(record.moves.len(), 1);
        assert_eq!(metadata.result.as_deref(), Some("B+R"));
        assert!(session.take_review_request().is_none(), "请求应被取走一次");
    }

    #[test]
    fn human_move_then_ai_reply_then_human_again() {
        let mut session = GameSession::start_headless(
            ai_app(),
            Some(heuristic_service()),
            None,
            None,
            None,
            Some(String::from("kyu_10k")),
            Color::Black,
        );
        session.click(Point::new(4, 4));
        assert_eq!(session.app().game().move_number(), 1);

        let deadline = Instant::now() + Duration::from_secs(5);
        while session.app().game().move_number() < 2 && Instant::now() < deadline {
            session.poll_engines();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            session.app().game().move_number(),
            2,
            "AI 应在超时前回填一手"
        );

        let point = session
            .app()
            .game()
            .legal_moves()
            .into_iter()
            .next()
            .expect("there should be a legal point");
        session.click(point);
        assert_eq!(session.app().game().move_number(), 3);
    }

    #[test]
    fn ai_opens_when_human_plays_white() {
        let mut session = GameSession::start_headless(
            ai_app_as(Color::White),
            Some(heuristic_service()),
            None,
            None,
            None,
            Some(String::from("kyu_10k")),
            Color::White,
        );
        assert_eq!(session.human_color(), Color::White);
        session.tick(Instant::now());

        let deadline = Instant::now() + Duration::from_secs(5);
        while session.app().game().move_number() < 1 && Instant::now() < deadline {
            session.poll_engines();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.app().game().move_number(), 1, "AI 执黑应先落子");
        assert_eq!(
            session.app().game().to_move(),
            Color::White,
            "AI 落子后轮到人类"
        );
    }

    #[test]
    fn clicking_while_ai_thinks_is_ignored() {
        let mut session = GameSession::start_headless(
            ai_app(),
            Some(heuristic_service()),
            None,
            None,
            None,
            Some(String::from("kyu_10k")),
            Color::Black,
        );
        session.click(Point::new(4, 4));
        assert_eq!(session.app().game().move_number(), 1);

        let point = session
            .app()
            .game()
            .legal_moves()
            .into_iter()
            .next()
            .expect("there should be a legal point");
        session.click(point);
        assert_eq!(
            session.app().game().move_number(),
            1,
            "AI 思考中不得重复落子"
        );
    }

    #[test]
    fn ticks_advance_the_clock() {
        let config = config();
        let app =
            LocalApp::with_time_control(config, TimeControl::absolute(Duration::from_secs(60)));
        let mut session =
            GameSession::start_headless(app, None, None, None, None, None, Color::Black);
        let before = session.app().clock_views().0.main_left;
        let start = Instant::now();
        session.tick(start);
        session.tick(start + Duration::from_millis(500));
        session.tick(start + Duration::from_millis(1_000));
        let after = session.app().clock_views().0.main_left;
        assert!(after < before, "clock should decrease after ticks");
    }

    #[test]
    fn request_quit_writes_autosave() {
        let dir = TempDir::new("quit");
        let path = dir.path().join("autosave.json");
        let mut session = GameSession::start_headless(
            LocalApp::new(config()),
            None,
            None,
            Some(path.clone()),
            Some(dir.path().join("games")),
            None,
            Color::Black,
        );
        session.click(Point::new(4, 4));
        assert_eq!(session.app().game().move_number(), 1);

        assert!(session.request_quit());
        let loaded = autosave::AutosaveFile::load_from(&path);
        assert!(loaded.saved.is_some(), "autosave should exist after quit");
    }

    #[test]
    fn notice_updates_the_visible_message() {
        let mut session = GameSession::start_headless(
            LocalApp::new(config()),
            None,
            None,
            None,
            None,
            None,
            Color::Black,
        );
        session.handle(Event::Notice(String::from("engine fell back")));
        let notice = session.notices().last().expect("应记录提示");
        assert_eq!(notice.text, "engine fell back");
        assert_eq!(notice.level, NoticeLevel::Warning, "引擎降级属于警告");
        assert_eq!(session.app().message(), "engine fell back");
    }

    #[test]
    fn session_config_uses_local_settings() {
        let settings = LocalSettings {
            last_opponent: Some(String::from("kyu_10k")),
            board_size: 13,
            komi: 5.5,
            ..LocalSettings::default()
        };
        let config = SessionConfig::from_settings(&settings);
        assert_eq!(config.size, 13);
        assert!((config.komi - 5.5).abs() < f32::EPSILON);
        assert_eq!(config.opponent.as_deref(), Some("kyu_10k"));
        assert_eq!(config.human, Color::Black);
        assert_eq!(config.seed, 1);
    }

    #[test]
    fn confirm_enter_executes_only_once() {
        let mut session = hotseat_session(None);
        session.handle(Event::Key(Key::Pass));
        assert!(session.view().dialog.is_some(), "Pass 应先弹确认框");
        assert_eq!(session.app().game().move_number(), 0);

        session.handle(Event::Key(Key::Enter));
        assert!(session.view().dialog.is_none());
        assert_eq!(
            session.app().game().move_number(),
            1,
            "Enter 只执行一次 Pass"
        );

        session.handle(Event::Key(Key::Enter));
        assert_eq!(
            session.app().game().move_number(),
            1,
            "重复 Enter 不得再落一手"
        );
        assert_eq!(session.app().game().history().len(), 1);
    }

    #[test]
    fn confirm_cancel_does_not_lock_enter() {
        let mut session = hotseat_session(None);
        session.handle(Event::Key(Key::Pass));
        session.handle(Event::Key(Key::Cancel));
        assert!(session.view().dialog.is_none());
        assert_eq!(session.app().game().move_number(), 0);

        session.handle(Event::Key(Key::Enter));
        assert_eq!(
            session.app().game().move_number(),
            1,
            "取消后 Enter 应正常落子"
        );
    }

    #[test]
    fn undo_rolls_back_both_colors_without_refunding_time() {
        let mut session = GameSession::start_headless(
            ai_app(),
            Some(heuristic_service()),
            None,
            None,
            None,
            Some(String::from("kyu_10k")),
            Color::Black,
        );
        session.click(Point::new(4, 4));
        assert_eq!(session.app().game().move_number(), 1);

        poll_until(&mut session, Duration::from_secs(5), |session| {
            session.app().game().move_number() >= 2
        });
        assert_eq!(session.app().game().move_number(), 2, "AI 应回填一手");

        let clocks_before = session.app().clock_views();
        session.handle(Event::Key(Key::Undo));
        assert_eq!(session.app().game().move_number(), 0, "应回退双方各一手");
        assert_eq!(
            session.app().clock_views(),
            clocks_before,
            "悔棋不得退还已用时间"
        );
    }

    #[test]
    fn hint_marks_candidates_without_playing() {
        let mut session = hotseat_session(Some(hint_service()));
        session.handle(Event::Key(Key::Hint));
        poll_until(&mut session, Duration::from_secs(5), |session| {
            session.view().analysis.is_some()
        });

        let view = session.view();
        assert!(view.analysis.is_some(), "提示面板应出现");
        assert_eq!(session.app().game().move_number(), 0, "提示不得自动落子");
        assert!(!view.board.candidates.is_empty(), "应标记候选点");
        assert!(view.board.candidates.len() <= 3, "候选点最多 3 个");
    }

    #[test]
    fn clicking_a_candidate_plays_it() {
        let mut session = hotseat_session(Some(hint_service()));
        session.handle(Event::Key(Key::Hint));
        poll_until(&mut session, Duration::from_secs(5), |session| {
            session.view().analysis.is_some()
        });

        let point = session.view().board.candidates[0].point;
        session.click(point);
        assert_eq!(session.app().game().move_number(), 1);
        assert_eq!(session.app().last_move_point(), Some(point));
    }

    // ---- 计分、结果与再来一局 ----

    fn japanese_config() -> GameConfig {
        GameConfig::with_komi(9, 6.5)
            .expect("valid config")
            .with_ruleset(Ruleset::Japanese)
            .with_end_mode(EndMode::AgreeDeadStones)
    }

    /// 黑右上角一子、白天元一子后双方停一手，进入计分阶段。
    fn session_in_scoring() -> GameSession {
        let mut session = GameSession::start_headless(
            LocalApp::new(japanese_config()),
            None,
            None,
            None,
            None,
            None,
            Color::Black,
        );
        session.click(Point::new(0, 0));
        session.click(Point::new(4, 4));
        session.handle(Event::Key(Key::Pass));
        session.handle(Event::Key(Key::Enter));
        session.handle(Event::Key(Key::Pass));
        session.handle(Event::Key(Key::Enter));
        assert!(session.app().is_scoring(), "双 Pass 必须进入计分");
        session
    }

    #[test]
    fn dead_suggestion_maps_only_stones_owned_by_the_opponent() {
        let black = (Point::new(0, 0), Color::Black);
        let white = (Point::new(8, 8), Color::White);
        let alive = (Point::new(4, 4), Color::Black);
        let neutral = (Point::new(2, 2), Color::White);
        let stones = [black, white, alive, neutral];
        let mut ownership = vec![0.0f32; 81];
        ownership[0] = -0.8;
        ownership[8 * 9 + 8] = 0.8;
        ownership[4 * 9 + 4] = 0.3;
        ownership[2 * 9 + 2] = 0.5;

        let dead = dead_from_ownership(&stones, 9, Color::Black, &ownership);
        assert_eq!(
            dead,
            BTreeSet::from([Point::new(0, 0), Point::new(8, 8)]),
            "只有归属明显偏向对方的棋子才算死子"
        );
        assert!(
            dead_from_ownership(&stones, 9, Color::Black, &[]).is_empty(),
            "缺少归属图时不得猜测"
        );

        // 白方行棋时引擎以白方为正；同一局面应得到相同结论。
        let white_perspective: Vec<f32> = ownership.iter().map(|value| -value).collect();
        assert_eq!(
            dead_from_ownership(&stones, 9, Color::White, &white_perspective),
            dead,
            "必须按行棋方解释归属符号"
        );
    }

    #[test]
    fn engine_suggestion_applies_and_clears_inside_scoring() {
        let mut session = session_in_scoring();
        session.apply_dead_suggestion(DeadSuggestion::Stones(BTreeSet::from([Point::new(0, 0)])));
        assert!(session.app().dead_stones().contains(&Point::new(0, 0)));
        assert_eq!(session.clear_dead_stones(), 1);
        assert!(session.app().dead_stones().is_empty());
    }

    #[test]
    fn suggestion_results_are_ignored_outside_scoring() {
        let mut session = hotseat_session(None);
        assert!(!session.request_dead_suggestion(), "非计分阶段不得启动分析");
        session.apply_dead_suggestion(DeadSuggestion::Stones(BTreeSet::from([Point::new(0, 0)])));
        assert!(session.app().dead_stones().is_empty());
    }

    #[test]
    fn local_fallback_suggests_stones_without_engine() {
        // 9×9 白棋占满外圈，中央 3×3 留空；黑子孤悬其中。
        let mut setup: Vec<(Point, Color)> = Vec::new();
        for y in 0..9u8 {
            for x in 0..9u8 {
                let inside = (3..6).contains(&x) && (3..6).contains(&y);
                if !inside {
                    setup.push((Point::new(x, y), Color::White));
                }
            }
        }
        setup.push((Point::new(4, 4), Color::Black));
        let config = GameConfig::with_komi(9, 6.5).expect("config");
        let state = GameState::replay_with_setup(config, &setup, Color::White, &[])
            .expect("setup position");
        let prepared = engine_setup::ReviewAnalysis {
            engine: None,
            external: false,
            error: None,
            notices: Vec::new(),
        };
        match analyze_dead_stones_with(prepared, &state, &setup) {
            DeadSuggestion::Local(dead) => {
                assert_eq!(dead, BTreeSet::from([Point::new(4, 4)]));
            }
            DeadSuggestion::Stones(_) => panic!("没有外部引擎时不得返回归属图结果"),
            DeadSuggestion::Failed(err) => panic!("本地兜底不应失败: {err}"),
        }
    }

    #[test]
    fn local_suggestion_is_explained_in_both_languages() {
        let mut session = session_in_scoring();
        session.set_language(Language::Zh);
        session.apply_dead_suggestion(DeadSuggestion::Local(BTreeSet::from([Point::new(0, 0)])));
        let zh = session
            .notices()
            .last()
            .map(|notice| notice.text.clone())
            .unwrap_or_default();
        assert!(
            zh.contains("本地") && zh.contains("请确认"),
            "中文应说明本地保守建议: {zh}"
        );
        assert!(session.app().dead_stones().contains(&Point::new(0, 0)));

        session.set_language(Language::En);
        session.apply_dead_suggestion(DeadSuggestion::Local(BTreeSet::new()));
        let en = session
            .notices()
            .last()
            .map(|notice| notice.text.clone())
            .unwrap_or_default();
        assert!(
            en.contains("local") && !en.contains("KataGo"),
            "英文应说明本地检查且不再要求 KataGo: {en}"
        );
    }

    /// 真实 KataGo 归属图应把白棋包围中的黑子判为死子。
    ///
    /// 运行前把 `WEIQI_TEST_PACKAGE` 指向含 `engines/manifest.json` 的完整包。
    #[test]
    #[ignore = "needs a real KataGo package via WEIQI_TEST_PACKAGE"]
    fn real_katago_ownership_suggests_dead_stone() {
        use std::path::Path;

        use weiqi_bot::{BotCatalog, plan_for};
        use weiqi_client::engine_config::{self, EngineStore};
        use weiqi_client::engine_sidecar;

        let package = std::env::var("WEIQI_TEST_PACKAGE").expect("set WEIQI_TEST_PACKAGE");
        let manifest = engine_sidecar::locate_manifest(Path::new(&package)).expect("manifest");
        let sidecar = engine_sidecar::load_manifest(&manifest).expect("verified package");
        let mut store = EngineStore::default();
        store.engines.push(sidecar.to_record());
        let catalog = BotCatalog::builtin();
        let plan = plan_for(&catalog, "max", store.availability()).expect("max profile");
        let engine = engine_config::prepare_analysis_engine(&plan.profile, &store, 9, 6.5)
            .expect("analysis engine");
        let mut engine = engine;
        // 普通对局（无摆子）也要能拿到归属图，确认空 initialStones 合法。
        let config = GameConfig::with_komi(9, 6.5).expect("config");
        let normal = GameState::replay(
            config.clone(),
            &[
                weiqi_core::Move::Play(Point::new(4, 4)),
                weiqi_core::Move::Play(Point::new(5, 5)),
            ],
        )
        .expect("normal game");
        let normal_analysis =
            weiqi_engine::Engine::analyze(&mut *engine, &normal, DEAD_SUGGESTION_BUDGET)
                .expect("normal analysis");
        assert_eq!(normal_analysis.ownership.len(), 81, "普通对局应返回归属图");

        let prepared = engine_setup::ReviewAnalysis {
            engine: Some(engine),
            external: true,
            error: None,
            notices: Vec::new(),
        };

        // 白棋占满外圈，黑子孤悬在 3×3 白空中；归属应明显为白。
        let mut setup: Vec<(Point, Color)> = Vec::new();
        for y in 0..9u8 {
            for x in 0..9u8 {
                let inside = (3..6).contains(&x) && (3..6).contains(&y);
                if !inside {
                    setup.push((Point::new(x, y), Color::White));
                }
            }
        }
        setup.push((Point::new(4, 4), Color::Black));
        let config = GameConfig::with_komi(9, 6.5).expect("config");
        let state = GameState::replay_with_setup(config, &setup, Color::White, &[])
            .expect("setup position");

        match analyze_dead_stones_with(prepared, &state, &setup) {
            DeadSuggestion::Stones(dead) => {
                assert!(dead.contains(&Point::new(4, 4)), "黑子应被判死: {dead:?}");
                assert_eq!(dead.len(), 1, "白棋不应被判死: {dead:?}");
            }
            DeadSuggestion::Local(_) => panic!("expected a KataGo engine"),
            DeadSuggestion::Failed(err) => panic!("analysis failed: {err}"),
        }
    }

    fn prepared_profile(id: &str) -> PreparedEngines {
        let profile = weiqi_bot::BotCatalog::builtin()
            .get(id)
            .expect("profile")
            .clone();
        let (_, fallback_notices) = mpsc::channel();
        PreparedEngines {
            move_engine: Some(Box::new(weiqi_bot::BotEngine::new(profile.clone(), 1))),
            hint_engine: Some(Box::new(weiqi_bot::BotEngine::new(profile.clone(), 1))),
            notices: Vec::new(),
            fallback_notices,
            opponent_label: Some(profile.id.clone()),
            opponent_name: Some(profile.name.clone()),
            opponent_rank: Some(profile.rank.to_string()),
            opponent_id: Some(profile.id.clone()),
            move_budget: profile.budget,
            strongest: StrongestBackend::PureRust,
            analysis_external: false,
        }
    }

    fn prepared_hotseat() -> PreparedEngines {
        let (_, fallback_notices) = mpsc::channel();
        PreparedEngines {
            move_engine: None,
            hint_engine: None,
            notices: Vec::new(),
            fallback_notices,
            opponent_label: None,
            opponent_name: None,
            opponent_rank: None,
            opponent_id: None,
            move_budget: Budget::default(),
            strongest: StrongestBackend::PureRust,
            analysis_external: false,
        }
    }

    #[test]
    fn switching_opponent_keeps_the_board_and_toggles_ai() {
        let mut session = hotseat_session(None);
        let moves = session.app().game().move_number();
        session.apply_opponent_switch(prepared_profile("kyu_10k"));
        assert_eq!(session.opponent_id(), Some("kyu_10k"));
        assert!(session.app().ai_config().is_some());
        assert_eq!(session.app().game().move_number(), moves);

        session.apply_opponent_switch(prepared_hotseat());
        assert_eq!(session.opponent_id(), None);
        assert!(session.app().ai_config().is_none());
        assert_eq!(session.app().game().move_number(), moves);
    }

    #[test]
    fn switching_language_relocalizes_opponent_name() {
        let mut session = hotseat_session(None);
        session.apply_opponent_switch(prepared_profile("kyu_10k"));
        let white_name =
            |session: &GameSession| session.view().white.expect("white player exists").name;
        assert_eq!(white_name(&session), "10 级");
        session.set_language(Language::En);
        assert_eq!(white_name(&session), "10 kyu");
        session.set_language(Language::Zh);
        assert_eq!(white_name(&session), "10 级");
    }

    #[test]
    fn prepared_opponent_name_follows_requested_language() {
        let mut cfg = session_config(Some("kyu_10k"));
        cfg.lang = Language::En;
        let session = GameSession::start_with_prepared(cfg, prepared_profile("kyu_10k"))
            .expect("start_with_prepared 应成功");
        assert_eq!(
            session.view().white.expect("white player exists").name,
            "10 kyu"
        );
    }

    #[test]
    fn scoring_click_toggles_dead_stone_once() {
        let mut session = session_in_scoring();
        let black = Point::new(0, 0);

        session.click(black);
        assert!(
            session.view().board.dead.contains(&black),
            "计分阶段单击应只标记一次死子"
        );

        session.click(black);
        assert!(
            session.view().board.dead.is_empty(),
            "再次点击同一点应取消死子"
        );
    }

    #[test]
    fn japanese_handicap_dead_stone_changes_score() {
        let config = GameConfig::with_komi(9, 0.5)
            .expect("valid config")
            .with_ruleset(Ruleset::Japanese)
            .with_handicap(2)
            .with_end_mode(EndMode::AgreeDeadStones);
        let stones = handicap_points(9, 2);
        assert_eq!(stones.len(), 2, "9 路 2 子让子应有两个摆子点");
        let state = GameState::new_with_setup(config.clone(), &stones, &[], Color::White)
            .expect("valid handicap setup");
        let app =
            LocalApp::with_ai_state(config, TimeControl::unlimited(), None, Color::White, state);
        let mut session =
            GameSession::start_headless(app, None, None, None, None, None, Color::White);

        // 让子局白先；双方依次停一手进入计分。
        session.handle(Event::Key(Key::Pass));
        session.handle(Event::Key(Key::Enter));
        session.handle(Event::Key(Key::Pass));
        session.handle(Event::Key(Key::Enter));
        assert!(session.app().is_scoring(), "双 Pass 必须进入计分");

        let live = session.app().game().score_with(&BTreeSet::new());
        session.click(stones[0]);
        assert!(session.view().board.dead.contains(&stones[0]));
        let dead = session.app().game().score_with(session.app().dead_stones());
        assert_ne!(live, dead, "标记让子死子必须改变日本规则分数");
    }

    #[test]
    fn scoring_enter_finishes_and_escape_resumes() {
        let mut session = session_in_scoring();
        // 清理上一个确认 Enter 的防重锁；实际界面由 Tick 完成。
        session.tick(Instant::now());
        session.handle(Event::Key(Key::Enter));
        assert!(!session.app().is_scoring());
        assert!(session.view().result.is_some(), "同意后应产生结果面板");

        let mut session = session_in_scoring();
        session.handle(Event::Key(Key::Cancel));
        assert!(!session.app().is_scoring());
        assert!(session.view().scoring.is_none());
        assert!(session.view().result.is_none(), "返回续弈不得结束对局");
    }

    #[test]
    fn requeue_resets_board_and_clock() {
        let control = TimeControl::absolute(Duration::from_secs(60));
        let app = LocalApp::with_time_control(config(), control);
        let mut session =
            GameSession::start_headless(app, None, None, None, None, None, Color::Black);
        session.click(Point::new(4, 4));
        let start = Instant::now();
        session.tick(start);
        session.tick(start + Duration::from_secs(3));
        assert!(
            session.app().clock_views().1.main_left < Duration::from_secs(60),
            "轮到白方时白方时钟应在走"
        );

        session.handle(Event::Key(Key::Resign));
        session.handle(Event::Key(Key::Enter));
        assert!(session.view().result.is_some());

        session.handle(Event::Key(Key::Requeue));
        assert!(session.view().dialog.is_some(), "再来一局应先确认");
        session.handle(Event::Key(Key::Enter));

        assert_eq!(session.app().game().move_number(), 0, "棋盘应重置");
        assert!(session.view().result.is_none());
        let (black, white) = session.app().clock_views();
        assert_eq!(black.main_left, Duration::from_secs(60), "黑方时钟恢复初始");
        assert_eq!(white.main_left, Duration::from_secs(60), "白方时钟恢复初始");
    }

    #[test]
    fn second_game_is_archived_again() {
        let dir = TempDir::new("archive-replay");
        let mut session = GameSession::start_headless(
            LocalApp::new(config()),
            None,
            None,
            None,
            Some(dir.path().to_path_buf()),
            None,
            Color::Black,
        );

        // 第一局：直接认输。
        session.handle(Event::Key(Key::Resign));
        session.handle(Event::Key(Key::Enter));
        assert!(session.view().result.is_some());

        // 再来一局并确认。
        session.handle(Event::Key(Key::Requeue));
        session.handle(Event::Key(Key::Enter));
        assert_eq!(session.app().game().move_number(), 0);

        // 第二局：同样认输。
        session.handle(Event::Key(Key::Resign));
        session.handle(Event::Key(Key::Enter));

        let archived = std::fs::read_dir(dir.path())
            .expect("读取归档目录")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("sgf"))
            .count();
        assert_eq!(archived, 2, "两局结束都应各归档一次");
        let notice = session.notices().last().expect("归档后应有提示");
        assert!(
            notice.text.contains("归档"),
            "提示应说明归档结果: {notice:?}"
        );
        assert_eq!(notice.level, NoticeLevel::Info, "归档成功属于信息提示");
    }

    // ---- 自动存档、继续与 SGF 保存 ----

    #[test]
    fn autosave_round_trip_resumes_board_clock_color_and_opponent() {
        let dir = TempDir::new("resume");
        let path = dir.path().join("autosave.json");
        let control = TimeControl::absolute(Duration::from_secs(300));
        let game_config = GameConfig::with_komi(9, 6.5).expect("config");
        let mut app = LocalApp::with_time_control(game_config, control);
        app.set_opponent_id(Some(String::from("kyu_10k")));
        let mut session = GameSession::start_headless(
            app,
            None,
            None,
            Some(path.clone()),
            Some(dir.path().join("games")),
            Some(String::from("kyu_10k")),
            Color::Black,
        );
        session.click(Point::new(4, 4));
        let start = Instant::now();
        session.tick(start);
        session.tick(start + Duration::from_secs(2));

        let moves = session.app().game().move_number();
        let clocks = session.app().clock_views();
        assert_eq!(moves, 1, "应先落一手再关闭");
        assert!(session.request_quit());

        let loaded = autosave::AutosaveFile::load_from(&path)
            .saved
            .expect("autosave should exist")
            .restore()
            .expect("autosave should restore");
        let resumed = GameSession::resume_headless(
            loaded,
            Language::Zh,
            Theme::Default,
            true,
            None,
            None,
            Some(path),
            None,
        )
        .expect("resume should succeed");

        assert_eq!(resumed.app().game().move_number(), moves, "手数应一致");
        assert_eq!(resumed.app().human_color(), Color::Black, "执子颜色应一致");
        assert_eq!(resumed.opponent_id(), Some("kyu_10k"), "对手 id 应一致");
        assert_eq!(resumed.app().clock_views(), clocks, "双方剩余时间应一致");
    }

    #[test]
    fn on_close_writes_autosave_once() {
        let dir = TempDir::new("close");
        let path = dir.path().join("autosave.json");
        let mut session = GameSession::start_headless(
            LocalApp::new(config()),
            None,
            None,
            Some(path.clone()),
            Some(dir.path().join("games")),
            None,
            Color::Black,
        );
        session.click(Point::new(4, 4));

        assert!(session.on_close(), "首次关闭应写自动存档");
        assert!(path.exists(), "关闭后应存在自动存档");
        assert!(
            autosave::AutosaveFile::load_from(&path).saved.is_some(),
            "自动存档应可解析"
        );
        assert!(!session.on_close(), "重复关闭不得重复写盘");
        assert!(!session.on_close(), "多次关闭仍应幂等");
    }

    #[test]
    fn save_writes_dt_re_pb_pw_ru_ha_metadata() {
        let dir = TempDir::new("sgf-meta");
        let path = dir.path().join("game.sgf");
        let game_config = GameConfig::with_komi(9, 0.5)
            .expect("config")
            .with_ruleset(Ruleset::Japanese)
            .with_handicap(2)
            .with_end_mode(EndMode::AgreeDeadStones);
        let stones = handicap_points(9, 2);
        let state = GameState::new_with_setup(game_config.clone(), &stones, &[], Color::White)
            .expect("valid handicap setup");
        let app = LocalApp::with_ai_state(
            game_config,
            TimeControl::unlimited(),
            None,
            Color::White,
            state,
        );
        let mut session = GameSession::start_headless(
            app,
            None,
            None,
            None,
            Some(dir.path().to_path_buf()),
            None,
            Color::White,
        );

        session.handle(Event::Key(Key::Resign));
        session.handle(Event::Key(Key::Enter));
        assert!(session.view().result.is_some(), "认输应结束对局");

        session.set_save_path(Some(path.clone()));
        session.handle(Event::Key(Key::Save));
        session.handle(Event::Key(Key::Enter));

        let text = std::fs::read_to_string(&path).expect("SGF should be written");
        for property in ["DT[", "RE[", "PB[", "PW[", "RU[Japanese]", "HA[2]", "AB["] {
            assert!(text.contains(property), "{property} missing in {text}");
        }
    }

    #[test]
    fn save_without_path_reports_and_keeps_game() {
        let mut session = hotseat_session(None);
        session.set_language(Language::En);
        session.click(Point::new(4, 4));
        let moves = session.app().game().move_number();
        session.set_save_path(None);

        session.handle(Event::Key(Key::Save));
        assert!(session.view().dialog.is_some(), "保存应先弹确认框");
        session.handle(Event::Key(Key::Enter));

        assert_eq!(session.app().message(), "no save path configured");
        assert_eq!(
            session.app().game().move_number(),
            moves,
            "保存失败不得改变棋局"
        );
    }

    #[test]
    fn archive_failure_keeps_autosave() {
        let dir = TempDir::new("archive-fail");
        // 用一个普通文件冒充归档目录，使 archive 必然失败。
        let archive_target = dir.path().join("archive-target");
        std::fs::write(&archive_target, b"not a directory").expect("write file");
        let autosave_path = dir.path().join("autosave.json");
        let mut session = GameSession::start_headless(
            LocalApp::new(config()),
            None,
            None,
            Some(autosave_path.clone()),
            Some(archive_target),
            None,
            Color::Black,
        );
        session.click(Point::new(4, 4));
        assert!(autosave_path.exists(), "落子后应写入自动存档");

        session.handle(Event::Key(Key::Resign));
        session.handle(Event::Key(Key::Enter));
        assert!(session.view().result.is_some(), "认输应结束对局");
        assert!(
            autosave_path.exists(),
            "归档失败时自动存档必须保留，不得删除"
        );
        assert!(
            session
                .notices()
                .iter()
                .any(|notice| notice.text.contains("归档未完成")
                    && notice.level == NoticeLevel::Warning),
            "应提示归档未完成且保留自动存档: {:?}",
            session.notices()
        );
    }

    fn session_config(opponent: Option<&str>) -> SessionConfig {
        SessionConfig {
            size: 9,
            komi: 7.5,
            ruleset: Ruleset::Chinese,
            handicap: 0,
            time_control: TimeControl::unlimited(),
            human: Color::Black,
            opponent: opponent.map(str::to_owned),
            seed: 1,
            lang: Language::Zh,
            theme: Theme::Default,
            coordinates: true,
            show_winrate: false,
        }
    }

    #[test]
    fn start_with_prepared_matches_start() {
        let prepared = engine_setup::prepare(9, 7.5, 1, None, false);
        let from_prepared = GameSession::start_with_prepared(session_config(None), prepared)
            .expect("start_with_prepared 应成功");
        let direct = GameSession::start(session_config(None)).expect("start 应成功");

        assert_eq!(from_prepared.human_color(), direct.human_color());
        assert_eq!(from_prepared.has_ai(), direct.has_ai());
        assert_eq!(from_prepared.move_count(), direct.move_count());
        assert!(!from_prepared.has_ai(), "热座不应有 AI 对手");
        assert_eq!(from_prepared.opponent_id(), None);
    }

    #[test]
    fn resume_with_prepared_matches_resume_autosave() {
        let dir = TempDir::new("resume-prepared");
        let path = dir.path().join("autosave.json");
        let game_config = GameConfig::with_komi(9, 6.5).expect("config");
        let mut app = LocalApp::with_time_control(
            game_config,
            TimeControl::absolute(Duration::from_secs(300)),
        );
        app.set_opponent_id(Some(String::from("kyu_10k")));
        let mut session = GameSession::start_headless(
            app,
            None,
            None,
            Some(path.clone()),
            Some(dir.path().join("games")),
            Some(String::from("kyu_10k")),
            Color::Black,
        );
        session.click(Point::new(4, 4));
        assert!(session.request_quit());

        let loaded = autosave::AutosaveFile::load_from(&path)
            .saved
            .expect("autosave should exist")
            .restore()
            .expect("autosave should restore");
        let prepared = engine_setup::prepare(
            loaded.config.size,
            loaded.config.komi,
            1,
            loaded.opponent.as_deref(),
            false,
        );
        let from_prepared = GameSession::resume_with_prepared(
            loaded.clone(),
            Language::Zh,
            Theme::Default,
            true,
            prepared,
        )
        .expect("resume_with_prepared 应成功");
        let direct = GameSession::resume_autosave(loaded, Language::Zh, Theme::Default, true)
            .expect("resume_autosave 应成功");

        assert_eq!(from_prepared.move_count(), direct.move_count());
        assert_eq!(from_prepared.opponent_id(), direct.opponent_id());
        assert_eq!(from_prepared.human_color(), direct.human_color());
    }

    #[test]
    fn practice_with_prepared_continues_review_position() {
        let base = GameConfig::with_komi(9, 7.5).expect("config");
        let state = GameState::replay(
            base,
            &[
                Move::Play(Point::new(2, 2)),
                Move::Play(Point::new(4, 4)),
                Move::Play(Point::new(6, 6)),
            ],
        )
        .expect("replay");
        let mut cfg = session_config(Some("kyu_10k"));
        cfg.human = Color::White;
        let session = GameSession::practice_with_prepared(cfg, state, prepared_profile("kyu_10k"))
            .expect("practice 应成功");

        assert_eq!(session.move_count(), 3, "续弈应从复盘手数继续");
        assert_eq!(session.human_color(), Color::White, "人类执当前行棋方");
        assert_eq!(session.opponent_id(), Some("kyu_10k"));
        assert_eq!(
            session.app().game().config().end_mode,
            EndMode::AgreeDeadStones,
            "续弈应统一为死子确认终局"
        );
    }

    #[test]
    fn live_winrate_requests_and_clamps() {
        let mut session = live_eval_session(1.4, true);
        assert!(session.show_winrate_enabled());
        session.tick(Instant::now());
        poll_until(&mut session, Duration::from_secs(3), |session| {
            session.black_winrate().is_some()
        });
        assert_eq!(session.black_winrate(), Some(1.0), "越界值应钳制到 1.0");
    }

    #[test]
    fn black_winrate_conversion_covers_boundaries() {
        assert_eq!(black_winrate_from(0.0, Color::Black), 0.0);
        assert_eq!(black_winrate_from(0.5, Color::Black), 0.5);
        assert_eq!(black_winrate_from(1.0, Color::Black), 1.0);
        assert_eq!(black_winrate_from(-0.2, Color::Black), 0.0);
        assert_eq!(black_winrate_from(1.4, Color::Black), 1.0);
        assert!((black_winrate_from(0.8, Color::White) - 0.2).abs() < 1e-6);
        assert_eq!(black_winrate_from(0.0, Color::White), 1.0);
        assert_eq!(black_winrate_from(1.0, Color::White), 0.0);
    }

    #[test]
    fn black_score_conversion_covers_signs() {
        assert_eq!(black_score_from(3.5, Color::Black), 3.5);
        assert_eq!(black_score_from(-2.0, Color::Black), -2.0);
        assert_eq!(black_score_from(3.5, Color::White), -3.5);
        assert_eq!(black_score_from(-2.0, Color::White), 2.0);
        assert_eq!(black_score_from(0.0, Color::White), 0.0);
    }

    #[test]
    fn live_winrate_reports_black_score_lead() {
        let mut session = live_eval_session_with(0.6, 4.5, true);
        session.tick(Instant::now());
        poll_until(&mut session, Duration::from_secs(3), |session| {
            session.black_winrate().is_some()
        });
        assert_eq!(session.black_score_lead(), Some(4.5));
    }

    #[test]
    fn live_winrate_is_disabled_without_external_engine() {
        let mut session = live_eval_session(0.7, false);
        assert!(!session.winrate_available());
        assert!(
            !session.show_winrate_enabled(),
            "无外部分析引擎时不应自动开启"
        );
        session.tick(Instant::now());
        assert!(session.black_winrate().is_none());
        assert!(!session.winrate_pending());
        session.set_show_winrate(true);
        assert!(!session.show_winrate_enabled(), "无引擎时开关保持关闭");
        assert!(session.eval_pending.is_empty(), "不得投递无法兑现的分析");
    }

    #[test]
    fn stale_live_eval_result_is_dropped() {
        let mut session = live_eval_session(0.9, true);
        let key = session.eval_key();
        let stale = (key.0, key.1, key.2 ^ 1);
        session.apply_live_eval(analysis_event(0.9), stale);
        assert!(session.black_winrate().is_none(), "过期结果不应写入");
        session.apply_live_eval(analysis_event(0.9), key);
        assert_eq!(session.black_winrate(), Some(0.9));
    }

    #[test]
    fn opponent_switch_clears_live_winrate() {
        let mut session = live_eval_session(0.6, true);
        session.tick(Instant::now());
        poll_until(&mut session, Duration::from_secs(3), |session| {
            session.black_winrate().is_some()
        });
        assert!(session.black_winrate().is_some());

        session.apply_opponent_switch(prepared_hotseat());
        assert!(session.black_winrate().is_none(), "换对手后旧胜率必须清空");
        assert!(!session.winrate_available());
        assert!(session.eval_pending.is_empty());
    }
}
