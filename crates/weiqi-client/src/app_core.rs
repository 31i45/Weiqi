//! 单向数据流骨架：输入 [`Event`]、副作用 [`Effect`]、只读 [`ViewModel`]。
//!
//! 三种模式（本地、联网、复盘）都只通过 [`App::update`] 改变状态，
//! 通过 [`App::view`] 暴露渲染所需数据；终端、网络、文件与引擎都在 `main` 中执行。

use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Deserializer, Serialize};
use weiqi_core::sgf::GameMetadata;
use weiqi_core::{
    ClockSnapshot, Color, GameConfig, GameRecord, GameState, Move, Point, Score, TimeControl,
};
use weiqi_engine::{Analysis, Budget, EngineError};
use weiqi_protocol::ClientMessage;
use weiqi_sgf::GameTree;

use crate::convert;
use crate::i18n;
use crate::net::NetEvent;

/// 侧栏最多展示的手数。
pub const SIDEBAR_MAX_MOVES: usize = 12;

/// 与终端库解耦的按键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Pass,
    Resign,
    Save,
    Requeue,
    Help,
    Quit,
    First,
    Last,
    /// 复盘：跳到本局最大失误手。
    Blunder,
    /// 本地：请求当前局面提示（不自动落子）。
    Hint,
    /// 本地：直接落提示面板中的第 N 个候选（1 起）。
    Candidate(u8),
    /// 本地：悔棋。
    Undo,
    /// 本地/复盘：切换棋盘坐标显示。
    ToggleCoordinates,
    /// 本地：暂停/继续对局（冻结时钟与操作）。
    Pause,
    /// 本地：切换棋盘手数显示。
    ToggleMoveNumbers,
    /// 本地计分阶段：标记/取消光标处死子。
    DeadStone,
    /// 取消当前确认（Esc）；无确认时为无操作。
    Cancel,
    /// 复盘：切换到上一个兄弟分支。
    BranchPrev,
    /// 复盘：切换到下一个兄弟分支。
    BranchNext,
    /// 复盘：删除当前手及其后续变化。
    DeleteNode,
    /// 复盘：光标上移。
    CursorUp,
    /// 复盘：光标下移。
    CursorDown,
    /// 复盘：光标左移。
    CursorLeft,
    /// 复盘：光标右移。
    CursorRight,
    /// 复盘：切换归属热图。
    ToggleOwnership,
    /// 复盘：切换分析视角（黑/白）。
    TogglePerspective,
    /// 复盘：切换教练面板。
    Coach,
    /// 复盘：进入错题重练模式。
    Practice,
}

/// 应用输入。
#[derive(Debug)]
pub enum Event {
    /// 用户按键。
    Key(Key),
    /// 棋盘左键点击；坐标已由界面换算成交叉点。
    Click(Point),
    /// 网络层事件（连接、消息、断开）。
    Net(NetEvent),
    /// 引擎请求完成。
    Engine(EngineEvent),
    /// SGF 保存完成；`error` 为 `None` 表示成功。
    SaveCompleted {
        path: PathBuf,
        error: Option<String>,
    },
    /// 由 `main` 回填的一次性提示（例如外部引擎不可用后的回退说明）。
    Notice(String),
    /// 时间推进；应用不自行读取时钟。
    Tick(Instant),
}

/// 引擎请求种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    /// 选一手棋（人机对局）。
    Genmove,
    /// 分析单个局面（复盘导航）。
    Analyze,
    /// 批量分析多个局面（复盘后台扫描），结果按 `states` 顺序返回。
    AnalyzeBatch,
}

/// 引擎请求目的；用于选择后端、展示与遥测，不改变执行语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnginePurpose {
    /// 人机对局落子。
    Genmove,
    /// 本地对局提示（不落子）。
    Hint,
    /// 复盘/教学分析。
    Review,
}

/// 引擎请求：由 `main` 执行，结果以 [`EngineEvent`] 回填。
#[derive(Debug)]
pub struct EngineRequest {
    /// 请求 id，用于丢弃过期响应。
    pub id: u64,
    /// 请求种类。
    pub kind: EngineKind,
    /// 请求目的。
    pub purpose: EnginePurpose,
    /// 请求强度档位 id（例如 `kyu_10k`）；无档位语义时为 `None`。
    pub profile: Option<String>,
    /// 请求所针对的局面；批量请求按顺序排列。
    pub states: Vec<GameState>,
    /// 资源预算。
    pub budget: Budget,
}

