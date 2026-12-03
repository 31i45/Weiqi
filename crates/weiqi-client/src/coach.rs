//! 本地可解释教练：把「这手损失了多少胜率」翻译成人类可理解的错误类型。
//!
//! 全部判定都是确定性的、离线的：只依赖落子前的局面、实际下的那一手、
//! 引擎在落子前给出的最佳候选，以及相邻两个节点的胜率差。没有网络、没有
//! LLM，也不读取系统时间。分类保守：只有在证据明确时才给出具体标签，
//! 否则回退到 [`ErrorKind::GeneralLoss`]。
//!
//! 胜率损失以「行棋方胜率」为单位：`loss = winrate_before + winrate_after - 1`，
//! 正数表示亏损，`0.08` 即 8 个百分点。

use std::collections::BTreeMap;

use weiqi_core::{Color, GameState, Move, Point};

use crate::app_core::Language;
use crate::convert;

/// 教练判定的错误类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrorKind {
    /// 最佳手可以提子，而实际这手没有提。
    MissedCapture,
    /// 落子后己方棋块只剩 1 气。
    SelfAtari,
    /// 逃出打吃后仍被连续打吃，最终被提（征子失败）。
    Ladder,
    /// 试图连接两块棋，但连接后整块只剩 1 气（接不归）。
    ConnectAndDie,
    /// 落下后己方单子仅剩 1 气，且对手下一步即可提掉（被提）。
    Captured,
    /// 填掉了自己的真眼。
    EyeFill,
    /// 落子前有己方棋块被打吃，这手既没有救也没有反提。
    IgnoredAtari,
    /// 打吃对方，但对方可以简单长出/连接，打吃不成立。
    PointlessAtari,
    /// 官子阶段（最后约 30% 手数）的次序失误。
    EndgameOrder,
    /// 布局阶段在一线/二线落子。
    LowLineRepeat,
    /// 其它明显损失。
    GeneralLoss,
}

impl ErrorKind {
    /// 全部错误类型；用于把 `profile.json` 的稳定键还原为界面标签。
    pub const ALL: [Self; 11] = [
        Self::MissedCapture,
        Self::SelfAtari,
        Self::Ladder,
        Self::ConnectAndDie,
        Self::Captured,
        Self::EyeFill,
        Self::IgnoredAtari,
        Self::PointlessAtari,
        Self::EndgameOrder,
        Self::LowLineRepeat,
        Self::GeneralLoss,
    ];

    /// 由稳定键还原错误类型；未知键返回 `None`（跨版本保留的统计）。
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    /// 稳定的统计键（写入 `profile.json`，不随界面语言变化）。
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::MissedCapture => "missed_capture",
            Self::SelfAtari => "self_atari",
            Self::Ladder => "ladder",
            Self::ConnectAndDie => "connect_and_die",
            Self::Captured => "captured",
            Self::EyeFill => "eye_fill",
            Self::IgnoredAtari => "ignored_atari",
            Self::PointlessAtari => "pointless_atari",
            Self::EndgameOrder => "endgame_order",
            Self::LowLineRepeat => "low_line_repeat",
            Self::GeneralLoss => "general_loss",
        }
    }

    /// 界面上的短标签。
    #[must_use]
    pub const fn label(self, lang: Language) -> &'static str {
        match lang {
            Language::Zh => match self {
                Self::MissedCapture => "漏提",
                Self::SelfAtari => "自打吃",
                Self::Ladder => "征子",
                Self::ConnectAndDie => "接不归",
                Self::Captured => "被提",
                Self::EyeFill => "填眼",
                Self::IgnoredAtari => "忽略打吃",
                Self::PointlessAtari => "无意义打吃",
                Self::EndgameOrder => "官子次序",
                Self::LowLineRepeat => "低线重复",
                Self::GeneralLoss => "失误",
            },
            Language::En => match self {
                Self::MissedCapture => "missed capture",
                Self::SelfAtari => "self-atari",
                Self::Ladder => "ladder",
                Self::ConnectAndDie => "connect-and-die",
                Self::Captured => "captured",
                Self::EyeFill => "eye fill",
                Self::IgnoredAtari => "ignored atari",
                Self::PointlessAtari => "pointless atari",
                Self::EndgameOrder => "endgame order",
                Self::LowLineRepeat => "low line",
                Self::GeneralLoss => "blunder",
            },
        }
    }
}

