//! 本地热座对局的状态机（不依赖终端，便于测试）。
//!
//! 拆分为会话/计分状态机（本模块）、只读视图（[`view`]）、AI 与提示（[`ai`]）
//! 以及持久化副作用（[`persist`]）；对外仍由 `app_local` 兼容导出 [`LocalApp`]。

mod ai;
mod persist;
mod view;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use weiqi_ai::AiConfig;
use weiqi_core::{
    ClockEvent, ClockSnapshot, Color, EndReason, GameClock, GameConfig, GameState, Move,
    MoveOutcome, PlayerClockView, Point, Score, TimeControl,
};
use weiqi_engine::Budget;

use crate::app_core::{
    AnalysisPanel, App, BoardView, CandidateView, DialogView, Effect, Event, FinishReason, Key,
    Language, StatusBar, Theme, ViewModel, key_hint, move_list_lang, move_sidebar_lang,
};
use crate::i18n;

/// 需要统一确认对话框的操作：认输、停一手、保存、开新局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Resign,
    Pass,
    Save,
    Requeue,
}

impl Confirm {
    /// 打开确认框时显示在状态栏的提示。
    const fn prompt(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Resign, Language::Zh) => "按 Enter 认输，Esc 取消",
            (Self::Resign, Language::En) => "press enter to resign, esc to cancel",
            (Self::Pass, Language::Zh) => "按 Enter 停一手，Esc 取消",
            (Self::Pass, Language::En) => "press enter to pass, esc to cancel",
            (Self::Save, Language::Zh) => "按 Enter 保存，Esc 取消",
            (Self::Save, Language::En) => "press enter to save, esc to cancel",
            (Self::Requeue, Language::Zh) => "按 Enter 开新局，Esc 取消",
            (Self::Requeue, Language::En) => "press enter to start a new game, esc to cancel",
        }
    }

    /// Esc 取消后的提示。
    const fn cancelled(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Resign, Language::Zh) => "已取消认输",
            (Self::Resign, Language::En) => "resign cancelled",
            (Self::Pass, Language::Zh) => "已取消停一手",
            (Self::Pass, Language::En) => "pass cancelled",
            (Self::Save, Language::Zh) => "已取消保存",
            (Self::Save, Language::En) => "save cancelled",
            (Self::Requeue, Language::Zh) => "已取消开新局",
            (Self::Requeue, Language::En) => "new game cancelled",
        }
    }

    /// 对话框标题与正文。
    fn dialog(self, lang: Language) -> DialogView {
        let (title, question) = match (self, lang) {
            (Self::Resign, Language::Zh) => (" 认输 ", "认输这一局？"),
            (Self::Resign, Language::En) => (" Resign ", "Resign this game?"),
            (Self::Pass, Language::Zh) => (" 停一手 ", "停一手？"),
            (Self::Pass, Language::En) => (" Pass ", "Pass this turn?"),
            (Self::Save, Language::Zh) => (" 保存 ", "保存为 SGF 棋谱？"),
            (Self::Save, Language::En) => (" Save ", "Save this game to SGF?"),
            (Self::Requeue, Language::Zh) => (" 新局 ", "开始新的一局？"),
            (Self::Requeue, Language::En) => (" New game ", "Start a new game?"),
        };
        DialogView {
            title: String::from(title),
            lines: vec![
                String::from(question),
                String::from(i18n::t(
                    lang,
                    "Enter：确认 · Esc：取消",
                    "Enter: yes · Esc: no",
                )),
            ],
        }
    }
}

/// 恢复对局的状态栏提示。
fn resume_message(lang: Language, move_number: u32) -> String {
    match lang {
        Language::Zh => format!("已从第 {move_number} 手恢复对局"),
        Language::En => format!("resumed at move {move_number}"),
    }
}

/// 状态栏常驻展示的「当前最强」后端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrongestBackend {
    /// KataGo 走子引擎。
    KataGo,
    /// KataGo Human SL 模型。
    HumanSl,
    /// 纯 Rust 保底档位。
    PureRust,
}

/// 本地热座对局应用。
pub struct LocalApp {
    game: GameState,
    cursor: Point,
    /// 是否在棋盘四周显示坐标。
    coordinates: bool,
    message: String,
    clock: GameClock,
    last_tick: Option<Instant>,
    timeout_winner: Option<Color>,
    show_help: bool,
    ai: Option<AiConfig>,
    human: Color,
    save_path: Option<PathBuf>,
    pending_engine: Option<u64>,
    pending_hint: Option<u64>,
    hint: Option<AnalysisPanel>,
    opponent_label: Option<String>,
    opponent_id: Option<String>,
    next_engine_id: u64,
    /// 棋盘或时钟发生变化，下一轮需要写入自动存档。
    dirty: bool,
    /// 终局归档副作用已产生，避免重复归档。
    finish_reported: bool,
    /// 本会话的局序号；`n` 再来一局时递增。
    session: u64,
    /// 从自动存档恢复时的着手数；语言切换时据此重写恢复提示。
    resumed_move: Option<u32>,
    /// 走子请求使用的预算；由 `main` 从档位下发。
    move_budget: Budget,
    /// 走子请求创建时刻；渲染「AI 思考中」用，不读系统时间。
    thinking_since: Option<Instant>,
    /// 已用重试次数；成功落子/人类走子/悔棋后清零。
    genmove_retries: u8,
    /// 等待 Enter 确认的操作；同一时刻最多一个。
    confirm: Option<Confirm>,
    /// 是否处于死子协商的计分阶段。
    scoring: bool,
    /// 计分阶段已标记的死子。
    dead: BTreeSet<Point>,
    /// 是否在棋子上显示手数。
    show_move_numbers: bool,
    /// 是否暂停对局：冻结时钟并拒绝落子/操作。
    paused: bool,
    /// 界面语言。
    lang: Language,
    /// 配色主题。
    theme: Theme,
    /// 提示候选点（用于棋盘标记）。
    hint_candidates: Vec<CandidateView>,
    /// 对手展示名与估算等级（人机对局）。
    opponent_name: Option<String>,
    opponent_rank: Option<String>,
    /// 状态栏常驻的当前最强后端；`None` 时不展示。
    strongest_backend: Option<StrongestBackend>,
}

impl LocalApp {
    /// 按配置创建一局新棋，光标置于棋盘中央，不限时。
    #[must_use]
    pub fn new(config: GameConfig) -> Self {
        Self::with_time_control(config, TimeControl::unlimited())
    }

    /// 按配置与时间制创建一局新棋，光标置于棋盘中央。
    #[must_use]
    pub fn with_time_control(config: GameConfig, control: TimeControl) -> Self {
        let size = config.size;
        Self {
            game: GameState::new(config),
            cursor: Point::new(size / 2, size / 2),
            coordinates: true,
            message: String::new(),
            clock: GameClock::new(control),
            last_tick: None,
            timeout_winner: None,
            show_help: false,
            ai: None,
            human: Color::Black,
            save_path: None,
            pending_engine: None,
            pending_hint: None,
            hint: None,
            opponent_label: None,
            opponent_id: None,
            next_engine_id: 0,
            dirty: false,
            finish_reported: false,
            session: 0,
            resumed_move: None,
            move_budget: Budget::default(),
            thinking_since: None,
            genmove_retries: 0,
            confirm: None,
            scoring: false,
            dead: BTreeSet::new(),
            show_move_numbers: false,
            paused: false,
            lang: Language::default(),
            theme: Theme::default(),
            hint_candidates: Vec::new(),
            opponent_name: None,
            opponent_rank: None,
            strongest_backend: None,
        }
    }

    /// 从自动存档恢复对局：重放局面并恢复时钟与执子颜色。
    ///
    /// 恢复后不立即写入存档；下一次落子、悔棋或退出时再持久化。
    #[must_use]
    pub fn resume(
        config: GameConfig,
        control: TimeControl,
        ai: Option<AiConfig>,
        human: Color,
        game: GameState,
        clock: ClockSnapshot,
    ) -> Self {
        let move_number = game.move_number();
        let message = resume_message(Language::default(), move_number);
        let mut app = Self::restore_session(config, control, ai, human, game, clock, message);
        app.resumed_move = Some(move_number);
        app
    }

    /// 从任意局面开始练习（错题重试）：时钟重置为不限时。
    #[must_use]
    pub fn practice(
        config: GameConfig,
        ai: Option<AiConfig>,
        human: Color,
        game: GameState,
        message: impl Into<String>,
    ) -> Self {
        let control = TimeControl::unlimited();
        let clock = GameClock::new(control).snapshot();
        Self::restore_session(config, control, ai, human, game, clock, message.into())
    }

    fn restore_session(
        config: GameConfig,
        control: TimeControl,
        ai: Option<AiConfig>,
        human: Color,
        game: GameState,
        clock: ClockSnapshot,
        message: String,
    ) -> Self {
        let size = config.size;
        let scoring = game.is_scoring();
        let dead = if scoring {
            game.suggest_dead_stones()
        } else {
            BTreeSet::new()
        };
        Self {
            game,
            cursor: Point::new(size / 2, size / 2),
            coordinates: true,
            message,
            clock: GameClock::restore(control, clock),
            last_tick: None,
            timeout_winner: None,
            show_help: false,
            ai,
            human,
            save_path: None,
            pending_engine: None,
            pending_hint: None,
            hint: None,
            opponent_label: None,
            opponent_id: None,
            next_engine_id: 0,
            dirty: false,
            finish_reported: false,
            session: 0,
            resumed_move: None,
            move_budget: Budget::default(),
            thinking_since: None,
            genmove_retries: 0,
            confirm: None,
            scoring,
            dead,
            show_move_numbers: false,
            paused: false,
            lang: Language::default(),
            theme: Theme::default(),
            hint_candidates: Vec::new(),
            opponent_name: None,
            opponent_rank: None,
            strongest_backend: None,
        }
    }

    /// 按配置、时间制与 AI 设置创建一局新棋；`human` 指定人类执子颜色。
    ///
    /// 应用核心只记录 AI 配置；真正的引擎调用由 `main` 执行 [`Effect::Engine`] 完成。
    #[must_use]
    pub fn with_ai(
        config: GameConfig,
        control: TimeControl,
        ai: Option<AiConfig>,
        human: Color,
    ) -> Self {
        let mut app = Self::with_time_control(config, control);
        app.ai = ai;
        app.human = human;
        app
    }

    /// AI 配置；`None` 表示纯热座对局。
    #[must_use]
    pub fn ai_config(&self) -> Option<AiConfig> {
        self.ai
    }

    /// 对局中更换或关闭 AI 对手；进行中的旧请求作废，下一次 Tick 按新对手重新决策。
    pub fn set_ai(&mut self, ai: Option<AiConfig>) {
        self.ai = ai;
        self.pending_engine = None;
        self.thinking_since = None;
        self.genmove_retries = 0;
        self.dirty = true;
    }

    /// 设置 SGF 存档路径。
    pub fn set_save_path(&mut self, path: Option<PathBuf>) {
        self.save_path = path;
    }

    /// 设置状态栏展示的对手标签（例如 `novice_20k (20k, heuristic)`）。
    pub fn set_opponent_label(&mut self, label: impl Into<String>) {
        self.opponent_label = Some(label.into());
    }

    /// 设置对手展示名与估算等级（人机对局球员栏使用）。
    pub fn set_opponent_profile(&mut self, name: Option<String>, rank: Option<String>) {
        self.opponent_name = name;
        self.opponent_rank = rank;
    }

    /// 设置界面语言。
    pub fn set_language(&mut self, lang: Language) {
        self.lang = lang;
        if let Some(move_number) = self.resumed_move {
            self.message = resume_message(lang, move_number);
        }
    }

    /// 设置配色主题。
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// 从已构造的局面开始人机/热座对局（用于让子摆子）。
    #[must_use]
    pub fn with_ai_state(
        config: GameConfig,
        control: TimeControl,
        ai: Option<AiConfig>,
        human: Color,
        game: GameState,
    ) -> Self {
        let clock = GameClock::new(control).snapshot();
        Self::restore_session(config, control, ai, human, game, clock, String::new())
    }

    /// 设置是否显示手数。
    pub fn set_show_move_numbers(&mut self, show: bool) {
        self.show_move_numbers = show;
    }

    /// 是否处于计分阶段。
    #[must_use]
    pub fn is_scoring(&self) -> bool {
        self.scoring
    }

    /// 是否有提示分析在途；GUI 用它避免实时胜率抢占同一分析队列。
    #[must_use]
    pub fn hint_pending(&self) -> bool {
        self.pending_hint.is_some()
    }

    /// 计分阶段已标记的死子。
    #[must_use]
    pub fn dead_stones(&self) -> &BTreeSet<Point> {
        &self.dead
    }

