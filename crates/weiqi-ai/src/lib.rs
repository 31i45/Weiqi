//! 围棋启发式 AI 引擎：对每个合法落点做局部评分，再按难度采样。
//!
//! 只依赖 [`weiqi_core`] 的规则与局面状态，不进行 IO、不读取系统时间、
//! 不使用全局可变状态；给定局面与 [`AiConfig`] 的输出完全可复现。

use std::collections::HashSet;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use weiqi_core::{Board, Color, GameState, Move, Point};
use weiqi_engine::{Analysis, Budget, EngineError};

/// 每提一子的分值（最高权重）。
const CAPTURE_PER_STONE: f64 = 30.0;
/// 打吃一个对方棋块的基础分。
const ATARI_BASE: f64 = 18.0;
/// 打吃时按被叫吃棋块大小追加的分值。
const ATARI_PER_STONE: f64 = 3.0;
/// 自身棋块仅剩 1 气时的惩罚。
const OWN_ONE_LIBERTY: f64 = -45.0;
/// 自身棋块仅剩 2 气时的惩罚。
const OWN_TWO_LIBERTIES: f64 = -10.0;
/// 自身棋块气数加分上限。
const OWN_LIBERTY_BONUS_CAP: f64 = 8.0;
/// 自填己方单点真眼的惩罚。
const EYE_FILL_PENALTY: f64 = -80.0;
/// 平分判定容差。
const SCORE_EPSILON: f64 = 1e-9;

/// 启用开局先验的棋子上限：开局阶段棋子稀少时，星位才有全局意义。
///
/// 超过该数量后回到纯局部评分，避免中盘的接触战被“空角”先验干扰。
const OPENING_STONE_LIMIT: usize = 8;
/// 角上星位（4-4 / 3-3）的开局加分。
const STAR_CORNER_BONUS: f64 = 5.0;
/// 边上星位的开局加分，略低于角星。
const STAR_SIDE_BONUS: f64 = 4.0;
/// 天元的开局加分，低于边星。
const STAR_CENTER_BONUS: f64 = 3.5;
/// 星位周围该距离（曼哈顿）内已有棋子时取消星位加成。
///
/// 对手先在角上落子后，贴着它再占同角星位等于自己挤自己；此时应转向
/// 其他空角。半径 2 覆盖 3-3 与 4-4、3-4 之间的相邻关系。
const STAR_CLEAR_RADIUS: u8 = 2;

/// 开局先验：星位表与已有棋子位置；只在开局阶段构造。
struct OpeningPrior {
    /// 当前棋盘的全部星位。
    stars: Vec<Point>,
    /// 棋盘上已有棋子的位置。
    stones: Vec<Point>,
}

/// AI 难度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiLevel {
    /// 在评分最高的前 5 手中按分数加权随机。
    Easy,
    /// 在评分最高的前 3 手中按分数加权随机。
    #[default]
    Normal,
    /// 总是选择评分最高的手，平分时随机。
    Hard,
}

/// AI 配置：难度与随机种子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AiConfig {
    pub level: AiLevel,
    pub seed: u64,
}

/// 以启发式评分为核心的 [`weiqi_engine::Engine`] 实现。
pub struct HeuristicEngine {
    config: AiConfig,
}

impl HeuristicEngine {
    /// 用给定配置创建启发式引擎。
    #[must_use]
    pub fn new(config: AiConfig) -> Self {
        Self { config }
    }

    /// 返回创建时使用的配置。
    #[must_use]
    pub fn config(&self) -> AiConfig {
        self.config
    }
}

impl weiqi_engine::Engine for HeuristicEngine {
    /// 调用 [`choose_move`] 为当前行棋方选择一手棋。
    ///
    /// 对局已结束（已有结果）时不应请求走子；没有合法落点时返回 [`Move::Pass`]，
    /// 与现有客户端逻辑一致。
    ///
    /// # Errors
    ///
    /// 对局已结束时返回 [`EngineError::Unavailable`]。
    fn genmove(&mut self, state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
        if state.result().is_some() {
            return Err(EngineError::Unavailable);
        }
        Ok(choose_move(state, self.config).unwrap_or(Move::Pass))
    }

