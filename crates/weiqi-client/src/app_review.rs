//! 复盘 / 打谱状态机：预计算每手后的局面，跳转 O(1)，并管理分析缓存。
//!
//! 每手保存一份局面快照（[`GameState::position_snapshot`]），只丢弃超级劫
//! 集合，因此 19 路 722 手整局的常驻内存仍在 4 MiB 预算内
//! （见 `tests/memory_budget.rs`）；换来前进 / 后退 / 跳到首末手的常数时间。
//! 分析结果按 `(节点, 预算)` 缓存，导航时取消过期请求（迟到的响应按请求 id
//! 丢弃）。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;

use weiqi_bot::BotCatalog;
use weiqi_core::{Color, GameConfig, GameMetadata, GameState, Move, Point, Ruleset};
use weiqi_engine::{Analysis, Budget};
use weiqi_sgf::{GameNode, GameTree, ImportError, Mark, sort_marks};

use crate::app_core::{
    AnalysisCandidate, AnalysisPanel, App, BoardMark, BoardView, CandidateView, Effect,
    EngineEvent, EngineKind, EnginePurpose, EngineRequest, EngineResponse, Event, Key, Language,
    PanelView, StatusBar, Theme, ViewModel, move_list_lang_quality, move_sidebar_lang,
};
use crate::coach::{CoachReport, ErrorKind, ISSUE_MIN_LOSS};
use crate::convert;
use crate::i18n;
use crate::library::HUMAN_PLAYER_NAME;

/// 分析缓存节点上限。
pub const ANALYSIS_CACHE_LIMIT: usize = 64;
/// 复盘分析使用的默认预算；也是缓存键的一部分。
pub const ANALYSIS_BUDGET: Budget = Budget {
    visits: 0,
    time_ms: 3_000,
    threads: 1,
};
/// 整局后台扫描使用的低预算：只为定位关键手，不用于最终展示。
/// 该预算会作为 `maxTime` 传给 KataGo，200 手约 20 秒后台完成。
pub const SCAN_BUDGET: Budget = Budget {
    visits: 0,
    time_ms: 100,
    threads: 1,
};
/// 后台扫描每批提交的节点数；块内约 1 秒，导航在块之间抢占。
pub const SCAN_CHUNK: usize = 10;

/// 复盘侧栏的同位置变化条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingBranch {
    /// 在父节点 `children` 中的序号。
    pub index: usize,
    /// 是否就是当前所在分支。
    pub current: bool,
    /// 分支第一手的坐标（`Q16`）或 `pass` / `resign`。
    pub label: String,
    /// 该分支节点上的注释，用于区分研究线。
    pub comment: Option<String>,
}

/// 一条缓存的分析结果。
struct CacheEntry {
    node: usize,
    budget: Budget,
    analysis: Analysis,
}

/// 全盘深度分析进度：从前往后逐节点按当前预算重算，可随时停止。
#[derive(Debug)]
struct DeepScan {
    /// 下一个待分析节点。
    cursor: usize,
    /// 需要重算的节点总数（已在当前预算缓存中的节点不计）。
    total: usize,
    /// 已经完成并写入缓存的节点数。
    done: usize,
}

/// 曲线上的一个采样点。
#[derive(Debug, Clone, Copy, PartialEq)]
struct CurveSample {
    /// 黑方视角胜率；启发分析不提供胜率，为 `None`。
    winrate: Option<f32>,
    /// 黑方视角目差（引擎）或启发分（纯 Rust）。
    score: f32,
    /// 是否来自纯 Rust 启发分析。
    heuristic: bool,
}

/// 是否为纯 Rust 启发分析：有候选但全部 `visits == 0`。
///
/// 这类结果把启发分写在 `score_lead`、胜率固定 0.5；按胜率/目差展示会
/// 得到“黑胜率 50.0% / 黑目差 +17.0”这种自相矛盾的读数。
fn is_heuristic_analysis(analysis: &Analysis) -> bool {
    !analysis.candidates.is_empty()
        && analysis
            .candidates
            .iter()
            .all(|candidate| candidate.visits == 0)
}

/// 错题重练状态：记录被重练的那一手及其原始损失。
struct PracticeState {
    /// 被重练的手数（1 起）。
    issue_node: usize,
    /// 原始损失（正数）。
    original_loss: f32,
    /// 重练前节点的行棋方胜率，用于判断是否改对。
    before_winrate: Option<f32>,
    /// 错误类型，仅用于面板展示。
    kind: ErrorKind,
    /// 已经按下 Enter 重下，等待新分析回填。
    attempt_pending: bool,
    /// 重练这一手的最新损失；`None` 表示还没试过。
    attempt_loss: Option<f32>,
}

/// 最近一次删除的节点及其原位置；用于一次撤销。
struct DeletedNode {
    /// 父节点的子节点下标路径；`None` 表示被删的是根节点（第一手）。
    parent_path: Option<Vec<usize>>,
    /// 被删节点在父节点中的下标；根节点为 0。
    child_index: usize,
    /// 被删节点（含全部子分支与注释）。
    node: GameNode,
    /// 删除前的线路。
    path: Vec<usize>,
    /// 删除前的光标手数。
    cursor: usize,
}

/// 复盘标记工具：选中后棋盘左键切换该点的标记，右键清除。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkTool {
    Triangle,
    Square,
    Circle,
    Cross,
    Label,
}

impl MarkTool {
    /// 该工具对应的 SGF 标记是否与给定标记同型。
    fn matches(self, mark: &Mark) -> bool {
        matches!(
            (mark, self),
            (Mark::Triangle(_), MarkTool::Triangle)
                | (Mark::Square(_), MarkTool::Square)
                | (Mark::Circle(_), MarkTool::Circle)
                | (Mark::Cross(_), MarkTool::Cross)
                | (Mark::Label { .. }, MarkTool::Label)
        )
    }
}

/// 教练报告中的一条问题手，供 GUI 渲染为可点击行。
#[derive(Debug, Clone, PartialEq)]
pub struct CoachIssueRow {
    pub node: usize,
    pub loss: f32,
    pub kind: ErrorKind,
    pub explanation: String,
}

/// 复盘应用：持有整局分支树、当前线路的走子/局面快照与分析缓存。
pub struct ReviewApp {
    config: GameConfig,
    /// 完整分支树；`path` 指向当前线路。
    tree: GameTree,
    /// 当前线路的子节点下标序列（根为起点）。
    path: Vec<usize>,
    /// 当前线路的走子（由 `tree` + `path` 推导）。
    moves: Vec<Move>,
    /// `snapshots[i]` 为走了前 `i` 手之后的局面，`snapshots[0]` 为初始局面。
    snapshots: Vec<GameState>,
    /// SGF 元数据（日期、结果、双方）。
    metadata: GameMetadata,
    index: usize,
    /// 复盘光标；用于在当前位置落一手变化。
    cursor: Point,
    /// 当前标记工具；`None` 时棋盘左键只移动光标。
    mark_tool: Option<MarkTool>,
    /// 文字标签内容，最多 4 个字符。
    label_text: String,
    /// 是否在棋盘四周显示坐标。
    coordinates: bool,
    /// 是否在棋子上显示手数。
    show_move_numbers: bool,
    /// 是否显示引擎归属热图。
    show_ownership: bool,
    /// 分析读数视角：黑方或白方。默认黑方。
    perspective: Color,
    /// 最近一次操作反馈（非法变化、保存结果等）。
    notice: Option<String>,
    /// 保存路径；未配置时 `s` 只提示而不写盘。
    save_path: Option<PathBuf>,
    show_help: bool,
    analysis_enabled: bool,
    /// 当前交互分析预算；设置页可在快/标准/深之间切换。
    analysis_budget: Budget,
    analysis_cache: VecDeque<CacheEntry>,
    /// 每个节点最近一次分析得到的曲线采样。
    ///
    /// 独立于 64 条详细分析缓存：长局中缓存会淘汰旧节点，但曲线仍能覆盖
    /// 全部已分析节点；启发采样与引擎采样分开累计，界面按当前分析类型取用，
    /// 不会把固定 50% 的启发“胜率”画成真实胜率曲线。
    curve_history: Vec<Option<CurveSample>>,
    /// `losses[i]` 为第 `i` 手让行棋方损失的胜率（正数表示亏损）。
    losses: Vec<Option<f32>>,
    /// 尚未完成的交互请求 `(请求 id, 节点下标)`。
    pending: Option<(u64, usize)>,
    /// 在途的后台扫描请求 `(请求 id, 对应节点列表)`。
    scan_pending: Option<(u64, Vec<usize>)>,
    /// 下一个待扫描节点；超过末手表示扫描完成。
    scan_cursor: usize,
    /// 全盘扫描是否已完成。
    scan_done: bool,
    /// 全盘深度分析进度；`None` 表示未在深度分析。
    deep_scan: Option<DeepScan>,
    /// 在途的深度分析请求 `(请求 id, 节点下标)`。
    deep_pending: Option<(u64, usize)>,
    next_request: u64,
    /// 界面语言。
    lang: Language,
    /// 配色主题。
    theme: Theme,
    /// 是否显示教练面板。
    coach_visible: bool,
    /// 缓存的教练报告与对应的分析代数。
    coach_cache: RefCell<Option<(u64, CoachReport)>>,
    /// 分析结果每变化一次递增，用于失效教练缓存。
    coach_generation: u64,
    /// 当前错题重练状态。
    practice: Option<PracticeState>,
    /// 本次复盘累计的重练尝试与改对（损失回到 2% 失误线内）次数。
    practice_attempts: u64,
    practice_corrections: u64,
    /// 是否已把报告交给 `main`，避免重复统计。
    report_taken: bool,
    /// 最近一次删除的节点；只保留一层，供 `U` 撤销。
    deleted: Option<DeletedNode>,
}

impl ReviewApp {
    /// 从 SGF 文本载入一局，并逐手预计算当前线路的局面快照。
    ///
    /// 外部 SGF 通过 [`weiqi_sgf`] 导入：支持日本规则、让子、摆子、`PL`
    /// 与分支/注释；初始线路为主线（每个节点的第一个子节点）。
    ///
    /// # Errors
    ///
    /// SGF 语法错误或不支持的特性由 [`weiqi_sgf::parse_with_metadata`] 返回；
    /// 若主线中出现 `Resign` 或某手非法，则返回 [`ImportError::BadMove`]。
    pub fn load(text: &str) -> Result<Self, ImportError> {
        let (game, metadata) = weiqi_sgf::parse_with_metadata(text)?;
        let tree = weiqi_sgf::parse_tree(text)?;
        let mut path = Vec::new();
        let mut node = &tree.root;
        while let Some(first) = node.children.first() {
            path.push(0);
            node = first;
        }
        let (moves, snapshots) = build_line(&game.config, &tree, &path)?;
        let move_count = moves.len();
        let size = game.config.size;
        Ok(Self {
            config: game.config,
            tree,
            path,
            moves,
            snapshots,
            metadata,
            index: 0,
            cursor: Point::new(size / 2, size / 2),
            mark_tool: None,
            label_text: String::from("A"),
            coordinates: true,
            show_move_numbers: false,
            show_ownership: false,
            perspective: Color::Black,
            notice: None,
            save_path: None,
            show_help: false,
            analysis_enabled: false,
            analysis_budget: ANALYSIS_BUDGET,
            analysis_cache: VecDeque::new(),
            curve_history: vec![None; move_count + 1],
            losses: vec![None; move_count + 1],
            pending: None,
            scan_pending: None,
            scan_cursor: 0,
            scan_done: false,
            deep_scan: None,
            deep_pending: None,
            next_request: 0,
            lang: Language::default(),
            theme: Theme::default(),
            coach_visible: false,
            coach_cache: RefCell::new(None),
            coach_generation: 0,
            practice: None,
            practice_attempts: 0,
            practice_corrections: 0,
            report_taken: false,
            deleted: None,
        })
    }

    /// 设置保存路径；未设置时按 `s` 只提示。
    pub fn set_save_path(&mut self, path: Option<PathBuf>) {
        self.save_path = path;
    }

    /// 保存路径。
    #[must_use]
    pub fn save_path(&self) -> Option<&std::path::Path> {
        self.save_path.as_deref()
    }

    /// 当前线路的节点列表：根节点加 `path` 选中的每个子节点。
    fn nodes_on_line(&self) -> Vec<&GameNode> {
        nodes_for(&self.tree, &self.path)
    }

    /// 当前节点自带的 SGF 标记（`TR` / `SQ` / `CR` / `MA` / `LB`）。
    ///
    /// 标记只属于声明它的节点，不向后继承；翻到下一手即隐藏上一手的标记。
    #[must_use]
    pub fn current_marks(&self) -> &[weiqi_sgf::Mark] {
        let depth = self.depth_at_index(self.index);
        self.nodes_on_line()
            .get(depth)
            .map_or(&[], |node| node.marks.as_slice())
    }

    /// 当前光标对应的局面（`index` 手之后）所在节点深度。
    fn depth_at_index(&self, index: usize) -> usize {
        let nodes = self.nodes_on_line();
        if index == 0 {
            return 0;
        }
        let mut moves = 0;
        for (depth, node) in nodes.iter().enumerate() {
            if node.mv.is_some() {
                moves += 1;
                if moves == index {
                    return depth;
                }
            }
        }
        nodes.len().saturating_sub(1)
    }

    /// 当前分支的兄弟序号与数量，例如 `branch 2/3`。
    #[must_use]
    pub fn branch_indicator(&self) -> Option<String> {
        let depth = self.depth_at_index(self.index);
        if depth == 0 {
            return None;
        }
        let parent = self.nodes_on_line().get(depth - 1).copied()?;
        let count = parent.children.len();
        if count <= 1 {
            return None;
        }
        let current = *self.path.get(depth - 1)?;
        Some(match self.lang {
            Language::Zh => format!("分支 {}/{}", current + 1, count),
            Language::En => format!("branch {}/{}", current + 1, count),
        })
    }

    /// 当前节点的兄弟分支摘要，供复盘侧栏直接跳转。
    ///
    /// 只在同一位置存在多条变化时返回；`current` 标记当前所在分支。
    #[must_use]
    pub fn sibling_branches(&self) -> Vec<SiblingBranch> {
        let depth = self.depth_at_index(self.index);
        if depth == 0 {
            return Vec::new();
        }
        let Some(parent) = self.nodes_on_line().get(depth - 1).copied() else {
            return Vec::new();
        };
        if parent.children.len() <= 1 {
            return Vec::new();
        }
        let current = self.path.get(depth - 1).copied().unwrap_or_default();
        parent
            .children
            .iter()
            .enumerate()
            .map(|(index, node)| SiblingBranch {
                index,
                current: index == current,
                label: match node.mv {
                    Some(Move::Play(point)) => convert::point_label(point, self.config.size),
                    Some(Move::Pass) => i18n::t(self.lang, "停一手", "pass").to_owned(),
                    Some(Move::Resign) => i18n::t(self.lang, "认输", "resign").to_owned(),
                    None => String::from("…"),
                },
                comment: node.comment.clone(),
            })
            .collect()
    }

    /// 切到指定序号的兄弟分支；越界或已在当前分支时返回 `false`。
    pub fn goto_sibling(&mut self, index: usize) -> bool {
        let depth = self.depth_at_index(self.index);
        if depth == 0 {
            return false;
        }
        let parent_path = &self.path[..depth - 1];
        let Some(parent) = nodes_for(&self.tree, parent_path).last().copied() else {
            return false;
        };
        if index >= parent.children.len() || self.path[depth - 1] == index {
            return false;
        }
        self.switch_to_sibling(index)
    }

    /// 当前线路是否已是棋谱主线（从根到当前节点全部走第一个子节点）。
    #[must_use]
    pub fn is_main_line(&self) -> bool {
        self.path.iter().all(|&child| child == 0)
    }

    /// 把当前线路在最早的分叉点提升为主线；当前局面与分析缓存保持不变。
    ///
    /// 只调整兄弟顺序、不移动节点，所以手数、快照、曲线与缓存键都仍然有效；
    /// 保存时当前变化会成为 SGF 的主线。返回是否真的调整了顺序。
    pub fn promote_current_line(&mut self) -> bool {
        let Some(position) = self.path.iter().position(|&child| child != 0) else {
            return false;
        };
        let child_index = self.path[position];
        let parent_path: Vec<usize> = self.path[..position].to_vec();
        {
            let parent = node_mut(&mut self.tree.root, &parent_path);
            if child_index >= parent.children.len() {
                return false;
            }
            let promoted = parent.children.remove(child_index);
            parent.children.insert(0, promoted);
        }
        self.path[position] = 0;
        self.notice = Some(String::from(match self.lang {
            Language::Zh => "已将当前变化设为主线",
            Language::En => "current variation is now the main line",
        }));
        true
    }

    /// 当前标记工具；`None` 表示正常导航。
    #[must_use]
    pub fn mark_tool(&self) -> Option<MarkTool> {
        self.mark_tool
    }

    /// 切换标记工具；传 `None` 退出标记模式。
    pub fn set_mark_tool(&mut self, tool: Option<MarkTool>) {
        self.mark_tool = tool;
    }

    /// 文字标签内容。
    #[must_use]
    pub fn label_text(&self) -> &str {
        &self.label_text
    }

    /// 更新文字标签；SGF 标签通常只有一个字，这里最多保留 4 个字符。
    pub fn set_label_text(&mut self, text: &str) {
        self.label_text = text.chars().take(4).collect();
    }

    /// 在当前节点切换标记：同型再点删除，异型替换；文字标签取 `label_text`。
    pub fn toggle_mark(&mut self, point: Point) -> bool {
        let Some(tool) = self.mark_tool else {
            return false;
        };
        if point.x >= self.config.size || point.y >= self.config.size {
            return false;
        }
        let label = self.label_text.trim();
        if tool == MarkTool::Label && label.is_empty() {
            self.notice = Some(String::from(match self.lang {
                Language::Zh => "请先输入标签文字",
                Language::En => "enter a label first",
            }));
            return false;
        }
        let depth = self.depth_at_index(self.index);
        let node_path: Vec<usize> = self.path[..depth.min(self.path.len())].to_vec();
        let node = node_mut(&mut self.tree.root, &node_path);
        let existing = node.marks.iter().position(|mark| mark.point() == point);
        let removing = existing.is_some_and(|slot| tool.matches(&node.marks[slot]));
        if let Some(slot) = existing {
            node.marks.remove(slot);
        }
        if !removing {
            node.marks.push(match tool {
                MarkTool::Triangle => Mark::Triangle(point),
                MarkTool::Square => Mark::Square(point),
                MarkTool::Circle => Mark::Circle(point),
                MarkTool::Cross => Mark::Cross(point),
                MarkTool::Label => Mark::Label {
                    point,
                    text: label.to_owned(),
                },
            });
            sort_marks(&mut node.marks);
        }
        true
    }

    /// 清除当前节点在某点的标记；返回是否有改动。
    pub fn clear_mark(&mut self, point: Point) -> bool {
        let depth = self.depth_at_index(self.index);
        let node_path: Vec<usize> = self.path[..depth.min(self.path.len())].to_vec();
        let node = node_mut(&mut self.tree.root, &node_path);
        let before = node.marks.len();
        node.marks.retain(|mark| mark.point() != point);
        node.marks.len() != before
    }