/// 单手问题。
#[derive(Debug, Clone, PartialEq)]
pub struct MoveIssue {
    /// 手数（1 起），也是复盘节点下标。
    pub node: usize,
    pub kind: ErrorKind,
    /// 该手损失的胜率（正数，`0.1` = 10 个百分点）。
    pub loss: f32,
    /// 实际下的那一手。
    pub played: Option<Move>,
    /// 落子前分析给出的最佳点。
    pub best: Option<Point>,
    /// 面向用户的解释；不含占位符。
    pub explanation: String,
}

/// 一局棋的教练报告。
#[derive(Debug, Clone, PartialEq)]
pub struct CoachReport {
    /// 平均准确率（0–100），按已分析的手数加权。
    pub accuracy: f32,
    /// 参与统计的手数（相邻节点都有分析）。
    pub analyzed_moves: usize,
    /// 按手数顺序排列的问题。
    pub issues: Vec<MoveIssue>,
    /// 各错误类型出现次数。
    pub counts: BTreeMap<ErrorKind, u32>,
}

/// 低于该损失的落子不记为问题（2 个百分点）。
///
/// 错题重练的「已改对」也用同一阈值：新手的损失不超过它才算真正改对，
/// 否则只算「比原手少亏」，避免报告把 14% 的损失叫成改对。
pub(crate) const ISSUE_MIN_LOSS: f32 = 0.02;
/// 官子次序问题的最低损失。
const ENDGAME_MIN_LOSS: f32 = 0.03;
/// 泛化失误的最低损失。
const GENERAL_MIN_LOSS: f32 = 0.08;

impl CoachReport {
    /// 从复盘快照推导报告。
    ///
    /// - `snapshots[i]` 是下了前 `i` 手之后的局面，长度应为 `moves.len() + 1`；
    /// - `best_points[i]` 是第 `i` 个节点的最佳候选点（即下一手的推荐点）；
    /// - `losses[i]` 是第 `i` 手让行棋方损失的胜率。
    #[must_use]
    pub fn analyze(
        snapshots: &[GameState],
        moves: &[Move],
        best_points: &[Option<Point>],
        losses: &[Option<f32>],
        lang: Language,
    ) -> Self {
        let total = moves.len();
        let mut issues = Vec::new();
        let mut analyzed_moves = 0usize;
        let mut accuracy_sum = 0.0f64;

        for node in 1..=total {
            let Some(loss) = losses.get(node).copied().flatten() else {
                continue;
            };
            analyzed_moves += 1;
            accuracy_sum += f64::from(1.0 - loss.clamp(0.0, 1.0));
            if loss <= ISSUE_MIN_LOSS {
                continue;
            }
            let Some(before) = snapshots.get(node - 1) else {
                continue;
            };
            let played = moves[node - 1];
            let best = best_points.get(node - 1).copied().flatten();
            if let Some(issue) = classify(node, before, played, best, loss, total, lang) {
                issues.push(issue);
            }
        }

        let accuracy = if analyzed_moves == 0 {
            100.0
        } else {
            (accuracy_sum / analyzed_moves as f64 * 100.0) as f32
        };
        let mut counts = BTreeMap::new();
        for issue in &issues {
            *counts.entry(issue.kind).or_insert(0) += 1;
        }
        Self {
            accuracy,
            analyzed_moves,
            issues,
            counts,
        }
    }

    /// 损失最大的前 `count` 个问题（损失相同则按手数靠后者优先）。
    #[must_use]
    pub fn top_issues(&self, count: usize) -> Vec<&MoveIssue> {
        let mut issues: Vec<&MoveIssue> = self.issues.iter().collect();
        issues.sort_by(|left, right| {
            right
                .loss
                .total_cmp(&left.loss)
                .then_with(|| right.node.cmp(&left.node))
        });
        issues.truncate(count);
        issues
    }

    /// 是否没有任何分析数据。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.analyzed_moves == 0
    }
}