    /// 启发式引擎不提供局面分析，复盘分析由 Phase 4/5 的引擎提供。
    ///
    /// # Errors
    ///
    /// 总是返回 [`EngineError::Unavailable`]，这里表示“该引擎不提供此能力”。
    fn analyze(&mut self, _state: &GameState, _budget: Budget) -> Result<Analysis, EngineError> {
        Err(EngineError::Unavailable)
    }
}

/// 候选落点及其启发式评分。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankedMove {
    /// 候选落点。
    pub point: Point,
    /// 启发式评分，越高越好。
    pub score: f64,
}

/// 为当前局面所有合法落点评分，按分数降序、坐标 `(y, x)` 升序稳定排序。
///
/// 对局已结束或没有合法落点时返回空向量；`limit` 为最多返回的候选数。
#[must_use]
pub fn rank_moves(state: &GameState, limit: usize) -> Vec<RankedMove> {
    if state.result().is_some() {
        return Vec::new();
    }
    let size = state.board().size();
    let me = state.to_move();
    let opening = opening_prior(state);
    let mut ranked: Vec<RankedMove> = state
        .legal_moves()
        .into_iter()
        .filter_map(|point| {
            score_move(state, point, me, size, opening.as_ref())
                .map(|score| RankedMove { point, score })
        })
        .collect();
    // 先按分数降序、再按坐标升序排序，保证后续采样与顺序无关的可复现性。
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| (a.point.y, a.point.x).cmp(&(b.point.y, b.point.x)))
    });
    ranked.truncate(limit);
    ranked
}

/// 为当前行棋方选择一手棋。
///
/// 对局已结束、或没有任何合法落点时返回 `None`；其余情况返回某个合法落点
/// （不会返回 `Pass`）。相同局面与相同 [`AiConfig`] 的输出一致。
#[must_use]
pub fn choose_move(state: &GameState, config: AiConfig) -> Option<Move> {
    let candidates = rank_moves(state, usize::MAX);
    if candidates.is_empty() {
        return None;
    }

    let mut rng = StdRng::seed_from_u64(config.seed);
    let point = match config.level {
        AiLevel::Hard => {
            let best = candidates[0].score;
            let tied: Vec<Point> = candidates
                .iter()
                .filter(|candidate| (candidate.score - best).abs() <= SCORE_EPSILON)
                .map(|candidate| candidate.point)
                .collect();
            tied[rng.random_range(0..tied.len())]
        }
        AiLevel::Normal => weighted_pick(&candidates[..candidates.len().min(3)], &mut rng),
        AiLevel::Easy => weighted_pick(&candidates[..candidates.len().min(5)], &mut rng),
    };
    Some(Move::Play(point))
}

/// 在候选池中按分数加权随机：分数越高权重越大，权重落在 `1.0..=4.0`。
fn weighted_pick(pool: &[RankedMove], rng: &mut StdRng) -> Point {
    if pool.len() == 1 {
        return pool[0].point;
    }
    let min = pool.iter().map(|m| m.score).fold(f64::INFINITY, f64::min);
    let max = pool
        .iter()
        .map(|m| m.score)
        .fold(f64::NEG_INFINITY, f64::max);
    let span = (max - min).max(SCORE_EPSILON);
    let weights: Vec<f64> = pool
        .iter()
        .map(|m| 1.0 + (m.score - min) / span * 3.0)
        .collect();
    let total: f64 = weights.iter().sum();
    let mut roll = rng.random::<f64>() * total;
    for (weight, candidate) in weights.iter().zip(pool) {
        if roll < *weight {
            return candidate.point;
        }
        roll -= *weight;
    }
    pool[pool.len() - 1].point
}

/// 为单个候选落点评分；落子失败（非法或自杀）时返回 `None`。
fn score_move(
    state: &GameState,
    point: Point,
    me: Color,
    size: u8,
    opening: Option<&OpeningPrior>,
) -> Option<f64> {
    let simulation = state.simulate(point).ok()?;
    let board = simulation.board();
    let mut score = simulation.captured() as f64 * CAPTURE_PER_STONE;
    score += atari_bonus(board, size, point, me);
    score += own_liberty_bonus(board, size, point);
    score += position_bonus(point, size);
    if let Some(opening) = opening {
        score += opening_bonus(opening, point, size);
    }
    if fills_own_eye(state, point, me, size) {
        score += EYE_FILL_PENALTY;
    }
    Some(score)
}