    /// 用建议结果替换计分阶段的死子标记；返回实际标记数。
    ///
    /// 只在计分阶段生效；空点与越界点会被忽略。
    pub fn set_dead_stones(&mut self, dead: &BTreeSet<Point>) -> usize {
        if !self.scoring {
            return 0;
        }
        self.dead = dead
            .iter()
            .copied()
            .filter(|point| self.game.board().get(*point).is_some())
            .collect();
        self.dead.len()
    }

    /// 设置走子请求预算（来自所选档位）。
    pub fn set_move_budget(&mut self, budget: Budget) {
        self.move_budget = budget;
    }

    /// 设置写入自动存档与档案的对手档位 id。
    pub fn set_opponent_id(&mut self, id: Option<String>) {
        self.opponent_id = id;
    }

    /// 设置状态栏常驻的「当前最强」后端。
    pub fn set_strongest_backend(&mut self, backend: Option<StrongestBackend>) {
        self.strongest_backend = backend;
    }

    /// 人类执子颜色。
    #[must_use]
    pub fn human_color(&self) -> Color {
        self.human
    }

    /// 当前的 SGF 存档路径。
    #[must_use]
    pub fn save_path(&self) -> Option<&Path> {
        self.save_path.as_deref()
    }
    /// 注入经过时间推进时钟；已终局或已超时时不再推进。
    pub fn advance(&mut self, elapsed: Duration) -> ClockEvent {
        if self.paused
            || self.scoring
            || self.timeout_winner.is_some()
            || self.game.result().is_some()
        {
            return ClockEvent::Running;
        }
        let event = self.clock.tick(elapsed);
        if event != ClockEvent::Running {
            self.dirty = true;
        }
        if let ClockEvent::Timeout { color } = event {
            self.timeout_winner = Some(color.opposite());
            self.message = self
                .result_text()
                .unwrap_or_else(|| String::from(i18n::t(self.lang, "超时", "timeout")));
        }
        event
    }

    /// 双方时钟快照 `(黑, 白)`。
    #[must_use]
    pub fn clock_views(&self) -> (PlayerClockView, PlayerClockView) {
        (
            self.clock.remaining(Color::Black),
            self.clock.remaining(Color::White),
        )
    }

    /// 本局时间制。
    #[must_use]
    pub fn time_control(&self) -> TimeControl {
        self.clock.control()
    }

    /// 打开帮助浮层。
    pub fn show_help(&mut self) {
        self.show_help = true;
    }

    /// 切换帮助浮层的可见性。
    pub fn toggle_help(&mut self) {
        self.show_help = !self.show_help;
    }

    /// 帮助浮层是否可见。
    #[must_use]
    pub fn help_visible(&self) -> bool {
        self.show_help
    }

    /// 当前光标位置。
    #[must_use]
    pub fn cursor(&self) -> Point {
        self.cursor
    }

    /// 设置是否显示棋盘坐标。
    pub fn set_coordinates(&mut self, coordinates: bool) {
        self.coordinates = coordinates;
    }

    /// 是否显示棋盘坐标。
    #[must_use]
    pub fn coordinates(&self) -> bool {
        self.coordinates
    }

    /// 按偏移移动光标；越界时钳制在棋盘内。
    pub fn move_cursor(&mut self, dx: i8, dy: i8) {
        let max = i16::from(self.game.config().size) - 1;
        let x = (i16::from(self.cursor.x) + i16::from(dx)).clamp(0, max);
        let y = (i16::from(self.cursor.y) + i16::from(dy)).clamp(0, max);
        self.cursor = Point::new(x as u8, y as u8);
    }

    /// 当前提示或错误信息。
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 棋盘尺寸。
    #[must_use]
    pub fn board_size(&self) -> u8 {
        self.game.config().size
    }

    /// 末手落子位置；若末手是 `Pass` / `Resign` 或尚无走子则为 `None`。
    #[must_use]
    pub fn last_move_point(&self) -> Option<Point> {
        match self.game.last_move() {
            Some(Move::Play(point)) => Some(point),
            Some(Move::Pass | Move::Resign) | None => None,
        }
    }
    /// 底层对局状态（渲染读取棋盘用）。
    #[must_use]
    pub fn game(&self) -> &GameState {
        &self.game
    }
    pub(super) fn apply(&mut self, mv: Move) {
        if self.timeout_winner.is_some() || self.game.result().is_some() {
            self.message = String::from(i18n::t(
                self.lang,
                "对局已结束 - 按 q 退出",
                "game is over - press q to quit",
            ));
            return;
        }
        match self.game.play(mv) {
            Ok(MoveOutcome::Played { captured }) => {
                self.genmove_retries = 0;
                self.thinking_since = None;
                self.dirty = true;
                self.clock.apply_move();
                self.clear_hint();
                self.message = if captured > 0 {
                    match self.lang {
                        Language::Zh => format!("提子 {captured} 颗"),
                        Language::En => format!("captured {captured} stone(s)"),
                    }
                } else {
                    String::new()
                };
            }
            Ok(MoveOutcome::Passed) => {
                self.genmove_retries = 0;
                self.thinking_since = None;
                self.dirty = true;
                self.clock.apply_move();
                self.clear_hint();
                self.message = String::from(i18n::pass(self.lang));
            }
            Ok(MoveOutcome::Finished | MoveOutcome::Resigned) => {
                self.genmove_retries = 0;
                self.thinking_since = None;
                self.dirty = true;
                self.clear_hint();
                self.message = self
                    .result_text()
                    .unwrap_or_else(|| String::from(i18n::t(self.lang, "对局结束", "game over")));
            }
            Ok(MoveOutcome::Scoring) => {
                self.genmove_retries = 0;
                self.thinking_since = None;
                self.dirty = true;
                self.clear_hint();
                self.clock.apply_move();
                self.scoring = true;
                self.dead = self.game.suggest_dead_stones();
                let marked = self.dead.len();
                self.message = if marked == 0 {
                    String::from(i18n::t(
                        self.lang,
                        "计分：标记死子，Enter 同意，Esc 继续对局",
                        "scoring: mark dead stones, enter to agree, esc to resume",
                    ))
                } else {
                    match self.lang {
                        Language::Zh => format!(
                            "计分：已按本地保守建议预标记 {marked} 颗死子，可点击修改；Enter 同意，Esc 继续"
                        ),
                        Language::En => format!(
                            "scoring: pre-marked {marked} dead stones from a conservative local check; click to adjust, enter to agree, esc to resume"
                        ),
                    }
                };
            }
            Err(err) => {
                self.message = i18n::rule_violation(self.lang, &err);
            }
        }
    }

    /// 落子后丢弃当前提示与在途提示；迟到的分析结果会被 id 检查挡下。
    fn clear_hint(&mut self) {
        self.pending_hint = None;
        self.hint = None;
        self.hint_candidates.clear();
    }

    pub(super) fn is_over(&self) -> bool {
        self.timeout_winner.is_some() || self.game.result().is_some()
    }

    /// 对局是否处于暂停状态（时钟冻结、落子被拒）。
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// 暂停/继续；终局、计分或等待 AI 时拒绝并给出提示。
    fn toggle_pause(&mut self) {
        if self.is_over() || self.scoring {
            self.message = String::from(i18n::t(
                self.lang,
                "对局结束后不能暂停",
                "cannot pause after the game ends",
            ));
            return;
        }
        if !self.paused && self.pending_engine.is_some() {
            self.message = String::from(i18n::t(
                self.lang,
                "等待 AI 落子，暂时不能暂停",
                "waiting for AI; cannot pause yet",
            ));
            return;
        }
        self.paused = !self.paused;
        self.last_tick = None;
        self.message = String::from(if self.paused {
            i18n::t(self.lang, "已暂停 · 空格继续", "paused · space to resume")
        } else {
            i18n::t(self.lang, "已继续对局", "resumed")
        });
    }

    /// 暂停期间拒绝操作时的统一提示。
    fn paused_notice(&mut self) {
        self.message = String::from(i18n::t(
            self.lang,
            "对局已暂停 · 空格继续",
            "game paused · press space to resume",
        ));
    }

    /// AI 模式下是否轮到人类且没有在途请求。
    fn human_may_act(&self) -> bool {
        self.ai.is_none() || (self.game.to_move() == self.human && self.pending_engine.is_none())
    }

    /// 落子/Pass/认输前的门禁：终局或 AI 回合/思考中都拒绝并给出提示。
    fn accept_human_action(&mut self) -> bool {
        if self.scoring {
            self.message = String::from(i18n::t(
                self.lang,
                "计分进行中 - Enter 同意，Esc 继续对局",
                "scoring in progress - enter to agree, esc to resume",
            ));
            return false;
        }
        if self.is_over() {
            self.message = String::from(i18n::t(
                self.lang,
                "对局已结束 - 按 q 退出",
                "game is over - press q to quit",
            ));
            return false;
        }
        if !self.human_may_act() {
            self.message = String::from(i18n::t(self.lang, "等待 AI 落子", "waiting for AI"));
            return false;
        }
        true
    }
    /// 回退最近一手；人机对局中若回退后轮到 AI，则再回退一手。
    ///
    /// 时钟已用时间不退还；终局或空历史时拒绝并给出提示。
    fn undo_effect(&mut self) -> Vec<Effect> {
        if self.is_over() {
            self.message = String::from(i18n::t(
                self.lang,
                "无法悔棋 - 对局已结束",
                "cannot undo - game is over",
            ));
            return Vec::new();
        }
        if self.game.history().is_empty() {
            self.message = String::from(i18n::t(self.lang, "没有可悔的棋", "nothing to undo"));
            return Vec::new();
        }

        let config = self.game.config().clone();
        // 悔棋重建必须保留开局摆子（让子）与开局行棋方，否则让子局会丢失。
        let setup = self.game.setup().to_vec();
        let initial = self.game.initial_to_move();
        let mut moves = self.game.history().to_vec();
        moves.pop();
        let mut removed = 1;
        let mut rebuilt =
            match GameState::replay_with_setup(config.clone(), &setup, initial, &moves) {
                Ok(state) => state,
                Err(err) => {
                    self.message = format!(
                        "{}：{}",
                        i18n::t(self.lang, "无法悔棋", "cannot undo"),
                        i18n::rule_violation(self.lang, &err)
                    );
                    return Vec::new();
                }
            };
        if self.ai.is_some() && !moves.is_empty() && rebuilt.to_move() != self.human {
            moves.pop();
            match GameState::replay_with_setup(config.clone(), &setup, initial, &moves) {
                Ok(state) => {
                    rebuilt = state;
                    removed += 1;
                }
                Err(err) => {
                    self.message = format!(
                        "{}：{}",
                        i18n::t(self.lang, "无法悔棋", "cannot undo"),
                        i18n::rule_violation(self.lang, &err)
                    );
                    return Vec::new();
                }
            }
        }

        self.game = rebuilt;
        self.clock.sync_to_move(self.game.to_move());
        self.pending_engine = None;
        self.thinking_since = None;
        self.genmove_retries = 0;
        self.confirm = None;
        self.clear_hint();
        self.dirty = true;
        self.message = match self.lang {
            Language::Zh => format!("已悔棋 {removed} 手"),
            Language::En => format!("undo {removed} move(s)"),
        };
        Vec::new()
    }

    /// 鼠标点击棋盘：首次点击移动光标，再次点击同一点落子；计分阶段直接标记死子。
    fn on_click(&mut self, point: Point) -> Vec<Effect> {
        if self.confirm.is_some() {
            return Vec::new();
        }
        if self.show_help {
            self.show_help = false;
            return Vec::new();
        }
        if self.scoring {
            self.cursor = point;
            return self.on_scoring_key(Key::DeadStone);
        }
        if self.paused {
            self.paused_notice();
            return Vec::new();
        }
        if !self.accept_human_action() {
            return Vec::new();
        }
        if self.cursor == point {
            self.apply(Move::Play(point));
            self.ai_effects()
        } else {
            self.cursor = point;
            Vec::new()
        }
    }