#[allow(clippy::too_many_arguments)]
fn classify(
    node: usize,
    before: &GameState,
    played: Move,
    best: Option<Point>,
    loss: f32,
    total: usize,
    lang: Language,
) -> Option<MoveIssue> {
    let size = before.config().size;
    let mover = before.to_move();
    let played_point = match played {
        Move::Play(point) => Some(point),
        Move::Pass | Move::Resign => None,
    };
    let played_sim = played_point.and_then(|point| before.simulate(point).ok());
    let played_captures = played_sim.as_ref().map_or(0, |sim| sim.captured());
    let best_captures = best
        .and_then(|point| before.simulate(point).ok())
        .map_or(0, |sim| sim.captured());
    let cells = board_cells(before);

    let self_atari = match (played_sim.as_ref(), played_point) {
        (Some(sim), Some(point)) => sim.captured() == 0 && sim.liberties_at(point) == 1,
        _ => false,
    };
    let played_group_size = match (played_sim.as_ref(), played_point) {
        (Some(sim), Some(point)) => {
            let after_cells = board_cells_of(sim.board());
            group_info(&after_cells, size, index_of(point, size))
                .0
                .len()
        }
        _ => 0,
    };
    let captured = self_atari
        && played_group_size == 1
        && played_point.is_some_and(|point| opponent_captures_next(before, point));
    let connect_and_die = self_atari
        && played_point.is_some_and(|point| connects_distinct_groups(before, point, mover));
    let ladder =
        !self_atari && played_point.is_some_and(|point| ladder_escape_fails(before, point, mover));
    let eye_fill = played_point
        .is_some_and(|point| played_captures == 0 && is_simple_eye(&cells, size, point, mover));

    let atari = if self_atari {
        Vec::new()
    } else {
        atari_groups(&cells, size, mover)
    };
    let ignored_atari = played_captures == 0
        && !atari.is_empty()
        && atari
            .iter()
            .any(|(_, liberty)| played_point != Some(*liberty));
    let pointless_atari = !self_atari
        && played_captures == 0
        && played_point.is_some_and(|point| creates_escapable_atari(before, point, mover));

    let kind = if best_captures > 0 && played_captures == 0 && best != played_point {
        ErrorKind::MissedCapture
    } else if connect_and_die {
        ErrorKind::ConnectAndDie
    } else if ladder {
        ErrorKind::Ladder
    } else if captured {
        ErrorKind::Captured
    } else if self_atari {
        ErrorKind::SelfAtari
    } else if eye_fill {
        ErrorKind::EyeFill
    } else if ignored_atari {
        ErrorKind::IgnoredAtari
    } else if pointless_atari {
        ErrorKind::PointlessAtari
    } else if loss > ENDGAME_MIN_LOSS && total > 0 && node * 10 >= total * 7 {
        ErrorKind::EndgameOrder
    } else if total > 0
        && node * 3 <= total
        && played_point.is_some_and(|point| on_low_line(point, size))
    {
        ErrorKind::LowLineRepeat
    } else if loss > GENERAL_MIN_LOSS {
        ErrorKind::GeneralLoss
    } else {
        return None;
    };

    let atari_point = atari.first().map(|(point, _)| *point);
    let explanation = explain(
        kind,
        lang,
        size,
        played,
        best,
        loss,
        best_captures,
        atari_point,
    );
    Some(MoveIssue {
        node,
        kind,
        loss,
        played: Some(played),
        best,
        explanation,
    })
}

#[allow(clippy::too_many_arguments)]
fn explain(
    kind: ErrorKind,
    lang: Language,
    size: u8,
    played: Move,
    best: Option<Point>,
    loss: f32,
    captures: usize,
    atari_point: Option<Point>,
) -> String {
    let played_text = move_text(played, size, lang);
    let best_text = best.map_or_else(
        || match lang {
            Language::Zh => String::from("未知"),
            Language::En => String::from("unknown"),
        },
        |point| convert::point_label(point, size),
    );
    let atari_text = atari_point.map_or_else(
        || match lang {
            Language::Zh => String::from("某块棋"),
            Language::En => String::from("a group"),
        },
        |point| convert::point_label(point, size),
    );
    match lang {
        Language::Zh => match kind {
            ErrorKind::MissedCapture => format!(
                "漏提：最佳 {best_text} 可提 {captures} 子，你下 {played_text}（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::SelfAtari => format!(
                "自打吃：{played_text} 落下后己方棋块只剩 1 气（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::Ladder => format!(
                "征子：{played_text} 逃出后仍被连续打吃，最终会被提（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::ConnectAndDie => format!(
                "接不归：{played_text} 试图连接两块棋，但连接后整块只剩 1 气（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::Captured => format!(
                "被提：{played_text} 落下后己方只剩 1 气，对手下一步即可提掉（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::EyeFill => format!(
                "填眼：{played_text} 是自己的真眼，眼形被破坏（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::IgnoredAtari => format!(
                "忽略打吃：{atari_text} 一带仅 1 气，这手没有接或反提（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::PointlessAtari => format!(
                "无意义打吃：{played_text} 打吃对方，但对方可简单长出/连接（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::EndgameOrder => format!(
                "官子次序：后盘这手损失 {:.1}%，应先收更大的官子",
                loss * 100.0
            ),
            ErrorKind::LowLineRepeat => format!(
                "低线重复：{played_text} 在低线，布局阶段效率偏低（损失 {:.1}%）",
                loss * 100.0
            ),
            ErrorKind::GeneralLoss => format!(
                "明显失误：这手损失 {:.1}%，最佳是 {best_text}",
                loss * 100.0
            ),
        },
        Language::En => match kind {
            ErrorKind::MissedCapture => format!(
                "missed capture: {best_text} would capture {captures} stone(s); you played {played_text} (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::SelfAtari => format!(
                "self-atari: after {played_text} your group has only 1 liberty (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::Ladder => format!(
                "ladder: {played_text} escapes atari but the forced ladder is captured (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::ConnectAndDie => format!(
                "connect-and-die: {played_text} connects two groups but leaves the joined group with 1 liberty (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::Captured => format!(
                "captured: {played_text} is left with 1 liberty and is captured next move (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::EyeFill => format!(
                "eye fill: {played_text} is your own true eye (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::IgnoredAtari => format!(
                "ignored atari: the group near {atari_text} has 1 liberty and was neither saved nor countered (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::PointlessAtari => format!(
                "pointless atari: {played_text} ataris a group that simply extends out (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::EndgameOrder => {
                format!("endgame order: late-game move costs {:.1}%", loss * 100.0)
            }
            ErrorKind::LowLineRepeat => format!(
                "low line: {played_text} is on the first/second line during the opening (-{:.1}%)",
                loss * 100.0
            ),
            ErrorKind::GeneralLoss => format!(
                "blunder: costs {:.1}%; the best move was {best_text}",
                loss * 100.0
            ),
        },
    }
}