/// 构造开局先验；棋盘没有星位或棋子数超过 [`OPENING_STONE_LIMIT`] 时返回 `None`。
fn opening_prior(state: &GameState) -> Option<OpeningPrior> {
    let board = state.board();
    let size = board.size();
    let stars = board.star_points();
    if stars.is_empty() {
        return None;
    }
    let mut stones = Vec::new();
    for y in 0..size {
        for x in 0..size {
            let point = Point::new(x, y);
            if board.get(point).is_some() {
                if stones.len() == OPENING_STONE_LIMIT {
                    return None;
                }
                stones.push(point);
            }
        }
    }
    Some(OpeningPrior { stars, stones })
}

/// 开局落点先验：空角星位优先，角星 > 边星 > 天元。
///
/// 星位半径 2 内已有棋子时不再加分：对手先占角后，AI 应转向其他空角，
/// 而不是贴着对方在同一角连下。空盘上四个角星同分，后按坐标稳定排序，
/// 因此前三个候选分散在不同角落，不会出现 C17/D17/E17 相邻三点。
fn opening_bonus(opening: &OpeningPrior, point: Point, size: u8) -> f64 {
    if !opening.stars.contains(&point) {
        return 0.0;
    }
    if opening
        .stones
        .iter()
        .any(|stone| manhattan(*stone, point) <= STAR_CLEAR_RADIUS)
    {
        return 0.0;
    }
    let center = size / 2;
    match (point.x != center, point.y != center) {
        (true, true) => STAR_CORNER_BONUS,
        (false, false) => STAR_CENTER_BONUS,
        _ => STAR_SIDE_BONUS,
    }
}

/// 落子后对方紧邻棋块仅剩 1 气时给予打吃加分。
fn atari_bonus(board: &Board, size: u8, point: Point, me: Color) -> f64 {
    let opponent = me.opposite();
    let mut seen: HashSet<Point> = HashSet::new();
    let mut bonus = 0.0;
    for neighbor in neighbors(point, size) {
        if board.get(neighbor) != Some(opponent) || !seen.insert(neighbor) {
            continue;
        }
        let (group, liberties) = group_and_liberties(board, size, neighbor);
        for stone in &group {
            seen.insert(*stone);
        }
        if liberties == 1 {
            bonus += ATARI_BASE + ATARI_PER_STONE * group.len() as f64;
        }
    }
    bonus
}

/// 按落子后己方棋块的气数评分：气太少重罚，气适中加分。
fn own_liberty_bonus(board: &Board, size: u8, point: Point) -> f64 {
    let (_, liberties) = group_and_liberties(board, size, point);
    match liberties {
        0 | 1 => OWN_ONE_LIBERTY,
        2 => OWN_TWO_LIBERTIES,
        n => ((n as f64 - 2.0) * 2.0).min(OWN_LIBERTY_BONUS_CAP),
    }
}

/// 角与边的位置加成：三、四线小加成，一线重罚，二线轻微罚。
fn position_bonus(point: Point, size: u8) -> f64 {
    let line = line_of(point, size);
    let line_bonus = match line {
        1 => -20.0,
        2 => -3.0,
        3 => 6.0,
        4 => 4.0,
        _ => 0.0,
    };
    let corner_bonus = if matches!(line, 3 | 4) && near_corner(point, size) {
        2.0
    } else {
        0.0
    };
    line_bonus + corner_bonus
}

/// 判断落子点四邻是否全为己方棋子（边界视为己方），即自填己方单点眼。
fn fills_own_eye(state: &GameState, point: Point, me: Color, size: u8) -> bool {
    let board = state.board();
    neighbors(point, size)
        .into_iter()
        .all(|neighbor| board.get(neighbor) == Some(me))
}