    /// 当前节点的注释。
    #[must_use]
    pub fn current_comment(&self) -> Option<&str> {
        let depth = self.depth_at_index(self.index);
        self.nodes_on_line()
            .get(depth)
            .and_then(|node| node.comment.as_deref())
    }

    /// 更新当前节点的注释；空白注释会清空该节点。
    pub fn set_current_comment(&mut self, text: &str) {
        let depth = self.depth_at_index(self.index);
        let node_path = self.path[..depth.min(self.path.len())].to_vec();
        let normalized = text.replace("\r\n", "\n");
        let trimmed = normalized.trim_end();
        let node = node_mut(&mut self.tree.root, &node_path);
        node.comment = if trimmed.trim().is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }

    /// 最近一次操作反馈。
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// 切换兄弟分支；`delta` 为 -1 / +1，循环到另一端。
    fn switch_sibling(&mut self, delta: isize) -> bool {
        let depth = self.depth_at_index(self.index);
        if depth == 0 {
            return false;
        }
        let parent_path = self.path[..depth - 1].to_vec();
        let Some(parent) = nodes_for(&self.tree, &parent_path).last().copied() else {
            return false;
        };
        let count = parent.children.len();
        if count <= 1 {
            return false;
        }
        let current = self.path[depth - 1];
        let next = if delta < 0 {
            if current == 0 { count - 1 } else { current - 1 }
        } else {
            (current + 1) % count
        };
        self.switch_to_sibling(next)
    }

    /// 切换到父节点的第 `next` 个孩子，并尽量沿第一子节点补全到原深度。
    fn switch_to_sibling(&mut self, next: usize) -> bool {
        let depth = self.depth_at_index(self.index);
        if depth == 0 {
            return false;
        }
        let parent_path = self.path[..depth - 1].to_vec();
        let original_len = self.path.len();
        let old_path = std::mem::take(&mut self.path);
        let mut new_path = parent_path;
        new_path.push(next);
        // 尽量保持原线路深度：沿第一个子节点补全。
        while new_path.len() < original_len {
            let node = nodes_for(&self.tree, &new_path);
            let Some(last) = node.last().copied() else {
                break;
            };
            if last.children.is_empty() {
                break;
            }
            new_path.push(0);
        }
        self.path = new_path;
        if self.rebuild_line().is_err() {
            self.path = old_path;
            let _ = self.rebuild_line();
            return false;
        }
        self.reset_analysis();
        if self.index > self.moves.len() {
            self.index = self.moves.len();
        }
        self.notice = None;
        self.leave_practice();
        true
    }

    /// 从当前节点尝试在光标处落一手变化；非法时保持局面不变。
    pub fn play_variation(&mut self, point: Point) -> Result<(), String> {
        if point.x >= self.config.size || point.y >= self.config.size {
            let message = String::from(i18n::t(
                self.lang,
                "变化点超出棋盘",
                "variation is outside the board",
            ));
            self.notice = Some(message.clone());
            return Err(message);
        }
        let mut state = self.snapshots[self.index].clone();
        let mv = Move::Play(point);
        if let Err(err) = state.play(mv) {
            let message = match self.lang {
                Language::Zh => {
                    format!("非法变化：{}", i18n::rule_violation(self.lang, &err))
                }
                Language::En => format!("illegal variation: {err}"),
            };
            self.notice = Some(message.clone());
            return Err(message);
        }
        let depth = self.depth_at_index(self.index);
        let node_path = self.path[..depth].to_vec();
        let child_index = {
            let node = nodes_for(&self.tree, &node_path)
                .last()
                .copied()
                .ok_or_else(|| {
                    String::from(i18n::t(self.lang, "缺少当前节点", "missing current node"))
                })?;
            match node.children.iter().position(|child| child.mv == Some(mv)) {
                Some(index) => index,
                None => {
                    let node = node_mut(&mut self.tree.root, &node_path);
                    node.children.push(GameNode {
                        mv: Some(mv),
                        marks: Vec::new(),
                        comment: None,
                        children: Vec::new(),
                    });
                    node.children.len() - 1
                }
            }
        };
        let mut new_path = node_path;
        new_path.push(child_index);
        self.path = new_path;
        if let Err(err) = self.rebuild_line() {
            let message = match self.lang {
                Language::Zh => format!("重建线路失败：{err}"),
                Language::En => format!("failed to rebuild line: {err}"),
            };
            self.notice = Some(message.clone());
            return Err(message);
        }
        self.reset_analysis();
        self.index = self.moves.len();
        self.notice = None;
        Ok(())
    }

    /// 当前手是否可以删除；初始局面不可删。
    #[must_use]
    pub fn can_delete(&self) -> bool {
        self.index > 0 && (self.depth_at_index(self.index) > 0 || self.tree.root.mv.is_some())
    }

    /// 是否有可撤销的删除。
    #[must_use]
    pub fn can_undo_delete(&self) -> bool {
        self.deleted.is_some()
    }