    /// 确认对话框：Enter 执行、Esc 取消，其余按键忽略。
    fn on_confirm(&mut self, confirm: Confirm, key: Key) -> Vec<Effect> {
        match key {
            Key::Enter => {
                self.confirm = None;
                match confirm {
                    Confirm::Resign => {
                        self.apply(Move::Resign);
                        Vec::new()
                    }
                    Confirm::Pass => {
                        self.apply(Move::Pass);
                        self.ai_effects()
                    }
                    Confirm::Save => self.save_effect(),
                    Confirm::Requeue => self.start_new_game(),
                }
            }
            Key::Cancel => {
                self.confirm = None;
                self.message = String::from(confirm.cancelled(self.lang));
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// 打开确认框并给出提示。
    fn request_confirm(&mut self, confirm: Confirm) -> Vec<Effect> {
        // 确认框独占输入，避免帮助浮层叠在其上并吞掉首次按键/点击。
        self.show_help = false;
        self.confirm = Some(confirm);
        self.message = String::from(confirm.prompt(self.lang));
        Vec::new()
    }

    fn on_key(&mut self, key: Key) -> Vec<Effect> {
        if let Some(confirm) = self.confirm {
            return self.on_confirm(confirm, key);
        }
        if key == Key::Help {
            self.toggle_help();
            return Vec::new();
        }
        if self.show_help {
            self.show_help = false;
            return Vec::new();
        }
        if self.scoring {
            return self.on_scoring_key(key);
        }
        if key == Key::Pause {
            self.toggle_pause();
            return Vec::new();
        }
        if self.paused
            && !matches!(
                key,
                Key::Quit
                    | Key::Help
                    | Key::Cancel
                    | Key::ToggleCoordinates
                    | Key::ToggleMoveNumbers
                    | Key::Save
            )
        {
            self.paused_notice();
            return Vec::new();
        }
        match key {
            Key::Quit => vec![Effect::Quit],
            Key::Up => {
                self.move_cursor(0, -1);
                Vec::new()
            }
            Key::Down => {
                self.move_cursor(0, 1);
                Vec::new()
            }
            Key::Left => {
                self.move_cursor(-1, 0);
                Vec::new()
            }
            Key::Right => {
                self.move_cursor(1, 0);
                Vec::new()
            }
            Key::Candidate(rank) => {
                if !self.accept_human_action() {
                    return Vec::new();
                }
                let Some(point) = self
                    .hint_candidates
                    .iter()
                    .find(|candidate| candidate.rank == rank)
                    .map(|candidate| candidate.point)
                else {
                    self.message = match self.lang {
                        Language::Zh => format!("没有第 {rank} 个候选；先按 h"),
                        Language::En => format!("no candidate {rank}; press h first"),
                    };
                    return Vec::new();
                };
                self.cursor = point;
                self.apply(Move::Play(point));
                self.ai_effects()
            }
            Key::Enter => {
                if !self.accept_human_action() {
                    return Vec::new();
                }
                self.apply(Move::Play(self.cursor));
                self.ai_effects()
            }
            Key::Pass => {
                if !self.accept_human_action() {
                    return Vec::new();
                }
                self.request_confirm(Confirm::Pass)
            }
            Key::Resign => {
                // 终局后 `r` 用于复盘刚结束的这局棋；对局中仍是认输。
                if self.is_over() {
                    return self.review_effect();
                }
                if !self.accept_human_action() {
                    return Vec::new();
                }
                self.request_confirm(Confirm::Resign)
            }
            Key::Save => self.request_confirm(Confirm::Save),
            Key::Hint => self.hint_effect(),
            Key::Undo => self.undo_effect(),
            Key::ToggleCoordinates => {
                self.coordinates = !self.coordinates;
                Vec::new()
            }
            Key::ToggleMoveNumbers => {
                self.show_move_numbers = !self.show_move_numbers;
                Vec::new()
            }
            Key::Requeue => {
                if self.is_over() {
                    self.request_confirm(Confirm::Requeue)
                } else {
                    self.message = String::from(i18n::t(
                        self.lang,
                        "对局结束后才能再来一局",
                        "cannot requeue until the game ends",
                    ));
                    Vec::new()
                }
            }
            Key::DeadStone => {
                self.message = String::from(i18n::t(
                    self.lang,
                    "只有计分阶段才能标记死子",
                    "dead-stone marking is only available while scoring",
                ));
                Vec::new()
            }
            Key::Cancel
            | Key::Pause
            | Key::First
            | Key::Last
            | Key::Help
            | Key::Blunder
            | Key::BranchPrev
            | Key::BranchNext
            | Key::DeleteNode
            | Key::CursorUp
            | Key::CursorDown
            | Key::CursorLeft
            | Key::CursorRight
            | Key::ToggleOwnership
            | Key::TogglePerspective
            | Key::Coach
            | Key::Practice => Vec::new(),
        }
    }

    /// 计分阶段按键：移动光标、标记死子、确认或返回续弈；不接受普通落子。
    fn on_scoring_key(&mut self, key: Key) -> Vec<Effect> {
        match key {
            Key::Quit => vec![Effect::Quit],
            Key::Up => {
                self.move_cursor(0, -1);
                Vec::new()
            }
            Key::Down => {
                self.move_cursor(0, 1);
                Vec::new()
            }
            Key::Left => {
                self.move_cursor(-1, 0);
                Vec::new()
            }
            Key::Right => {
                self.move_cursor(1, 0);
                Vec::new()
            }
            Key::ToggleCoordinates => {
                self.coordinates = !self.coordinates;
                Vec::new()
            }
            Key::ToggleMoveNumbers => {
                self.show_move_numbers = !self.show_move_numbers;
                Vec::new()
            }
            Key::Pause => {
                self.message = String::from(i18n::t(
                    self.lang,
                    "计分中不能暂停",
                    "cannot pause while scoring",
                ));
                Vec::new()
            }
            Key::DeadStone => {
                if self.game.board().get(self.cursor).is_some() {
                    if self.dead.remove(&self.cursor) {
                        self.message =
                            String::from(i18n::t(self.lang, "已取消死子", "dead stone cleared"));
                    } else {
                        self.dead.insert(self.cursor);
                        self.message =
                            String::from(i18n::t(self.lang, "已标记死子", "dead stone marked"));
                    }
                } else {
                    self.message =
                        String::from(i18n::t(self.lang, "光标处没有棋子", "no stone at cursor"));
                }
                Vec::new()
            }
            Key::Enter => {
                let dead = self.dead.clone();
                match self.game.finalize_score(&dead) {
                    Ok(_) => {
                        self.scoring = false;
                        self.dirty = true;
                        self.message = self.result_text().unwrap_or_else(|| {
                            String::from(i18n::t(self.lang, "对局结束", "game over"))
                        });
                    }
                    Err(err) => self.message = i18n::rule_violation(self.lang, &err),
                }
                Vec::new()
            }
            Key::Cancel => {
                self.game.resume_from_scoring();
                self.scoring = false;
                self.dead.clear();
                self.clock.sync_to_move(self.game.to_move());
                self.dirty = true;
                self.message = String::from(i18n::t(
                    self.lang,
                    "已恢复对局",
                    "resumed play after scoring",
                ));
                self.ai_effects()
            }
            Key::Save => self.request_confirm(Confirm::Save),
            Key::Help
            | Key::Pass
            | Key::Resign
            | Key::Requeue
            | Key::Hint
            | Key::Undo
            | Key::First
            | Key::Last
            | Key::Blunder
            | Key::BranchPrev
            | Key::BranchNext
            | Key::DeleteNode
            | Key::CursorUp
            | Key::CursorDown
            | Key::CursorLeft
            | Key::CursorRight
            | Key::ToggleOwnership
            | Key::TogglePerspective
            | Key::Coach
            | Key::Practice
            | Key::Candidate(_) => Vec::new(),
        }
    }
    /// 终局后开新局：保留配置/时间制/AI/人类颜色/存档路径与标签。
    fn start_new_game(&mut self) -> Vec<Effect> {
        let config = self.game.config().clone();
        // 再来一局同样保留让子摆子与开局行棋方；重建失败时退回空棋盘，绝不 panic。
        let setup = self.game.setup().to_vec();
        let initial = self.game.initial_to_move();
        let control = self.clock.control();
        let size = config.size;
        self.game = GameState::replay_with_setup(config.clone(), &setup, initial, &[])
            .unwrap_or_else(|_| GameState::new(config));
        self.cursor = Point::new(size / 2, size / 2);
        self.clock = GameClock::new(control);
        self.timeout_winner = None;
        self.pending_engine = None;
        self.pending_hint = None;
        self.hint = None;
        self.thinking_since = None;
        self.genmove_retries = 0;
        self.confirm = None;
        self.resumed_move = None;
        self.scoring = false;
        self.paused = false;
        self.dead.clear();
        self.hint_candidates.clear();
        self.finish_reported = false;
        self.session += 1;
        self.dirty = true;
        self.message = String::from(i18n::t(self.lang, "新的一局", "new game"));
        self.ai_effects()
    }

    /// 处理事件并更新状态；自动存档与终局副作用由 [`App::update`] 追加。
    fn dispatch(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Tick(now) => {
                // 暂停时只刷新基准时刻，恢复后不补扣暂停期间的挂钟时间。
                if self.paused {
                    self.last_tick = Some(now);
                    return Vec::new();
                }
                // 单次 Tick 最多扣 1 秒：阻塞对话框或长帧不应一次性扣掉整段挂钟时间。
                let elapsed = self
                    .last_tick
                    .map_or(Duration::ZERO, |previous| {
                        now.saturating_duration_since(previous)
                    })
                    .min(Duration::from_secs(1));
                self.last_tick = Some(now);
                self.advance(elapsed);
                self.ai_effects()
            }
            Event::Key(key) => self.on_key(key),
            Event::Click(point) => self.on_click(point),
            Event::Engine(event) => self.on_engine(event),
            Event::SaveCompleted { path, error } => {
                self.message = match error {
                    None => match self.lang {
                        Language::Zh => format!("已保存到 {}", path.display()),
                        Language::En => format!("saved to {}", path.display()),
                    },
                    Some(err) => match self.lang {
                        Language::Zh => format!("保存 {} 失败：{err}", path.display()),
                        Language::En => format!("failed to save {}: {err}", path.display()),
                    },
                };
                Vec::new()
            }
            Event::Notice(message) => {
                self.message = message;
                Vec::new()
            }
            Event::Net(_) => Vec::new(),
        }
    }

    /// 终局类型、胜方与分数；对局未结束时为 `None`。
    pub(super) fn end_summary(&self) -> Option<(Option<Color>, FinishReason, Score)> {
        if let Some(winner) = self.timeout_winner {
            return Some((Some(winner), FinishReason::Timeout, self.game.score()));
        }
        let result = self.game.result()?;
        let reason = if result.reason == EndReason::Resign {
            FinishReason::Resign
        } else {
            FinishReason::Scored
        };
        Some((result.winner, reason, result.score.clone()))
    }
}

impl App for LocalApp {
    fn update(&mut self, event: Event) -> Vec<Effect> {
        let mut effects = self.dispatch(event);
        if let Some(finished) = self.take_finished() {
            self.dirty = false;
            effects.push(Effect::LocalFinished(finished));
        } else if !self.is_over() {
            let quitting = effects.iter().any(|effect| matches!(effect, Effect::Quit));
            if self.dirty || (quitting && !self.game.history().is_empty()) {
                self.dirty = false;
                effects.push(Effect::Autosave(self.snapshot()));
            }
        }
        effects
    }

    fn view(&self) -> ViewModel {
        let history = self.game.history();
        let size = self.board_size();
        let highlight = history.len().checked_sub(1);
        let (black, white) = self.player_views();
        let result = self.result_panel();
        // 计分阶段与「双方确认」的终局都保留地域着色；认输/超时等不显示。
        let show_territory = self.scoring
            || self
                .game
                .result()
                .is_some_and(|result| result.reason == EndReason::ScoreAgreed);
        ViewModel {
            board: BoardView {
                size,
                stones: self.stones(),
                cursor: Some(self.cursor),
                last_move: self.last_move_point(),
                coordinates: self.coordinates,
                dead: if self.scoring || !self.dead.is_empty() {
                    self.dead.iter().copied().collect()
                } else {
                    Vec::new()
                },
                candidates: if self.scoring {
                    Vec::new()
                } else {
                    self.hint_candidates.clone()
                },
                move_numbers: self.move_numbers(),
                marks: Vec::new(),
                show_move_numbers: self.show_move_numbers,
                ownership: Vec::new(),
                territory: if show_territory {
                    self.game.territory_points(&self.dead)
                } else {
                    Vec::new()
                },
            },
            sidebar: move_sidebar_lang(self.lang, history, size, highlight),
            move_list: move_list_lang(self.lang, history, size, highlight),
            gauge: self.gauge(),
            status: StatusBar {
                lines: [
                    self.status_line(),
                    String::from(key_hint(self.lang)),
                    self.result_text().unwrap_or_else(|| self.message.clone()),
                ],
            },
            analysis: self.hint.clone(),
            coach: None,
            help: self.show_help,
            black: Some(black),
            white: Some(white),
            score: Some(self.score_panel()),
            result,
            dialog: self.confirm.map(|confirm| confirm.dialog(self.lang)),
            scoring: self.scoring.then(|| self.scoring_panel()),
            lang: self.lang,
            theme: self.theme,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app_core::{
        EngineEvent, EngineKind, EnginePurpose, EngineRequest, EngineResponse, FinishedGame,
        LocalSnapshot,
    };
    use weiqi_ai::{AiLevel, HeuristicEngine};
    use weiqi_core::{EndMode, Ruleset};
    use weiqi_engine::{Analysis, Candidate, Engine, EngineError, MockEngine};

    use super::*;

    fn app() -> LocalApp {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("valid config"));
        // 断言沿用英文文案；中文默认由 `help_overlay_is_chinese_by_default` 覆盖。
        app.set_language(Language::En);
        app
    }

    fn key(app: &mut LocalApp, key: Key) -> Vec<Effect> {
        app.update(Event::Key(key))
    }

    /// 断言没有引擎或退出请求；自动存档/归档副作用是预期行为。
    fn assert_no_engine(effects: &[Effect]) {
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(_) | Effect::Quit)),
            "{effects:?}"
        );
    }