/// 引擎响应。
#[derive(Debug)]
pub enum EngineResponse {
    Move(Move),
    Analysis(Analysis),
    /// 批量分析结果，与请求的 `states` 一一对应。
    Analyses(Vec<Result<Analysis, EngineError>>),
}

/// 引擎请求完成事件。
#[derive(Debug)]
pub struct EngineEvent {
    pub id: u64,
    pub result: Result<EngineResponse, EngineError>,
}

/// 终局原因（本地归档用；超时不进入规则内核）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    /// 双方停一手后按区域法数子。
    Scored,
    /// 一方认输。
    Resign,
    /// 一方超时。
    Timeout,
}

/// 本地对局结束时的归档数据；由应用在终局后产生一次。
#[derive(Debug, Clone, PartialEq)]
pub struct FinishedGame {
    /// 产生该终局的会话序号；再来一局会递增，用于区分同一会话中的多局。
    pub session: u64,
    /// 去掉认输手的可保存棋谱。
    pub record: GameRecord,
    /// 胜方；平局为 `None`。
    pub winner: Option<Color>,
    pub reason: FinishReason,
    /// 终局时刻的区域法分数。
    pub score: Score,
}

/// 本地对局状态快照；供 `main` 写入自动存档，不包含任何 IO。
#[derive(Debug, Clone, PartialEq)]
pub struct LocalSnapshot {
    pub config: GameConfig,
    pub time_control: TimeControl,
    pub clock: ClockSnapshot,
    pub moves: Vec<Move>,
    /// 开局摆子（含让子），恢复时需要据此重建棋盘。
    pub setup: Vec<(Point, Color)>,
    /// 人类执子颜色。
    pub human: Color,
    /// 对手档位 id；热座为 `None`。
    pub opponent: Option<String>,
}

/// 应用副作用，只能由 `main` 执行。
#[derive(Debug)]
pub enum Effect {
    /// 发送协议消息。
    Send(ClientMessage),
    /// 请求引擎计算。
    Engine(EngineRequest),
    /// 把对局写入 SGF；`metadata` 保留结果、双方与规则信息。
    SaveSgf {
        path: PathBuf,
        record: GameRecord,
        metadata: GameMetadata,
    },
    /// 把复盘树（含分支与注释）写入 SGF；`metadata` 由 `main` 补齐日期。
    SaveSgfTree {
        path: PathBuf,
        tree: GameTree,
        metadata: GameMetadata,
    },
    /// 本地对局状态变化，写入自动存档（原子替换）。
    Autosave(LocalSnapshot),
    /// 本地对局结束，归档棋谱并更新档案。
    LocalFinished(FinishedGame),
    /// 结果页请求复盘刚结束的这局棋；`main` 据此就地进入复盘界面。
    ReviewRequest {
        record: GameRecord,
        metadata: GameMetadata,
    },
    /// 退出界面。
    Quit,
}

/// 界面语言；默认中文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// 中文。
    #[default]
    Zh,
    /// English.
    En,
}

impl Language {
    /// 序列化/展示用短名。
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    /// 从 `zh`/`en` 解析；未知值返回 `None`。
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "zh" | "chinese" => Some(Self::Zh),
            "en" | "english" => Some(Self::En),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::from_key(&raw).unwrap_or_default())
    }
}

/// 配色主题；颜色只是增强，无色主题仍靠符号区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// 默认 256 色。
    #[default]
    Default,
    /// 高对比：更亮的棋子与标记颜色。
    HighContrast,
    /// 无色：不使用前景/背景色，仅保留加粗/下划线/反色。
    NoColor,
}

impl Theme {
    /// 设置文件中的主题名。
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::HighContrast => "high-contrast",
            Self::NoColor => "no-color",
        }
    }

    /// 从设置字符串解析；未知值返回 `None`。
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "default" => Some(Self::Default),
            "high-contrast" => Some(Self::HighContrast),
            "no-color" => Some(Self::NoColor),
            _ => None,
        }
    }
}