    /// 删除当前手及其全部后续变化；线路回到父节点。
    ///
    /// 只保留最近一次删除供 [`Self::undo_delete`] 撤销；删除第二个节点会
    /// 覆盖上一次的撤销记录。返回是否真的删除了节点。
    pub fn delete_current_node(&mut self) -> bool {
        let depth = self.depth_at_index(self.index);
        let old_path = std::mem::take(&mut self.path);
        let old_cursor = self.index;
        let (deleted, move_number) = if depth > 0 {
            let parent_path = old_path[..depth - 1].to_vec();
            let child_index = old_path[depth - 1];
            let removed = {
                let parent = node_mut(&mut self.tree.root, &parent_path);
                if child_index >= parent.children.len() {
                    self.path = old_path;
                    return false;
                }
                parent.children.remove(child_index)
            };
            self.path = parent_path.clone();
            (
                DeletedNode {
                    parent_path: Some(parent_path),
                    child_index,
                    node: removed,
                    path: old_path.clone(),
                    cursor: old_cursor,
                },
                depth,
            )
        } else if old_cursor > 0 && self.tree.root.mv.is_some() {
            // 根节点本身就是第一手：删除它等于清空整条线路。
            let node = std::mem::replace(
                &mut self.tree.root,
                GameNode {
                    mv: None,
                    marks: Vec::new(),
                    comment: None,
                    children: Vec::new(),
                },
            );
            (
                DeletedNode {
                    parent_path: None,
                    child_index: 0,
                    node,
                    path: old_path.clone(),
                    cursor: old_cursor,
                },
                1,
            )
        } else {
            self.path = old_path;
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "初始局面没有可删除的手",
                "nothing to delete at the start position",
            )));
            return false;
        };
        self.deleted = Some(deleted);
        if let Err(err) = self.rebuild_line() {
            if let Some(deleted) = self.deleted.take() {
                self.reinsert_deleted(deleted);
            }
            self.path = old_path;
            self.index = old_cursor;
            let _ = self.rebuild_line();
            self.notice = Some(match self.lang {
                Language::Zh => format!("删除失败：{err}"),
                Language::En => format!("failed to delete: {err}"),
            });
            return false;
        }
        self.index = self.moves.len();
        self.reset_analysis();
        self.notice = Some(match self.lang {
            Language::Zh => format!("已删除第 {move_number} 手及其后续变化，按 U 撤销"),
            Language::En => {
                format!("deleted move {move_number} and its later variations, press U to undo")
            }
        });
        true
    }

    /// 把被删节点插回原位；父路径失效时退回根节点。
    fn reinsert_deleted(&mut self, deleted: DeletedNode) {
        if let Some(parent_path) = &deleted.parent_path {
            let parent = node_mut(&mut self.tree.root, parent_path);
            let insert = deleted.child_index.min(parent.children.len());
            parent.children.insert(insert, deleted.node);
        } else {
            self.tree.root = deleted.node;
        }
    }

    /// 撤销最近一次删除：把节点连同注释与子分支插回原位置。
    pub fn undo_delete(&mut self) -> bool {
        let Some(deleted) = self.deleted.take() else {
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "没有可撤销的删除",
                "nothing to undo",
            )));
            return false;
        };
        // 删除后可能又删过其它节点，父路径可能已失效；失效时丢弃撤销记录。
        let valid = match &deleted.parent_path {
            None => self.tree.root.mv.is_none(),
            Some(parent_path) => {
                let mut current = &self.tree.root;
                let mut exists = true;
                for &index in parent_path {
                    match current.children.get(index) {
                        Some(next) => current = next,
                        None => {
                            exists = false;
                            break;
                        }
                    }
                }
                exists
            }
        };
        if !valid {
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "删除记录已失效",
                "the deleted variation is no longer available",
            )));
            return false;
        }
        let (cursor, path) = (deleted.cursor, deleted.path.clone());
        self.reinsert_deleted(deleted);
        self.path = path;
        if let Err(err) = self.rebuild_line() {
            self.notice = Some(match self.lang {
                Language::Zh => format!("撤销失败：{err}"),
                Language::En => format!("failed to undo: {err}"),
            });
            return false;
        }
        self.index = cursor.min(self.moves.len());
        self.reset_analysis();
        self.notice = Some(String::from(i18n::t(
            self.lang,
            "已恢复被删除的变化",
            "restored the deleted variation",
        )));
        true
    }

    /// 按 `tree` + `path` 重建走子与快照。
    fn rebuild_line(&mut self) -> Result<(), ImportError> {
        let (moves, snapshots) = build_line(&self.config, &self.tree, &self.path)?;
        self.moves = moves;
        self.snapshots = snapshots;
        if self.index > self.moves.len() {
            self.index = self.moves.len();
        }
        self.losses = vec![None; self.moves.len() + 1];
        Ok(())
    }

    /// 线路或分支变化后丢弃按节点下标缓存的分析结果。
    fn reset_analysis(&mut self) {
        self.analysis_cache.clear();
        self.curve_history = vec![None; self.moves.len() + 1];
        self.losses = vec![None; self.moves.len() + 1];
        self.pending = None;
        self.scan_pending = None;
        self.scan_cursor = 0;
        self.scan_done = false;
        self.coach_generation = self.coach_generation.wrapping_add(1);
    }

    /// 移动复盘光标；越界时钳制。
    fn move_cursor(&mut self, dx: i16, dy: i16) {
        let max = i16::from(self.config.size.saturating_sub(1));
        let x = (i16::from(self.cursor.x) + dx).clamp(0, max);
        let y = (i16::from(self.cursor.y) + dy).clamp(0, max);
        self.cursor = Point::new(x as u8, y as u8);
    }

    /// 切换归属热图。
    pub fn toggle_ownership(&mut self) {
        self.show_ownership = !self.show_ownership;
    }

    /// 是否显示归属热图。
    #[must_use]
    pub fn show_ownership(&self) -> bool {
        self.show_ownership
    }

    /// 当前分析视角（黑方或白方）。
    #[must_use]
    pub fn perspective(&self) -> Color {
        self.perspective
    }

    /// 设置分析视角。
    pub fn set_perspective(&mut self, color: Color) {
        self.perspective = color;
    }

    /// 切换分析视角：黑 ↔ 白。
    pub fn toggle_perspective(&mut self) {
        self.perspective = match self.perspective {
            Color::Black => Color::White,
            Color::White => Color::Black,
        };
    }

    /// 是否在棋子上显示手数。
    #[must_use]
    pub fn show_move_numbers(&self) -> bool {
        self.show_move_numbers
    }

    /// 复盘光标。
    #[must_use]
    pub fn cursor(&self) -> Point {
        self.cursor
    }

    /// 把复盘光标移到指定交叉点；越界时钳制。
    pub fn set_cursor(&mut self, point: Point) {
        let max = self.config.size.saturating_sub(1);
        self.cursor = Point::new(point.x.min(max), point.y.min(max));
    }

    /// 当前分支树（只读）。
    #[must_use]
    pub fn tree(&self) -> &GameTree {
        &self.tree
    }

    /// 设置界面语言。
    pub fn set_language(&mut self, lang: Language) {
        if self.lang != lang {
            self.lang = lang;
            self.coach_cache.borrow_mut().take();
        }
    }

    /// 设置配色主题。
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// 启用分析：`main` 配置了可用引擎时调用；未启用时界面显示导航模式。
    pub fn enable_analysis(&mut self) {
        self.analysis_enabled = true;
    }

    /// 当前交互分析预算。
    #[must_use]
    pub fn analysis_budget(&self) -> Budget {
        self.analysis_budget
    }

    /// 设置交互分析预算；进行中的请求作废，按新强度重新分析当前节点。
    ///
    /// 缓存键包含预算，旧强度的结果不会被误读；迟到的旧请求按 id 丢弃。
    pub fn set_analysis_budget(&mut self, budget: Budget) {
        if self.analysis_budget == budget {
            return;
        }
        self.analysis_budget = budget;
        self.pending = None;
        // 旧预算的深度分析结果不能写进新预算的缓存键。
        self.cancel_deep_scan();
    }

    /// 是否可以在当前预算下继续深扫：分析已启用，且还有节点只有浅层结果。
    #[must_use]
    pub fn can_deep_scan(&self) -> bool {
        // 每帧都会调用：找到第一个浅层节点即可返回，避免整局扫描。
        self.analysis_enabled
            && self.deep_scan.is_none()
            && (0..=self.moves.len())
                .any(|node| self.cached_with(node, self.analysis_budget).is_none())
    }

    /// 深度分析进度 `(已完成, 总数)`；未在深扫时返回 `None`。
    #[must_use]
    pub fn deep_scan_progress(&self) -> Option<(usize, usize)> {
        self.deep_scan.as_ref().map(|scan| (scan.done, scan.total))
    }

    /// 按当前分析预算从第一手起重扫整局；完成或停止后浅层结果仍保留。
    pub fn start_deep_scan(&mut self) {
        if !self.can_deep_scan() {
            return;
        }
        let total = self.missing_deep_nodes();
        self.deep_scan = Some(DeepScan {
            cursor: 0,
            total,
            done: 0,
        });
        // 深扫优先于交互与浅扫；清掉在途请求，结果按 id 丢弃。
        self.pending = None;
        self.scan_pending = None;
    }

    /// 停止深扫；已写入的结果保留，重新点击会跳过这些节点。
    pub fn cancel_deep_scan(&mut self) {
        self.deep_scan = None;
        self.deep_pending = None;
    }

    /// 缺少当前预算完整分析的节点数。
    fn missing_deep_nodes(&self) -> usize {
        (0..=self.moves.len())
            .filter(|node| self.cached_with(*node, self.analysis_budget).is_none())
            .count()
    }

    /// 分析是否启用。
    #[must_use]
    pub fn analysis_enabled(&self) -> bool {
        self.analysis_enabled
    }

    /// 前进一手；已在末手时保持不变。
    pub fn step_forward(&mut self) {
        if self.index < self.moves.len() {
            self.leave_practice();
            self.index += 1;
        }
    }

    /// 后退一手；已在初始局面时保持不变。
    pub fn step_back(&mut self) {
        if self.index > 0 {
            self.leave_practice();
            self.index -= 1;
        }
    }

    /// 跳到初始局面。
    pub fn to_start(&mut self) {
        if self.index != 0 {
            self.leave_practice();
        }
        self.index = 0;
    }

    /// 跳到末手。
    pub fn to_end(&mut self) {
        if self.index != self.moves.len() {
            self.leave_practice();
        }
        self.index = self.moves.len();
    }

    /// 跳到指定手数；越界时钳制。返回位置是否发生变化。
    pub fn goto(&mut self, index: usize) -> bool {
        let target = index.min(self.moves.len());
        if target == self.index {
            return false;
        }
        self.leave_practice();
        self.index = target;
        true
    }

    /// 重练只绑定在原失误手；一旦切到别的局面就结束，避免「少亏 / 已改对」
    /// 的结果挂到无关局面上。
    fn leave_practice(&mut self) {
        if self.practice.take().is_some() {
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "已退出重练：局面已切换",
                "practice ended: position changed",
            )));
        }
    }

    /// 当前局面对应的手数（走了前多少手）。
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }

    /// 总手数。
    #[must_use]
    pub fn total(&self) -> usize {
        self.moves.len()
    }

    /// 整局走子序列，供侧栏展示历史。
    #[must_use]
    pub fn moves(&self) -> &[Move] {
        &self.moves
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

    /// 设置是否显示棋盘坐标。
    pub fn set_coordinates(&mut self, coordinates: bool) {
        self.coordinates = coordinates;
    }

    /// 是否显示棋盘坐标。
    #[must_use]
    pub fn coordinates(&self) -> bool {
        self.coordinates
    }

    /// 当前局面快照。
    #[must_use]
    pub fn current_state(&self) -> &GameState {
        &self.snapshots[self.index]
    }

    /// 刚刚落下的那一手；初始局面为 `None`。
    #[must_use]
    pub fn current_move(&self) -> Option<Move> {
        self.index.checked_sub(1).map(|i| self.moves[i])
    }

    /// 对局配置。
    #[must_use]
    pub fn config(&self) -> &GameConfig {
        &self.config
    }

    /// SGF 元数据（日期、结果、双方名称）。
    #[must_use]
    pub fn metadata(&self) -> &GameMetadata {
        &self.metadata
    }

    /// 替换对局元数据；下一次保存按新值写出 `PB` / `PW` / `DT` / `RE`。
    pub fn set_metadata(&mut self, metadata: GameMetadata) {
        self.metadata = metadata;
    }

    /// 当前贴目。
    #[must_use]
    pub fn komi(&self) -> f32 {
        self.tree.config.komi
    }

    /// 修改贴目：限定 0–100、按 0.5 取整，并同步状态栏、保存结果与当前局面。
    pub fn set_komi(&mut self, komi: f32) {
        if !komi.is_finite() {
            return;
        }
        let komi = ((komi * 2.0).round() / 2.0).clamp(0.0, 100.0);
        self.config.komi = komi;
        self.tree.config.komi = komi;
        // 快照里的 `GameState` 也读取自己的配置（「从这手续弈」与计分），
        // 只改 `config` / `tree.config` 会让续弈沿用旧贴目。
        for state in &mut self.snapshots {
            let ruleset = state.config().ruleset;
            state.set_scoring_config(komi, ruleset);
        }
    }

    /// 当前计分规则。
    #[must_use]
    pub fn ruleset(&self) -> Ruleset {
        self.tree.config.ruleset
    }

    /// 修改计分规则；保存写出 `RU`，并影响后续形势判断与续弈。
    pub fn set_ruleset(&mut self, ruleset: Ruleset) {
        self.config.ruleset = ruleset;
        self.tree.config.ruleset = ruleset;
        for state in &mut self.snapshots {
            let komi = state.config().komi;
            state.set_scoring_config(komi, ruleset);
        }
    }

    /// 是否处于初始局面。
    #[must_use]
    pub fn is_start(&self) -> bool {
        self.index == 0
    }

    /// 是否处于末手。
    #[must_use]
    pub fn is_end(&self) -> bool {
        self.index == self.moves.len()
    }

    /// 已缓存的分析节点数。
    #[must_use]
    pub fn cached_nodes(&self) -> usize {
        self.analysis_cache.len()
    }

    /// 状态栏：手数、行棋方、双方提子数、末手、贴目。
    #[must_use]
    pub fn status_line(&self) -> String {
        let state = self.current_state();
        let (black, white) = state.captures();
        let mut line = match self.lang {
            Language::Zh => format!(
                "第 {}/{} 手 | {}行棋 | 提子 黑 {} 白 {} | 末手 {} | 贴目 {:.1}",
                self.index,
                self.moves.len(),
                i18n::color(self.lang, state.to_move()),
                black,
                white,
                self.last_move_text(),
                self.config.komi
            ),
            Language::En => format!(
                "move {}/{} | {} to move | captures B {} W {} | last {} | komi {:.1}",
                self.index,
                self.moves.len(),
                convert::color_name(state.to_move()),
                black,
                white,
                self.last_move_text(),
                self.config.komi
            ),
        };
        if let Some(branch) = self.branch_indicator() {
            line.push_str(" | ");
            line.push_str(&branch);
        }
        if let Some(comment) = self.current_comment() {
            // 状态行是单行文本；注释的换行压成空格，完整内容由 GUI 注释卡片展示。
            let flat = comment.split_whitespace().collect::<Vec<_>>().join(" ");
            if !flat.is_empty() {
                line.push_str(" | ");
                line.push_str(&match self.lang {
                    Language::Zh => format!("注释 {flat}"),
                    Language::En => format!("comment {flat}"),
                });
            }
        }
        line
    }

    fn last_move_text(&self) -> String {
        match self.current_move() {
            None => String::from("--"),
            Some(mv @ (Move::Pass | Move::Resign)) => i18n::move_label(self.lang, mv, 0),
            Some(Move::Play(point)) => convert::point_label(point, self.config.size),
        }
    }

    /// 保存当前完整分支树；日期由 `main` 补齐。
    fn save_effect(&mut self) -> Vec<Effect> {
        let Some(path) = self.save_path.clone() else {
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "未配置保存路径",
                "no save path configured",
            )));
            return Vec::new();
        };
        vec![Effect::SaveSgfTree {
            path,
            tree: self.tree.clone(),
            metadata: self.metadata.clone(),
        }]
    }

    fn cached(&self, node: usize) -> Option<&Analysis> {
        self.cached_with(node, self.analysis_budget)
            .or_else(|| self.cached_with(node, SCAN_BUDGET))
    }

    fn cached_with(&self, node: usize, budget: Budget) -> Option<&Analysis> {
        self.analysis_cache
            .iter()
            .find(|entry| entry.node == node && entry.budget == budget)
            .map(|entry| &entry.analysis)
    }

    /// 写入一条交互分析结果（当前完整预算）；超过上限时淘汰最旧的条目。
    pub(crate) fn store_analysis(&mut self, node: usize, analysis: Analysis) {
        let budget = self.analysis_budget;
        self.store_with_budget(node, budget, analysis);
    }

    /// 写入一条后台扫描结果（低预算）。
    fn store_scan_analysis(&mut self, node: usize, analysis: Analysis) {
        self.store_with_budget(node, SCAN_BUDGET, analysis);
    }

    fn store_with_budget(&mut self, node: usize, budget: Budget, analysis: Analysis) {
        if self.cached_with(node, budget).is_some() {
            return;
        }
        let winrate = analysis.winrate;
        // 曲线历史独立于详细缓存：先按节点记录黑方视角的采样。启发分析
        // 的胜率固定 0.5，不写入 `winrate`，避免画出一条假的 50% 平线。
        let heuristic = is_heuristic_analysis(&analysis);
        if node < self.snapshots.len() {
            let sample = CurveSample {
                winrate: (!heuristic).then(|| self.black_winrate(node, analysis.winrate)),
                score: self.black_score(node, analysis.score_lead),
                heuristic,
            };
            if let Some(slot) = self.curve_history.get_mut(node) {
                *slot = Some(sample);
            }
        }
        if budget != SCAN_BUDGET {
            // 完整预算结果替换同一节点的扫描结果。
            self.analysis_cache
                .retain(|entry| !(entry.node == node && entry.budget == SCAN_BUDGET));
        }
        while self.analysis_cache.len() >= ANALYSIS_CACHE_LIMIT {
            self.analysis_cache.pop_front();
        }
        self.analysis_cache.push_back(CacheEntry {
            node,
            budget,
            analysis,
        });
        self.update_losses(node);
        self.update_losses(node.saturating_add(1));
        self.coach_generation = self.coach_generation.wrapping_add(1);
        self.check_practice(node, winrate);
    }

    /// 重新计算受 `node` 影响的两手损失（第 `node` 手与第 `node + 1` 手）。
    ///
    /// 只有相邻两个节点都来自真实引擎胜率时才计算损失；任一端是纯 Rust
    /// 启发分析（胜率固定 0.5）都会把损失清空，避免教练面板与战绩页出现
    /// “准确率 100%”这种没有依据的结论。
    fn update_losses(&mut self, node: usize) {
        if node == 0 || node >= self.losses.len() {
            return;
        }
        let loss = {
            let before = self.cached(node - 1);
            let after = self.cached(node);
            match (before, after) {
                (Some(before), Some(after))
                    if !is_heuristic_analysis(before) && !is_heuristic_analysis(after) =>
                {
                    Some(before.winrate + after.winrate - 1.0)
                }
                _ => None,
            }
        };
        self.losses[node] = loss;
    }

    /// 本局已算出的最大失误 `(手数, 损失胜率)`；只统计正损失。
    #[must_use]
    pub fn biggest_loss(&self) -> Option<(usize, f32)> {
        self.losses
            .iter()
            .enumerate()
            .filter_map(|(node, loss)| {
                (*loss)
                    .filter(|value| *value > 0.0)
                    .map(|value| (node, value))
            })
            .max_by(|left, right| left.1.total_cmp(&right.1))
    }

    /// 整局准确率与已分析手数；口径与教练报告一致（每手 `1 - 损失` 的均值）。
    ///
    /// 直接读逐手损失，不触发教练报告的分类，因此每帧构建视图也很便宜。
    #[must_use]
    pub fn move_accuracy(&self) -> Option<(f32, usize)> {
        let mut sum = 0.0f32;
        let mut count = 0usize;
        for loss in self.losses.iter().skip(1).flatten() {
            sum += 1.0 - loss.clamp(0.0, 1.0);
            count += 1;
        }
        (count > 0).then(|| (sum / count as f32 * 100.0, count))
    }

    /// 存档里的玩家名：`Human` 标记与内置档位 id 换成当前语言展示名。
    ///
    /// 导入的 SGF 保留原始 `PB`/`PW`；只有命中本应用写入的 `Human` 标记或
    /// 内置档位 id（`dan_1d`、`kyu_10k`…）时才替换，职业棋手姓名不受影响。
    fn display_player(&self, name: &str) -> String {
        if name.eq_ignore_ascii_case(HUMAN_PLAYER_NAME) {
            return i18n::human(self.lang).to_owned();
        }
        let catalog = BotCatalog::builtin();
        let Some(profile) = catalog.get(name) else {
            return name.to_owned();
        };
        let display = profile.display_name(self.lang == Language::En);
        let rank = profile.rank.to_string();
        let compact: String = display
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        if compact.contains(&rank.to_lowercase()) {
            display.to_owned()
        } else {
            format!("{display} ({rank})")
        }
    }

    /// 对局双方名称，供复盘侧栏展示；缺少 `PB` / `PW` 时返回 `None`。
    #[must_use]
    pub fn players_line(&self) -> Option<String> {
        let black = self
            .metadata
            .black_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| self.display_player(name));
        let white = self
            .metadata
            .white_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| self.display_player(name));
        let (black_label, white_label) = match self.lang {
            Language::Zh => ("黑", "白"),
            Language::En => ("Black", "White"),
        };
        // 热座存档的 PB/PW 就是 `Black` / `White`（中文界面下也是），再加
        // 颜色前缀会得到「Black Black」「黑 Black」；名字等于任一语言的
        // 默认颜色名时只保留当前语言的标签。
        let other = |label: &str| match label {
            "黑" => "Black",
            "白" => "White",
            "Black" => "黑",
            _ => "白",
        };
        let labelled = |label: &str, name: &str| {
            if name.eq_ignore_ascii_case(label) || name.eq_ignore_ascii_case(other(label)) {
                label.to_owned()
            } else {
                format!("{label} {name}")
            }
        };
        match (black.as_deref(), white.as_deref()) {
            (Some(black), Some(white)) => Some(format!(
                "{} · {}",
                labelled(black_label, black),
                labelled(white_label, white)
            )),
            (Some(black), None) => Some(labelled(black_label, black)),
            (None, Some(white)) => Some(labelled(white_label, white)),
            (None, None) => None,
        }
    }

    /// 整条线路上出现同位置变化的手数（1 起），用于在棋谱中定位分支点。
    #[must_use]
    pub fn branch_points(&self) -> Vec<usize> {
        let mut points = Vec::new();
        let mut move_number = 0;
        for node in self.nodes_on_line() {
            if node.mv.is_some() {
                move_number += 1;
            }
            if node.children.len() > 1 {
                // 父节点之后的第一手就是分叉手。
                points.push(move_number + 1);
            }
        }
        points
    }

    /// 亏损最大的前 `limit` 手（至少 2% 胜率），供复盘「重点手」列表跳转。
    #[must_use]
    pub fn key_moves(&self, limit: usize) -> Vec<(usize, f32)> {
        top_losses(&self.losses, limit)
    }

    /// 优先分析当前节点；空闲时推进整局低预算扫描。
    fn request_effect(&mut self) -> Vec<Effect> {
        if !self.analysis_enabled {
            return Vec::new();
        }
        // 深度分析优先推进；一次只算一个节点，完成后再发下一个。
        if self.deep_scan.is_some() {
            if self.deep_pending.is_some() {
                // 深扫在途时不再发交互/浅扫请求，避免抢占队列或留下永不返回的请求。
                return Vec::new();
            }
            if let Some(effect) = self.deep_step() {
                return vec![effect];
            }
        }
        if self.pending.is_some() || self.scan_pending.is_some() {
            return Vec::new();
        }
        let node = self.index;
        // 扫描结果只用于快速定位关键手；当前局面始终升级为完整预算分析，
        // 否则面板会一直展示低访问数的浅层结果（候选也只有一个）。
        if self.cached_with(node, self.analysis_budget).is_none() {
            return vec![self.request(node)];
        }
        self.scan_effect()
    }

    /// 发出下一个深度分析请求；全部完成时结束深扫并返回 `None`。
    fn deep_step(&mut self) -> Option<Effect> {
        loop {
            let scan = self.deep_scan.as_mut()?;
            if scan.cursor > self.moves.len() {
                self.deep_scan = None;
                return None;
            }
            let node = scan.cursor;
            scan.cursor += 1;
            if self.cached_with(node, self.analysis_budget).is_some() {
                continue;
            }
            let id = self.next_request;
            self.next_request += 1;
            self.deep_pending = Some((id, node));
            return Some(Effect::Engine(EngineRequest {
                id,
                kind: EngineKind::Analyze,
                purpose: EnginePurpose::Review,
                profile: None,
                states: vec![self.snapshots[node].clone()],
                budget: self.analysis_budget,
            }));
        }
    }

    /// 为下一批未缓存节点发出低预算批量扫描请求；全盘扫描完成后不再请求。
    fn scan_effect(&mut self) -> Vec<Effect> {
        if self.scan_done {
            return Vec::new();
        }
        let mut nodes = Vec::new();
        while nodes.len() < SCAN_CHUNK && self.scan_cursor <= self.moves.len() {
            let node = self.scan_cursor;
            self.scan_cursor += 1;
            if self.cached(node).is_none() {
                nodes.push(node);
            }
        }
        if nodes.is_empty() {
            self.scan_done = true;
            return Vec::new();
        }
        let id = self.next_request;
        self.next_request += 1;
        let states = nodes
            .iter()
            .map(|&node| self.snapshots[node].clone())
            .collect();
        self.scan_pending = Some((id, nodes));
        vec![Effect::Engine(EngineRequest {
            id,
            kind: EngineKind::AnalyzeBatch,
            purpose: EnginePurpose::Review,
            profile: None,
            states,
            budget: SCAN_BUDGET,
        })]
    }

    /// 为当前节点发出完整预算的分析请求。
    fn request(&mut self, node: usize) -> Effect {
        let id = self.next_request;
        self.next_request += 1;
        self.pending = Some((id, node));
        Effect::Engine(EngineRequest {
            id,
            kind: EngineKind::Analyze,
            purpose: EnginePurpose::Review,
            profile: None,
            states: vec![self.snapshots[node].clone()],
            budget: self.analysis_budget,
        })
    }

    /// 导航后取消过期请求，并为新节点补发请求。
    fn after_navigation(&mut self) -> Vec<Effect> {
        self.pending = None;
        // 手动换手会中断整局深扫：否则当前局面要等深扫走到本手才出分析。
        if self.deep_scan.is_some() {
            self.cancel_deep_scan();
        }
        self.request_effect()
    }

    fn on_engine(&mut self, event: EngineEvent) -> Vec<Effect> {
        if let Some((id, node)) = self.pending {
            if id == event.id {
                self.pending = None;
                return match event.result {
                    Ok(EngineResponse::Analysis(analysis)) => {
                        self.store_analysis(node, analysis);
                        self.request_effect()
                    }
                    _ => Vec::new(),
                };
            }
        }
        if self
            .scan_pending
            .as_ref()
            .is_some_and(|(id, _)| *id == event.id)
        {
            if let Some((_, nodes)) = self.scan_pending.take() {
                match event.result {
                    Ok(EngineResponse::Analyses(results)) => {
                        for (node, result) in nodes.into_iter().zip(results) {
                            if let Ok(analysis) = result {
                                self.store_scan_analysis(node, analysis);
                            }
                        }
                    }
                    _ => {
                        // 引擎失败时停止扫描，避免快速失败循环。
                        self.scan_done = true;
                        return Vec::new();
                    }
                }
                return self.request_effect();
            }
        }
        if self.deep_pending.is_some_and(|(id, _)| id == event.id) {
            let Some((_, node)) = self.deep_pending.take() else {
                return Vec::new();
            };
            match event.result {
                Ok(EngineResponse::Analysis(analysis)) => {
                    if let Some(scan) = self.deep_scan.as_mut() {
                        scan.done += 1;
                    }
                    self.store_with_budget(node, self.analysis_budget, analysis);
                    return self.request_effect();
                }
                _ => {
                    self.deep_scan = None;
                    self.notice = Some(String::from(match self.lang {
                        Language::Zh => "深度分析中断，可稍后重试",
                        Language::En => "deep analysis stopped; try again later",
                    }));
                    return Vec::new();
                }
            }
        }
        Vec::new()
    }

    /// 黑方视角胜率；引擎胜率以行棋方为准。
    fn black_winrate(&self, node: usize, winrate: f32) -> f32 {
        if self.snapshots[node].to_move() == Color::Black {
            winrate
        } else {
            1.0 - winrate
        }
    }

    /// 黑方视角目差；引擎目差以行棋方为准。
    fn black_score(&self, node: usize, score_lead: f32) -> f32 {
        if self.snapshots[node].to_move() == Color::Black {
            score_lead
        } else {
            -score_lead
        }
    }

    /// 按当前视角翻转黑方视角胜率：白方视角取补。
    fn flip_winrate(&self, black_winrate: f32) -> f32 {
        match self.perspective {
            Color::Black => black_winrate,
            Color::White => 1.0 - black_winrate,
        }
    }

    /// 按当前视角翻转黑方视角目差：白方视角取反。
    fn flip_score(&self, black_score: f32) -> f32 {
        match self.perspective {
            Color::Black => black_score,
            Color::White => -black_score,
        }
    }

    /// 当前视角下的胜率：引擎胜率以行棋方为准。
    fn view_winrate(&self, node: usize, winrate: f32) -> f32 {
        self.flip_winrate(self.black_winrate(node, winrate))
    }

    /// 当前视角下的目差：引擎目差以行棋方为准。
    fn view_score(&self, node: usize, score_lead: f32) -> f32 {
        self.flip_score(self.black_score(node, score_lead))
    }

    /// 曲线数据：`(节点, 黑方胜率, 黑方目差)`，只取与当前分析类型一致的采样。
    ///
    /// 启发分析不提供胜率，`winrates` 为空；`nodes` 与 `scores` 组成启发分
    /// 走势。引擎分析时三者等长。
    fn curve_data(&self, heuristic: bool) -> (Vec<u32>, Vec<f32>, Vec<f32>) {
        let mut nodes = Vec::new();
        let mut winrates = Vec::new();
        let mut scores = Vec::new();
        for (node, entry) in self.curve_history.iter().enumerate() {
            let Some(sample) = entry else {
                continue;
            };
            if sample.heuristic != heuristic {
                continue;
            }
            nodes.push(node as u32);
            if let Some(winrate) = sample.winrate {
                winrates.push(self.flip_winrate(winrate));
            }
            // 启发分没有黑/白方向语义，白方视角下保持原值。
            scores.push(if sample.heuristic {
                sample.score
            } else {
                self.flip_score(sample.score)
            });
        }
        (nodes, winrates, scores)
    }

    /// 当前这一手让行棋方损失的胜率（百分点）；缺少相邻节点缓存时为 `None`。
    fn move_loss(&self) -> Option<f32> {
        let previous = self.index.checked_sub(1)?;
        let before = self.cached(previous)?.winrate;
        let after = self.cached(self.index)?.winrate;
        Some(before + after - 1.0)
    }

    fn analysis_panel(&self) -> AnalysisPanel {
        let mut lines = Vec::new();
        let mut candidates = Vec::new();
        let mut candidate_line = None;
        // 纯 Rust 浅层分析把启发分塞在 `score_lead`、胜率固定 0.5；直接当
        // 胜率/目差展示会得到“黑胜率 50.0% / 黑目差 +17.0”这种自相矛盾的
        // 读数。识别 `visits == 0` 后改为展示启发分，并撤掉胜率曲线。
        let heuristic =
            self.analysis_enabled && self.cached(self.index).is_some_and(is_heuristic_analysis);
        if !self.analysis_enabled {
            lines.push(String::from(i18n::t(
                self.lang,
                "浏览模式（未启用引擎）",
                "navigation mode (no engine)",
            )));
            lines.push(match self.lang {
                Language::Zh => format!("第 {}/{} 手", self.index, self.moves.len()),
                Language::En => format!("move {}/{}", self.index, self.moves.len()),
            });
        } else {
            let winrate = if heuristic {
                String::from("--")
            } else {
                self.cached(self.index).map_or_else(
                    || String::from("--"),
                    |analysis| {
                        format!(
                            "{:.1}%",
                            self.view_winrate(self.index, analysis.winrate) * 100.0
                        )
                    },
                )
            };
            let loss = if heuristic {
                String::from("--")
            } else {
                self.move_loss().map_or_else(
                    || String::from("--"),
                    |loss| format!("{:+.1}%", loss * 100.0),
                )
            };
            let score = if heuristic {
                String::from("--")
            } else {
                self.cached(self.index).map_or_else(
                    || String::from("--"),
                    |analysis| format!("{:+.1}", self.view_score(self.index, analysis.score_lead)),
                )
            };
            if heuristic {
                lines.push(String::from(i18n::t(
                    self.lang,
                    "纯 Rust 启发分析（未启用外部分析引擎）",
                    "pure-Rust heuristic analysis (no external engine)",
                )));
            } else {
                let (side_zh, side_en) = match self.perspective {
                    Color::Black => ("黑", "B"),
                    Color::White => ("白", "W"),
                };
                lines.push(match self.lang {
                    Language::Zh => {
                        format!("{side_zh}胜率 {winrate} | 损失 {loss} | {side_zh}目差 {score}")
                    }
                    Language::En => {
                        format!(
                            "winrate {side_en} {winrate} | loss {loss} | score {side_en} {score}"
                        )
                    }
                });
            }

            if self.practice.is_some() {
                // 重练时直接列出候选等于把答案给出去。
                lines.push(String::from(i18n::t(
                    self.lang,
                    "重练中已隐藏候选",
                    "candidates hidden during practice",
                )));
            } else {
                let top = self.cached(self.index).map_or_else(
                    || String::from(i18n::t(self.lang, "候选 --", "top --")),
                    |analysis| {
                        let parts = analysis
                            .candidates
                            .iter()
                            .take(3)
                            .enumerate()
                            .map(|(index, candidate)| {
                                let label = convert::point_label(candidate.point, self.config.size);
                                let winrate = self.view_winrate(self.index, candidate.winrate);
                                let summary = if heuristic {
                                    match self.lang {
                                        Language::Zh => {
                                            format!("{label} 启发 {:+.1}", candidate.score_lead)
                                        }
                                        Language::En => {
                                            format!("{label} heur {:+.1}", candidate.score_lead)
                                        }
                                    }
                                } else {
                                    format!("{label} {:.1}%", winrate * 100.0)
                                };
                                let pv = candidate
                                    .pv
                                    .iter()
                                    .take(3)
                                    .map(|point| convert::point_label(*point, self.config.size))
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                candidates.push(AnalysisCandidate {
                                    point: candidate.point,
                                    rank: index as u8 + 1,
                                    summary: summary.clone(),
                                    pv: pv.clone(),
                                    pv_points: candidate.pv.iter().take(6).copied().collect(),
                                });
                                match (self.lang, pv.is_empty()) {
                                    (_, true) => summary,
                                    (Language::Zh, false) => format!("{summary} 变化 {pv}"),
                                    (Language::En, false) => format!("{summary} pv {pv}"),
                                }
                            })
                            .collect::<Vec<_>>();
                        if parts.is_empty() {
                            String::from(i18n::t(self.lang, "候选 --", "top --"))
                        } else {
                            match self.lang {
                                Language::Zh => format!("候选 {}", parts.join(" | ")),
                                Language::En => format!("top {}", parts.join(" | ")),
                            }
                        }
                    },
                );
                if !candidates.is_empty() {
                    candidate_line = Some(lines.len());
                }
                lines.push(top);
            }
            lines.push(match self.biggest_loss() {
                Some((node, loss)) => match self.lang {
                    Language::Zh => {
                        format!("最大失误 -{:.1}% 第 {node} 手 · b 跳转", loss * 100.0)
                    }
                    Language::En => {
                        format!("biggest loss -{:.1}% at move {node} · b jump", loss * 100.0)
                    }
                },
                None => String::from(i18n::t(self.lang, "最大失误 --", "biggest loss --")),
            });
        }
        if let Some(notice) = &self.notice {
            lines.push(notice.clone());
        }
        let title = if self.analysis_enabled {
            let total = self.moves.len() + 1;
            let scanned = if self.scan_done {
                total
            } else {
                self.scan_cursor.min(total)
            };
            let busy = self.pending.is_some() || self.scan_pending.is_some();
            let note = if heuristic {
                i18n::t(
                    self.lang,
                    "启发分析不提供胜率曲线",
                    "heuristic analysis has no winrate curve",
                )
            } else {
                i18n::t(
                    self.lang,
                    "曲线覆盖全部已分析节点",
                    "curve covers all analyzed nodes",
                )
            };
            match self.lang {
                Language::Zh => format!(
                    " 分析 · 扫描 {scanned}/{total}{} · {note} ",
                    if busy { " · 分析中" } else { "" }
                ),
                Language::En => format!(
                    " Analysis · scan {scanned}/{total}{} · {note} ",
                    if busy { " · analyzing" } else { "" }
                ),
            }
        } else {
            String::from(i18n::t(self.lang, " 分析 ", " Analysis "))
        };
        let (curve_nodes, curve, score_curve) = self.curve_data(heuristic);
        AnalysisPanel {
            title,
            lines,
            candidates,
            candidate_line,
            curve,
            score_curve,
            curve_nodes,
            heuristic,
        }
    }

    /// 教练面板是否显示。
    #[must_use]
    pub fn coach_visible(&self) -> bool {
        self.coach_visible
    }

    /// 切换教练面板。
    pub fn toggle_coach(&mut self) {
        self.coach_visible = !self.coach_visible;
    }

    /// 从当前分析缓存与线路推导教练报告。
    fn build_coach_report(&self) -> CoachReport {
        let bests: Vec<Option<Point>> = (0..=self.moves.len())
            .map(|node| {
                self.cached(node)
                    .and_then(|analysis| analysis.candidates.first())
                    .map(|candidate| candidate.point)
            })
            .collect();
        CoachReport::analyze(
            &self.snapshots,
            &self.moves,
            &bests,
            &self.losses,
            self.lang,
        )
    }

    /// 报告按 `coach_generation` 缓存；导航或新分析到达后只重建一次。
    fn ensure_coach_report(&self) {
        let generation = self.coach_generation;
        let stale = self
            .coach_cache
            .borrow()
            .as_ref()
            .is_none_or(|(cached, _)| *cached != generation);
        if stale {
            *self.coach_cache.borrow_mut() = Some((generation, self.build_coach_report()));
        }
    }

    /// 教练报告的前三问题手，按损失从大到小；供 GUI 渲染可点击行。
    #[must_use]
    pub fn coach_issues(&self) -> Vec<CoachIssueRow> {
        self.ensure_coach_report();
        let cache = self.coach_cache.borrow();
        let Some((_, report)) = cache.as_ref() else {
            return Vec::new();
        };
        report
            .top_issues(3)
            .into_iter()
            .map(|issue| CoachIssueRow {
                node: issue.node,
                loss: issue.loss,
                kind: issue.kind,
                explanation: issue.explanation.clone(),
            })
            .collect()
    }

    /// 错误类型分布，数量从多到少；同数量按稳定键排序。
    #[must_use]
    pub fn coach_counts(&self) -> Vec<(ErrorKind, u32)> {
        self.ensure_coach_report();
        let cache = self.coach_cache.borrow();
        let Some((_, report)) = cache.as_ref() else {
            return Vec::new();
        };
        let mut rows: Vec<(ErrorKind, u32)> = report
            .counts
            .iter()
            .map(|(kind, count)| (*kind, *count))
            .collect();
        rows.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| left.0.key().cmp(right.0.key()))
        });
        rows
    }

    /// 取（必要时计算并缓存）教练面板。
    fn coach_panel(&self) -> PanelView {
        self.ensure_coach_report();
        let mut lines = Vec::new();
        {
            let cache = self.coach_cache.borrow();
            if let Some((_, report)) = cache.as_ref() {
                if report.analyzed_moves == 0 {
                    lines.push(String::from(match self.lang {
                        Language::Zh => "准确率 -- · 已分析 0 手",
                        Language::En => "accuracy -- · analyzed 0",
                    }));
                    lines.push(String::from(i18n::t(
                        self.lang,
                        "启用外部分析引擎后可生成报告",
                        "enable an external engine to analyze",
                    )));
                } else {
                    lines.push(match self.lang {
                        Language::Zh => format!(
                            "准确率 {:.1}% · 已分析 {} 手",
                            report.accuracy, report.analyzed_moves
                        ),
                        Language::En => format!(
                            "accuracy {:.1}% · analyzed {} moves",
                            report.accuracy, report.analyzed_moves
                        ),
                    });
                    for issue in report.top_issues(3) {
                        lines.push(match self.lang {
                            Language::Zh => format!(
                                "第 {} 手 {} -{:.1}% · {}",
                                issue.node,
                                issue.kind.label(self.lang),
                                issue.loss * 100.0,
                                issue.explanation
                            ),
                            Language::En => format!(
                                "m{} {} -{:.1}% · {}",
                                issue.node,
                                issue.kind.label(self.lang),
                                issue.loss * 100.0,
                                issue.explanation
                            ),
                        });
                    }
                    if report.counts.is_empty() {
                        lines.push(String::from(i18n::t(
                            self.lang,
                            "没有发现明显失误",
                            "no mistakes found",
                        )));
                    } else {
                        let counts = report
                            .counts
                            .iter()
                            .map(|(kind, count)| format!("{} {count}", kind.label(self.lang)))
                            .collect::<Vec<_>>()
                            .join(" · ");
                        lines.push(match self.lang {
                            Language::Zh => format!("错误类型 {counts}"),
                            Language::En => format!("issue types {counts}"),
                        });
                    }
                }
            }
        }
        if let Some(practice) = &self.practice {
            // 只有损失回到失误线以内才算「已改对」；否则最多是「少亏」，
            // 与上方失误列表保持一致，避免 14% 的损失被叫成改对。
            let (suffix, retry) = match practice.attempt_loss {
                Some(loss) if loss <= ISSUE_MIN_LOSS => (
                    i18n::t(self.lang, " · 已改对", " · corrected"),
                    i18n::t(self.lang, "Enter 再试", "enter again"),
                ),
                Some(_) => (
                    i18n::t(self.lang, " · 少亏", " · better"),
                    i18n::t(self.lang, "Enter 再试", "enter again"),
                ),
                None => ("", i18n::t(self.lang, "Enter 重下", "enter retry")),
            };
            lines.push(match self.lang {
                Language::Zh => format!(
                    "重练 第 {} 手 {} -{:.1}% · {retry} · Esc 退出{suffix}",
                    practice.issue_node,
                    practice.kind.label(self.lang),
                    practice.original_loss * 100.0
                ),
                Language::En => format!(
                    "practice m{} {} -{:.1}% · {retry} · esc exit{suffix}",
                    practice.issue_node,
                    practice.kind.label(self.lang),
                    practice.original_loss * 100.0
                ),
            });
        }
        // 操作结果由界面单独的 notice 行展示（红色提示 / 状态栏）；
        // 报告里不再复制同一句，避免同屏出现两遍「已改对 / 已退出重练」。
        let title = if self.practice.is_some() {
            String::from(i18n::t(self.lang, " 教练 · 重练 ", " Coach · practice "))
        } else {
            String::from(i18n::t(self.lang, " 教练 ", " Coach "))
        };
        PanelView { title, lines }
    }

    /// 当前手若是问题手，返回其手数与损失。
    ///
    /// 完整棋谱的 `?!` / `?` / `??` 标签让用户直接定位到问题手；重练应
    /// 优先重下这一手，而不是总跳到全局限度最大的那一手。
    #[must_use]
    pub fn current_issue(&self) -> Option<(usize, f32)> {
        let loss = self.losses.get(self.index).copied().flatten()?;
        (self.index > 0 && loss > ISSUE_MIN_LOSS).then_some((self.index, loss))
    }

    /// 进入错题重练：优先当前问题手，否则跳到最大失误之前，准备重下。
    fn begin_practice(&mut self) {
        let Some((node, loss)) = self.current_issue().or_else(|| self.biggest_loss()) else {
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "重练需要分析结果：还没有缓存任何损失",
                "practice needs analysis: no losses cached yet",
            )));
            self.coach_visible = true;
            return;
        };
        if node == 0 {
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "重练：没有可重下的手",
                "practice: nothing to replay",
            )));
            return;
        }
        let report = self.build_coach_report();
        let kind = report
            .issues
            .iter()
            .find(|issue| issue.node == node)
            .map_or(ErrorKind::GeneralLoss, |issue| issue.kind);
        let before_winrate = self.cached(node - 1).map(|analysis| analysis.winrate);
        self.index = node - 1;
        self.practice = Some(PracticeState {
            issue_node: node,
            original_loss: loss,
            before_winrate,
            kind,
            attempt_pending: false,
            attempt_loss: None,
        });
        self.coach_visible = true;
        self.notice = Some(match self.lang {
            Language::Zh => format!("重练第 {node} 手：从这里重下 · Enter 尝试更好的手 · Esc 退出"),
            Language::En => format!(
                "practice move {node}: replay from here · enter to try a better move · esc to exit"
            ),
        });
    }

    /// 新分析到达后判断本次重练是否改对。
    fn check_practice(&mut self, node: usize, winrate: f32) {
        let Some(practice) = self.practice.as_ref() else {
            return;
        };
        if practice.issue_node != node || !practice.attempt_pending {
            return;
        }
        let (before, original) = (practice.before_winrate, practice.original_loss);
        let Some(before) = before else {
            if let Some(practice) = self.practice.as_mut() {
                practice.attempt_pending = false;
            }
            self.notice = Some(String::from(i18n::t(
                self.lang,
                "重练：这一手缺少参考分析",
                "practice: no reference analysis for this move",
            )));
            return;
        };
        let loss = before + winrate - 1.0;
        let clean = loss <= ISSUE_MIN_LOSS;
        let improved = loss + 1e-4 < original;
        if let Some(practice) = self.practice.as_mut() {
            practice.attempt_pending = false;
            practice.attempt_loss = Some(loss);
        }
        if clean {
            self.practice_corrections += 1;
        }
        self.notice = Some(match (self.lang, clean, improved) {
            (Language::Zh, true, _) => format!(
                "已改对：损失 {:.1}% < {:.1}% · Esc 退出",
                loss * 100.0,
                original * 100.0
            ),
            (Language::Zh, false, true) => format!(
                "比原手少亏：损失 {:.1}% < {:.1}%，仍高于 2% 失误线 · 再试或 Esc 退出",
                loss * 100.0,
                original * 100.0
            ),
            (Language::Zh, false, false) => format!(
                "仍然更差：损失 {:.1}% vs {:.1}% · 再试或 Esc 退出",
                loss * 100.0,
                original * 100.0
            ),
            (Language::En, true, _) => format!(
                "corrected: loss {:.1}% < {:.1}% · esc to exit",
                loss * 100.0,
                original * 100.0
            ),
            (Language::En, false, true) => format!(
                "less loss: {:.1}% < {:.1}%, still above the 2% mistake line · try again or esc to exit",
                loss * 100.0,
                original * 100.0
            ),
            (Language::En, false, false) => format!(
                "still worse: loss {:.1}% vs {:.1}% · try again or esc to exit",
                loss * 100.0,
                original * 100.0
            ),
        });
    }

    /// 取出本次复盘的教练报告；已取出过或没有分析时返回 `None`。
    pub fn take_report(&mut self) -> Option<CoachReport> {
        if self.report_taken {
            return None;
        }
        let report = self.build_coach_report();
        if report.analyzed_moves == 0 {
            return None;
        }
        self.report_taken = true;
        Some(report)
    }

    /// 取走并清空本次复盘的重练尝试与改对次数，避免重复累计。
    pub fn take_practice_counts(&mut self) -> (u64, u64) {
        let counts = (self.practice_attempts, self.practice_corrections);
        self.practice_attempts = 0;
        self.practice_corrections = 0;
        counts
    }
}