fn move_text(mv: Move, size: u8, lang: Language) -> String {
    match mv {
        Move::Play(point) => convert::point_label(point, size),
        Move::Pass => match lang {
            Language::Zh => String::from("停一手"),
            Language::En => String::from("pass"),
        },
        Move::Resign => match lang {
            Language::Zh => String::from("认输"),
            Language::En => String::from("resign"),
        },
    }
}

/// 征子读取的最大半手数；超过后保守放弃，不误报。
const LADDER_MAX_PLIES: u32 = 48;

/// `point` 落子前是否同时挨着两块或更多独立的己方棋块（连接手）。
fn connects_distinct_groups(state: &GameState, point: Point, color: Color) -> bool {
    let size = state.config().size;
    let cells = board_cells(state);
    let mut seen = vec![false; cells.len()];
    let mut groups = 0usize;
    for neighbour in orthogonal(point, size) {
        if cells[neighbour] != Some(color) || seen[neighbour] {
            continue;
        }
        let (group, _) = group_info(&cells, size, neighbour);
        for &stone in &group {
            seen[stone] = true;
        }
        groups += 1;
    }
    groups >= 2
}

/// 这手是否从打吃中逃出，并在强制征子序列里被提。
fn ladder_escape_fails(state: &GameState, played: Point, color: Color) -> bool {
    let size = state.config().size;
    let cells = board_cells(state);
    let played_index = index_of(played, size);
    let escaping = orthogonal(played, size).into_iter().any(|neighbour| {
        if cells[neighbour] != Some(color) {
            return false;
        }
        let (_, liberties) = group_info(&cells, size, neighbour);
        liberties.len() == 1 && liberties[0] == played_index
    });
    if !escaping {
        return false;
    }
    let mut after = state.clone();
    if after.play(Move::Play(played)).is_err() {
        return false;
    }
    // 逃出后必须仍只有 2 气，才是可读的征子形状。
    let Some((_, liberties)) = group_liberties_at(&after, played) else {
        return false;
    };
    if liberties.len() != 2 {
        return false;
    }
    ladder_reads_captured(&mut after, played, color, LADDER_MAX_PLIES)
}

/// 从 `anchor` 所在棋块出发，双方强制打吃/长出；任一对局方选择能导致被提即返回 `true`。
fn ladder_reads_captured(
    state: &mut GameState,
    anchor: Point,
    color: Color,
    remaining: u32,
) -> bool {
    if remaining == 0 {
        return false;
    }
    let Some((_, liberties)) = group_liberties_at(state, anchor) else {
        return true;
    };
    if liberties.len() == 1 {
        // 轮到对手，下一手提掉；若轮到己方则不是征子序列。
        return state.to_move() != color;
    }
    if liberties.len() != 2 || state.to_move() == color {
        return false;
    }
    let size = state.config().size;
    for liberty in liberties {
        let atari_point = point_from_index(liberty, size);
        let mut atari_state = state.clone();
        if atari_state.play(Move::Play(atari_point)).is_err() {
            continue;
        }
        let Some((_, after_atari)) = group_liberties_at(&atari_state, anchor) else {
            return true;
        };
        if after_atari.len() != 1 {
            continue;
        }
        let escape = point_from_index(after_atari[0], size);
        let mut extended = atari_state.clone();
        if extended.play(Move::Play(escape)).is_err() {
            return true;
        }
        if ladder_reads_captured(&mut extended, anchor, color, remaining.saturating_sub(2)) {
            return true;
        }
    }
    false
}