/// 到最近边界的距离（1 表示一线）。
fn line_of(point: Point, size: u8) -> u8 {
    let last = size.saturating_sub(1);
    let distance = point
        .x
        .min(last.saturating_sub(point.x))
        .min(point.y)
        .min(last.saturating_sub(point.y));
    distance.saturating_add(1)
}

/// 判断该点是否靠近某个角（到最近角点的曼哈顿距离不超过 6）。
fn near_corner(point: Point, size: u8) -> bool {
    let last = size.saturating_sub(1);
    let xs = [point.x, last.saturating_sub(point.x)];
    let ys = [point.y, last.saturating_sub(point.y)];
    let mut best = u8::MAX;
    for dx in xs {
        for dy in ys {
            best = best.min(dx.saturating_add(dy));
        }
    }
    best <= 6
}

/// 两个交叉点之间的曼哈顿距离。
fn manhattan(left: Point, right: Point) -> u8 {
    left.x.abs_diff(right.x) + left.y.abs_diff(right.y)
}

/// 返回棋盘内的四个正交相邻点。
fn neighbors(point: Point, size: u8) -> Vec<Point> {
    let mut result = Vec::with_capacity(4);
    if point.x > 0 {
        result.push(Point::new(point.x - 1, point.y));
    }
    if point.x + 1 < size {
        result.push(Point::new(point.x + 1, point.y));
    }
    if point.y > 0 {
        result.push(Point::new(point.x, point.y - 1));
    }
    if point.y + 1 < size {
        result.push(Point::new(point.x, point.y + 1));
    }
    result
}