    fn take_autosave(effects: Vec<Effect>) -> LocalSnapshot {
        for effect in effects {
            if let Effect::Autosave(snapshot) = effect {
                return snapshot;
            }
        }
        panic!("expected an autosave effect");
    }

    fn take_finished(effects: Vec<Effect>) -> FinishedGame {
        for effect in effects {
            if let Effect::LocalFinished(finished) = effect {
                return finished;
            }
        }
        panic!("expected a finished-game effect");
    }

    fn take_engine(effects: Vec<Effect>) -> EngineRequest {
        for effect in effects {
            if let Effect::Engine(request) = effect {
                return request;
            }
        }
        panic!("expected an engine request");
    }

    fn run_genmove(request: &EngineRequest, seed: u64) -> EngineEvent {
        let mut engine = HeuristicEngine::new(AiConfig {
            level: AiLevel::Normal,
            seed,
        });
        let result = engine
            .genmove(&request.states[0], request.budget)
            .map(EngineResponse::Move);
        EngineEvent {
            id: request.id,
            result,
        }
    }

    #[test]
    fn double_pass_finishes_game() {
        let mut app = app();
        app.move_cursor(-4, -4);
        assert_no_engine(&key(&mut app, Key::Enter));
        app.move_cursor(2, 0);
        assert_no_engine(&key(&mut app, Key::Enter));

        assert_no_engine(&key(&mut app, Key::Pass));
        assert!(app.result_text().is_none());
        assert_eq!(app.message(), "press enter to pass, esc to cancel");
        assert_no_engine(&key(&mut app, Key::Enter));
        assert!(app.result_text().is_none());
        assert_no_engine(&key(&mut app, Key::Pass));
        let finished = take_finished(key(&mut app, Key::Enter));
        assert_eq!(finished.reason, FinishReason::Scored);

        let result = app.result_text().expect("game must be finished");
        assert!(!result.is_empty());
        assert!(key(&mut app, Key::Enter).is_empty());
    }