fn group_liberties_at(state: &GameState, point: Point) -> Option<(Vec<usize>, Vec<usize>)> {
    let size = state.config().size;
    let cells = board_cells(state);
    let index = index_of(point, size);
    cells.get(index).copied().flatten()?;
    let (group, liberties) = group_info(&cells, size, index);
    if group.is_empty() {
        None
    } else {
        Some((group, liberties))
    }
}

fn point_from_index(index: usize, size: u8) -> Point {
    Point::new(
        (index % usize::from(size)) as u8,
        (index / usize::from(size)) as u8,
    )
}

fn board_cells(state: &GameState) -> Vec<Option<Color>> {
    let size = state.config().size;
    (0..size)
        .flat_map(|y| (0..size).map(move |x| state.board().get(Point::new(x, y))))
        .collect()
}

fn board_cells_of(board: &weiqi_core::Board) -> Vec<Option<Color>> {
    let size = board.size();
    (0..size)
        .flat_map(|y| (0..size).map(move |x| board.get(Point::new(x, y))))
        .collect()
}

/// 落子后己方该子仅 1 气，且对手下一步即可提掉。
fn opponent_captures_next(before: &GameState, point: Point) -> bool {
    let mut after = before.clone();
    if after.play(Move::Play(point)).is_err() {
        return false;
    }
    let size = after.config().size;
    let Some((_, liberties)) = group_liberties_at(&after, point) else {
        return false;
    };
    if liberties.len() != 1 {
        return false;
    }
    let capture = point_from_index(liberties[0], size);
    after.simulate(capture).is_ok_and(|sim| sim.captured() > 0)
}

/// 这手是否新打吃对方，但对方能简单长出到至少 2 气。
///
/// 只处理「新产生的打吃」；维持既有打吃或直接提子交给其它分类。
fn creates_escapable_atari(before: &GameState, point: Point, mover: Color) -> bool {
    let Ok(sim) = before.simulate(point) else {
        return false;
    };
    let size = sim.board().size();
    let after_cells = board_cells_of(sim.board());
    let opponent = mover.opposite();
    let after_atari = atari_groups(&after_cells, size, opponent);
    if after_atari.is_empty() {
        return false;
    }
    if !atari_groups(&board_cells(before), size, opponent).is_empty() {
        return false;
    }
    let mut state = before.clone();
    if state.play(Move::Play(point)).is_err() {
        return false;
    }
    after_atari.iter().any(|(_, liberty)| {
        let Ok(reply) = state.simulate(*liberty) else {
            return false;
        };
        let reply_cells = board_cells_of(reply.board());
        let (group, liberties) = group_info(&reply_cells, size, index_of(*liberty, size));
        !group.is_empty() && liberties.len() >= 2
    })
}

fn index_of(point: Point, size: u8) -> usize {
    usize::from(point.y) * usize::from(size) + usize::from(point.x)
}

fn in_board(x: i16, y: i16, size: u8) -> Option<usize> {
    let limit = i16::from(size);
    if x < 0 || y < 0 || x >= limit || y >= limit {
        return None;
    }
    let x = usize::try_from(x).ok()?;
    let y = usize::try_from(y).ok()?;
    Some(y * usize::from(size) + x)
}

fn orthogonal(point: Point, size: u8) -> Vec<usize> {
    let x = i16::from(point.x);
    let y = i16::from(point.y);
    [(x, y - 1), (x, y + 1), (x - 1, y), (x + 1, y)]
        .into_iter()
        .filter_map(|(x, y)| in_board(x, y, size))
        .collect()
}

fn diagonals(point: Point, size: u8) -> Vec<usize> {
    let x = i16::from(point.x);
    let y = i16::from(point.y);
    [
        (x - 1, y - 1),
        (x + 1, y - 1),
        (x - 1, y + 1),
        (x + 1, y + 1),
    ]
    .into_iter()
    .filter_map(|(x, y)| in_board(x, y, size))
    .collect()
}

fn neighbor_indices(index: usize, size: u8) -> Vec<usize> {
    let size_usize = usize::from(size);
    let x = index % size_usize;
    let y = index / size_usize;
    let mut result = Vec::with_capacity(4);
    if y > 0 {
        result.push(index - size_usize);
    }
    if y + 1 < size_usize {
        result.push(index + size_usize);
    }
    if x > 0 {
        result.push(index - 1);
    }
    if x + 1 < size_usize {
        result.push(index + 1);
    }
    result
}