/// 用栈计算 `start` 所在连通块的全部棋子及其气数。
///
/// `start` 为空点时返回空块与 0 气。
fn group_and_liberties(board: &Board, size: u8, start: Point) -> (Vec<Point>, usize) {
    let Some(color) = board.get(start) else {
        return (Vec::new(), 0);
    };
    let mut visited: HashSet<Point> = HashSet::from([start]);
    let mut liberties: HashSet<Point> = HashSet::new();
    let mut stack = vec![start];
    let mut group = Vec::new();
    while let Some(point) = stack.pop() {
        group.push(point);
        for neighbor in neighbors(point, size) {
            match board.get(neighbor) {
                None => {
                    liberties.insert(neighbor);
                }
                Some(stone) if stone == color => {
                    if visited.insert(neighbor) {
                        stack.push(neighbor);
                    }
                }
                Some(_) => {}
            }
        }
    }
    (group, liberties.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use weiqi_core::{GameConfig, MoveOutcome};
    use weiqi_engine::{Budget, Engine, EngineError};

    fn play(x: u8, y: u8) -> Move {
        Move::Play(Point::new(x, y))
    }

    fn state_with(size: u8, moves: &[Move]) -> GameState {
        GameState::replay(GameConfig::with_komi(size, 7.5).unwrap(), moves)
            .expect("测试局面应当合法")
    }

    #[test]
    fn hard_prefers_capture_over_other_moves() {
        // 白 (0,0),(1,0),(0,1) 仅剩 (0,2) 一气，黑可直接提 3 子。
        let state = state_with(
            9,
            &[
                play(2, 0),
                play(0, 0),
                play(1, 1),
                play(1, 0),
                play(5, 5),
                play(0, 1),
            ],
        );
        assert_eq!(state.to_move(), Color::Black);
        assert_eq!(state.captures(), (0, 0));
        let (group, liberties) = group_and_liberties(state.board(), 9, Point::new(0, 0));
        assert_eq!(group.len(), 3);
        assert_eq!(liberties, 1);

        let chosen = choose_move(
            &state,
            AiConfig {
                level: AiLevel::Hard,
                seed: 42,
            },
        );
        assert_eq!(chosen, Some(play(0, 2)));
    }

    #[test]
    fn hard_prefers_atari_without_capture() {
        // 白 (1,4) 尚有两气 (2,4)、(1,5)，黑于 (2,4) 打吃，并不提子。
        let state = state_with(9, &[play(0, 4), play(1, 4), play(1, 3), play(8, 8)]);
        assert_eq!(state.to_move(), Color::Black);
        let (_, liberties) = group_and_liberties(state.board(), 9, Point::new(1, 4));
        assert_eq!(liberties, 2);

        let chosen = choose_move(
            &state,
            AiConfig {
                level: AiLevel::Hard,
                seed: 7,
            },
        );
        assert_eq!(chosen, Some(play(2, 4)));

        // 确认该手只是打吃，不是提子。
        let mut after = state.clone();
        assert_eq!(
            after.play(play(2, 4)).unwrap(),
            MoveOutcome::Played { captured: 0 }
        );
        let (_, white_liberties) = group_and_liberties(after.board(), 9, Point::new(1, 4));
        assert_eq!(white_liberties, 1);
    }

    #[test]
    fn avoids_filling_own_single_point_eye() {
        // 黑 (0,1),(2,1),(1,0),(1,2) 围出单点眼 (1,1)。
        let state = state_with(
            9,
            &[
                play(0, 1),
                play(8, 8),
                play(2, 1),
                play(8, 0),
                play(1, 0),
                play(0, 8),
                play(1, 2),
                play(7, 7),
            ],
        );
        assert_eq!(state.to_move(), Color::Black);
        assert_eq!(state.board().get(Point::new(1, 1)), None);

        let chosen = choose_move(
            &state,
            AiConfig {
                level: AiLevel::Normal,
                seed: 3,
            },
        );
        assert_ne!(chosen, Some(play(1, 1)));
    }

    #[test]
    fn same_config_is_reproducible() {
        let state = state_with(9, &[play(0, 4), play(1, 4), play(1, 3), play(8, 8)]);
        for level in [AiLevel::Easy, AiLevel::Normal, AiLevel::Hard] {
            let config = AiConfig { level, seed: 12345 };
            assert_eq!(
                choose_move(&state, config),
                choose_move(&state, config),
                "{level:?} 在相同配置下应返回同一手"
            );
        }
    }

    #[test]
    fn finished_game_returns_none() {
        let state = state_with(9, &[Move::Pass, Move::Pass]);
        assert!(state.result().is_some());
        assert_eq!(choose_move(&state, AiConfig::default()), None);
    }

    #[test]
    fn chosen_move_is_always_legal_on_9x9() {
        // 只使用双数坐标，棋子之间互不相邻，保证重放始终合法且无提子。
        let config = GameConfig::with_komi(9, 7.5).unwrap();
        let points: Vec<Point> = (0..9u8)
            .step_by(2)
            .flat_map(|y| (0..9u8).step_by(2).map(move |x| Point::new(x, y)))
            .collect();
        let levels = [AiLevel::Easy, AiLevel::Normal, AiLevel::Hard];

        for count in [0usize, 10, 20, 24] {
            let moves: Vec<Move> = points
                .iter()
                .take(count)
                .map(|&point| Move::Play(point))
                .collect();
            let state = GameState::replay(config.clone(), &moves).expect("稀疏布局应当合法");
            let legal = state.legal_moves();
            for (index, level) in levels.into_iter().enumerate() {
                let chosen = choose_move(
                    &state,
                    AiConfig {
                        level,
                        seed: index as u64,
                    },
                );
                match chosen {
                    None => assert!(legal.is_empty()),
                    Some(Move::Play(point)) => assert!(legal.contains(&point)),
                    Some(other) => panic!("AI 不应返回 {other:?}"),
                }
            }
        }
    }

    #[test]
    fn random_9x9_positions_always_return_legal_move_or_none() {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};

        let mut state = GameState::new(GameConfig::with_komi(9, 7.5).unwrap());
        let levels = [AiLevel::Easy, AiLevel::Normal, AiLevel::Hard];
        let mut rng = StdRng::seed_from_u64(2026);
        for step in 0..80u32 {
            let legal = state.legal_moves();
            for (index, level) in levels.into_iter().enumerate() {
                let seed = u64::from(step) + index as u64;
                match choose_move(&state, AiConfig { level, seed }) {
                    None => assert!(legal.is_empty(), "step {step}: 有合法点却返回 None"),
                    Some(Move::Play(point)) => {
                        assert!(legal.contains(&point), "step {step}: {point:?} 非法")
                    }
                    Some(other) => panic!("AI 不应返回 {other:?}"),
                }
            }
            let ranked = rank_moves(&state, 3);
            assert!(ranked.len() <= 3);
            for candidate in ranked {
                assert!(
                    legal.contains(&candidate.point),
                    "step {step}: 排名含非法点"
                );
            }
            if legal.is_empty() {
                break;
            }
            // 随机推进一手，覆盖中盘提子与打劫等形态。
            let next = legal[rng.random_range(0..legal.len())];
            state.play(Move::Play(next)).expect("随机合法点应当可落子");
        }
    }

    #[test]
    fn heuristic_engine_genmove_matches_choose_move() {
        // 与 `hard_prefers_capture_over_other_moves` 相同的局面。
        let state = state_with(
            9,
            &[
                play(2, 0),
                play(0, 0),
                play(1, 1),
                play(1, 0),
                play(5, 5),
                play(0, 1),
            ],
        );
        let config = AiConfig {
            level: AiLevel::Hard,
            seed: 42,
        };
        let expected = choose_move(&state, config).expect("应存在合法落点");
        assert_eq!(
            HeuristicEngine::new(config).genmove(&state, Budget::default()),
            Ok(expected)
        );
    }

    #[test]
    fn heuristic_engine_rejects_finished_game() {
        let state = state_with(9, &[Move::Pass, Move::Pass]);
        assert!(state.result().is_some());
        let mut engine = HeuristicEngine::new(AiConfig::default());
        assert_eq!(
            engine.genmove(&state, Budget::default()),
            Err(EngineError::Unavailable)
        );
    }

    #[test]
    fn heuristic_engine_analyze_is_unavailable() {
        let state = state_with(9, &[play(0, 4), play(1, 4)]);
        let mut engine = HeuristicEngine::new(AiConfig::default());
        assert_eq!(
            engine.analyze(&state, Budget::default()),
            Err(EngineError::Unavailable)
        );
    }

    fn sparse_moves(size: u8, count: usize) -> Vec<Move> {
        (0..size)
            .step_by(2)
            .flat_map(|y| (0..size).step_by(2).map(move |x| play(x, y)))
            .take(count)
            .collect()
    }

    fn assert_choice(state: &GameState, level: AiLevel, seed: u64, expected: Point) {
        assert_eq!(
            choose_move(state, AiConfig { level, seed }),
            Some(Move::Play(expected)),
            "{level:?} seed={seed}"
        );
    }

    #[test]
    fn rank_moves_is_sorted_and_truncated() {
        let state = state_with(9, &[play(0, 4), play(1, 4), play(1, 3), play(8, 8)]);
        let all = rank_moves(&state, usize::MAX);
        assert_eq!(all.len(), state.legal_moves().len());
        for pair in all.windows(2) {
            assert!(pair[0].score >= pair[1].score);
            if pair[0].score == pair[1].score {
                assert!(
                    (pair[0].point.y, pair[0].point.x) < (pair[1].point.y, pair[1].point.x),
                    "同分候选应按坐标升序"
                );
            }
        }
        for candidate in &all {
            assert!(state.board().get(candidate.point).is_none());
            assert!(candidate.score.is_finite());
        }

        let limited = rank_moves(&state, 3);
        assert_eq!(limited, all[..3].to_vec());
        assert!(rank_moves(&state, 0).is_empty());
    }

    #[test]
    fn rank_moves_returns_empty_for_finished_game() {
        let state = state_with(9, &[Move::Pass, Move::Pass]);
        assert!(state.result().is_some());
        assert!(rank_moves(&state, 10).is_empty());
    }

    /// 空盘的首选必须是星位，且前三个候选要分散在不同区域。
    ///
    /// 回归：旧评分只按坐标稳定排序，19 路空盘会给出 C17/D17/E17 三个相邻
    /// 同分候选，AI 与复盘提示都像是“贴着下”。
    #[test]
    fn empty_board_prefers_spread_star_points() {
        let state = GameState::new(GameConfig::with_komi(19, 7.5).unwrap());
        let stars = state.board().star_points();
        let ranked = rank_moves(&state, 3);
        assert_eq!(ranked.len(), 3);
        for candidate in &ranked {
            assert!(
                stars.contains(&candidate.point),
                "空盘首选应为星位，实际 {:?}",
                candidate.point
            );
        }
        for (index, left) in ranked.iter().enumerate() {
            for right in &ranked[index + 1..] {
                assert!(
                    manhattan(left.point, right.point) >= 4,
                    "开局候选不应相邻：{:?} 与 {:?}",
                    left.point,
                    right.point
                );
            }
        }
    }

    /// 对手先在角上 3-3 落子后，AI 不应贴着它占同角 4-4 星位。
    #[test]
    fn opening_star_bonus_is_suppressed_next_to_a_stone() {
        let state = state_with(19, &[play(2, 2)]);
        let stars = state.board().star_points();
        let best = rank_moves(&state, 1);
        let best = best.first().expect("空盘应存在候选").point;
        assert!(stars.contains(&best), "AI 应仍选星位，实际 {best:?}");
        assert_ne!(best, Point::new(3, 3), "不应贴着对手的 3-3 下 4-4");
        assert!(
            manhattan(best, Point::new(2, 2)) >= 3,
            "开局落点应远离已有棋子，实际 {best:?}"
        );
    }

    #[test]
    fn rank_moves_only_returns_legal_points_on_9x9() {
        let config = GameConfig::with_komi(9, 7.5).unwrap();
        let points: Vec<Point> = (0..9u8)
            .step_by(2)
            .flat_map(|y| (0..9u8).step_by(2).map(move |x| Point::new(x, y)))
            .collect();
        for count in [0usize, 10, 20, 24] {
            let moves: Vec<Move> = points.iter().take(count).map(|&p| Move::Play(p)).collect();
            let state = GameState::replay(config.clone(), &moves).expect("稀疏布局应当合法");
            let legal = state.legal_moves();
            let ranked = rank_moves(&state, 5);
            assert!(ranked.len() <= 5);
            for candidate in ranked {
                assert!(legal.contains(&candidate.point));
            }
        }
    }

    /// 固定局面 × 三级难度 × 多种子的走子应与 A12 优化前快照一致。
    #[test]
    fn fixed_positions_match_pre_a12_baseline() {
        let capture = state_with(
            9,
            &[
                play(2, 0),
                play(0, 0),
                play(1, 1),
                play(1, 0),
                play(5, 5),
                play(0, 1),
            ],
        );
        assert_choice(&capture, AiLevel::Hard, 0, Point::new(0, 2));

        let atari = state_with(9, &[play(0, 4), play(1, 4), play(1, 3), play(8, 8)]);
        assert_choice(&atari, AiLevel::Hard, 0, Point::new(2, 4));

        let eye = state_with(
            9,
            &[
                play(0, 1),
                play(8, 8),
                play(2, 1),
                play(8, 0),
                play(1, 0),
                play(0, 8),
                play(1, 2),
                play(7, 7),
            ],
        );
        assert_choice(&eye, AiLevel::Normal, 0, Point::new(2, 6));

        let sparse9 = state_with(9, &sparse_moves(9, 20));
        assert_choice(&sparse9, AiLevel::Hard, 3, Point::new(6, 5));

        let sparse13 = state_with(13, &sparse_moves(13, 20));
        assert_choice(&sparse13, AiLevel::Easy, 1, Point::new(5, 2));

        let sparse19 = state_with(19, &sparse_moves(19, 40));
        assert_choice(&sparse19, AiLevel::Normal, 4, Point::new(16, 3));

        let mid19 = state_with(
            19,
            &[
                play(3, 3),
                play(15, 15),
                play(15, 3),
                play(3, 15),
                play(9, 9),
                play(3, 9),
                play(9, 3),
                play(15, 9),
                play(9, 15),
                play(9, 6),
                play(6, 9),
                play(12, 9),
                play(9, 12),
                play(5, 5),
                play(13, 13),
            ],
        );
        assert_choice(&mid19, AiLevel::Hard, 0, Point::new(15, 16));
    }
}