    #[test]
    fn occupied_point_keeps_state_and_reports_message() {
        let mut app = app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        let moves = app.game().move_number();

        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), moves);
        assert!(!app.message().is_empty());
    }

    #[test]
    fn cursor_is_clamped_in_all_corners() {
        let mut app = app();
        app.move_cursor(-100, -100);
        assert_eq!(app.cursor(), Point::new(0, 0));
        app.move_cursor(100, 100);
        assert_eq!(app.cursor(), Point::new(8, 8));
        app.move_cursor(0, -1);
        assert_eq!(app.cursor(), Point::new(8, 7));
        app.move_cursor(-1, 0);
        assert_eq!(app.cursor(), Point::new(7, 7));
    }

    #[test]
    fn click_moves_cursor_then_plays_the_same_point() {
        let mut app = app();
        let point = Point::new(6, 2);
        app.update(Event::Click(point));
        assert_eq!(app.cursor(), point);
        assert_eq!(app.game().move_number(), 0, "first click only moves cursor");

        app.update(Event::Click(point));
        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.last_move_point(), Some(point));
    }

    #[test]
    fn click_while_ai_thinks_is_ignored() {
        // 人类执白，黑方 AI 先手：点击既不移动光标也不落子。
        let mut app = ai_app(Color::White, 7);
        let cursor = app.cursor();
        app.update(Event::Click(Point::new(0, 0)));
        assert_eq!(app.cursor(), cursor);
        assert_eq!(app.game().move_number(), 0);
    }

    #[test]
    fn resignation_requires_confirmation() {
        let mut app = app();
        let effects = key(&mut app, Key::Resign);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::LocalFinished(_))),
            "r must only open the confirm dialog: {effects:?}"
        );
        assert!(app.result_text().is_none());
        assert!(app.message().contains("cancel"));

        let effects = key(&mut app, Key::Cancel);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::LocalFinished(_)))
        );
        assert!(app.result_text().is_none());
        assert_eq!(app.message(), "resign cancelled");

        key(&mut app, Key::Resign);
        let finished = take_finished(key(&mut app, Key::Enter));
        assert_eq!(finished.reason, FinishReason::Resign);
        assert_eq!(finished.winner, Some(Color::White));
        assert!(app.result_text().is_some());
        assert!(app.message().contains("wins"));
    }

    #[test]
    fn pass_requires_confirmation_and_esc_cancels() {
        let mut app = app();
        assert!(key(&mut app, Key::Pass).is_empty());
        assert_eq!(app.game().move_number(), 0);
        assert_eq!(app.message(), "press enter to pass, esc to cancel");
        let dialog = app.view().dialog.expect("pass dialog");
        assert_eq!(dialog.title, " Pass ");
        assert!(dialog.lines[0].contains("Pass this turn?"));

        key(&mut app, Key::Cancel);
        assert_eq!(app.message(), "pass cancelled");
        assert_eq!(app.game().move_number(), 0);
        assert!(app.view().dialog.is_none());

        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.game().to_move(), Color::White);
    }

    #[test]
    fn repeated_pass_key_does_not_double_pass() {
        let mut app = app();
        key(&mut app, Key::Pass);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Pass);
        assert_eq!(app.game().move_number(), 0, "dialog open, no move");
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), 1, "only one pass applied");
    }

    #[test]
    fn pass_after_game_over_is_noop() {
        let mut app = app();
        key(&mut app, Key::Resign);
        let finished = take_finished(key(&mut app, Key::Enter));
        assert_eq!(finished.reason, FinishReason::Resign);
        let moves = app.game().move_number();
        assert!(key(&mut app, Key::Pass).is_empty());
        assert_eq!(app.game().move_number(), moves);
        assert!(app.view().dialog.is_none());
        assert!(app.message().contains("game is over"));
    }

    #[test]
    fn review_key_on_result_page_requests_review_without_rearchiving() {
        let mut app = app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Resign);
        let finished = take_finished(key(&mut app, Key::Enter));
        assert_eq!(finished.reason, FinishReason::Resign);

        let effects = key(&mut app, Key::Resign);
        let [Effect::ReviewRequest { record, metadata }] = effects.as_slice() else {
            panic!("expected ReviewRequest, got {effects:?}");
        };
        assert_eq!(record.moves, finished.record.moves);
        assert_eq!(record.moves.len(), 1);
        assert_eq!(metadata.result.as_deref(), Some("B+R"));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::LocalFinished(_))),
            "review must not re-archive: {effects:?}"
        );
    }

    fn timed_app() -> LocalApp {
        let mut app = LocalApp::with_time_control(
            GameConfig::with_komi(9, 7.5).expect("valid config"),
            TimeControl::byoyomi(Duration::from_secs(2), Duration::from_secs(1), 1),
        );
        app.set_language(Language::En);
        app
    }

    #[test]
    fn main_time_runs_out_into_byoyomi_before_timeout() {
        let mut app = timed_app();
        assert_eq!(app.advance(Duration::from_secs(1)), ClockEvent::Running);
        assert!(app.result_text().is_none());

        // 主时限耗尽的同一次推进只进入读秒，不误判超时。
        assert_eq!(
            app.advance(Duration::from_secs(1)),
            ClockEvent::ByoyomiStarted {
                color: Color::Black
            }
        );
        assert!(app.result_text().is_none());
        assert!(app.status_line().contains("1s x1"));

        // 唯一一个读秒周期耗尽 → 黑方超时，白方胜。
        assert_eq!(
            app.advance(Duration::from_secs(1)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
        let text = app.result_text().expect("timeout ends game");
        assert!(text.contains("timeout"));
        assert!(text.contains("White"));
        assert!(text.contains("wins"));
    }

    #[test]
    fn player_rows_expose_clock_pressure_for_gui() {
        let mut app = LocalApp::with_time_control(
            GameConfig::with_komi(9, 7.5).expect("valid config"),
            TimeControl::absolute(Duration::from_secs(600)),
        );
        app.set_language(Language::En);
        let view = app.view();
        let black = view.black.expect("black");
        assert_eq!(black.clock_seconds, Some(600));
        assert_eq!(black.clock_percent, Some(100));
        assert!(!black.clock_low);
        assert!(!black.in_byoyomi);

        // 默认不限时：不画进度条，也不进入警戒态。
        let unlimited = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
        let black = unlimited.view().black.expect("black");
        assert_eq!(black.clock_seconds, None);
        assert_eq!(black.clock_percent, None);
        assert!(!black.clock_low);

        let mut short = timed_app();
        let black = short.view().black.expect("black");
        assert_eq!(black.clock_seconds, Some(2));
        assert_eq!(black.clock_percent, Some(100));
        assert!(black.clock_low);

        short.advance(Duration::from_millis(2500));
        let black = short.view().black.expect("black");
        assert!(black.in_byoyomi);
        assert_eq!(black.clock_seconds, Some(0));
        assert_eq!(black.clock_percent, Some(50));
        assert!(black.clock_low);
    }

    #[test]
    fn timeout_rejects_further_moves() {
        let mut app = timed_app();
        app.advance(Duration::from_secs(3));
        assert!(app.result_text().is_some());

        let moves = app.game().move_number();
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), moves);
        assert!(app.message().contains("game is over"));
    }

    #[test]
    fn legal_move_switches_clock_and_status_shows_time() {
        let mut app = timed_app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        assert_eq!(app.game().to_move(), Color::White);

        // 落子后由白方计时：推进 1 秒只消耗白方主时限。
        app.advance(Duration::from_secs(1));
        let (black, white) = app.clock_views();
        assert_eq!(black.main_left, Duration::from_secs(2));
        assert_eq!(white.main_left, Duration::from_secs(1));
        assert!(app.status_line().contains("B 00:02 W 00:01"));
        assert!(app.result_text().is_none());
    }

    #[test]
    fn pause_freezes_clock_and_rejects_moves_until_resumed() {
        let mut app = timed_app();
        key(&mut app, Key::Pause);
        assert!(app.is_paused());
        assert!(app.message().contains("paused"));

        // 暂停期间推进时间不扣钟，也不能落子。
        app.advance(Duration::from_secs(1));
        let (black, _) = app.clock_views();
        assert_eq!(black.main_left, Duration::from_secs(2));
        let moves = app.game().move_number();
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), moves);
        assert!(app.message().contains("paused"));

        // 继续后时钟恢复推进。
        key(&mut app, Key::Pause);
        assert!(!app.is_paused());
        app.advance(Duration::from_secs(1));
        let (black, _) = app.clock_views();
        assert_eq!(black.main_left, Duration::from_secs(1));
    }

    #[test]
    fn pause_is_rejected_after_game_ends() {
        let mut app = app();
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);
        assert!(app.is_over());

        key(&mut app, Key::Pause);
        assert!(!app.is_paused());
        assert!(app.message().contains("cannot pause"));
    }

    #[test]
    fn unlimited_game_status_uses_dashes() {
        let app = app();
        assert!(app.status_line().contains("B --:-- W --:--"));
    }

    #[test]
    fn save_effect_round_trips_history() {
        let mut app = app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        app.move_cursor(1, 0);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);

        let path = std::env::temp_dir().join(format!(
            "weiqi-save-effect-{}-{:?}.sgf",
            std::process::id(),
            std::thread::current().id()
        ));
        app.set_save_path(Some(path.clone()));

        let effects = key(&mut app, Key::Save);
        assert!(effects.is_empty(), "save must ask for confirmation first");
        let mut effects = key(&mut app, Key::Enter);
        assert_eq!(effects.len(), 1);
        let Effect::SaveSgf {
            path: emitted,
            record,
            ..
        } = effects.remove(0)
        else {
            panic!("expected SaveSgf");
        };
        assert_eq!(emitted, path);
        let expected: Vec<Move> = app
            .game()
            .history()
            .iter()
            .copied()
            .filter(|mv| !matches!(mv, Move::Resign))
            .collect();
        assert_eq!(record.moves, expected);
        assert_eq!(expected.len(), 3);
        let moves_before = app.game().move_number();

        std::fs::write(&path, weiqi_core::sgf::write(&record)).expect("write temp sgf");

        let text = std::fs::read_to_string(&path).expect("read temp sgf");
        let game = weiqi_sgf::parse(&text).expect("parse saved sgf");
        assert_eq!(game.moves, expected);
        assert_eq!(game.config.size, app.board_size());

        std::fs::remove_file(&path).expect("remove temp sgf");
        assert_eq!(app.game().move_number(), moves_before);
    }

    fn ai_app(human: Color, seed: u64) -> LocalApp {
        let mut app = LocalApp::with_ai(
            GameConfig::with_komi(9, 7.5).expect("valid config"),
            TimeControl::unlimited(),
            Some(AiConfig {
                level: AiLevel::Normal,
                seed,
            }),
            human,
        );
        app.set_language(Language::En);
        app
    }

    #[test]
    fn human_black_move_then_ai_replies() {
        let mut app = ai_app(Color::Black, 7);
        app.move_cursor(-4, -4);
        let request = take_engine(key(&mut app, Key::Enter));
        assert_eq!(app.game().move_number(), 1);

        app.update(Event::Engine(run_genmove(&request, 7)));
        assert_eq!(app.game().move_number(), 2);
        assert_eq!(app.game().to_move(), Color::Black);
        assert!(app.stones().iter().any(|(_, color)| *color == Color::White));
    }

    #[test]
    fn ai_reply_is_reproducible_for_same_seed() {
        fn play_round(seed: u64) -> Vec<(Point, Color)> {
            let mut app = ai_app(Color::Black, seed);
            app.move_cursor(-4, -4);
            let request = take_engine(key(&mut app, Key::Enter));
            app.update(Event::Engine(run_genmove(&request, seed)));
            app.stones()
        }

        let first = play_round(7);
        let second = play_round(7);
        assert_eq!(first, second);
        assert_eq!(first.len(), 2);
    }

    #[test]
    fn human_white_lets_ai_open_the_game() {
        let mut app = ai_app(Color::White, 11);
        let request = take_engine(app.update(Event::Tick(Instant::now())));
        app.update(Event::Engine(run_genmove(&request, 11)));
        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.game().to_move(), Color::White);
        assert_eq!(app.stones().len(), 1);
    }

    #[test]
    fn human_cannot_play_on_ai_turn() {
        // 人类执白，AI 执黑先行；AI 尚未返回时人类按 Enter 必须被拒绝。
        let mut app = ai_app(Color::White, 5);
        let request = take_engine(app.update(Event::Tick(Instant::now())));
        let effects = key(&mut app, Key::Enter);
        assert_no_engine(&effects);
        assert_eq!(app.game().move_number(), 0);
        assert_eq!(app.message(), "waiting for AI");

        app.update(Event::Engine(run_genmove(&request, 5)));
        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.game().to_move(), Color::White);

        // AI 落子后轮到人类，可以正常落子。
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), 2);
    }

    #[test]
    fn repeated_enter_while_ai_thinks_plays_only_one_move() {
        let mut app = ai_app(Color::Black, 9);
        app.move_cursor(-4, -4);
        let request = take_engine(key(&mut app, Key::Enter));
        assert_eq!(app.game().move_number(), 1);

        for _ in 0..3 {
            let effects = key(&mut app, Key::Enter);
            assert_no_engine(&effects);
            assert_eq!(app.message(), "waiting for AI");
        }
        assert_eq!(app.game().move_number(), 1);

        app.update(Event::Engine(run_genmove(&request, 9)));
        assert_eq!(app.game().move_number(), 2);
    }

    #[test]
    fn ai_can_finish_the_game_by_passing() {
        use weiqi_bot::{BotCatalog, BotEngine};

        // AI 执黑先行；人类执白停一手后，纯 Rust 黑方落后贴目且无增值点，
        // 应停一手形成双 Pass 终局。
        let mut app = ai_app(Color::White, 3);
        let opening = take_engine(app.update(Event::Tick(Instant::now())));
        app.update(Event::Engine(run_genmove(&opening, 3)));
        assert_eq!(app.game().move_number(), 1);

        key(&mut app, Key::Pass);
        let request = take_engine(key(&mut app, Key::Enter));
        assert_eq!(app.game().move_number(), 2);

        let profile = BotCatalog::builtin()
            .get("kyu_10k")
            .expect("builtin profile")
            .clone();
        let mut engine = BotEngine::new(profile, 3);
        let mv = engine
            .genmove(&request.states[0], request.budget)
            .expect("bot move");
        let effects = app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Move(mv)),
        }));
        let finished = take_finished(effects);
        assert_eq!(finished.reason, FinishReason::Scored);
        assert!(app.result_text().is_some());
    }

    #[test]
    fn status_shows_ai_thinking_time() {
        let mut app = ai_app(Color::White, 1);
        let start = Instant::now();
        app.update(Event::Tick(start));
        assert!(app.status_line().contains("AI thinking"));

        app.update(Event::Tick(start + Duration::from_millis(1_200)));
        assert!(
            app.status_line().contains("AI thinking 1.2s"),
            "{}",
            app.status_line()
        );
        let elapsed = app.thinking_elapsed_secs().expect("思考中应有已用时长");
        assert!((elapsed - 1.2).abs() < 1e-6, "{elapsed}");
    }

    #[test]
    fn genmove_request_uses_configured_move_budget() {
        let mut app = ai_app(Color::White, 1);
        app.set_opponent_id(Some(String::from("kyu_10k")));
        app.set_move_budget(Budget {
            visits: 0,
            time_ms: 10_000,
            threads: 4,
        });
        let request = take_engine(app.update(Event::Tick(Instant::now())));
        assert_eq!(request.budget.time_ms, 10_000);
        assert_eq!(request.budget.threads, 4);
        assert_eq!(request.purpose, EnginePurpose::Genmove);
        assert_eq!(request.profile.as_deref(), Some("kyu_10k"));
    }

    #[test]
    fn save_after_finish_carries_metadata() {
        let mut app = ai_app(Color::Black, 1);
        app.set_opponent_id(Some(String::from("kyu_10k")));
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);
        let path = std::env::temp_dir().join(format!(
            "weiqi-save-meta-{}-{:?}.sgf",
            std::process::id(),
            std::thread::current().id()
        ));
        app.set_save_path(Some(path));

        let effects = key(&mut app, Key::Save);
        assert!(effects.is_empty(), "save must ask for confirmation first");
        let effects = key(&mut app, Key::Enter);
        let [Effect::SaveSgf { metadata, .. }] = effects.as_slice() else {
            panic!("expected SaveSgf, got {effects:?}");
        };
        assert_eq!(metadata.result.as_deref(), Some("W+R"));
        assert_eq!(metadata.black_name.as_deref(), Some("Human"));
        assert_eq!(metadata.white_name.as_deref(), Some("kyu_10k"));
        assert!(metadata.date.is_none(), "date is filled by main");
    }

    #[test]
    fn finished_view_shows_result_panel() {
        let mut app = ai_app(Color::Black, 1);
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);
        let view = app.view();
        assert!(view.analysis.is_none(), "hint panel must not mask result");
        let panel = view.result.expect("result panel");
        assert_eq!(panel.title, " Result ");
        assert!(panel.lines[0].contains("wins"), "{:?}", panel.lines);
        assert!(
            panel.lines.iter().any(|line| line.contains("territory")),
            "{:?}",
            panel.lines
        );
        assert!(panel.lines.iter().any(|line| line.contains("n: new game")));
        assert!(
            panel.lines.iter().any(|line| line.contains("r: review")),
            "result page must advertise review: {:?}",
            panel.lines
        );
        assert!(
            view.status.lines[1].contains("n new"),
            "{:?}",
            view.status.lines
        );
    }

    #[test]
    fn chinese_is_default_for_status_dialog_and_result() {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("valid config"));
        assert!(app.status_line().contains("行棋"), "{}", app.status_line());

        key(&mut app, Key::Resign);
        let dialog = app.view().dialog.expect("resign dialog");
        assert_eq!(dialog.title, " 认输 ");
        assert!(dialog.lines[0].contains("认输"));

        key(&mut app, Key::Enter);
        let panel = app.view().result.expect("result panel");
        assert_eq!(panel.title, " 结果 ");
        assert!(panel.lines[0].contains("获胜"), "{:?}", panel.lines);
        assert!(panel.lines.iter().any(|line| line.contains("r 复盘")));
    }

    #[test]
    fn result_panel_lists_headline_and_each_side_once() {
        let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("valid config"));
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);
        let panel = app.view().result.expect("result panel");
        assert_eq!(panel.lines.len(), 4, "{:?}", panel.lines);
        assert_eq!(
            panel
                .lines
                .iter()
                .filter(|line| line.contains("获胜"))
                .count(),
            1,
            "胜方只应出现一次：{:?}",
            panel.lines
        );
        assert!(
            !panel.lines.iter().any(|line| line.contains("胜方")),
            "不应再有重复的胜方行：{:?}",
            panel.lines
        );
        assert!(panel.lines[1].starts_with("黑 ") && panel.lines[1].contains("子 +"));
        assert!(panel.lines[2].starts_with("白 ") && panel.lines[2].contains("子 +"));
        assert!(
            panel.lines[2].contains("贴目 7.5"),
            "白方明细必须包含贴目，否则算式对不上：{:?}",
            panel.lines
        );
        assert!(panel.lines[3].contains("r 复盘"));
    }

    #[test]
    fn japanese_result_panel_shows_territory_and_prisoners() {
        let config = GameConfig::with_komi(9, 6.5)
            .expect("config")
            .with_ruleset(Ruleset::Japanese)
            .with_end_mode(EndMode::AgreeDeadStones);
        let mut app = LocalApp::new(config);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        // 第二次停一手后进入计分阶段，再确认才产生终局结果。
        assert!(app.view().scoring.is_some(), "应进入计分阶段");
        key(&mut app, Key::Enter);
        let panel = app.view().result.expect("result panel");
        assert!(
            panel.lines[1].contains("地域") && panel.lines[1].contains("提子"),
            "{:?}",
            panel.lines
        );
        assert!(panel.lines[2].contains("贴目"), "{:?}", panel.lines);
        assert!(
            !panel.lines[1..3].iter().any(|line| line.contains("子 +")),
            "数目法不应显示「子 + 目」：{:?}",
            panel.lines
        );
    }

    #[test]
    fn chinese_scoring_panel_is_localized() {
        let config = GameConfig::with_komi(9, 6.5)
            .expect("config")
            .with_ruleset(Ruleset::Japanese)
            .with_end_mode(EndMode::AgreeDeadStones);
        let mut app = LocalApp::new(config);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);

        let panel = app.view().scoring.expect("scoring panel");
        assert_eq!(panel.title, " 计分 ");
        assert!(panel.lines[0].contains("日本规则"), "{:?}", panel.lines);
        assert!(panel.lines.iter().any(|line| line.contains("死子")));
    }

    #[test]
    fn tick_does_not_request_engine_without_ai() {
        let mut app = app();
        assert!(app.update(Event::Tick(Instant::now())).is_empty());
        assert_eq!(app.game().move_number(), 0);
    }

    #[test]
    fn tick_does_not_duplicate_pending_engine_request() {
        let mut app = ai_app(Color::White, 3);
        let first = app.update(Event::Tick(Instant::now()));
        assert_eq!(first.len(), 1);
        assert!(app.update(Event::Tick(Instant::now())).is_empty());
    }

    #[test]
    fn set_ai_switches_turns_and_cancels_the_old_request() {
        let mut app = LocalApp::with_ai(
            GameConfig::with_komi(9, 7.5).expect("valid config"),
            TimeControl::unlimited(),
            None,
            Color::White,
        );
        app.set_language(Language::En);
        assert!(app.update(Event::Tick(Instant::now())).is_empty());

        app.set_ai(Some(AiConfig {
            level: AiLevel::Normal,
            seed: 1,
        }));
        let first = take_engine(app.update(Event::Tick(Instant::now())));
        assert_eq!(first.states.len(), 1);

        // 换人后旧请求作废，不会阻塞新对手。
        app.set_ai(None);
        assert_no_engine(&app.update(Event::Tick(Instant::now())));
        app.set_ai(Some(AiConfig {
            level: AiLevel::Normal,
            seed: 2,
        }));
        let second = take_engine(app.update(Event::Tick(Instant::now())));
        assert_ne!(first.id, second.id);
    }

    #[test]
    fn ai_move_from_mock_engine_is_applied() {
        let mut app = ai_app(Color::White, 0);
        let request = take_engine(app.update(Event::Tick(Instant::now())));
        let mut engine = MockEngine::new();
        engine.push_genmove(Ok(Move::Play(Point::new(4, 4))));
        let result = engine
            .genmove(&request.states[0], request.budget)
            .map(EngineResponse::Move);
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result,
        }));

        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.stones(), vec![(Point::new(4, 4), Color::Black)]);
    }

    #[test]
    fn engine_failure_retries_then_falls_back_to_pure_rust() {
        let mut app = ai_app(Color::White, 0);
        let request = take_engine(app.update(Event::Tick(Instant::now())));
        let effects = app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Err(EngineError::Unavailable),
        }));
        let retry = take_engine(effects);
        assert_ne!(retry.id, request.id);
        assert_eq!(retry.budget, request.budget);
        assert_eq!(app.game().move_number(), 0);
        assert!(app.message().contains("retrying"));

        let effects = app.update(Event::Engine(EngineEvent {
            id: retry.id,
            result: Err(EngineError::Unavailable),
        }));
        assert_no_engine(&effects);
        assert_eq!(app.game().move_number(), 1);
        assert!(app.message().contains("fallback"));
        assert!(app.stones().iter().all(|(_, color)| *color == Color::Black));
    }

    #[test]
    fn illegal_engine_move_is_rejected_then_falls_back() {
        let mut app = ai_app(Color::White, 0);
        let request = take_engine(app.update(Event::Tick(Instant::now())));
        let effects = app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Move(Move::Play(Point::new(9, 9)))),
        }));
        let retry = take_engine(effects);
        assert_eq!(app.game().move_number(), 0);

        app.update(Event::Engine(EngineEvent {
            id: retry.id,
            result: Ok(EngineResponse::Move(Move::Play(Point::new(9, 9)))),
        }));
        assert_eq!(app.game().move_number(), 1);
        assert!(app.message().contains("fallback"));
    }

    #[test]
    fn stale_engine_response_is_ignored() {
        let mut app = ai_app(Color::White, 0);
        let request = take_engine(app.update(Event::Tick(Instant::now())));
        app.update(Event::Engine(EngineEvent {
            id: request.id + 100,
            result: Ok(EngineResponse::Move(Move::Play(Point::new(4, 4)))),
        }));
        assert_eq!(app.game().move_number(), 0);
    }

    #[test]
    fn undo_while_ai_thinks_cancels_pending_request() {
        let mut app = ai_app(Color::Black, 7);
        app.move_cursor(-4, -4);
        let request = take_engine(key(&mut app, Key::Enter));
        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.game().to_move(), Color::White, "人类落子后轮到 AI");

        // AI 思考中仍可悔棋：撤销人类刚下的一手，并作废在途请求。
        key(&mut app, Key::Undo);
        assert_eq!(app.game().move_number(), 0, "应撤销人类刚下的一手");
        assert_eq!(app.game().to_move(), Color::Black);

        // 迟到的引擎结果按请求号丢弃，不会落到已撤销的局面上。
        app.update(Event::Engine(run_genmove(&request, 7)));
        assert_eq!(app.game().move_number(), 0, "在途结果应被丢弃");
    }

    #[test]
    fn save_command_emits_effect_with_configured_path() {
        let mut app = app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);

        let path = std::env::temp_dir().join("weiqi-save-cmd.sgf");
        app.set_save_path(Some(path.clone()));
        assert_eq!(app.save_path(), Some(path.as_path()));

        let effects = key(&mut app, Key::Save);
        assert!(effects.is_empty(), "save must ask for confirmation first");
        let effects = key(&mut app, Key::Enter);
        match effects.as_slice() {
            [
                Effect::SaveSgf {
                    path: emitted,
                    record,
                    ..
                },
            ] => {
                assert_eq!(emitted, &path);
                assert_eq!(record.moves, app.game().history());
                assert_eq!(record.config.size, app.board_size());
            }
            other => panic!("expected one SaveSgf effect, got {other:?}"),
        }
    }

    #[test]
    fn save_uses_unified_confirm_dialog() {
        let mut app = app();
        key(&mut app, Key::Save);
        let dialog = app.view().dialog.expect("save dialog");
        assert_eq!(dialog.title, " Save ");
        key(&mut app, Key::Cancel);
        assert_eq!(app.message(), "save cancelled");
        assert!(app.view().dialog.is_none());
    }

    #[test]
    fn save_without_path_reports_message() {
        let mut app = app();
        assert!(key(&mut app, Key::Save).is_empty());
        assert!(key(&mut app, Key::Enter).is_empty());
        assert_eq!(app.message(), "no save path configured");
    }

    #[test]
    fn save_completion_updates_message_through_update() {
        let mut app = app();
        let path = PathBuf::from("game.sgf");
        assert!(
            app.update(Event::SaveCompleted {
                path: path.clone(),
                error: None,
            })
            .is_empty()
        );
        assert_eq!(app.message(), format!("saved to {}", path.display()));

        assert!(
            app.update(Event::SaveCompleted {
                path: path.clone(),
                error: Some(String::from("permission denied")),
            })
            .is_empty()
        );
        assert!(app.message().contains("failed to save"));
        assert!(app.message().contains("permission denied"));
    }

    #[test]
    fn notice_updates_message_through_update() {
        let mut app = app();
        assert!(
            app.update(Event::Notice(String::from("using heuristic")))
                .is_empty()
        );
        assert_eq!(app.message(), "using heuristic");
    }

    #[test]
    fn fallback_notice_is_visible_in_status_bar() {
        let mut app = app();
        app.update(Event::Notice(String::from(
            "engine fell back to pure-Rust (kyu_10k)",
        )));
        let view = app.view();
        assert!(
            view.status.lines[2].contains("engine fell back to pure-Rust (kyu_10k)"),
            "状态栏应显示回退提示: {:?}",
            view.status.lines
        );
    }

    #[test]
    fn requeue_before_finish_is_rejected() {
        let mut app = app();
        assert!(key(&mut app, Key::Requeue).is_empty());
        assert_eq!(app.message(), "cannot requeue until the game ends");
    }

    #[test]
    fn requeue_after_finish_starts_a_fresh_game() {
        let mut app = app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Pass);
        let finished = take_finished(key(&mut app, Key::Enter));
        assert_eq!(finished.session, 0);
        assert!(app.result_text().is_some());

        let effects = key(&mut app, Key::Requeue);
        assert!(effects.is_empty(), "new game must ask for confirmation");
        assert!(
            app.result_text().is_some(),
            "dialog must not reset the game"
        );
        let effects = key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), 0);
        assert!(app.stones().is_empty());
        assert!(app.result_text().is_none());
        assert_eq!(app.game().to_move(), Color::Black);
        assert_eq!(app.view().board.stones.len(), 0);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(_)))
        );
        assert!(take_autosave(effects).moves.is_empty());

        // 新一局可以正常终局，会话序号随 `n` 递增。
        key(&mut app, Key::Resign);
        let finished = take_finished(key(&mut app, Key::Enter));
        assert_eq!(finished.session, 1);
    }

    #[test]
    fn view_exposes_board_sidebar_and_status() {
        let mut app = app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);

        let view = app.view();
        assert_eq!(view.board.size, 9);
        assert_eq!(view.board.cursor, Some(app.cursor()));
        assert_eq!(view.board.stones.len(), 1);
        let sidebar = view.sidebar.expect("sidebar");
        assert_eq!(sidebar.items.len(), 1);
        assert!(sidebar.items[0].highlight);
        assert!(view.status.lines[0].contains("to move"));
        assert!(view.gauge.is_none());
        assert!(view.analysis.is_none());
    }

    #[test]
    fn game_view_exposes_read_only_move_list_with_last_move_highlighted() {
        let config = GameConfig::with_komi(19, 6.5).expect("config");
        let mut moves = vec![Move::Play(Point::new(15, 2))];
        for index in 0..23u8 {
            // 前 18 手沿最上行，其余落在第 2 行；与首手 Q17 互不重叠。
            let point = if index < 18 {
                Point::new(index, 0)
            } else {
                Point::new(index - 18, 1)
            };
            moves.push(Move::Play(point));
        }
        let game = GameState::replay(config.clone(), &moves).expect("replay");
        let app = LocalApp::practice(config, None, Color::Black, game, "practice");
        let view = app.view();

        let list = view.move_list.expect("move list");
        assert_eq!(list.items.len(), 24);
        assert_eq!(list.items[0].number, 1);
        assert_eq!(list.items[0].text, "1. Q17");
        assert_eq!(list.items[23].number, 24);
        assert!(list.items[23].highlight, "末手应高亮");
        assert!(list.items[..23].iter().all(|item| !item.highlight));
        // 终端侧栏仍只保留最近 12 手。
        assert_eq!(view.sidebar.expect("sidebar").items.len(), 12);
    }

    #[test]
    fn coordinate_toggle_flips_view_without_touching_the_game() {
        let mut app = app();
        assert!(app.coordinates());
        assert!(app.view().board.coordinates);

        assert!(key(&mut app, Key::ToggleCoordinates).is_empty());
        assert!(!app.coordinates());
        assert!(!app.view().board.coordinates);
        assert_eq!(app.game().move_number(), 0);

        app.set_coordinates(true);
        assert!(app.view().board.coordinates);
    }

    #[test]
    fn help_toggles_and_consumes_next_key() {
        let mut app = app();
        key(&mut app, Key::Help);
        assert!(app.help_visible());
        assert!(app.view().help);

        let cursor = app.cursor();
        key(&mut app, Key::Up);
        assert!(!app.help_visible());
        assert_eq!(app.cursor(), cursor);
    }

    #[test]
    fn help_does_not_stack_over_confirm_dialog() {
        let mut app = app();
        key(&mut app, Key::Resign);
        let dialog = app.view().dialog.expect("resign dialog");

        assert!(key(&mut app, Key::Help).is_empty());
        assert!(!app.help_visible(), "confirm dialog must block help");
        assert!(!app.view().help);
        assert_eq!(
            app.view().dialog,
            Some(dialog.clone()),
            "dialog must stay open"
        );

        let cursor = app.cursor();
        assert!(app.update(Event::Click(Point::new(0, 0))).is_empty());
        assert_eq!(app.cursor(), cursor);
        assert_eq!(
            app.view().dialog,
            Some(dialog),
            "click must not alter dialog"
        );
    }

    #[test]
    fn help_dismissal_consumes_only_the_first_key() {
        let mut app = app();
        key(&mut app, Key::Help);
        assert!(app.help_visible());

        key(&mut app, Key::Resign);
        assert!(!app.help_visible(), "first key dismisses help");
        assert!(app.view().dialog.is_none(), "dismissal key is consumed");

        key(&mut app, Key::Resign);
        assert!(app.view().dialog.is_some(), "second key opens confirm");
    }

    #[test]
    fn tick_advances_clock_without_app_reading_time() {
        let mut app = timed_app();
        let start = Instant::now();
        assert!(app.update(Event::Tick(start)).is_empty());
        app.update(Event::Tick(start + Duration::from_secs(1)));
        let (black, _) = app.clock_views();
        assert_eq!(black.main_left, Duration::from_secs(1));
    }

    fn heuristic_analysis() -> Analysis {
        Analysis {
            winrate: 0.62,
            score_lead: 4.5,
            candidates: vec![
                Candidate {
                    point: Point::new(2, 2),
                    visits: 0,
                    winrate: 0.5,
                    score_lead: 12.0,
                    pv: Vec::new(),
                },
                Candidate {
                    point: Point::new(6, 6),
                    visits: 0,
                    winrate: 0.5,
                    score_lead: 8.0,
                    pv: Vec::new(),
                },
                Candidate {
                    point: Point::new(0, 6),
                    visits: 0,
                    winrate: 0.5,
                    score_lead: 3.0,
                    pv: Vec::new(),
                },
                Candidate {
                    point: Point::new(8, 8),
                    visits: 0,
                    winrate: 0.5,
                    score_lead: 1.0,
                    pv: Vec::new(),
                },
            ],
            ownership: Vec::new(),
        }
    }

    #[test]
    fn hint_requests_analysis_without_changing_board() {
        let mut app = app();
        let request = take_engine(key(&mut app, Key::Hint));
        assert_eq!(request.kind, EngineKind::Analyze);
        assert_eq!(request.purpose, EnginePurpose::Hint);
        assert_eq!(request.profile, None);
        assert_eq!(request.budget.time_ms, 1_000);
        assert_eq!(request.states.len(), 1);
        assert_eq!(request.states[0].move_number(), 0);
        assert_eq!(app.game().move_number(), 0);
        assert!(app.stones().is_empty());

        // 在途提示未完成时不重复请求。
        assert!(key(&mut app, Key::Hint).is_empty());
        assert!(app.message().contains("hint"));
    }

    #[test]
    fn hint_candidates_carry_pv_points_for_board_preview() {
        let mut app = app();
        let request = take_engine(key(&mut app, Key::Hint));
        let mut analysis = heuristic_analysis();
        analysis.candidates[0].pv = vec![
            Point::new(2, 2),
            Point::new(3, 3),
            Point::new(4, 4),
            Point::new(5, 5),
            Point::new(6, 6),
            Point::new(7, 7),
            Point::new(8, 8),
        ];
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(analysis)),
        }));

        let view = app.view();
        let candidate = &view.board.candidates[0];
        assert_eq!(candidate.pv_points.len(), 6);
        assert_eq!(candidate.pv_points[0], Point::new(2, 2));
        assert_eq!(candidate.pv_points[5], Point::new(7, 7));
    }

    #[test]
    fn hint_result_renders_top_three_heuristic_candidates() {
        let mut app = app();
        let request = take_engine(key(&mut app, Key::Hint));
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(heuristic_analysis())),
        }));

        let panel = app.view().analysis.expect("hint panel");
        assert_eq!(panel.title, " Hint ");
        assert!(
            panel.lines[0].contains("heuristic analysis"),
            "{:?}",
            panel.lines
        );
        assert!(
            !panel.lines[0].contains("62.0%"),
            "启发提示不应伪装成 62% 胜率：{:?}",
            panel.lines
        );
        assert!(panel.heuristic);
        assert_eq!(panel.lines.len(), 4, "{:?}", panel.lines);
        assert!(
            panel.lines.iter().any(|line| line.contains("heur +12.0")),
            "{:?}",
            panel.lines
        );
        assert!(panel.curve.is_empty());
        assert_eq!(app.game().move_number(), 0);
    }

    #[test]
    fn candidate_digit_plays_hinted_move() {
        let mut app = app();
        let request = take_engine(key(&mut app, Key::Hint));
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(heuristic_analysis())),
        }));

        key(&mut app, Key::Candidate(2));
        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.last_move_point(), Some(Point::new(6, 6)));
        assert!(app.view().analysis.is_none(), "hint must clear after move");
    }

    #[test]
    fn unknown_candidate_digit_keeps_board_unchanged() {
        let mut app = app();
        key(&mut app, Key::Candidate(3));
        assert_eq!(app.game().move_number(), 0);
        assert!(app.message().contains("candidate 3"), "{}", app.message());
    }

    #[test]
    fn hint_clears_after_move_and_late_result_is_dropped() {
        let mut app = app();
        let request = take_engine(key(&mut app, Key::Hint));
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        assert!(app.view().analysis.is_none());

        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(heuristic_analysis())),
        }));
        assert!(app.view().analysis.is_none(), "late hint must be dropped");
    }

    #[test]
    fn stale_hint_id_is_ignored() {
        let mut app = app();
        let request = take_engine(key(&mut app, Key::Hint));
        app.update(Event::Engine(EngineEvent {
            id: request.id + 100,
            result: Ok(EngineResponse::Analysis(heuristic_analysis())),
        }));
        assert!(app.view().analysis.is_none());

        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(heuristic_analysis())),
        }));
        assert!(app.view().analysis.is_some());
    }

    #[test]
    fn hint_error_clears_pending_and_reports() {
        let mut app = app();
        let request = take_engine(key(&mut app, Key::Hint));
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Err(EngineError::Unavailable),
        }));
        assert!(app.message().starts_with("hint:"), "{}", app.message());
        assert!(app.view().analysis.is_none());
        // 失败后可以再次请求。
        assert_eq!(
            take_engine(key(&mut app, Key::Hint)).kind,
            EngineKind::Analyze
        );
    }

    #[test]
    fn undo_rewinds_ai_reply_without_refunding_clock() {
        let mut app = LocalApp::with_ai(
            GameConfig::with_komi(9, 7.5).expect("valid config"),
            TimeControl::absolute(Duration::from_secs(10)),
            Some(AiConfig {
                level: AiLevel::Normal,
                seed: 7,
            }),
            Color::Black,
        );
        app.set_language(Language::En);
        app.move_cursor(-4, -4);
        let request = take_engine(key(&mut app, Key::Enter));
        app.update(Event::Engine(run_genmove(&request, 7)));
        assert_eq!(app.game().move_number(), 2);
        app.advance(Duration::from_secs(1));
        let (black_before, white_before) = app.clock_views();

        assert_no_engine(&key(&mut app, Key::Undo));
        assert_eq!(app.game().move_number(), 0);
        assert_eq!(app.game().to_move(), Color::Black);
        assert!(app.stones().is_empty());
        let (black_after, white_after) = app.clock_views();
        assert_eq!(black_after.main_left, black_before.main_left);
        assert_eq!(white_after.main_left, white_before.main_left);
        assert!(app.message().contains("undo 2"));
    }

    #[test]
    fn undo_rejects_empty_history_and_finished_game() {
        let mut app = app();
        assert!(key(&mut app, Key::Undo).is_empty());
        assert_eq!(app.message(), "nothing to undo");
        assert_eq!(app.game().move_number(), 0);

        let mut timed = timed_app();
        timed.advance(Duration::from_secs(3));
        assert!(timed.result_text().is_some());
        let finished = take_finished(key(&mut timed, Key::Undo));
        assert_eq!(finished.reason, FinishReason::Timeout);
        assert!(timed.message().contains("cannot undo"));
    }

    #[test]
    fn undo_cancels_pending_genmove() {
        let mut app = ai_app(Color::Black, 7);
        app.move_cursor(-4, -4);
        let request = take_engine(key(&mut app, Key::Enter));
        let effects = key(&mut app, Key::Undo);
        assert_no_engine(&effects);
        assert_eq!(app.game().move_number(), 0);
        // 悔棋后时钟行棋方必须与棋盘一致，否则续局会拒绝或计错方。
        assert_eq!(take_autosave(effects).clock.to_move, Color::Black);

        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Move(Move::Play(Point::new(4, 4)))),
        }));
        assert_eq!(
            app.game().move_number(),
            0,
            "cancelled request must be dropped"
        );
    }

    #[test]
    fn undo_keeps_clock_side_in_sync_in_hotseat() {
        let mut app = app();
        app.move_cursor(-4, -4);
        app.update(Event::Key(Key::Enter));
        assert_eq!(app.game().to_move(), Color::White);

        let snapshot = take_autosave(key(&mut app, Key::Undo));
        assert_eq!(app.game().to_move(), Color::Black);
        assert_eq!(snapshot.clock.to_move, Color::Black);
    }

    #[test]
    fn opponent_label_is_shown_in_status() {
        let mut app = app();
        assert!(!app.status_line().contains("vs "));
        app.set_opponent_label("novice_20k (20k, heuristic)");
        assert!(
            app.status_line()
                .contains("| vs novice_20k (20k, heuristic)")
        );
    }

    #[test]
    fn strongest_backend_stays_in_status_line() {
        let mut app = app();
        assert!(!app.status_line().contains("strongest"));
        app.set_strongest_backend(Some(StrongestBackend::KataGo));
        assert!(app.status_line().contains("| strongest KataGo"));
        app.set_language(Language::Zh);
        assert!(
            app.status_line().contains("| 最强 KataGo"),
            "{}",
            app.status_line()
        );
        app.set_strongest_backend(Some(StrongestBackend::PureRust));
        assert!(app.status_line().contains("| 最强 纯 Rust"));
        app.set_strongest_backend(None);
        assert!(!app.status_line().contains("最强"));
    }

    #[test]
    fn practice_starts_from_position_with_unlimited_clock() {
        let config = GameConfig::with_komi(9, 6.5).expect("config");
        let game =
            GameState::replay(config.clone(), &[Move::Play(Point::new(4, 4))]).expect("replay");
        let app = LocalApp::practice(config, None, Color::White, game, "retrying move 2");
        assert_eq!(app.message(), "retrying move 2");
        assert_eq!(app.game().move_number(), 1);
        assert_eq!(app.human_color(), Color::White);
        assert!(app.time_control().main.is_zero());
    }

    #[test]
    fn moves_emit_autosave_snapshot() {
        let mut app = app();
        app.set_opponent_id(Some(String::from("novice_20k")));
        app.move_cursor(-4, -4);
        let snapshot = take_autosave(key(&mut app, Key::Enter));
        assert_eq!(snapshot.moves, vec![Move::Play(Point::new(0, 0))]);
        assert_eq!(snapshot.opponent.as_deref(), Some("novice_20k"));
        assert_eq!(snapshot.config.size, 9);
        assert_eq!(snapshot.clock.to_move, Color::White);
        assert_eq!(snapshot.human, Color::Black);
    }

    #[test]
    fn finished_game_does_not_emit_autosave() {
        let mut app = app();
        key(&mut app, Key::Resign);
        let effects = key(&mut app, Key::Enter);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Autosave(_))),
            "{effects:?}"
        );
        // 终局后退出也不应再写自动存档。
        let effects = key(&mut app, Key::Quit);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Autosave(_))),
            "{effects:?}"
        );
    }

    #[test]
    fn resume_restores_board_clock_and_message() {
        let config = GameConfig::with_komi(9, 6.5).expect("config");
        let control = TimeControl::absolute(Duration::from_secs(60));
        let moves = [Move::Play(Point::new(4, 4)), Move::Pass];
        let game = GameState::replay(config.clone(), &moves).expect("replay");
        let mut clock = GameClock::new(control);
        clock.tick(Duration::from_secs(3));
        clock.apply_move();
        clock.tick(Duration::from_secs(2));
        clock.apply_move();

        let mut app = LocalApp::resume(config, control, None, Color::Black, game, clock.snapshot());
        app.set_language(Language::En);
        assert_eq!(app.game().move_number(), 2);
        assert_eq!(app.game().to_move(), Color::Black);
        assert!(app.message().contains("resumed at move 2"));
        let (black, white) = app.clock_views();
        assert_eq!(black.main_left, Duration::from_secs(57));
        assert_eq!(white.main_left, Duration::from_secs(58));
    }

    #[test]
    fn new_game_clears_resume_prompt_across_language_switch() {
        let config = GameConfig::with_komi(9, 6.5).expect("config");
        let control = TimeControl::absolute(Duration::from_secs(60));
        let moves = [Move::Play(Point::new(4, 4)), Move::Pass];
        let game = GameState::replay(config.clone(), &moves).expect("replay");
        let mut app = LocalApp::resume(
            config,
            control,
            None,
            Color::Black,
            game,
            GameClock::new(control).snapshot(),
        );
        app.set_language(Language::En);
        assert!(app.message().contains("resumed at move 2"));

        // 认输结束本局，再走「再来一局」的确认路径。
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Requeue);
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), 0);

        app.set_language(Language::Zh);
        assert_eq!(app.message(), "new game");
        assert!(!app.message().contains("恢复"), "{}", app.message());
        assert!(!app.message().contains("resumed"), "{}", app.message());
    }

    // ---- 计分阶段 ----

    fn scoring_app() -> LocalApp {
        let config = GameConfig::with_komi(9, 6.5)
            .expect("config")
            .with_ruleset(Ruleset::Japanese)
            .with_end_mode(EndMode::AgreeDeadStones);
        let mut app = LocalApp::new(config);
        app.set_language(Language::En);
        app
    }

    /// 下一颗黑子、一颗白子后连续停一手，进入计分阶段。
    fn enter_scoring(app: &mut LocalApp) {
        app.move_cursor(-4, -4);
        key(app, Key::Enter);
        app.move_cursor(4, 4);
        key(app, Key::Enter);
        key(app, Key::Pass);
        key(app, Key::Enter);
        key(app, Key::Pass);
        key(app, Key::Enter);
        assert!(app.is_scoring(), "double pass must enter scoring");
    }

    #[test]
    fn double_pass_enters_scoring_without_finishing() {
        let mut app = scoring_app();
        enter_scoring(&mut app);
        assert!(app.result_text().is_none());
        let view = app.view();
        assert!(view.scoring.is_some(), "scoring panel missing");
        assert!(view.status.lines[0].contains("scoring"));
        let panel = view.scoring.expect("panel");
        assert!(panel.lines.iter().any(|line| line.contains("Japanese")));
        assert!(panel.lines.iter().any(|line| line.contains("dead stones")));
    }

    #[test]
    fn scoring_restore_prefills_conservative_dead_suggestion() {
        let config = GameConfig::with_komi(5, 0.0)
            .expect("config")
            .with_ruleset(Ruleset::Japanese)
            .with_end_mode(EndMode::AgreeDeadStones);
        let mut setup = Vec::new();
        for y in 0..5u8 {
            setup.push((Point::new(1, y), Color::Black));
            setup.push((Point::new(3, y), Color::White));
        }
        setup.push((Point::new(0, 2), Color::White));
        let state =
            GameState::replay_with_setup(config, &setup, Color::Black, &[Move::Pass, Move::Pass])
                .expect("scoring position");
        assert!(state.is_scoring());
        let app = LocalApp::practice(
            state.config().clone(),
            None,
            Color::Black,
            state,
            "practice",
        );
        assert_eq!(app.dead_stones(), &BTreeSet::from([Point::new(0, 2)]));
    }

    #[test]
    fn scoring_view_exposes_territory_points_for_visualisation() {
        let mut app = chinese_corner_scoring_app();

        let view = app.view();
        assert!(
            view.board
                .territory
                .contains(&(Point::new(0, 0), Color::Black)),
            "角点 (0,0) 只接触黑棋，应显示为黑地域: {:?}",
            view.board.territory
        );

        key(&mut app, Key::Enter);
        let scored = app.view();
        assert!(scored.result.is_some(), "确认计分后应给出终局结果");
        assert!(
            scored
                .board
                .territory
                .contains(&(Point::new(0, 0), Color::Black)),
            "确认计分后终局页面仍应保留地域着色"
        );

        key(&mut app, Key::Requeue);
        key(&mut app, Key::Enter);
        assert!(
            app.view().board.territory.is_empty(),
            "再来一局后地域着色应清空"
        );
    }

    #[test]
    fn leaving_scoring_clears_territory() {
        let mut app = chinese_corner_scoring_app();
        key(&mut app, Key::Cancel);
        assert!(!app.is_scoring(), "取消后回到对局");
        assert!(
            app.view().board.territory.is_empty(),
            "离开计分阶段后不再绘制地域"
        );
    }

    /// 5 路中国规则：黑角 (0,0) 只接触黑棋，用于地域着色测试。
    fn chinese_corner_scoring_app() -> LocalApp {
        let config = GameConfig::with_komi(5, 0.0)
            .expect("config")
            .with_ruleset(Ruleset::Chinese)
            .with_end_mode(EndMode::AgreeDeadStones);
        let mut app = LocalApp::new(config);
        app.move_cursor(-1, -2);
        key(&mut app, Key::Enter);
        app.move_cursor(3, 4);
        key(&mut app, Key::Enter);
        app.move_cursor(-4, -3);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Pass);
        key(&mut app, Key::Enter);
        assert!(app.is_scoring(), "双 Pass 应进入计分");
        app
    }

    #[test]
    fn resignation_does_not_show_territory() {
        let mut app = LocalApp::new(GameConfig::default());
        app.move_cursor(-1, -2);
        key(&mut app, Key::Enter);
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);
        let view = app.view();
        assert!(view.result.is_some(), "认输后应终局");
        assert!(
            view.board.territory.is_empty(),
            "认输终局不应显示地域着色: {:?}",
            view.board.territory
        );
    }

    #[test]
    fn dead_stone_toggle_changes_preview_and_final_score() {
        let mut app = scoring_app();
        enter_scoring(&mut app);

        // 光标移到左上角黑子并标记死子。
        app.move_cursor(-100, -100);
        let live = app.game().score_with(&BTreeSet::new());
        key(&mut app, Key::DeadStone);
        assert!(app.dead_stones().contains(&Point::new(0, 0)));
        assert!(app.view().board.dead.contains(&Point::new(0, 0)));
        let dead = app.game().score_with(app.dead_stones());
        assert_ne!(
            (live.white, live.white_prisoners),
            (dead.white, dead.white_prisoners),
            "marking a dead black stone must change the Japanese score"
        );
        assert!(
            app.view()
                .scoring
                .expect("panel")
                .lines
                .iter()
                .any(|line| line.contains("B 1"))
        );

        // 再按一次取消标记。
        key(&mut app, Key::DeadStone);
        assert!(app.dead_stones().is_empty());
        key(&mut app, Key::DeadStone);

        let effects = key(&mut app, Key::Enter);
        assert!(!app.is_scoring());
        let finished = take_finished(effects);
        assert_eq!(finished.reason, FinishReason::Scored);
        let result = app.game().result().expect("finalized result");
        assert_eq!(result.reason, EndReason::ScoreAgreed);
        assert_eq!(result.score.white_prisoners, 1);
        assert!(app.view().result.is_some());
    }

    #[test]
    fn esc_resumes_play_from_scoring() {
        let mut app = scoring_app();
        enter_scoring(&mut app);
        let effects = key(&mut app, Key::Cancel);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(_) | Effect::LocalFinished(_))),
            "{effects:?}"
        );
        assert!(!app.is_scoring());
        assert!(app.result_text().is_none());
        let view = app.view();
        assert!(view.scoring.is_none());
        assert!(view.board.dead.is_empty());

        app.move_cursor(0, 1);
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), 5);
    }

    #[test]
    fn set_dead_stones_replaces_marks_only_while_scoring() {
        let dead = BTreeSet::from([Point::new(0, 0), Point::new(8, 8)]);
        let mut app = scoring_app();
        assert_eq!(app.set_dead_stones(&dead), 0, "非计分阶段不得修改死子");

        enter_scoring(&mut app);
        assert_eq!(app.set_dead_stones(&dead), 1, "只标记实际有子的点");
        assert!(app.dead_stones().contains(&Point::new(0, 0)));
        assert!(!app.dead_stones().contains(&Point::new(8, 8)));

        assert_eq!(app.set_dead_stones(&BTreeSet::new()), 0, "空集合清除全部");
        assert!(app.dead_stones().is_empty());
        assert!(app.view().board.dead.is_empty());
    }

    #[test]
    fn scoring_ignores_regular_moves_and_dead_mark_on_empty_points() {
        let mut app = scoring_app();
        enter_scoring(&mut app);
        let moves = app.game().move_number();
        app.move_cursor(1, 0);
        key(&mut app, Key::Enter);
        assert_eq!(app.game().move_number(), moves, "enter must only confirm");
        assert!(!app.is_scoring(), "enter with no dead stones agrees score");

        let mut app = scoring_app();
        enter_scoring(&mut app);
        // 光标在空点：不产生死子标记。
        app.move_cursor(0, -100);
        key(&mut app, Key::DeadStone);
        assert!(!app.dead_stones().contains(&Point::new(0, 0)));
        assert!(app.message().contains("no stone"));
    }

    #[test]
    fn players_score_and_move_numbers_are_exposed() {
        let mut app = app();
        app.move_cursor(-4, -4);
        key(&mut app, Key::Enter);
        app.move_cursor(1, 0);
        key(&mut app, Key::Enter);

        let view = app.view();
        assert_eq!(view.black.expect("black").captures, 0);
        assert!(view.white.expect("white").name.contains("White"));
        assert!(view.score.expect("score").lines[0].contains("Chinese"));
        assert_eq!(
            view.board.move_numbers,
            vec![(Point::new(0, 0), 1), (Point::new(1, 0), 2)]
        );

        key(&mut app, Key::ToggleMoveNumbers);
        assert!(app.view().board.show_move_numbers);
    }

    #[test]
    fn resign_dialog_is_exposed_in_view() {
        let mut app = app();
        key(&mut app, Key::Resign);
        let dialog = app.view().dialog.expect("resign dialog");
        assert_eq!(dialog.title, " Resign ");
        assert!(dialog.lines[0].contains("Resign this game?"));
    }

    #[test]
    fn ai_player_bar_uses_profile_name_and_rank() {
        let mut app = ai_app(Color::Black, 1);
        app.set_opponent_id(Some(String::from("kyu_10k")));
        app.set_opponent_profile(Some(String::from("Kyu 10k")), Some(String::from("10k")));
        let view = app.view();
        let white = view.white.expect("white player");
        assert_eq!(white.name, "Kyu 10k");
        assert_eq!(white.rank.as_deref(), Some("10k"));
        assert_eq!(view.black.expect("black").name, "Human");
    }

    // ---- 让子局保留开局摆子 ----

    /// 19 路 3 子让子、白先；人类执白，落白、黑两手后承载到练习对局。
    fn handicap_app() -> LocalApp {
        let config = GameConfig::with_komi(19, 6.5).expect("config");
        let stones = weiqi_core::handicap_points(19, 3);
        assert_eq!(stones.len(), 3);
        let mut game = GameState::new_with_setup(config.clone(), &stones, &[], Color::White)
            .expect("handicap setup");
        game.play(Move::Play(Point::new(9, 9))).expect("white move");
        game.play(Move::Play(Point::new(10, 10)))
            .expect("black move");
        LocalApp::practice(
            config,
            Some(AiConfig {
                level: AiLevel::Normal,
                seed: 1,
            }),
            Color::White,
            game,
            "handicap",
        )
    }

    fn black_stones(app: &LocalApp) -> usize {
        app.stones()
            .into_iter()
            .filter(|(_, color)| *color == Color::Black)
            .count()
    }

    #[test]
    fn undo_keeps_handicap_setup_and_initial_player() {
        let mut app = handicap_app();
        app.set_language(Language::En);
        key(&mut app, Key::Undo);
        // AI 对局悔棋会回退到人类行棋方（即开局白先）。
        assert_eq!(app.game().to_move(), Color::White);
        assert_eq!(app.game().setup().len(), 3);
        assert_eq!(black_stones(&app), 3);
    }

    #[test]
    fn new_game_keeps_handicap_setup_and_initial_player() {
        let mut app = handicap_app();
        app.set_language(Language::En);
        key(&mut app, Key::Resign);
        key(&mut app, Key::Enter);
        assert!(app.result_text().is_some(), "resign must end the game");

        key(&mut app, Key::Requeue);
        key(&mut app, Key::Enter);
        assert_eq!(app.game().setup().len(), 3);
        assert_eq!(app.game().to_move(), Color::White);
        assert_eq!(black_stones(&app), 3);
    }

    // ---- 单次 Tick 的扣时上限 ----

    #[test]
    fn single_tick_caps_clock_drain_at_one_second() {
        let mut app = timed_app();
        let start = Instant::now();
        app.update(Event::Tick(start));
        app.update(Event::Tick(start + Duration::from_secs(120)));
        assert!(app.result_text().is_none(), "long gap must not time out");
        let (black, _) = app.clock_views();
        assert_eq!(black.main_left, Duration::from_secs(1));
    }

    // ---- 规则分数面板文案 ----

    #[test]
    fn score_panel_japanese_formula_uses_territory_and_prisoners() {
        for lang in [Language::Zh, Language::En] {
            let config = GameConfig::with_komi(9, 6.5)
                .expect("config")
                .with_ruleset(Ruleset::Japanese);
            let mut app = LocalApp::new(config);
            app.set_language(lang);
            let panel = app.view().score.expect("score panel");
            match lang {
                Language::Zh => {
                    assert!(
                        panel
                            .lines
                            .iter()
                            .any(|line| line.contains("地域") && line.contains("提子")),
                        "{:?}",
                        panel.lines
                    );
                    assert!(
                        panel.lines.iter().all(|line| !line.contains("子 +")),
                        "Japanese rule must not use the area formula: {:?}",
                        panel.lines
                    );
                }
                Language::En => {
                    assert!(
                        panel
                            .lines
                            .iter()
                            .any(|line| line.contains("territory") && line.contains("prisoners")),
                        "{:?}",
                        panel.lines
                    );
                    assert!(
                        panel.lines.iter().all(|line| !line.contains("stones +")),
                        "Japanese rule must not use the area formula: {:?}",
                        panel.lines
                    );
                }
            }
        }
    }

    #[test]
    fn area_score_panel_includes_komi_in_white_formula() {
        for lang in [Language::Zh, Language::En] {
            let mut app = LocalApp::new(GameConfig::with_komi(9, 7.5).expect("config"));
            app.set_language(lang);
            let panel = app.view().score.expect("score panel");
            match lang {
                Language::Zh => assert!(
                    panel
                        .lines
                        .iter()
                        .any(|line| line.starts_with("白 ") && line.contains("贴目 7.5")),
                    "{:?}",
                    panel.lines
                ),
                Language::En => assert!(
                    panel
                        .lines
                        .iter()
                        .any(|line| line.starts_with("W ") && line.contains("komi 7.5")),
                    "{:?}",
                    panel.lines
                ),
            }
        }
    }

    #[test]
    fn english_stone_unit_is_singular_only_for_one() {
        assert_eq!(super::view::stones_unit(0), "stones");
        assert_eq!(super::view::stones_unit(1), "stone");
        assert_eq!(super::view::stones_unit(2), "stones");
    }
}