/// 返回 `start` 所在棋块的全部下标与气（去重后的下标）。
fn group_info(cells: &[Option<Color>], size: u8, start: usize) -> (Vec<usize>, Vec<usize>) {
    let Some(color) = cells.get(start).copied().flatten() else {
        return (Vec::new(), Vec::new());
    };
    let mut visited = vec![false; cells.len()];
    let mut counted = vec![false; cells.len()];
    let mut stack = vec![start];
    visited[start] = true;
    let mut group = Vec::new();
    let mut liberties = Vec::new();
    while let Some(index) = stack.pop() {
        group.push(index);
        for neighbor in neighbor_indices(index, size) {
            match cells[neighbor] {
                None => {
                    if !counted[neighbor] {
                        counted[neighbor] = true;
                        liberties.push(neighbor);
                    }
                }
                Some(stone) if stone == color && !visited[neighbor] => {
                    visited[neighbor] = true;
                    stack.push(neighbor);
                }
                Some(_) => {}
            }
        }
    }
    (group, liberties)
}

/// 找出 `color` 所有仅剩 1 气的棋块：`(代表点, 唯一气点)`。
fn atari_groups(cells: &[Option<Color>], size: u8, color: Color) -> Vec<(Point, Point)> {
    let mut seen = vec![false; cells.len()];
    let mut result = Vec::new();
    for index in 0..cells.len() {
        if seen[index] || cells[index] != Some(color) {
            continue;
        }
        let (group, liberties) = group_info(cells, size, index);
        for &stone in &group {
            seen[stone] = true;
        }
        if liberties.len() == 1 {
            let point = Point::new(
                (group[0] % usize::from(size)) as u8,
                (group[0] / usize::from(size)) as u8,
            );
            let liberty = Point::new(
                (liberties[0] % usize::from(size)) as u8,
                (liberties[0] / usize::from(size)) as u8,
            );
            result.push((point, liberty));
        }
    }
    result
}

/// 保守的真眼判定：落点为空，四邻（界内）全为 `color`，四斜（界内）也全为
/// `color`。棋盘边缘缺少的邻点/斜点按己方处理，因此边角真眼也能识别。
fn is_simple_eye(cells: &[Option<Color>], size: u8, point: Point, color: Color) -> bool {
    if point.x >= size || point.y >= size {
        return false;
    }
    if cells[index_of(point, size)].is_some() {
        return false;
    }
    let orthogonal = orthogonal(point, size);
    if orthogonal.is_empty() {
        return false;
    }
    if orthogonal.iter().any(|&index| cells[index] != Some(color)) {
        return false;
    }
    diagonals(point, size)
        .into_iter()
        .all(|index| cells[index] == Some(color))
}