impl App for ReviewApp {
    fn update(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Key(key) => {
                if key == Key::Help {
                    self.toggle_help();
                    return Vec::new();
                }
                if self.show_help {
                    self.show_help = false;
                    return Vec::new();
                }
                match key {
                    Key::Quit => return vec![Effect::Quit],
                    Key::Right => self.step_forward(),
                    Key::Left => self.step_back(),
                    Key::First => self.to_start(),
                    Key::Last => self.to_end(),
                    Key::Blunder => match self.biggest_loss() {
                        Some((node, _)) => {
                            if node != self.index {
                                self.leave_practice();
                            }
                            self.index = node;
                        }
                        None => {
                            self.notice = Some(String::from(i18n::t(
                                self.lang,
                                "没有发现明显失误",
                                "no clear blunder found",
                            )));
                        }
                    },
                    Key::BranchPrev => {
                        self.switch_sibling(-1);
                        return self.after_navigation();
                    }
                    Key::BranchNext => {
                        self.switch_sibling(1);
                        return self.after_navigation();
                    }
                    Key::DeleteNode => {
                        self.delete_current_node();
                        return self.after_navigation();
                    }
                    Key::Undo => {
                        self.undo_delete();
                        return self.after_navigation();
                    }
                    Key::CursorUp | Key::Up => {
                        self.move_cursor(0, -1);
                        return Vec::new();
                    }
                    Key::CursorDown | Key::Down => {
                        self.move_cursor(0, 1);
                        return Vec::new();
                    }
                    Key::CursorLeft => {
                        self.move_cursor(-1, 0);
                        return Vec::new();
                    }
                    Key::CursorRight => {
                        self.move_cursor(1, 0);
                        return Vec::new();
                    }
                    Key::Enter => {
                        let point = self.cursor;
                        let practice = self
                            .practice
                            .as_ref()
                            .is_some_and(|practice| practice.issue_node == self.index + 1);
                        let result = self.play_variation(point);
                        return match result {
                            Ok(()) => {
                                if practice {
                                    self.practice_attempts += 1;
                                    if let Some(practice) = self.practice.as_mut() {
                                        practice.attempt_pending = true;
                                        practice.attempt_loss = None;
                                    }
                                }
                                self.after_navigation()
                            }
                            Err(_) => Vec::new(),
                        };
                    }
                    Key::Save => return self.save_effect(),
                    Key::ToggleOwnership => {
                        self.show_ownership = !self.show_ownership;
                        return Vec::new();
                    }
                    Key::TogglePerspective => {
                        self.toggle_perspective();
                        return Vec::new();
                    }
                    Key::ToggleCoordinates => {
                        self.coordinates = !self.coordinates;
                        return Vec::new();
                    }
                    Key::ToggleMoveNumbers => {
                        self.show_move_numbers = !self.show_move_numbers;
                        return Vec::new();
                    }
                    Key::Coach => {
                        self.coach_visible = !self.coach_visible;
                        self.coach_cache.borrow_mut().take();
                        return Vec::new();
                    }
                    Key::Practice => {
                        self.begin_practice();
                        return Vec::new();
                    }
                    Key::Cancel => {
                        if self.mark_tool.take().is_some() {
                            self.notice = Some(String::from(i18n::t(
                                self.lang,
                                "已退出标记模式",
                                "mark mode ended",
                            )));
                            return Vec::new();
                        }
                        if self.practice.take().is_some() {
                            self.notice = Some(String::from(i18n::t(
                                self.lang,
                                "已退出重练",
                                "practice ended",
                            )));
                        }
                        return Vec::new();
                    }
                    Key::Pass
                    | Key::Resign
                    | Key::Requeue
                    | Key::Hint
                    | Key::Pause
                    | Key::DeadStone
                    | Key::Candidate(_) => return Vec::new(),
                    Key::Help => return Vec::new(),
                }
                self.after_navigation()
            }
            // `Tick` 只用于驱动“补发当前节点分析”，不表示真实时间。
            Event::Tick(_) => self.request_effect(),
            Event::Engine(event) => self.on_engine(event),
            Event::Net(_) => Vec::new(),
            Event::Click(_) => Vec::new(),
            Event::SaveCompleted { path, error } => {
                self.notice = Some(match error {
                    None => match self.lang {
                        Language::Zh => format!("已保存到 {}", path.display()),
                        Language::En => format!("saved to {}", path.display()),
                    },
                    Some(err) => match self.lang {
                        Language::Zh => format!("保存 {} 失败：{err}", path.display()),
                        Language::En => format!("failed to save {}: {err}", path.display()),
                    },
                });
                Vec::new()
            }
            Event::Notice(message) => {
                self.notice = Some(message);
                Vec::new()
            }
        }
    }

    fn view(&self) -> ViewModel {
        let state = self.current_state();
        let size = self.config.size;
        let history = &self.moves[..self.index.min(self.moves.len())];
        let highlight = self.index.checked_sub(1);
        let analysis = self.cached(self.index);
        // 引擎的归属图以「行棋方」为正；界面统一用黑正白负，热图与地域颜色才一致。
        let absolute = analysis.map(|analysis| {
            let mut ownership = analysis.ownership.clone();
            if state.to_move() == Color::White {
                for value in &mut ownership {
                    *value = -*value;
                }
            }
            ownership
        });
        let ownership = if self.show_ownership {
            absolute.clone().unwrap_or_default()
        } else {
            Vec::new()
        };
        // 领地标记和归属热图都来自引擎归属图；关闭「归属」时两者一起隐藏，
        // 否则扫描过的节点会凭空冒出白色小方块，像是棋盘噪点。
        let territory = if self.show_ownership {
            absolute
                .as_deref()
                .map(|ownership| territory_of(ownership, size, state))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let move_numbers =
            line_move_numbers(&self.moves[..self.index.min(self.moves.len())], state);
        let marks: Vec<BoardMark> = self
            .current_marks()
            .iter()
            .map(|mark| match mark {
                weiqi_sgf::Mark::Triangle(point) => BoardMark::Triangle(*point),
                weiqi_sgf::Mark::Square(point) => BoardMark::Square(*point),
                weiqi_sgf::Mark::Circle(point) => BoardMark::Circle(*point),
                weiqi_sgf::Mark::Cross(point) => BoardMark::Cross(*point),
                weiqi_sgf::Mark::Label { point, text } => BoardMark::Label {
                    point: *point,
                    text: text.clone(),
                },
            })
            .collect();
        // 复盘棋盘上直接标出引擎前三候选（重练时隐藏，避免直接看到答案）。
        let candidates: Vec<CandidateView> = if self.practice.is_some() {
            Vec::new()
        } else {
            analysis.map_or_else(Vec::new, |analysis| {
                analysis
                    .candidates
                    .iter()
                    .take(3)
                    .enumerate()
                    .filter(|(_, candidate)| candidate.point.x < size && candidate.point.y < size)
                    .map(|(index, candidate)| CandidateView {
                        point: candidate.point,
                        rank: index as u8 + 1,
                        winrate: Some(self.view_winrate(self.index, candidate.winrate)),
                        score_lead: Some(self.view_score(self.index, candidate.score_lead)),
                        pv_points: candidate.pv.iter().take(6).copied().collect(),
                    })
                    .collect()
            })
        };
        ViewModel {
            board: BoardView {
                size,
                stones: stones_of(state),
                cursor: Some(self.cursor),
                last_move: match self.current_move() {
                    Some(Move::Play(point)) => Some(point),
                    Some(Move::Pass | Move::Resign) | None => None,
                },
                coordinates: self.coordinates,
                dead: Vec::new(),
                candidates,
                move_numbers,
                marks,
                show_move_numbers: self.show_move_numbers,
                ownership,
                territory,
            },
            sidebar: move_sidebar_lang(self.lang, history, size, highlight),
            move_list: move_list_lang_quality(
                self.lang,
                &self.moves,
                size,
                highlight,
                &self.losses[1..],
            )
            .map(|mut list| {
                if let Some((accuracy, _)) = self.move_accuracy() {
                    // 标题保持短：准确率放在棋谱标题里，右侧还要容纳
                    // 「设为主线 / 从这手续弈」两个按钮，800×600 下不能挤行。
                    list.title = match self.lang {
                        Language::Zh => format!(" 完整棋谱 · {accuracy:.0}% "),
                        Language::En => format!(" Move list · {accuracy:.0}% "),
                    };
                }
                list
            }),
            gauge: None,
            status: StatusBar {
                lines: [
                    match self.lang {
                        Language::Zh => {
                            format!("复盘 · {size}x{size} · 贴目 {:.1}", self.config.komi)
                        }
                        Language::En => {
                            format!("review · {size}x{size} · komi {:.1}", self.config.komi)
                        }
                    },
                    String::from(match self.lang {
                        Language::Zh => {
                            "←/→ 前后  [ ] 分支  Enter 下变化  Del 删除  U 撤销  o 归属  v 视角  e 教练  p 重练  ? 帮助"
                        }
                        Language::En => {
                            "left/right: step  [ ]: branch  enter: variation  del: delete  u: undo  o: ownership  v: viewpoint  e: coach  p: practice  ?: help"
                        }
                    }),
                    self.status_line(),
                ],
            },
            analysis: Some(self.analysis_panel()),
            coach: self.coach_visible.then(|| self.coach_panel()),
            help: self.show_help,
            black: None,
            white: None,
            score: None,
            result: None,
            dialog: None,
            scoring: None,
            lang: self.lang,
            theme: self.theme,
        }
    }
}