/// 一方玩家的展示信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerView {
    pub name: String,
    pub color: Color,
    /// 估算等级；热座或未知时为 `None`。
    pub rank: Option<String>,
    /// 已格式化的剩余时间（`--:--` 表示不限时）。
    pub clock: String,
    /// 当前计时阶段的有效剩余秒数；不限时为 `None`。
    pub clock_seconds: Option<u64>,
    /// 当前计时阶段已用比例（0..=100）；不限时为 `None`。
    ///
    /// 主时限按 `main_left / main`，读秒/加拿大周期按 `byoyomi_left / byoyomi`。
    pub clock_percent: Option<u8>,
    /// 是否时间紧张：主时限 ≤ 30 秒或读秒/周期 ≤ 10 秒。
    pub clock_low: bool,
    /// 是否正处于读秒或加拿大周期。
    pub in_byoyomi: bool,
    /// 提子数。
    pub captures: u32,
    /// 是否轮到该方。
    pub active: bool,
}

/// 棋盘上的候选点标记。
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateView {
    pub point: Point,
    /// 候选序号（1 起）。
    pub rank: u8,
    pub winrate: Option<f32>,
    pub score_lead: Option<f32>,
    /// 候选变化的前几手（从候选点起，最多 6 手），供 GUI 棋盘预览。
    pub pv_points: Vec<Point>,
}

/// 通用文本面板（分数、结果、计分阶段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelView {
    pub title: String,
    pub lines: Vec<String>,
}

/// 居中对话框（例如认输确认）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogView {
    pub title: String,
    pub lines: Vec<String>,
}

/// 棋盘标记（SGF 的 `TR` / `SQ` / `CR` / `MA` / `LB`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardMark {
    Triangle(Point),
    Square(Point),
    Circle(Point),
    Cross(Point),
    Label { point: Point, text: String },
}

/// 棋盘渲染视图。
#[derive(Debug, Clone, PartialEq)]
pub struct BoardView {
    pub size: u8,
    pub stones: Vec<(Point, Color)>,
    /// 光标位置；复盘模式没有光标。
    pub cursor: Option<Point>,
    pub last_move: Option<Point>,
    /// 是否在棋盘四周显示坐标。
    pub coordinates: bool,
    /// 计分阶段标记的死子。
    pub dead: Vec<Point>,
    /// 候选点标记。
    pub candidates: Vec<CandidateView>,
    /// 手数标记 `(交叉点, 手数)`。
    pub move_numbers: Vec<(Point, usize)>,
    /// SGF 局面标记；只显示当前节点的标记。
    pub marks: Vec<BoardMark>,
    /// 是否显示手数。
    pub show_move_numbers: bool,
    /// 归属图（行优先，`y * size + x`）；空表示不显示。
    pub ownership: Vec<f32>,
    /// 地域标记 `(交叉点, 归属方)`；用于计分/复盘。
    pub territory: Vec<(Point, Color)>,
}

/// 侧栏条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarItem {
    pub text: String,
    /// 是否为当前手。
    pub highlight: bool,
}

/// 侧栏视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidebar {
    pub title: String,
    pub items: Vec<SidebarItem>,
}

/// 完整棋谱中的一手。
#[derive(Debug, Clone, PartialEq)]
pub struct MoveListItem {
    /// 手数（1 起）。
    pub number: usize,
    /// 文本：`1. D4 ?`；失误手带 `?!` / `?` / `??` 后缀。
    pub text: String,
    /// 是否为当前手。
    pub highlight: bool,
    /// 该手让行棋方损失的胜率（正数，`0.1` = 10 个百分点）；未分析时为 `None`。
    pub loss: Option<f32>,
}

/// 完整棋谱：当前线路的全部手数。
///
/// 复盘界面可点击跳转；对局界面只读展示并高亮最后一手。
/// 终端侧栏仍用 [`Sidebar`]（只显示最近若干手）；GUI 复盘改用完整列表，
/// 长局也能一眼定位任意一手。
#[derive(Debug, Clone, PartialEq)]
pub struct MoveList {
    pub title: String,
    pub items: Vec<MoveListItem>,
}

/// 计时条视图。
#[derive(Debug, Clone, PartialEq)]
pub struct GaugeView {
    /// 剩余时间比例，钳制到 `0..=1`。
    pub ratio: f64,
    pub label: String,
}

/// 分析面板中的一个候选点，供界面渲染成可点击的棋块。
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisCandidate {
    /// 落子点；点击棋块时直接在此处下一手变化。
    pub point: Point,
    /// 候选序号（1 起），与棋盘上的候选标记一致。
    pub rank: u8,
    /// 紧凑文案：`Q16 58.7%`（黑方视角胜率；无胜率时只有坐标）。
    pub summary: String,
    /// 主要变化：`Q16 D4 Q16`；引擎没有给出 PV 时为空。
    pub pv: String,
    /// 结构化主要变化（从候选点起、最多 6 手，保持引擎顺序）。
    ///
    /// GUI 用它画棋盘预览；TUI 不读取。引擎没有 PV 时为空。
    pub pv_points: Vec<Point>,
}