/// 一线/二线。
fn on_low_line(point: Point, size: u8) -> bool {
    if size < 3 {
        return false;
    }
    let far = size - 1;
    point.x <= 1 || point.y <= 1 || point.x >= far - 1 || point.y >= far - 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use weiqi_core::GameConfig;

    #[test]
    fn every_error_kind_round_trips_through_its_key() {
        for kind in ErrorKind::ALL {
            assert_eq!(ErrorKind::from_key(kind.key()), Some(kind), "{kind:?}");
        }
        assert_eq!(ErrorKind::from_key("unknown_future_kind"), None);
    }

    fn config() -> GameConfig {
        GameConfig::with_komi(9, 7.5).expect("config")
    }

    fn state(black: &[Point], white: &[Point], to_move: Color) -> GameState {
        GameState::new_with_setup(config(), black, white, to_move).expect("setup")
    }

    fn play(mut state: GameState, mv: Move) -> GameState {
        state.play(mv).expect("legal move");
        state
    }

    fn report(
        before: &GameState,
        after: &GameState,
        played: Move,
        best: Option<Point>,
        loss: f32,
        lang: Language,
    ) -> CoachReport {
        let snapshots = vec![before.clone(), after.clone()];
        CoachReport::analyze(
            &snapshots,
            &[played],
            &[best, None],
            &[None, Some(loss)],
            lang,
        )
    }

    #[test]
    fn flags_missed_capture() {
        // 白 (1,0) 仅剩 (0,0) 一气；黑最佳手 (0,0) 提子，实战却下 (5,5)。
        let before = state(
            &[Point::new(2, 0), Point::new(1, 1)],
            &[Point::new(1, 0)],
            Color::Black,
        );
        let after = play(before.clone(), Move::Play(Point::new(5, 5)));
        let report = report(
            &before,
            &after,
            Move::Play(Point::new(5, 5)),
            Some(Point::new(0, 0)),
            0.15,
            Language::Zh,
        );
        assert_eq!(report.issues.len(), 1);
        let issue = &report.issues[0];
        assert_eq!(issue.kind, ErrorKind::MissedCapture);
        assert!(issue.explanation.contains("漏提"), "{}", issue.explanation);
        assert!(issue.explanation.contains("1 子"), "{}", issue.explanation);
        assert_eq!(report.counts.get(&ErrorKind::MissedCapture), Some(&1));
    }

    #[test]
    fn flags_self_atari() {
        // 黑 (0,1) 向左长到 (0,0)，被白 (1,0)、(1,1) 封住后仅剩 (0,2) 一气。
        let before = state(
            &[Point::new(0, 1)],
            &[Point::new(1, 0), Point::new(1, 1)],
            Color::Black,
        );
        let after = play(before.clone(), Move::Play(Point::new(0, 0)));
        let report = report(
            &before,
            &after,
            Move::Play(Point::new(0, 0)),
            None,
            0.10,
            Language::Zh,
        );
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, ErrorKind::SelfAtari);
        assert!(report.issues[0].explanation.contains("自打吃"));
    }

    #[test]
    fn flags_captured_single_stone() {
        // 白 (1,0) 封住右侧；黑下 (0,0) 只剩 (0,1) 一气，白下一步即可提掉这颗单子。
        let before = state(&[], &[Point::new(1, 0)], Color::Black);
        let played = Move::Play(Point::new(0, 0));
        let after = play(before.clone(), played);
        let report = report(&before, &after, played, None, 0.10, Language::Zh);
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].kind, ErrorKind::Captured);
        assert!(report.issues[0].explanation.contains("被提"));
    }

    #[test]
    fn flags_failed_ladder_escape() {
        // 黑 (2,2) 被白封住仅剩 (2,3) 一气；逃出后白在左侧连续打吃，
        // 右侧 (3,2)…(3,8) 的白墙把黑棋一路逼到上边被提。
        let mut white = vec![Point::new(2, 1), Point::new(1, 2)];
        white.extend((2..9).map(|y| Point::new(3, y)));
        let before = state(&[Point::new(2, 2)], &white, Color::Black);
        let played = Move::Play(Point::new(2, 3));
        let after = play(before.clone(), played);
        let report = report(&before, &after, played, None, 0.18, Language::Zh);
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].kind, ErrorKind::Ladder);
        assert!(report.issues[0].explanation.contains("征子"));
    }

    #[test]
    fn flags_connect_and_die() {
        // 黑 (0,0) 与 (2,0) 两块各自只剩 (1,0) 一气；实战在 (1,0) 连接，
        // 连成一块后只剩 (1,1) 一气，被白提掉。
        let before = state(
            &[Point::new(0, 0), Point::new(2, 0)],
            &[Point::new(0, 1), Point::new(2, 1), Point::new(3, 0)],
            Color::Black,
        );
        let played = Move::Play(Point::new(1, 0));
        let after = play(before.clone(), played);
        let report = report(&before, &after, played, None, 0.20, Language::Zh);
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].kind, ErrorKind::ConnectAndDie);
        assert!(report.issues[0].explanation.contains("接不归"));
    }

    #[test]
    fn flags_pointless_atari() {
        // 白 (4,4) 原有 (3,4)/(5,4) 两气；黑在 (3,4) 打吃，白可从 (5,4) 从容长出。
        let before = state(
            &[Point::new(4, 3), Point::new(4, 5)],
            &[Point::new(4, 4)],
            Color::Black,
        );
        let played = Move::Play(Point::new(3, 4));
        let after = play(before.clone(), played);
        let report = report(&before, &after, played, None, 0.06, Language::Zh);
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!(report.issues[0].kind, ErrorKind::PointlessAtari);
        assert!(report.issues[0].explanation.contains("无意义打吃"));
    }

    #[test]
    fn flags_eye_fill() {
        // 黑在中心围出一个真眼 (4,4)，实战却填了进去。
        let ring = [
            Point::new(4, 3),
            Point::new(3, 4),
            Point::new(5, 4),
            Point::new(4, 5),
            Point::new(3, 3),
            Point::new(5, 3),
            Point::new(3, 5),
            Point::new(5, 5),
        ];
        let before = state(&ring, &[], Color::Black);
        let after = play(before.clone(), Move::Play(Point::new(4, 4)));
        let report = report(
            &before,
            &after,
            Move::Play(Point::new(4, 4)),
            None,
            0.05,
            Language::Zh,
        );
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, ErrorKind::EyeFill);
        assert!(report.issues[0].explanation.contains("填眼"));
    }

    #[test]
    fn flags_ignored_atari() {
        // 黑 (0,1) 被白 (0,0)、(1,1) 打吃，唯一气是 (0,2)；实战却下 (5,5)。
        let before = state(
            &[Point::new(0, 1)],
            &[Point::new(0, 0), Point::new(1, 1)],
            Color::Black,
        );
        let after = play(before.clone(), Move::Play(Point::new(5, 5)));
        let report = report(
            &before,
            &after,
            Move::Play(Point::new(5, 5)),
            None,
            0.06,
            Language::Zh,
        );
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, ErrorKind::IgnoredAtari);
        assert!(report.issues[0].explanation.contains("忽略打吃"));
    }

    #[test]
    fn flags_endgame_order_in_last_thirty_percent() {
        let moves: Vec<Move> = (0..10)
            .map(|i| Move::Play(Point::new(4 + i % 2, 4 + i / 2)))
            .collect();
        let snapshots: Vec<GameState> = (0..=moves.len())
            .map(|i| GameState::replay(config(), &moves[..i]).expect("replay"))
            .collect();
        let mut losses = vec![None; moves.len() + 1];
        losses[10] = Some(0.04);
        let bests = vec![None; moves.len()];
        let report = CoachReport::analyze(&snapshots, &moves, &bests, &losses, Language::En);
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, ErrorKind::EndgameOrder);
        assert!(report.issues[0].explanation.contains("endgame order"));
    }

    #[test]
    fn flags_low_line_early() {
        let report = report_at_first(Move::Play(Point::new(0, 0)), 0.03, Language::Zh);
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, ErrorKind::LowLineRepeat);
        assert!(report.issues[0].explanation.contains("低线"));
    }

    #[test]
    fn falls_back_to_general_loss() {
        let report = report_at_first(Move::Play(Point::new(4, 4)), 0.20, Language::En);
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, ErrorKind::GeneralLoss);
        assert!(report.issues[0].explanation.contains("blunder"));
    }

    /// 构造 10 手对局，把第一手换成 `first` 并在第 1 手注入损失。
    fn report_at_first(first: Move, loss: f32, lang: Language) -> CoachReport {
        let mut moves: Vec<Move> = (0..10)
            .map(|i| Move::Play(Point::new(2 + i % 2, 2 + i / 2)))
            .collect();
        moves[0] = first;
        let snapshots: Vec<GameState> = (0..=moves.len())
            .map(|i| GameState::replay(config(), &moves[..i]).expect("replay"))
            .collect();
        let mut losses = vec![None; moves.len() + 1];
        losses[1] = Some(loss);
        let bests = vec![None; moves.len()];
        CoachReport::analyze(&snapshots, &moves, &bests, &losses, lang)
    }

    #[test]
    fn clean_game_has_no_issues_and_full_accuracy() {
        let moves: Vec<Move> = (0..5).map(|i| Move::Play(Point::new(2 + i, 3))).collect();
        let snapshots: Vec<GameState> = (0..=moves.len())
            .map(|i| GameState::replay(config(), &moves[..i]).expect("replay"))
            .collect();
        let mut losses = vec![None; moves.len() + 1];
        for loss in losses.iter_mut().skip(1) {
            *loss = Some(0.0);
        }
        let bests = vec![None; moves.len()];
        let report = CoachReport::analyze(&snapshots, &moves, &bests, &losses, Language::Zh);
        assert!(report.issues.is_empty());
        assert!(report.counts.is_empty());
        assert_eq!(report.analyzed_moves, 5);
        assert!((report.accuracy - 100.0).abs() < f32::EPSILON);
        assert!(!report.is_empty());
    }

    #[test]
    fn no_analysis_is_reported_as_empty() {
        let report = CoachReport::analyze(&[], &[], &[], &[], Language::Zh);
        assert!(report.is_empty());
        assert_eq!(report.analyzed_moves, 0);
        assert_eq!(report.accuracy, 100.0);
        assert!(report.top_issues(3).is_empty());
    }

    #[test]
    fn top_issues_sort_by_loss() {
        let before = state(&[], &[], Color::Black);
        let after = play(before.clone(), Move::Play(Point::new(4, 4)));
        let snapshots = vec![before.clone(), after.clone()];
        let losses = vec![None, Some(0.20)];
        let report = CoachReport::analyze(
            &snapshots,
            &[Move::Play(Point::new(4, 4))],
            &[None],
            &losses,
            Language::Zh,
        );
        assert_eq!(report.top_issues(3).len(), 1);
        assert_eq!(report.top_issues(3)[0].node, 1);
    }
}