/// 当前线路上仍在盘上的棋子的手数；被提点与旧手数被过滤。
fn line_move_numbers(
    moves: &[Move],
    state: &weiqi_core::GameState,
) -> Vec<(weiqi_core::Point, usize)> {
    let mut numbers = std::collections::BTreeMap::new();
    for (index, mv) in moves.iter().enumerate() {
        if let Move::Play(point) = mv {
            if state.board().get(*point).is_some() {
                numbers.insert(*point, index + 1);
            }
        }
    }
    numbers.into_iter().collect()
}

/// 当前线路的节点：根节点加 `path` 选中的每个子节点。
/// 取亏损最大的前 `limit` 手，过滤 2% 以下的噪声；同亏损按手数升序。
fn top_losses(losses: &[Option<f32>], limit: usize) -> Vec<(usize, f32)> {
    let mut items: Vec<(usize, f32)> = losses
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(node, loss)| {
            loss.filter(|value| *value >= 0.02)
                .map(|value| (node, value))
        })
        .collect();
    items.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    items.truncate(limit);
    items
}

fn nodes_for<'a>(tree: &'a GameTree, path: &[usize]) -> Vec<&'a GameNode> {
    let mut nodes = vec![&tree.root];
    let mut node = &tree.root;
    for &index in path {
        let Some(child) = node.children.get(index) else {
            break;
        };
        nodes.push(child);
        node = child;
    }
    nodes
}

/// 按路径取得可变节点。
fn node_mut<'a>(mut node: &'a mut GameNode, path: &[usize]) -> &'a mut GameNode {
    for &index in path {
        node = &mut node.children[index];
    }
    node
}

/// 按配置、摆子与线路重放，得到走子与每手之后的快照。
fn build_line(
    config: &GameConfig,
    tree: &GameTree,
    path: &[usize],
) -> Result<(Vec<Move>, Vec<GameState>), ImportError> {
    let moves: Vec<Move> = nodes_for(tree, path)
        .into_iter()
        .filter_map(|node| node.mv)
        .collect();
    let black: Vec<Point> = tree
        .setup
        .iter()
        .filter(|(_, color)| *color == Color::Black)
        .map(|(point, _)| *point)
        .collect();
    let white: Vec<Point> = tree
        .setup
        .iter()
        .filter(|(_, color)| *color == Color::White)
        .map(|(point, _)| *point)
        .collect();
    let mut state = GameState::new_with_setup(config.clone(), &black, &white, tree.to_move)
        .map_err(|err| ImportError::BadMove(format!("invalid setup: {err}")))?;
    let mut snapshots = Vec::with_capacity(moves.len() + 1);
    snapshots.push(state.position_snapshot());
    for (i, mv) in moves.iter().enumerate() {
        if matches!(mv, Move::Resign) {
            return Err(ImportError::BadMove(format!(
                "move {} is a resignation, which cannot be reviewed",
                i + 1
            )));
        }
        state
            .play(*mv)
            .map_err(|err| ImportError::BadMove(format!("move {}: {err}", i + 1)))?;
        snapshots.push(state.position_snapshot());
    }
    Ok((moves, snapshots))
}

/// 由归属图推导地域标记：黑正白负且绝对值 ≥ 0.5 的空点。
fn territory_of(ownership: &[f32], size: u8, state: &GameState) -> Vec<(Point, Color)> {
    if ownership.len() != usize::from(size) * usize::from(size) {
        return Vec::new();
    }
    let mut territory = Vec::new();
    for y in 0..size {
        for x in 0..size {
            let point = Point::new(x, y);
            if state.board().get(point).is_some() {
                continue;
            }
            let value = ownership[usize::from(y) * usize::from(size) + usize::from(x)];
            if value >= 0.5 {
                territory.push((point, Color::Black));
            } else if value <= -0.5 {
                territory.push((point, Color::White));
            }
        }
    }
    territory
}