/// 分析面板视图。
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisPanel {
    pub title: String,
    /// 文本行（胜率、损失、前三候选、缓存状态）。
    pub lines: Vec<String>,
    /// 前三候选的结构化数据；为空表示当前没有可用候选。
    ///
    /// GUI 用可点击棋块代替 `lines[candidate_line]` 里的纯文本，终端
    /// 渲染仍只读 `lines`。
    pub candidates: Vec<AnalysisCandidate>,
    /// `lines` 中候选摘要行的下标；没有候选时为 `None`。
    pub candidate_line: Option<usize>,
    /// 黑方视角胜率曲线，按节点顺序排列；启发分析时为空。
    pub curve: Vec<f32>,
    /// 黑方视角目差曲线（启发分析时为启发分）；空表示没有数据。
    pub score_curve: Vec<f32>,
    /// `curve` 与 `score_curve` 对应的节点（0 为初始局面）。
    ///
    /// 引擎分析时三者等长；启发分析的 `curve` 为空，`curve_nodes` 只与
    /// `score_curve` 对齐。曲线覆盖全部已分析节点，GUI 用节点下标把曲线
    /// 画到正确的横轴位置，而不是把缓存等距拉伸成整局。
    pub curve_nodes: Vec<u32>,
    /// 当前分析是否来自纯 Rust 启发引擎。
    ///
    /// 这类结果只有启发分，胜率固定 0.5；为 `true` 时界面应隐藏胜率曲线
    /// 与切换，把 `score_curve` 标成「启发分」，不能把 50% 平线画成真实
    /// 胜率。
    pub heuristic: bool,
}

/// 状态栏三行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBar {
    pub lines: [String; 3],
}

/// 渲染所需的全部状态。
#[derive(Debug, Clone, PartialEq)]
pub struct ViewModel {
    pub board: BoardView,
    pub sidebar: Option<Sidebar>,
    /// 完整棋谱：复盘可点击跳转，对局中只读展示并高亮最后一手。
    pub move_list: Option<MoveList>,
    /// 兼容旧界面的单方计时条；有双方球员信息时以球员栏为准。
    pub gauge: Option<GaugeView>,
    pub status: StatusBar,
    pub analysis: Option<AnalysisPanel>,
    /// 复盘教练面板；`None` 表示未打开。
    pub coach: Option<PanelView>,
    pub help: bool,
    /// 黑方球员栏。
    pub black: Option<PlayerView>,
    /// 白方球员栏。
    pub white: Option<PlayerView>,
    /// 实时分数面板。
    pub score: Option<PanelView>,
    /// 终局结果面板。
    pub result: Option<PanelView>,
    /// 居中对话框（认输确认等）。
    pub dialog: Option<DialogView>,
    /// 计分阶段面板。
    pub scoring: Option<PanelView>,
    /// 界面语言。
    pub lang: Language,
    /// 配色主题。
    pub theme: Theme,
}

/// 应用核心：纯状态机。
pub trait App {
    /// 处理一个输入，返回需要 `main` 执行的副作用。
    fn update(&mut self, event: Event) -> Vec<Effect>;
    /// 只读视图。
    fn view(&self) -> ViewModel;
}

/// 把走子格式化为侧栏文本。
#[must_use]
pub fn move_label(mv: Move, size: u8) -> String {
    match mv {
        Move::Play(point) => convert::point_label(point, size),
        Move::Pass => String::from("pass"),
        Move::Resign => String::from("resign"),
    }
}

/// 用最近若干手构建 Moves 侧栏；`highlight` 为高亮条目下标。
#[must_use]
pub fn move_sidebar(history: &[Move], size: u8, highlight: Option<usize>) -> Option<Sidebar> {
    move_sidebar_lang(Language::En, history, size, highlight)
}