/// 从局面收集所有棋子。
fn stones_of(state: &GameState) -> Vec<(Point, Color)> {
    let size = state.config().size;
    let board = state.board();
    let mut stones = Vec::new();
    for y in 0..size {
        for x in 0..size {
            let point = Point::new(x, y);
            if let Some(color) = board.get(point) {
                stones.push((point, color));
            }
        }
    }
    stones
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use weiqi_engine::Candidate;

    use super::*;
    use weiqi_core::Point;
    use weiqi_core::Ruleset;
    use weiqi_core::sgf;

    const SAMPLE: &str = "(;FF[4]GM[1]SZ[9]KM[7.5];B[ee];W[ef];B[de];W[dd];B[cc])";

    fn sample_moves() -> Vec<Move> {
        // SGF 坐标顺序为 `列行`：B[ee]=(4,4)、W[ef]=(4,5)、B[de]=(3,4)、
        // W[dd]=(3,3)、B[cc]=(2,2)。
        vec![
            Move::Play(Point::new(4, 4)),
            Move::Play(Point::new(4, 5)),
            Move::Play(Point::new(3, 4)),
            Move::Play(Point::new(3, 3)),
            Move::Play(Point::new(2, 2)),
        ]
    }

    fn board_snapshot(state: &GameState) -> Vec<Option<Color>> {
        let size = state.config().size;
        (0..size)
            .flat_map(|y| (0..size).map(move |x| state.board().get(Point::new(x, y))))
            .collect()
    }

    fn analysis(winrate: f32) -> Analysis {
        Analysis {
            winrate,
            score_lead: winrate * 10.0 - 5.0,
            candidates: vec![
                Candidate {
                    point: Point::new(2, 2),
                    visits: 100,
                    winrate,
                    score_lead: 1.0,
                    pv: Vec::new(),
                },
                Candidate {
                    point: Point::new(6, 6),
                    visits: 50,
                    winrate: winrate - 0.02,
                    score_lead: 0.5,
                    pv: Vec::new(),
                },
            ],
            ownership: Vec::new(),
        }
    }

    /// 与纯 Rust 浅层引擎一致：候选全部 `visits == 0`、胜率固定 0.5。
    fn heuristic_analysis(score_lead: f32) -> Analysis {
        Analysis {
            winrate: 0.5,
            score_lead,
            candidates: vec![Candidate {
                point: Point::new(2, 2),
                visits: 0,
                winrate: 0.5,
                score_lead,
                pv: Vec::new(),
            }],
            ownership: Vec::new(),
        }
    }

    fn load_english(sgf: &str) -> ReviewApp {
        let mut app = ReviewApp::load(sgf).expect("valid sgf");
        // 既有断言使用英文文案；中文默认由 i18n 单元测试覆盖。
        app.set_language(Language::En);
        app
    }

    #[test]
    fn sgf_marks_are_rendered_for_the_current_node_only() {
        let mut app = load_english("(;FF[4]GM[1]SZ[9]TR[dd]LB[cc:A];B[ee]SQ[ff];W[gg])");
        assert_eq!(
            app.view().board.marks,
            vec![
                BoardMark::Label {
                    point: Point::new(2, 2),
                    text: String::from("A"),
                },
                BoardMark::Triangle(Point::new(3, 3)),
            ]
        );
        // 标记不向后继承：翻到下一手只剩该节点自己的方块。
        app.update(Event::Key(Key::Right));
        assert_eq!(
            app.view().board.marks,
            vec![BoardMark::Square(Point::new(5, 5))]
        );
        app.update(Event::Key(Key::Right));
        assert!(app.view().board.marks.is_empty());
    }

    #[test]
    fn chinese_review_panels_are_localized() {
        let mut app = ReviewApp::load(SAMPLE).expect("valid sgf");
        app.to_end();
        let view = app.view();
        let analysis = view.analysis.expect("analysis panel");
        assert_eq!(analysis.title, " 分析 ");
        assert!(
            analysis.lines[0].contains("浏览模式"),
            "{:?}",
            analysis.lines
        );
        assert!(
            view.status.lines[0].contains("复盘"),
            "{:?}",
            view.status.lines
        );
        assert!(view.sidebar.expect("sidebar").title.contains("手数"));
        assert!(app.status_line().contains("手 |"), "{}", app.status_line());

        app.update(Event::Key(Key::Coach));
        let coach = app.view().coach.expect("coach panel");
        assert_eq!(coach.title, " 教练 ");
        assert!(coach.lines[0].contains("准确率"), "{:?}", coach.lines);
    }

    #[test]
    fn review_move_numbers_follow_toggle_and_live_stones() {
        let mut app = ReviewApp::load(SAMPLE).expect("valid sgf");
        app.to_end();
        assert!(!app.show_move_numbers());
        let view = app.view();
        assert!(!view.board.show_move_numbers);
        assert_eq!(view.board.move_numbers.len(), 5);

        app.update(Event::Key(Key::ToggleMoveNumbers));
        assert!(app.show_move_numbers());
        let view = app.view();
        assert!(view.board.show_move_numbers);
        assert_eq!(view.board.move_numbers.len(), 5);

        // 初始空盘上没有任何棋子，历史落子点不应显示手数。
        assert!(line_move_numbers(&sample_moves(), &app.snapshots[0]).is_empty());
    }

    fn request_node(effects: Vec<Effect>) -> (u64, usize) {
        let request = take_request(effects);
        (request.id, request.states[0].move_number() as usize)
    }

    fn take_request(effects: Vec<Effect>) -> EngineRequest {
        effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Engine(request) => Some(request),
                _ => None,
            })
            .expect("expected an analysis request")
    }

    #[test]
    fn loads_japanese_handicap_with_setup() {
        let text = "(;FF[4]GM[1]SZ[19]KM[6.5]RU[Japanese]HA[3]AB[dd][pd][dp];W[pp];B[qq])";
        let mut app = load_english(text);
        assert_eq!(app.config().ruleset, Ruleset::Japanese);
        assert_eq!(app.current_state().setup().len(), 3);
        assert_eq!(app.current_state().to_move(), Color::White);
        assert_eq!(app.current_state().initial_to_move(), Color::White);
        assert_eq!(app.total(), 2);

        app.step_forward();
        assert_eq!(app.current_state().move_number(), 1);
        assert_eq!(app.current_state().to_move(), Color::Black);
        assert_eq!(
            app.current_state().board().get(Point::new(15, 15)),
            Some(Color::White)
        );
    }

    #[test]
    fn load_starts_at_zero_and_counts_all_moves() {
        let app = load_english(SAMPLE);
        assert_eq!(app.index(), 0);
        assert_eq!(app.total(), 5);
        assert!(app.is_start());
        assert!(!app.is_end());
        assert_eq!(app.current_move(), None);
        assert_eq!(app.current_state().move_number(), 0);
    }

    #[test]
    fn stepping_matches_replay_prefixes() {
        let mut app = load_english(SAMPLE);
        let moves = sample_moves();
        let config = app.config().clone();
        for i in 1..=moves.len() {
            app.step_forward();
            assert_eq!(app.index(), i);
            let expected = GameState::replay(config.clone(), &moves[..i]).expect("replay");
            assert_eq!(app.current_state().move_number(), expected.move_number());
            assert_eq!(app.current_state().captures(), expected.captures());
            assert_eq!(
                board_snapshot(app.current_state()),
                board_snapshot(&expected)
            );
            assert_eq!(app.current_move(), Some(moves[i - 1]));
        }
    }

    #[test]
    fn forward_at_end_and_back_at_start_are_clamped() {
        let mut app = load_english(SAMPLE);
        app.to_end();
        assert!(app.is_end());
        app.step_forward();
        assert_eq!(app.index(), 5);

        app.to_start();
        assert!(app.is_start());
        app.step_back();
        assert_eq!(app.index(), 0);

        app.step_forward();
        assert_eq!(app.index(), 1);
        app.step_back();
        assert_eq!(app.index(), 0);
    }

    #[test]
    fn to_start_and_to_end_jump_correctly() {
        let mut app = load_english(SAMPLE);
        app.to_end();
        assert_eq!(app.index(), 5);
        assert_eq!(app.current_state().move_number(), 5);
        app.to_start();
        assert_eq!(app.index(), 0);
        assert_eq!(app.current_state().move_number(), 0);
    }

    #[test]
    fn goto_clamps_and_reports_change() {
        let mut app = load_english(SAMPLE);
        assert!(app.goto(3));
        assert_eq!(app.index(), 3);
        assert_eq!(app.current_state().move_number(), 3);
        assert!(!app.goto(3), "同一位置不应报告变化");
        assert!(app.goto(99), "越界跳转应钳制到末手并报告变化");
        assert_eq!(app.index(), 5);
        assert!(!app.goto(99), "已在末手时不再报告变化");
        assert!(app.goto(0));
        assert_eq!(app.index(), 0);
    }

    #[test]
    fn set_cursor_clamps_to_board() {
        let mut app = load_english(SAMPLE);
        app.set_cursor(Point::new(3, 4));
        assert_eq!(app.cursor(), Point::new(3, 4));
        app.set_cursor(Point::new(99, 99));
        assert_eq!(app.cursor(), Point::new(8, 8));
    }

    #[test]
    fn status_line_reports_position_and_last_move() {
        let app = load_english(SAMPLE);
        assert_eq!(
            app.status_line(),
            "move 0/5 | Black to move | captures B 0 W 0 | last -- | komi 7.5"
        );

        let mut app = load_english(SAMPLE);
        app.to_end();
        assert_eq!(
            app.status_line(),
            "move 5/5 | White to move | captures B 0 W 0 | last C7 | komi 7.5"
        );
    }

    #[test]
    fn status_line_shows_pass() {
        let mut app = load_english("(;FF[4]GM[1]SZ[9]KM[7.5];B[ee];W[])");
        app.to_end();
        assert!(app.status_line().contains("last pass"));
    }

    #[test]
    fn chinese_is_default_for_review_panels() {
        let mut app = ReviewApp::load(SAMPLE).expect("valid sgf");
        app.to_end();
        let view = app.view();
        let analysis = view.analysis.expect("analysis panel");
        assert_eq!(analysis.title, " 分析 ");
        assert!(
            analysis.lines[0].contains("浏览模式"),
            "{:?}",
            analysis.lines
        );
        assert!(
            view.status.lines[0].contains("复盘"),
            "{:?}",
            view.status.lines
        );
        assert!(app.status_line().contains("手"), "{}", app.status_line());
        let sidebar = view.sidebar.expect("move sidebar");
        assert_eq!(sidebar.title, " 手数 ");
    }

    #[test]
    fn invalid_sgf_returns_error() {
        assert!(ReviewApp::load("garbage").is_err());
    }

    #[test]
    fn coordinate_toggle_keeps_position_and_view_in_sync() {
        let mut app = load_english(SAMPLE);
        app.step_forward();
        assert!(app.coordinates());
        assert!(app.view().board.coordinates);

        assert!(app.update(Event::Key(Key::ToggleCoordinates)).is_empty());
        assert!(!app.coordinates());
        assert!(!app.view().board.coordinates);
        assert_eq!(app.index(), 1);
        assert_eq!(app.current_state().move_number(), 1);
    }

    #[test]
    fn hint_and_undo_do_not_change_review_position() {
        let mut app = load_english(SAMPLE);
        app.step_forward();
        assert!(app.update(Event::Key(Key::Hint)).is_empty());
        assert!(app.update(Event::Key(Key::Undo)).is_empty());
        assert_eq!(app.index(), 1);
        assert_eq!(app.current_state().move_number(), 1);
    }

    #[test]
    fn navigation_mode_without_engine_emits_no_request() {
        let mut app = load_english(SAMPLE);
        let effects = app.update(Event::Key(Key::Right));
        assert!(effects.is_empty());
        let panel = app.view().analysis.expect("analysis panel");
        assert!(panel.lines[0].contains("navigation mode"));
        assert!(panel.lines[1].contains("move 1/5"));
        assert!(!app.analysis_enabled());
    }

    #[test]
    fn navigation_requests_analysis_when_enabled() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        let (id, node) = request_node(app.update(Event::Key(Key::Right)));
        assert_eq!(id, 0);
        assert_eq!(node, 1);
        assert_eq!(app.cached_nodes(), 0);

        // 在途请求不会重复发送。
        assert!(app.update(Event::Tick(Instant::now())).is_empty());

        app.update(Event::Engine(EngineEvent {
            id,
            result: Ok(EngineResponse::Analysis(analysis(0.5))),
        }));
        assert_eq!(app.cached_nodes(), 1);
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[0].contains("winrate B 50.0%"),
            "{:?}",
            panel.lines
        );
        assert!(panel.lines[1].contains("top C7"), "{:?}", panel.lines);
    }

    #[test]
    fn scan_result_is_upgraded_for_the_current_node() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        // 后台扫描先给了当前节点一份低预算结果；它只能临时展示，
        // 仍应再发一个完整预算请求。
        app.store_scan_analysis(0, analysis(0.5));
        let request = take_request(app.update(Event::Tick(Instant::now())));
        assert_eq!(request.kind, EngineKind::Analyze);
        assert_eq!(request.budget, ANALYSIS_BUDGET);
        assert_eq!(request.states[0].move_number(), 0);
    }

    #[test]
    fn changing_analysis_budget_requeues_current_node() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        let (stale_id, _) = request_node(app.update(Event::Tick(Instant::now())));
        let deep = Budget {
            visits: 0,
            time_ms: 8_000,
            threads: 1,
        };
        app.set_analysis_budget(deep);
        let request = take_request(app.update(Event::Tick(Instant::now())));
        assert_eq!(request.kind, EngineKind::Analyze);
        assert_eq!(request.budget, deep, "应按新强度重新分析当前节点");
        assert_ne!(request.id, stale_id, "旧预算的请求应被丢弃");

        app.update(Event::Engine(EngineEvent {
            id: stale_id,
            result: Ok(EngineResponse::Analysis(analysis(0.9))),
        }));
        assert_eq!(app.cached_nodes(), 0, "旧预算的迟到结果应丢弃");

        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(analysis(0.5))),
        }));
        assert_eq!(app.cached_nodes(), 1);
    }

    #[test]
    fn navigating_away_discards_stale_response() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        let (stale_id, _) = request_node(app.update(Event::Key(Key::Right)));
        let (fresh_id, node) = request_node(app.update(Event::Key(Key::Right)));
        assert_ne!(stale_id, fresh_id);
        assert_eq!(node, 2);

        app.update(Event::Engine(EngineEvent {
            id: stale_id,
            result: Ok(EngineResponse::Analysis(analysis(0.9))),
        }));
        assert_eq!(app.cached_nodes(), 0, "stale response must be dropped");

        app.update(Event::Engine(EngineEvent {
            id: fresh_id,
            result: Ok(EngineResponse::Analysis(analysis(0.4))),
        }));
        assert_eq!(app.cached_nodes(), 1);
    }

    #[test]
    fn deep_scan_walks_every_node_at_full_budget() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        let total = app.moves.len() + 1;
        assert!(app.can_deep_scan());
        app.start_deep_scan();
        assert_eq!(app.deep_scan_progress(), Some((0, total)));

        let mut effects = app.update(Event::Tick(Instant::now()));
        let mut processed = 0;
        while app.deep_scan_progress().is_some() {
            let request = take_request(effects);
            assert_eq!(request.kind, EngineKind::Analyze);
            assert_eq!(request.budget, ANALYSIS_BUDGET, "深扫应使用当前强度");
            assert_eq!(
                request.states[0].move_number() as usize,
                processed,
                "应从第 0 手依次向后"
            );
            processed += 1;
            // 深扫请求在途时，每帧的 Tick 不能另发交互或浅扫请求。
            let idle = app.update(Event::Tick(Instant::now()));
            assert!(
                !idle
                    .iter()
                    .any(|effect| matches!(effect, Effect::Engine(_))),
                "深扫在途时不应再发请求"
            );
            effects = app.update(Event::Engine(EngineEvent {
                id: request.id,
                result: Ok(EngineResponse::Analysis(analysis(0.5))),
            }));
            assert!(processed <= total, "深扫不应重复请求节点");
        }
        assert_eq!(processed, total);
        assert_eq!(app.cached_nodes(), total);
        assert!(!app.can_deep_scan(), "全部节点已有完整分析后按钮应消失");
    }

    #[test]
    fn navigating_stops_deep_scan_and_drops_late_result() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.start_deep_scan();
        let request = take_request(app.update(Event::Tick(Instant::now())));

        app.update(Event::Key(Key::Right));
        assert!(
            app.deep_scan_progress().is_none(),
            "手动换手应停止深扫，当前局面优先"
        );

        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(analysis(0.9))),
        }));
        assert_eq!(app.cached_nodes(), 0, "停止后迟到的深扫结果应丢弃");
    }

    #[test]
    fn cached_node_does_not_request_again() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        let (id, _) = request_node(app.update(Event::Key(Key::Right)));
        app.update(Event::Engine(EngineEvent {
            id,
            result: Ok(EngineResponse::Analysis(analysis(0.5))),
        }));
        app.update(Event::Key(Key::Left));
        assert!(app.update(Event::Key(Key::Right)).is_empty());
    }

    #[test]
    fn cache_evicts_oldest_at_limit() {
        let mut app = load_english(&long_sgf(65));
        app.enable_analysis();
        for node in 0..ANALYSIS_CACHE_LIMIT + 1 {
            app.store_analysis(node, analysis(0.5));
        }
        assert_eq!(app.cached_nodes(), ANALYSIS_CACHE_LIMIT);
        assert!(app.cached(0).is_none(), "oldest node must be evicted");
        assert!(app.cached(1).is_some());
        // 曲线历史不受详细缓存淘汰影响：65 个节点应全部保留。
        let panel = app.view().analysis.expect("panel");
        assert_eq!(panel.curve_nodes.len(), ANALYSIS_CACHE_LIMIT + 1);
        assert_eq!(panel.curve_nodes.first(), Some(&0));
        assert_eq!(
            panel.curve_nodes.last(),
            Some(&(ANALYSIS_CACHE_LIMIT as u32))
        );
        assert_eq!(panel.curve.len(), panel.curve_nodes.len());
        assert_eq!(panel.score_curve.len(), panel.curve_nodes.len());
    }

    #[test]
    fn branch_change_clears_curve_history() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.5));
        assert!(!app.view().analysis.expect("panel").curve_nodes.is_empty());
        app.reset_analysis();
        assert!(app.view().analysis.expect("panel").curve_nodes.is_empty());
    }

    #[test]
    fn loss_uses_adjacent_nodes_in_mover_perspective() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.6));
        app.store_analysis(1, analysis(0.55));
        app.update(Event::Key(Key::Right));

        let panel = app.view().analysis.expect("panel");
        assert!(panel.lines[0].contains("loss +15.0%"), "{:?}", panel.lines);
        // 黑方视角：节点 0 黑走 60%，节点 1 白走 55% → 黑 45%。
        assert_eq!(panel.curve, vec![0.6, 0.45]);
    }

    #[test]
    fn biggest_loss_tracks_worst_move_and_jumps() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.6));
        app.store_analysis(1, analysis(0.55));
        app.store_analysis(2, analysis(0.75));
        app.store_analysis(3, analysis(0.72));

        assert_eq!(app.biggest_loss().map(|(node, _)| node), Some(3));
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[2].contains("biggest loss -47.0% at move 3"),
            "{:?}",
            panel.lines
        );

        app.update(Event::Key(Key::Blunder));
        assert_eq!(app.index(), 3);
        assert_eq!(app.current_state().move_number(), 3);
    }

    #[test]
    fn background_scan_covers_all_nodes_with_low_budget() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();

        let mut request = take_request(app.update(Event::Tick(Instant::now())));
        assert_eq!(request.kind, EngineKind::Analyze);
        assert_eq!(request.states[0].move_number(), 0);
        assert_eq!(request.budget, ANALYSIS_BUDGET);
        request = take_request(app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(analysis(0.5))),
        })));

        let mut batches = Vec::new();
        loop {
            assert_eq!(request.kind, EngineKind::AnalyzeBatch);
            assert_eq!(request.budget, SCAN_BUDGET);
            batches.push(
                request
                    .states
                    .iter()
                    .map(|state| state.move_number())
                    .collect::<Vec<_>>(),
            );
            let results = request
                .states
                .iter()
                .map(|_| Ok(analysis(0.5)))
                .collect::<Vec<_>>();
            let effects = app.update(Event::Engine(EngineEvent {
                id: request.id,
                result: Ok(EngineResponse::Analyses(results)),
            }));
            let Some(next) = effects.into_iter().find_map(|effect| match effect {
                Effect::Engine(request) => Some(request),
                _ => None,
            }) else {
                break;
            };
            request = next;
        }

        assert_eq!(batches, vec![vec![1, 2, 3, 4, 5]]);
        assert_eq!(app.cached_nodes(), 6);
        let panel = app.view().analysis.expect("panel");
        assert!(panel.title.contains("scan 6/6"), "{:?}", panel.title);
        assert!(
            panel.title.contains("covers all analyzed"),
            "title must state the curve covers all analyzed nodes: {:?}",
            panel.title
        );
    }

    #[test]
    fn analysis_title_states_full_curve_coverage_in_chinese() {
        let mut app = ReviewApp::load(SAMPLE).expect("valid sgf");
        app.enable_analysis();
        let panel = app.view().analysis.expect("panel");
        assert!(panel.title.contains("扫描"), "{:?}", panel.title);
        assert!(
            panel.title.contains("覆盖全部已分析"),
            "title must state the curve covers all analyzed nodes: {:?}",
            panel.title
        );
    }

    #[test]
    fn background_scan_is_chunked() {
        let mut app = load_english(&long_sgf(SCAN_CHUNK * 2 + 5));
        app.enable_analysis();

        let mut request = take_request(app.update(Event::Tick(Instant::now())));
        request = take_request(app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(analysis(0.5))),
        })));
        let mut chunks = Vec::new();
        loop {
            let results = request
                .states
                .iter()
                .map(|_| Ok(analysis(0.5)))
                .collect::<Vec<_>>();
            chunks.push(request.states.len());
            let effects = app.update(Event::Engine(EngineEvent {
                id: request.id,
                result: Ok(EngineResponse::Analyses(results)),
            }));
            let Some(next) = effects.into_iter().find_map(|effect| match effect {
                Effect::Engine(request) => Some(request),
                _ => None,
            }) else {
                break;
            };
            request = next;
        }

        assert_eq!(chunks, vec![SCAN_CHUNK, SCAN_CHUNK, 5]);
    }

    #[test]
    fn navigation_preempts_scan_after_inflight_request() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();

        let first = take_request(app.update(Event::Tick(Instant::now())));
        let scan = take_request(app.update(Event::Engine(EngineEvent {
            id: first.id,
            result: Ok(EngineResponse::Analysis(analysis(0.5))),
        })));
        assert_eq!(scan.kind, EngineKind::AnalyzeBatch);
        assert_eq!(scan.states[0].move_number(), 1);
        assert_eq!(scan.budget, SCAN_BUDGET);

        // 扫描在途时导航：先等扫描返回，再优先分析当前节点。
        app.update(Event::Key(Key::Right));
        app.update(Event::Key(Key::Right));
        let next = take_request(app.update(Event::Engine(EngineEvent {
            id: scan.id,
            result: Ok(EngineResponse::Analyses(vec![Ok(analysis(0.6))])),
        })));
        assert_eq!(next.kind, EngineKind::Analyze);
        assert_eq!(next.states[0].move_number(), 2);
        assert_eq!(next.budget, ANALYSIS_BUDGET);
    }

    #[test]
    fn biggest_loss_ignores_gains_and_keeps_position() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        // 0.7 → 0.2 表示行棋方胜率上升，不构成失误。
        app.store_analysis(0, analysis(0.7));
        app.store_analysis(1, analysis(0.2));

        assert!(app.biggest_loss().is_none());
        app.update(Event::Key(Key::Blunder));
        assert_eq!(app.index(), 0);
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[2].contains("biggest loss --"),
            "{:?}",
            panel.lines
        );
    }

    #[test]
    fn view_shows_review_status_and_sidebar_prefix() {
        let mut app = load_english(SAMPLE);
        let start = app.view();
        assert!(start.sidebar.is_none());
        let start_list = start.move_list.expect("move list");
        assert_eq!(start_list.items.len(), 5);
        assert!(start_list.items.iter().all(|item| !item.highlight));
        assert!(start.status.lines[0].contains("review"));
        assert_eq!(start.board.cursor, Some(Point::new(4, 4)));

        app.to_end();
        let end = app.view();
        let sidebar = end.sidebar.expect("sidebar");
        assert_eq!(sidebar.items.len(), 5);
        assert!(sidebar.items[4].highlight);
        let list = end.move_list.expect("move list");
        assert_eq!(list.items.len(), 5);
        assert_eq!(list.items[0].number, 1);
        assert_eq!(list.items[0].text, "1. E5");
        assert_eq!(list.items[4].text, "5. C7");
        assert!(list.items[4].highlight);
        assert!(list.items[..4].iter().all(|item| !item.highlight));
        assert!(end.status.lines[2].contains("move 5/5"));
    }

    #[test]
    fn branch_tree_switches_siblings_and_preserves_comments() {
        let text = "(;B[aa](;W[bb]C[var1])(;W[cc]C[var2]))";
        let mut app = load_english(text);
        assert_eq!(app.total(), 2, "main line follows the first child");
        app.to_end();
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(1, 1))));
        assert_eq!(app.branch_indicator().as_deref(), Some("branch 1/2"));
        assert!(app.status_line().contains("branch 1/2"));
        assert_eq!(app.current_comment(), Some("var1"));

        app.update(Event::Key(Key::BranchNext));
        assert_eq!(app.index(), 2);
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(2, 2))));
        assert_eq!(app.branch_indicator().as_deref(), Some("branch 2/2"));
        assert_eq!(app.current_comment(), Some("var2"));

        app.update(Event::Key(Key::BranchPrev));
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(1, 1))));
        assert_eq!(app.current_comment(), Some("var1"));
    }

    #[test]
    fn promoting_variation_reorders_main_line_without_moving_position() {
        let mut app = load_english("(;B[aa](;W[bb])(;W[cc]))");
        app.to_end();
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(1, 1))));
        app.update(Event::Key(Key::BranchNext));
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(2, 2))));
        assert!(!app.is_main_line());

        let before = app.current_state().history().to_vec();
        assert!(app.promote_current_line());
        assert!(app.is_main_line());
        assert_eq!(
            app.current_state().history().to_vec(),
            before,
            "提升只调整顺序，当前局面不变"
        );
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(2, 2))));
        assert!(!app.promote_current_line(), "已是主线时不再调整");

        // 主线默认顺序已经改变：从根直接走到第 2 手是原来的变化。
        app.goto(0);
        app.goto(2);
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(2, 2))));
        assert_eq!(app.branch_indicator().as_deref(), Some("branch 1/2"));
    }

    #[test]
    fn promoting_keeps_deeper_variation_selection() {
        let mut app = load_english("(;B[aa](;W[bb];B[dd])(;W[cc];B[ee]))");
        app.to_end();
        app.goto(2);
        app.update(Event::Key(Key::BranchNext));
        app.to_end();
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(4, 4))));
        assert_eq!(app.path, vec![1, 0]);

        let before = app.current_state().history().to_vec();
        assert!(app.promote_current_line());
        assert_eq!(app.path, vec![0, 0], "深层路径的下标保持不变");
        assert_eq!(app.current_state().history().to_vec(), before);
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(4, 4))));
    }

    #[test]
    fn mark_tool_toggles_and_replaces_marks() {
        let mut app = load_english("(;B[aa])");
        app.to_end();
        let point = Point::new(3, 3);
        assert!(!app.toggle_mark(point), "未选工具时不改标记");

        app.set_mark_tool(Some(MarkTool::Triangle));
        assert!(app.toggle_mark(point));
        assert_eq!(current_marks(&app), vec![Mark::Triangle(point)]);
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(0, 0))));

        // 同型再点删除。
        assert!(app.toggle_mark(point));
        assert!(current_marks(&app).is_empty());

        // 异型替换而不是叠加。
        app.set_mark_tool(Some(MarkTool::Square));
        assert!(app.toggle_mark(point));
        app.set_mark_tool(Some(MarkTool::Cross));
        assert!(app.toggle_mark(point));
        assert_eq!(current_marks(&app), vec![Mark::Cross(point)]);

        // 越界不落标记。
        assert!(!app.toggle_mark(Point::new(19, 3)));
    }

    #[test]
    fn label_mark_requires_text_and_is_written_to_sgf() {
        let mut app = load_english("(;B[aa])");
        app.to_end();
        app.set_mark_tool(Some(MarkTool::Label));
        app.set_label_text("  ");
        assert!(!app.toggle_mark(Point::new(4, 4)));
        assert!(current_marks(&app).is_empty());
        assert_eq!(app.notice(), Some("enter a label first"));

        app.set_label_text("劫");
        assert!(app.toggle_mark(Point::new(4, 4)));
        assert_eq!(
            current_marks(&app),
            vec![Mark::Label {
                point: Point::new(4, 4),
                text: String::from("劫"),
            }]
        );
        let sgf = weiqi_sgf::write_tree(&app.tree);
        assert!(sgf.contains("LB[ee:劫]"), "{sgf}");

        // 右键清除；没有标记时返回 false。
        assert!(app.clear_mark(Point::new(4, 4)));
        assert!(!app.clear_mark(Point::new(4, 4)));

        // Esc 退出标记模式，工具状态不写进棋谱。
        app.set_mark_tool(Some(MarkTool::Cross));
        app.update(Event::Key(Key::Cancel));
        assert_eq!(app.mark_tool(), None);
    }

    #[test]
    fn review_move_list_shows_accuracy_and_losses() {
        let mut app = load_english("(;B[aa];W[bb];B[cc])");
        app.losses[1] = Some(0.01);
        app.losses[2] = Some(0.06);
        app.losses[3] = Some(0.13);

        assert_eq!(
            app.move_accuracy()
                .map(|(accuracy, count)| (accuracy.round(), count)),
            Some((93.0, 3))
        );
        let view = app.view();
        let list = view.move_list.expect("move list");
        assert!(list.title.contains("93%"), "{}", list.title);
        assert!(list.title.contains("Move list"), "{}", list.title);
        assert!(list.items[1].text.starts_with("2. "));
        assert!(list.items[1].text.ends_with(" ?"));
        assert!(list.items[2].text.ends_with(" ??"));
        assert_eq!(list.items[2].loss, Some(0.13));

        // 没有分析数据时标题保持原样。
        let fresh = load_english("(;B[aa];W[bb])");
        assert_eq!(fresh.move_accuracy(), None);
        let list = fresh.view().move_list.expect("move list");
        assert!(!list.title.contains('%'));
    }

    #[test]
    fn practice_prefers_current_issue_over_global_biggest_loss() {
        let mut app = load_english("(;B[aa];W[bb];B[cc];W[dd];B[ee])");
        app.losses[2] = Some(0.03);
        app.losses[5] = Some(0.25);

        app.goto(2);
        assert_eq!(app.current_issue(), Some((2, 0.03)));
        app.update(Event::Key(Key::Practice));
        assert_eq!(app.practice.as_ref().map(|p| p.issue_node), Some(2));

        // 当前手不是问题手时回退到全局限度最大的手。
        app.update(Event::Key(Key::Cancel));
        app.goto(3);
        assert_eq!(app.current_issue(), None);
        app.update(Event::Key(Key::Practice));
        assert_eq!(app.practice.as_ref().map(|p| p.issue_node), Some(5));
    }

    #[test]
    fn coach_issues_expose_ordered_rows_for_gui() {
        let mut app = load_english("(;B[aa];W[bb];B[cc];W[dd];B[ee])");
        app.losses[2] = Some(0.15);
        app.losses[5] = Some(0.25);
        app.coach_visible = true;

        let issues = app.coach_issues();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(issues[0].node, 5, "按损失从大到小");
        assert!(issues[0].loss > issues[1].loss);
        assert!(!issues[0].explanation.is_empty());

        // TUI 的文本面板保持原有三行结构，GUI 只把问题手换成可点击行。
        let panel = app.view().coach.expect("coach panel");
        assert!(panel.lines[0].contains("accuracy"));
        assert!(panel.lines.iter().any(|line| line.contains("m5")));
        assert_eq!(app.coach_issues().len(), 2);
    }

    #[test]
    fn coach_counts_are_sorted_for_distribution_bar() {
        let mut app = load_english("(;B[aa];W[bb];B[cc];W[dd];B[ee])");
        app.losses[2] = Some(0.15);
        app.losses[4] = Some(0.12);
        app.losses[5] = Some(0.25);

        let counts = app.coach_counts();
        let total: u32 = counts.iter().map(|(_, count)| count).sum();
        assert_eq!(total, 3);
        assert_eq!(counts[0].0, ErrorKind::EndgameOrder);
        assert_eq!(counts[0].1, 2);
        assert!(counts.windows(2).all(|pair| pair[0].1 >= pair[1].1));
    }

    #[test]
    fn metadata_edits_flow_into_save_effect() {
        let mut app = load_english("(;B[aa];W[bb])");
        let mut meta = app.metadata().clone();
        meta.black_name = Some(String::from("Lee"));
        meta.white_name = Some(String::from("Cho"));
        meta.date = Some(String::from("2026-12-01"));
        meta.result = Some(String::from("B+R"));
        app.set_metadata(meta);
        assert_eq!(app.metadata().white_name.as_deref(), Some("Cho"));

        app.set_save_path(Some(std::path::PathBuf::from("out.sgf")));
        let effects = app.save_effect();
        let Effect::SaveSgfTree { metadata, .. } = &effects[0] else {
            panic!("expected SaveSgfTree");
        };
        assert_eq!(metadata.black_name.as_deref(), Some("Lee"));
        assert_eq!(metadata.result.as_deref(), Some("B+R"));
        assert_eq!(metadata.date.as_deref(), Some("2026-12-01"));
    }

    #[test]
    fn komi_and_ruleset_flow_into_saved_tree() {
        let mut app = load_english("(;B[aa];W[bb])");
        app.set_komi(6.5);
        app.set_ruleset(Ruleset::Japanese);
        assert!((app.komi() - 6.5).abs() < f32::EPSILON);
        assert_eq!(app.ruleset(), Ruleset::Japanese);
        // 状态栏读的是 `config`，两处必须同步。
        assert!((app.config.komi - 6.5).abs() < f32::EPSILON);
        assert_eq!(app.config.ruleset, Ruleset::Japanese);

        app.set_save_path(Some(PathBuf::from("out.sgf")));
        let effects = app.save_effect();
        let Effect::SaveSgfTree { tree, .. } = &effects[0] else {
            panic!("expected SaveSgfTree");
        };
        assert!((tree.config.komi - 6.5).abs() < f32::EPSILON);
        assert_eq!(tree.config.ruleset, Ruleset::Japanese);

        let text = weiqi_sgf::write_tree(tree);
        assert!(text.contains("KM[6.5]"), "{text}");
        assert!(text.contains("RU[Japanese]"), "{text}");
    }

    #[test]
    fn komi_and_ruleset_edits_reach_every_state_snapshot() {
        let mut app = load_english("(;B[aa];W[bb])");
        app.set_komi(6.5);
        app.set_ruleset(Ruleset::Japanese);

        assert!((app.current_state().config().komi - 6.5).abs() < f32::EPSILON);
        assert_eq!(app.current_state().config().ruleset, Ruleset::Japanese);
        // 「从这手续弈」克隆的是快照，任何一手都必须带上新配置。
        for (index, state) in app.snapshots.iter().enumerate() {
            assert!(
                (state.config().komi - 6.5).abs() < f32::EPSILON,
                "snapshot {index} komi"
            );
            assert_eq!(
                state.config().ruleset,
                Ruleset::Japanese,
                "snapshot {index} ruleset"
            );
        }
    }

    #[test]
    fn komi_edits_round_to_half_point_and_ignore_nan() {
        let mut app = load_english("(;B[aa];W[bb])");
        app.set_komi(6.3);
        assert!((app.komi() - 6.5).abs() < f32::EPSILON, "6.3 → 6.5");
        app.set_komi(120.0);
        assert!((app.komi() - 100.0).abs() < f32::EPSILON, "上限 100");
        app.set_komi(-3.0);
        assert!(app.komi().abs() < f32::EPSILON, "下限 0");
        app.set_komi(f32::NAN);
        assert!(app.komi().abs() < f32::EPSILON, "NaN 不应改动贴目");
        assert!((app.config.komi - app.komi()).abs() < f32::EPSILON);
    }

    fn current_marks(app: &ReviewApp) -> Vec<Mark> {
        let depth = app.depth_at_index(app.index);
        app.nodes_on_line()[depth].marks.clone()
    }

    #[test]
    fn players_line_uses_sgf_names() {
        let both = load_english("(;GM[1]FF[4]SZ[19]PB[Shin Jinseo]PW[Ke Jie]B[aa];W[bb])");
        assert_eq!(
            both.players_line().as_deref(),
            Some("Black Shin Jinseo · White Ke Jie")
        );
        let one = load_english("(;GM[1]FF[4]SZ[19]PW[Ke Jie]B[aa];W[bb])");
        assert_eq!(one.players_line().as_deref(), Some("White Ke Jie"));
        let none = load_english("(;GM[1]FF[4]SZ[19]B[aa];W[bb])");
        assert!(none.players_line().is_none());
        let blank = load_english("(;GM[1]FF[4]SZ[19]PB[  ]PW[]B[aa];W[bb])");
        assert!(blank.players_line().is_none(), "空白名字不展示");
        // 热座存档的 PB/PW 与颜色同名时不要重复成「Black Black」。
        let hotseat = load_english("(;GM[1]FF[4]SZ[9]PB[Black]PW[White]B[ee])");
        assert_eq!(hotseat.players_line().as_deref(), Some("Black · White"));
        // 中文界面（默认语言）同样不应出现「黑 Black」。
        let hotseat_zh =
            ReviewApp::load("(;GM[1]FF[4]SZ[9]PB[Black]PW[White]B[ee])").expect("valid sgf");
        assert_eq!(hotseat_zh.players_line().as_deref(), Some("黑 · 白"));
        // 本机存档写入的是档位 id 与 `Human` 标记，按当前语言换成展示名。
        let saved_zh = ReviewApp::load("(;GM[1]FF[4]SZ[19]PB[Human]PW[dan_1d]B[aa];W[bb])")
            .expect("valid sgf");
        assert_eq!(
            saved_zh.players_line().as_deref(),
            Some("黑 人类 · 白 初段 (1d)")
        );
        let saved_en = load_english("(;GM[1]FF[4]SZ[19]PB[Human]PW[dan_1d]B[aa];W[bb])");
        assert_eq!(
            saved_en.players_line().as_deref(),
            Some("Black Human · White 1 dan")
        );
    }

    #[test]
    fn branch_points_mark_each_variation_start() {
        let mut app = load_english("(;B[aa](;W[bb](;B[cc])(;B[dd]))(;W[ee]))");
        assert_eq!(app.branch_points(), vec![2, 3]);
        app.to_end();
        assert_eq!(app.branch_points(), vec![2, 3], "与当前手位置无关");

        let plain = load_english("(;B[aa];W[bb];B[cc])");
        assert!(plain.branch_points().is_empty());
        let root_branch = load_english("(;B[aa](;W[bb])(;W[cc]))");
        assert_eq!(root_branch.branch_points(), vec![2]);
    }

    #[test]
    fn top_losses_filters_noise_and_orders() {
        let losses = vec![
            None,
            Some(0.05),
            None,
            Some(0.31),
            Some(0.012),
            Some(0.2),
            Some(0.05),
        ];
        assert_eq!(top_losses(&losses, 2), vec![(3, 0.31), (5, 0.2)]);
        assert_eq!(
            top_losses(&losses, 10),
            vec![(3, 0.31), (5, 0.2), (1, 0.05), (6, 0.05)],
            "2% 以下被过滤，同亏损按手数升序"
        );
        assert!(top_losses(&losses, 0).is_empty());
        assert!(top_losses(&[None, Some(0.01)], 3).is_empty());
    }

    #[test]
    fn sibling_branches_list_labels_and_jump_directly() {
        let mut app = load_english("(;B[aa](;W[bb]C[var1])(;W[cc]C[var2])(;W[dd]))");
        assert!(app.sibling_branches().is_empty(), "root has no siblings");
        app.to_end();
        let branches = app.sibling_branches();
        assert_eq!(branches.len(), 3);
        assert_eq!(branches[0].label, "B18");
        assert!(branches[0].current);
        assert_eq!(branches[0].comment.as_deref(), Some("var1"));
        assert_eq!(branches[1].label, "C17");
        assert!(!branches[1].current);
        assert_eq!(branches[1].comment.as_deref(), Some("var2"));
        assert_eq!(branches[2].label, "D16");
        assert!(branches[2].comment.is_none());

        assert!(app.goto_sibling(1));
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(2, 2))));
        assert_eq!(app.branch_indicator().as_deref(), Some("branch 2/3"));
        assert!(app.sibling_branches()[1].current);
        // 已在当前分支 / 越界都不做无谓的重建。
        assert!(!app.goto_sibling(1));
        assert!(!app.goto_sibling(9));
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(2, 2))));

        assert!(app.goto_sibling(2));
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(3, 3))));
        assert_eq!(app.branch_indicator().as_deref(), Some("branch 3/3"));
    }

    #[test]
    fn enter_plays_variation_and_saves_tree_with_branches() {
        let text = "(;B[aa](;W[bb]C[var1])(;W[cc]C[var2]))";
        let mut app = load_english(text);
        app.enable_analysis();
        app.step_forward();
        assert_eq!(app.index(), 1);
        app.cursor = Point::new(5, 5);
        let effects = app.update(Event::Key(Key::Enter));
        assert_eq!(app.index(), 2);
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(5, 5))));
        assert_eq!(app.branch_indicator().as_deref(), Some("branch 3/3"));
        // 新变化会触发一次当前节点分析请求。
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(_)))
        );

        app.set_save_path(Some(PathBuf::from("review.sgf")));
        let tree = app
            .update(Event::Key(Key::Save))
            .into_iter()
            .find_map(|effect| match effect {
                Effect::SaveSgfTree { tree, .. } => Some(tree),
                _ => None,
            })
            .expect("save tree effect");
        assert_eq!(tree.root.children.len(), 3);
        assert_eq!(tree.root.children[0].comment.as_deref(), Some("var1"));
        assert_eq!(tree.root.children[1].comment.as_deref(), Some("var2"));

        let text = weiqi_sgf::write_tree(&tree);
        let reloaded = load_english(&text);
        assert_eq!(reloaded.tree().root.children.len(), 3);
        assert_eq!(
            reloaded.tree().root.children[0].comment.as_deref(),
            Some("var1")
        );
        assert_eq!(
            reloaded.tree().root.children[1].comment.as_deref(),
            Some("var2")
        );
        assert_eq!(
            reloaded.tree().root.children[2].mv,
            Some(Move::Play(Point::new(5, 5)))
        );
    }

    #[test]
    fn delete_removes_variation_subtree_and_undo_restores_it() {
        let text = "(;GM[1]FF[4]SZ[9];B[aa];W[bb]C[main](;B[dd]C[deep];W[ee])(;B[cc]C[alt]))";
        let mut app = load_english(text);
        app.set_save_path(Some(PathBuf::from("review.sgf")));
        assert_eq!(app.total(), 4);
        app.goto(3);
        assert!(app.can_delete());
        assert!(!app.can_undo_delete());

        app.update(Event::Key(Key::DeleteNode));
        assert_eq!(app.total(), 2, "第 3 手及其后的第 4 手一并删除");
        assert_eq!(app.index(), 2);
        assert!(
            app.notice()
                .is_some_and(|notice| notice.contains("deleted move 3"))
        );
        let parent = &app.tree().root.children[0].children[0];
        assert_eq!(parent.children.len(), 1, "兄弟变化 B[cc] 保留");
        assert_eq!(parent.children[0].comment.as_deref(), Some("alt"));

        // 删除后的保存结果不含被删节点与其子分支。
        let tree = app
            .update(Event::Key(Key::Save))
            .into_iter()
            .find_map(|effect| match effect {
                Effect::SaveSgfTree { tree, .. } => Some(tree),
                _ => None,
            })
            .expect("save tree effect");
        let saved = &tree.root.children[0].children[0].children[0];
        assert_eq!(saved.mv, Some(Move::Play(Point::new(2, 2))));
        assert!(saved.children.is_empty());

        assert!(app.can_undo_delete());
        app.update(Event::Key(Key::Undo));
        assert_eq!(app.total(), 4);
        assert_eq!(app.index(), 3);
        assert!(
            app.notice()
                .is_some_and(|notice| notice.contains("restored"))
        );
        let restored = &app.tree().root.children[0].children[0].children[0];
        assert_eq!(restored.comment.as_deref(), Some("deep"));
        assert_eq!(restored.children[0].mv, Some(Move::Play(Point::new(4, 4))));
        assert!(!app.can_undo_delete());
    }

    #[test]
    fn delete_at_start_is_rejected_without_changing_tree() {
        let mut app = load_english(SAMPLE);
        assert_eq!(app.index(), 0);
        assert!(!app.can_delete());
        app.update(Event::Key(Key::DeleteNode));
        assert_eq!(app.total(), 5);
        assert_eq!(app.index(), 0);
        assert!(
            app.notice()
                .is_some_and(|notice| notice.contains("nothing to delete"))
        );
        assert!(app.tree().root.children[0].children[0].children.len() == 1);
    }

    #[test]
    fn second_delete_only_undoes_the_last_one() {
        let text = "(;GM[1]FF[4]SZ[9];B[aa];W[bb]C[main](;B[dd]C[deep];W[ee])(;B[cc]C[alt]))";
        let mut app = load_english(text);
        app.to_end();
        app.update(Event::Key(Key::DeleteNode));
        assert_eq!(app.total(), 3, "先删末手 W[ee]");
        app.update(Event::Key(Key::DeleteNode));
        assert_eq!(app.total(), 2, "再删 B[dd]");
        app.update(Event::Key(Key::Undo));
        assert_eq!(app.total(), 3, "只恢复 B[dd]，W[ee] 已永久删除");
        assert!(!app.can_undo_delete());
        app.update(Event::Key(Key::Undo));
        assert_eq!(app.total(), 3);
        assert!(
            app.notice()
                .is_some_and(|notice| notice.contains("nothing to undo"))
        );
    }

    #[test]
    fn deleting_root_move_clears_line_and_undo_restores_it() {
        let mut app = load_english("(;GM[1]FF[4]SZ[9];B[aa];W[bb])");
        assert_eq!(app.total(), 2);
        app.step_forward();
        assert_eq!(app.index(), 1);
        assert!(app.can_delete(), "根节点就是第一手，也应可删");
        app.update(Event::Key(Key::DeleteNode));
        assert_eq!(app.total(), 0);
        assert_eq!(app.index(), 0);
        app.update(Event::Key(Key::Undo));
        assert_eq!(app.total(), 2);
        assert_eq!(app.index(), 1);
        assert_eq!(app.current_move(), Some(Move::Play(Point::new(0, 0))));
    }

    #[test]
    fn comment_edit_updates_current_node_only_and_saves() {
        let text = "(;GM[1]FF[4]SZ[9];B[aa]C[first];W[bb])";
        let mut app = load_english(text);
        app.set_save_path(Some(PathBuf::from("review.sgf")));
        app.goto(2);
        assert_eq!(app.current_comment(), None);
        app.set_current_comment("  too slow\r\nnext line\n");
        assert_eq!(app.current_comment(), Some("  too slow\nnext line"));
        assert!(
            app.status_line().contains("comment too slow next line"),
            "状态行把注释压成单行：{}",
            app.status_line()
        );
        app.goto(1);
        assert_eq!(app.current_comment(), Some("first"), "其它节点注释不受影响");

        let tree = app
            .update(Event::Key(Key::Save))
            .into_iter()
            .find_map(|effect| match effect {
                Effect::SaveSgfTree { tree, .. } => Some(tree),
                _ => None,
            })
            .expect("save tree effect");
        assert_eq!(tree.root.children[0].comment.as_deref(), Some("first"));
        assert_eq!(
            tree.root.children[0].children[0].comment.as_deref(),
            Some("  too slow\nnext line")
        );
        let reloaded = load_english(&weiqi_sgf::write_tree(&tree));
        assert_eq!(
            reloaded.tree().root.children[0].children[0]
                .comment
                .as_deref(),
            Some("  too slow\nnext line"),
            "保存后的 SGF 往返保留注释"
        );

        app.goto(2);
        app.set_current_comment("   \n");
        assert_eq!(app.current_comment(), None, "空白注释清空节点");
    }

    #[test]
    fn illegal_variation_is_rejected_without_changing_position() {
        let mut app = load_english(SAMPLE);
        app.to_end();
        app.cursor = Point::new(4, 4);
        let total = app.total();
        app.update(Event::Key(Key::Enter));
        assert_eq!(app.total(), total);
        assert_eq!(app.index(), 5);
        assert!(
            app.notice()
                .unwrap_or_default()
                .contains("illegal variation")
        );
        assert_eq!(app.branch_indicator(), None);
    }

    #[test]
    fn cursor_moves_with_arrows_and_is_clamped() {
        let mut app = load_english(SAMPLE);
        assert_eq!(app.cursor(), Point::new(4, 4));
        app.update(Event::Key(Key::Up));
        assert_eq!(app.cursor(), Point::new(4, 3));
        app.update(Event::Key(Key::CursorLeft));
        assert_eq!(app.cursor(), Point::new(3, 3));
        for _ in 0..20 {
            app.update(Event::Key(Key::CursorRight));
            app.update(Event::Key(Key::CursorDown));
        }
        assert_eq!(app.cursor(), Point::new(8, 8));
        assert_eq!(app.index(), 0, "cursor movement must not navigate");
    }

    #[test]
    fn analysis_panel_shows_pv_score_and_score_curve() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(
            0,
            Analysis {
                winrate: 0.6,
                score_lead: 3.0,
                candidates: vec![Candidate {
                    point: Point::new(2, 2),
                    visits: 80,
                    winrate: 0.6,
                    score_lead: 3.0,
                    pv: vec![Point::new(0, 0), Point::new(1, 1), Point::new(2, 2)],
                }],
                ownership: Vec::new(),
            },
        );
        let panel = app.view().analysis.expect("panel");
        assert!(panel.lines[0].contains("score B +3.0"), "{:?}", panel.lines);
        assert!(panel.lines[1].contains("pv A9 B8 C7"), "{:?}", panel.lines);
        assert_eq!(panel.candidates.len(), 1);
        assert_eq!(panel.candidates[0].point, Point::new(2, 2));
        assert_eq!(panel.candidates[0].rank, 1);
        assert_eq!(panel.candidates[0].summary, "C7 60.0%");
        assert_eq!(panel.candidates[0].pv, "A9 B8 C7");
        assert_eq!(
            panel.candidates[0].pv_points,
            vec![Point::new(0, 0), Point::new(1, 1), Point::new(2, 2)]
        );
        assert_eq!(panel.candidate_line, Some(1));
        assert_eq!(panel.score_curve, vec![3.0]);
        assert_eq!(panel.curve_nodes, vec![0]);

        let board = app.view().board;
        assert_eq!(board.candidates.len(), 1, "复盘棋盘应标出候选");
        assert_eq!(board.candidates[0].point, Point::new(2, 2));
        assert_eq!(board.candidates[0].rank, 1);
        assert_eq!(board.candidates[0].winrate, Some(0.6));
    }

    #[test]
    fn perspective_toggle_flips_engine_readouts_and_curves() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(
            0,
            Analysis {
                winrate: 0.6,
                score_lead: 3.0,
                candidates: vec![Candidate {
                    point: Point::new(2, 2),
                    visits: 80,
                    winrate: 0.55,
                    score_lead: 2.0,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            },
        );
        assert_eq!(app.perspective(), Color::Black);

        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[0].contains("winrate B 60.0%"),
            "{:?}",
            panel.lines
        );
        assert!(panel.lines[0].contains("score B +3.0"), "{:?}", panel.lines);
        assert_eq!(panel.candidates[0].summary, "C7 55.0%");
        assert_eq!(panel.curve, vec![0.6]);
        assert_eq!(panel.score_curve, vec![3.0]);
        assert_eq!(app.view().board.candidates[0].winrate, Some(0.55));

        app.update(Event::Key(Key::TogglePerspective));
        assert_eq!(app.perspective(), Color::White);
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[0].contains("winrate W 40.0%"),
            "{:?}",
            panel.lines
        );
        assert!(panel.lines[0].contains("score W -3.0"), "{:?}", panel.lines);
        assert_eq!(panel.candidates[0].summary, "C7 45.0%");
        assert!((panel.curve[0] - 0.4).abs() < 1e-6, "{:?}", panel.curve);
        assert_eq!(panel.score_curve, vec![-3.0]);
        let board = app.view().board;
        assert!((board.candidates[0].winrate.expect("winrate") - 0.45).abs() < 1e-6);
        assert_eq!(board.candidates[0].score_lead, Some(-2.0));
        assert_eq!(app.move_loss(), None, "视角不影响损失");

        // 导航不重置视角。
        app.update(Event::Key(Key::Right));
        assert_eq!(app.perspective(), Color::White);
    }

    #[test]
    fn perspective_flips_white_to_move_positions_and_restores() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(
            1,
            Analysis {
                winrate: 0.7,
                score_lead: 3.0,
                candidates: vec![Candidate {
                    point: Point::new(3, 3),
                    visits: 60,
                    winrate: 0.7,
                    score_lead: 3.0,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            },
        );
        app.goto(1);
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[0].contains("winrate B 30.0%"),
            "{:?}",
            panel.lines
        );
        assert!(panel.lines[0].contains("score B -3.0"), "{:?}", panel.lines);

        app.update(Event::Key(Key::TogglePerspective));
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[0].contains("winrate W 70.0%"),
            "{:?}",
            panel.lines
        );
        assert!(panel.lines[0].contains("score W +3.0"), "{:?}", panel.lines);

        app.update(Event::Key(Key::TogglePerspective));
        assert_eq!(app.perspective(), Color::Black);
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[0].contains("winrate B 30.0%"),
            "{:?}",
            panel.lines
        );
    }

    #[test]
    fn heuristic_analysis_labels_scores_instead_of_fake_winrate() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(
            0,
            Analysis {
                winrate: 0.5,
                score_lead: 16.0,
                candidates: vec![Candidate {
                    point: Point::new(2, 2),
                    visits: 0,
                    winrate: 0.5,
                    score_lead: 16.0,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            },
        );
        let panel = app.view().analysis.expect("panel");
        assert!(
            panel.lines[0].contains("heuristic analysis"),
            "{:?}",
            panel.lines
        );
        assert!(
            !panel.lines[0].contains("50.0%"),
            "启发分析不应伪装成 50% 胜率：{:?}",
            panel.lines
        );
        assert!(panel.lines[1].contains("heur +16.0"), "{:?}", panel.lines);
        assert_eq!(panel.candidates[0].summary, "C7 heur +16.0");
        assert!(panel.heuristic);
        assert!(
            panel.curve.is_empty(),
            "启发分析不得生成胜率曲线：{:?}",
            panel.curve
        );
        assert_eq!(panel.score_curve, vec![16.0]);
        assert_eq!(panel.curve_nodes, vec![0]);
        assert!(
            panel
                .title
                .contains("heuristic analysis has no winrate curve"),
            "{:?}",
            panel.title
        );
    }

    #[test]
    fn heuristic_curve_stays_separate_from_engine_winrate() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.6));
        app.store_analysis(
            1,
            Analysis {
                winrate: 0.5,
                score_lead: 4.0,
                candidates: vec![Candidate {
                    point: Point::new(3, 3),
                    visits: 0,
                    winrate: 0.5,
                    score_lead: 4.0,
                    pv: Vec::new(),
                }],
                ownership: Vec::new(),
            },
        );

        // 节点 0 是引擎结果：胜率曲线正常，启发采样不得混入。
        let panel = app.view().analysis.expect("panel");
        assert!(!panel.heuristic);
        assert_eq!(panel.curve_nodes, vec![0]);
        assert_eq!(panel.curve, vec![0.6]);
        assert_eq!(panel.score_curve, vec![1.0]);

        // 节点 1 是启发结果：只显示启发分，胜率曲线为空。
        app.update(Event::Key(Key::Right));
        let panel = app.view().analysis.expect("panel");
        assert!(panel.heuristic);
        assert_eq!(panel.curve_nodes, vec![1]);
        assert!(panel.curve.is_empty(), "{:?}", panel.curve);
        // 白方行棋，黑方视角的启发分取反。
        assert_eq!(panel.score_curve, vec![-4.0]);
    }

    #[test]
    fn heuristic_analysis_does_not_fake_coach_accuracy() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        for node in 0..=2 {
            app.store_analysis(node, heuristic_analysis(4.0));
        }

        assert_eq!(app.biggest_loss(), None, "启发分析没有胜率，不能产生损失");
        assert!(app.key_moves(3).is_empty(), "关键手不能来自启发胜率");
        assert!(app.take_report().is_none(), "纯启发复盘不得计入准确率");

        app.update(Event::Key(Key::Coach));
        let panel = app.view().coach.expect("coach panel");
        assert!(panel.lines[0].contains("accuracy --"), "{:?}", panel.lines);
        assert!(panel.lines[0].contains("analyzed 0"), "{:?}", panel.lines);
        assert!(
            panel
                .lines
                .iter()
                .any(|line| line.contains("external engine")),
            "{:?}",
            panel.lines
        );
        assert!(
            !panel.lines.iter().any(|line| line.contains("100.0%")),
            "启发分析不能伪装成 100% 准确率：{:?}",
            panel.lines
        );
    }

    #[test]
    fn toggle_ownership_exposes_cached_heatmap_and_territory() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        let mut ownership = vec![0.0f32; 81];
        ownership[0] = 0.9; // 顶行左侧，黑方归属
        ownership[80] = -0.9; // 底行右侧，白方归属
        app.store_analysis(
            0,
            Analysis {
                winrate: 0.5,
                score_lead: 0.0,
                candidates: Vec::new(),
                ownership,
            },
        );
        assert!(!app.show_ownership());
        assert!(app.view().board.ownership.is_empty());
        assert!(
            app.view().board.territory.is_empty(),
            "关闭归属时领地标记也应隐藏"
        );
        app.update(Event::Key(Key::ToggleOwnership));
        assert!(app.show_ownership());
        let board = app.view().board;
        assert_eq!(board.ownership.len(), 81);
        assert!(
            board
                .territory
                .iter()
                .any(|(point, color)| *point == Point::new(0, 0) && *color == Color::Black)
        );
        assert!(
            board
                .territory
                .iter()
                .any(|(point, color)| *point == Point::new(8, 8) && *color == Color::White)
        );
    }

    #[test]
    fn ownership_is_interpreted_from_the_players_perspective() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.goto(1); // 黑方落子后轮到白方
        let mut ownership = vec![0.0f32; 81];
        ownership[0] = 0.9; // 白方行棋视角：正数表示白方
        app.store_analysis(
            1,
            Analysis {
                winrate: 0.5,
                score_lead: 0.0,
                candidates: Vec::new(),
                ownership,
            },
        );
        app.update(Event::Key(Key::ToggleOwnership));
        let board = app.view().board;
        assert!(
            (board.ownership[0] + 0.9).abs() < f32::EPSILON,
            "界面归属图应统一为黑正白负"
        );
        assert!(
            board
                .territory
                .iter()
                .any(|(point, color)| *point == Point::new(0, 0) && *color == Color::White),
            "白方行棋视角的正归属应显示为白地域: {:?}",
            board.territory
        );
    }

    #[test]
    fn coach_panel_summarizes_losses_and_toggles() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.7));
        app.store_analysis(1, analysis(0.6));

        let report = app.take_report().expect("coach report");
        assert_eq!(report.analyzed_moves, 1);
        assert!(report.issues.iter().any(|issue| issue.node == 1));
        assert!(app.take_report().is_none(), "报告只能统计一次");

        assert!(!app.coach_visible());
        assert!(app.view().coach.is_none());
        app.update(Event::Key(Key::Coach));
        assert!(app.coach_visible());
        let panel = app.view().coach.expect("coach panel");
        assert!(panel.title.contains("Coach"), "{}", panel.title);
        assert!(panel.lines[0].contains("accuracy"), "{:?}", panel.lines);
        assert!(
            panel.lines.iter().any(|line| line.contains("blunder")),
            "{:?}",
            panel.lines
        );
        app.update(Event::Key(Key::Coach));
        assert!(app.view().coach.is_none());
    }

    #[test]
    fn full_miniature_game_produces_plausible_report() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        for node in 0..=5 {
            app.store_analysis(node, analysis(0.5));
        }
        let report = app.take_report().expect("coach report");
        assert_eq!(report.analyzed_moves, 5);
        assert!((0.0..=100.0).contains(&report.accuracy));
        assert!(report.issues.is_empty(), "boilerplate game has no blunders");
    }

    #[test]
    fn practice_jumps_back_records_attempt_and_correction() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.7));
        app.store_analysis(1, analysis(0.6));
        assert_eq!(app.biggest_loss().map(|(node, _)| node), Some(1));

        app.update(Event::Key(Key::Practice));
        assert_eq!(app.index(), 0, "jump before the biggest loss");
        assert!(app.coach_visible());
        assert!(
            app.notice().unwrap_or_default().contains("practice"),
            "{:?}",
            app.notice()
        );

        app.cursor = Point::new(6, 6);
        let effects = app.update(Event::Key(Key::Enter));
        assert_eq!(app.index(), 1);
        let request = take_request(effects);
        assert_eq!(request.states[0].move_number(), 1);

        // 新变化让白方胜率降到 30%，黑方损失 0.7 + 0.3 - 1 = 0，优于原来的 30%。
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(analysis(0.3))),
        }));
        assert!(
            app.notice().unwrap_or_default().contains("corrected"),
            "{:?}",
            app.notice()
        );
        assert_eq!(app.take_practice_counts(), (1, 1));
        assert_eq!(app.take_practice_counts(), (0, 0));

        app.update(Event::Key(Key::Cancel));
        assert!(
            app.notice().unwrap_or_default().contains("practice ended"),
            "{:?}",
            app.notice()
        );
    }

    #[test]
    fn practice_improvement_above_mistake_line_is_not_corrected() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.7));
        app.store_analysis(1, analysis(0.5));
        assert_eq!(app.biggest_loss().map(|(node, _)| node), Some(1));

        app.update(Event::Key(Key::Practice));
        app.cursor = Point::new(6, 6);
        let effects = app.update(Event::Key(Key::Enter));
        let request = take_request(effects);
        // 新手损失 10%：比原来的 20% 好，但仍高于 2% 失误线，只能算少亏。
        app.update(Event::Engine(EngineEvent {
            id: request.id,
            result: Ok(EngineResponse::Analysis(analysis(0.4))),
        }));
        assert!(
            app.notice().unwrap_or_default().contains("less loss"),
            "{:?}",
            app.notice()
        );
        assert_eq!(app.take_practice_counts(), (1, 0));
    }

    #[test]
    fn changing_position_ends_practice_to_avoid_stale_result() {
        let mut app = load_english("(;B[aa];W[bb];B[dd])");
        app.enable_analysis();
        app.store_analysis(0, analysis(0.5));
        app.store_analysis(1, analysis(0.5));
        app.store_analysis(2, analysis(0.7));
        assert_eq!(app.biggest_loss().map(|(node, _)| node), Some(2));

        app.update(Event::Key(Key::Practice));
        assert_eq!(app.index(), 1, "重练跳到失误前一手");
        let coach = app.view().coach.expect("practice opens the coach");
        assert!(coach.title.contains("practice"), "{:?}", coach.title);

        // 在失误手重下，形成兄弟分支后再切回主线，练习应立即结束。
        app.cursor = Point::new(2, 2);
        app.update(Event::Key(Key::Enter));
        assert_eq!(app.index(), 2);
        assert_eq!(app.branch_indicator().as_deref(), Some("branch 2/2"));

        app.update(Event::Key(Key::BranchNext));
        assert_eq!(
            app.current_move(),
            Some(Move::Play(Point::new(1, 1))),
            "应切回主线"
        );
        assert!(
            app.notice().unwrap_or_default().contains("practice ended"),
            "{:?}",
            app.notice()
        );
        let coach = app.view().coach.expect("coach stays open");
        assert!(!coach.title.contains("practice"), "{:?}", coach.title);
    }

    #[test]
    fn practice_without_analysis_explains_requirement() {
        let mut app = load_english(SAMPLE);
        app.update(Event::Key(Key::Practice));
        assert_eq!(app.index(), 0);
        assert!(
            app.notice().unwrap_or_default().contains("needs analysis"),
            "{:?}",
            app.notice()
        );
    }

    #[test]
    fn practice_hides_candidate_suggestions() {
        let mut app = load_english(SAMPLE);
        app.enable_analysis();
        app.store_analysis(0, analysis(0.7));
        app.store_analysis(1, analysis(0.5));
        app.update(Event::Key(Key::Practice));
        assert_eq!(app.index(), 0, "practice jumps before the blunder");

        let view = app.view();
        let panel = view.analysis.expect("panel");
        assert!(
            panel.candidates.is_empty(),
            "practice must not list candidate answers: {:?}",
            panel.candidates
        );
        assert!(
            panel.lines.iter().any(|line| line.contains("hidden")),
            "practice must explain why candidates are gone: {:?}",
            panel.lines
        );
        assert!(
            view.board.candidates.is_empty(),
            "practice must not mark candidates on the board"
        );
    }

    fn long_sgf(moves: usize) -> String {
        let config = GameConfig::with_komi(19, 7.5).expect("config");
        let points: Vec<Point> = (0..19u8)
            .step_by(2)
            .flat_map(|y| (0..19u8).step_by(2).map(move |x| Point::new(x, y)))
            .collect();
        let moves = points
            .iter()
            .take(moves)
            .map(|point| Move::Play(*point))
            .collect();
        sgf::write(&weiqi_core::GameRecord::new(config, moves))
    }
}