/// 按界面语言构建手数侧栏。
#[must_use]
pub fn move_sidebar_lang(
    lang: Language,
    history: &[Move],
    size: u8,
    highlight: Option<usize>,
) -> Option<Sidebar> {
    if history.is_empty() {
        return None;
    }
    let start = history.len().saturating_sub(SIDEBAR_MAX_MOVES);
    let items = history
        .iter()
        .enumerate()
        .skip(start)
        .map(|(index, mv)| SidebarItem {
            text: format!("{}. {}", index + 1, i18n::move_label(lang, *mv, size)),
            highlight: highlight == Some(index),
        })
        .collect();
    Some(Sidebar {
        title: String::from(i18n::t(lang, " 手数 ", " Moves ")),
        items,
    })
}

/// 构建完整棋谱；`highlight` 为当前手下标（0 起）。
#[must_use]
pub fn move_list_lang(
    lang: Language,
    history: &[Move],
    size: u8,
    highlight: Option<usize>,
) -> Option<MoveList> {
    move_list_lang_quality(lang, history, size, highlight, &[])
}

/// 失误标记：与教练报告一致，2% 起算。
fn quality_suffix(loss: Option<f32>) -> &'static str {
    match loss {
        Some(loss) if loss >= 0.10 => " ??",
        Some(loss) if loss >= 0.05 => " ?",
        Some(loss) if loss >= 0.02 => " ?!",
        _ => "",
    }
}

/// 带逐手损失的完整棋谱：`losses[i]` 是第 `i + 1` 手损失的胜率。
///
/// 用传统围棋/象棋批注后缀标出问题手：`?!`（2% 起）、`?`（5% 起）、
/// `??`（10% 起）；未分析或损失不足 2% 的手不加后缀。
pub fn move_list_lang_quality(
    lang: Language,
    history: &[Move],
    size: u8,
    highlight: Option<usize>,
    losses: &[Option<f32>],
) -> Option<MoveList> {
    if history.is_empty() {
        return None;
    }
    let items = history
        .iter()
        .enumerate()
        .map(|(index, mv)| {
            let loss = losses
                .get(index)
                .copied()
                .flatten()
                .filter(|loss| loss.is_finite())
                .map(|loss| loss.max(0.0));
            MoveListItem {
                number: index + 1,
                text: format!(
                    "{}. {}{}",
                    index + 1,
                    i18n::move_label(lang, *mv, size),
                    quality_suffix(loss)
                ),
                highlight: highlight == Some(index),
                loss,
            }
        })
        .collect();
    Some(MoveList {
        title: String::from(i18n::t(lang, " 完整棋谱 ", " Move list ")),
        items,
    })
}

/// 把剩余时间占比换算为 [`GaugeView`] 的合法比例。
#[must_use]
pub fn fill_ratio(left: f64, total: f64) -> f64 {
    if total <= 0.0 {
        0.0
    } else {
        (left / total).clamp(0.0, 1.0)
    }
}

/// 帮助浮层的唯一数据源；界面与文档共用，避免按键说明漂移。
#[must_use]
pub fn help_lines(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Zh => &[
            "方向键  移动光标",
            "鼠标    点击移动光标，再点同点落子",
            "Enter   落子 / 确认",
            "p       停一手（Enter 确认 / Esc 取消）",
            "r       认输（Enter 确认 / Esc 取消）；终局后 r 复盘",
            "s       保存 SGF（Enter 确认）",
            "c       切换坐标",
            "m / #   切换手数",
            "空格    暂停/继续（冻结时钟）",
            "h       提示（本地）",
            "1/2/3   直接落提示面板对应候选（本地）",
            "u       悔棋（本地）",
            "n       再来一局（终局后，Enter 确认）",
            "?       帮助",
            "q       退出",
            "复盘: ←/→ 前后  g 首手  G 末手  b 最大失误",
            "复盘: [ ] 切换分支  ↑/↓ 光标  Shift+←/→ 光标横向  Enter 下变化  o 归属",
            "复盘: Del/Backspace 删除当前手及后续  u 撤销删除",
            "复盘: e 教练  p 错题重练（Enter 重下  Esc 退出）",
            "计分: 方向键移动  d 标记死子  Enter 确认  Esc 续弈",
            "CLI: local --continue 继续存档对局",
            "CLI: library list · profile · settings show",
        ],
        Language::En => &[
            "arrows  move cursor",
            "mouse   click to move cursor, click the same point again to play",
            "enter   play / confirm",
            "p       pass (enter yes, esc no)",
            "r       resign (enter yes, esc no); review after game over",
            "s       save sgf (enter yes)",
            "c       toggle coordinates",
            "m / #   toggle move numbers",
            "space   pause / resume (clock frozen)",
            "h       hint (local only)",
            "1/2/3   play hinted candidate (local only)",
            "u       undo (local only)",
            "n       new game (after game ends, enter yes)",
            "?       toggle help",
            "q       quit",
            "review: <-/-> step  g first  G last  b loss",
            "review: [ ] branch  up/down cursor  shift+<-/-> cursor  enter variation  o ownership",
            "review: del/backspace delete this move and later  u undo delete",
            "review: e coach  p practice (enter retry, esc exit)",
            "scoring: arrows move  d dead stone  enter agree  esc resume",
            "cli: local --continue   resume saved game",
            "cli: library list · profile · settings show",
        ],
    }
}

/// 状态栏的紧凑按键提示；与 [`help_lines`] 同源维护。
#[must_use]
pub fn key_hint(lang: Language) -> &'static str {
    match lang {
        Language::Zh => {
            "方向键移动 · Enter 落子 · 1/2/3 落候选 · p 停一手 · r 认输/复盘 · s 保存 · c 坐标 · m 手数 · 空格 暂停 · h 提示 · u 悔棋 · n 新局 · ? 帮助 · q 退出"
        }
        Language::En => {
            "arrows move · enter play · 1/2/3 hinted · p pass · r resign/review · s save · c coords · m numbers · space pause · h hint · u undo · n new · ? help · q quit"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plays(count: u8) -> Vec<Move> {
        (0..count)
            .map(|i| Move::Play(Point::new(i % 9, i / 9)))
            .collect()
    }

    #[test]
    fn sidebar_is_empty_without_history() {
        assert!(move_sidebar(&[], 9, None).is_none());
    }

    #[test]
    fn sidebar_keeps_latest_moves_and_highlights() {
        let history = plays(20);
        let sidebar = move_sidebar(&history, 9, Some(19)).expect("sidebar");
        assert_eq!(sidebar.items.len(), SIDEBAR_MAX_MOVES);
        assert_eq!(sidebar.items[0].text, "9. J9");
        assert!(sidebar.items[SIDEBAR_MAX_MOVES - 1].highlight);
        assert!(
            sidebar.items[..SIDEBAR_MAX_MOVES - 1]
                .iter()
                .all(|item| !item.highlight)
        );
    }

    #[test]
    fn move_list_covers_every_move_and_highlights_current() {
        let history = plays(20);
        let list = move_list_lang(Language::En, &history, 9, Some(19)).expect("move list");
        assert_eq!(list.items.len(), 20);
        assert_eq!(list.items[0].number, 1);
        assert_eq!(list.items[0].text, "1. A9");
        assert_eq!(list.items[19].text, "20. B7");
        assert!(list.items[19].highlight);
        assert!(list.items[..19].iter().all(|item| !item.highlight));
        assert!(move_list_lang(Language::En, &[], 9, None).is_none());
    }

    #[test]
    fn move_list_tags_losses_with_go_annotations() {
        let history = plays(3);
        let losses = [Some(0.01), Some(0.06), Some(0.12)];
        let list =
            move_list_lang_quality(Language::En, &history, 9, Some(1), &losses).expect("move list");
        assert_eq!(list.items[0].text, "1. A9");
        assert_eq!(list.items[1].text, "2. B9 ?");
        assert_eq!(list.items[2].text, "3. C9 ??");
        assert_eq!(list.items[0].loss, Some(0.01));
        assert_eq!(list.items[1].loss, Some(0.06));
        assert!(list.items[1].highlight);

        // 未分析的手不加后缀，也不显示损失。
        let list =
            move_list_lang_quality(Language::En, &history, 9, None, &[None]).expect("move list");
        assert_eq!(list.items[2].text, "3. C9");
        assert_eq!(list.items[2].loss, None);
        assert_eq!(list.items[0].loss, None);
    }

    #[test]
    fn labels_cover_pass_and_resign() {
        assert_eq!(move_label(Move::Pass, 9), "pass");
        assert_eq!(move_label(Move::Resign, 9), "resign");
        assert_eq!(move_label(Move::Play(Point::new(2, 2)), 9), "C7");
    }

    #[test]
    fn gauge_ratio_is_clamped() {
        assert_eq!(fill_ratio(5.0, 10.0), 0.5);
        assert_eq!(fill_ratio(20.0, 10.0), 1.0);
        assert_eq!(fill_ratio(1.0, 0.0), 0.0);
    }
}
