use std::collections::{BTreeSet, HashSet};

use crate::board::{group_and_liberties, neighbors, point_from_index, star_axis};
use crate::score::{area_score, japanese_score};
use crate::zobrist;
use crate::{
    Board, Color, EndMode, EndReason, GameConfig, GameRecord, GameResult, KoRule, Move,
    MoveOutcome, Point, RuleViolation, Ruleset, Score,
};

/// 一次落子模拟的结果，用于在提交前完成全部合法性校验。
struct PlayEval {
    cells: Vec<Option<Color>>,
    captured: Vec<usize>,
    ko_point: Option<Point>,
}

/// 单次落子模拟的结果；不修改原对局状态。
///
/// 通过 [`GameState::simulate`] 创建，供 AI 在提交前评估候选点。
#[derive(Debug, Clone)]
pub struct MoveSimulation {
    board: Board,
    point: Point,
    color: Color,
    captured: usize,
    ko_point: Option<Point>,
}

impl MoveSimulation {
    /// 被模拟的落子点。
    #[must_use]
    pub fn point(&self) -> Point {
        self.point
    }

    /// 落子一方的颜色（即模拟前局面的行棋方）。
    #[must_use]
    pub fn color(&self) -> Color {
        self.color
    }

    /// 落子后的棋盘。
    #[must_use]
    pub fn board(&self) -> &Board {
        &self.board
    }

    /// 本手提掉的对方棋子数。
    #[must_use]
    pub fn captured(&self) -> usize {
        self.captured
    }

    /// 落子后形成的劫点。
    #[must_use]
    pub fn ko_point(&self) -> Option<Point> {
        self.ko_point
    }

    /// 落子后 `point` 所在棋块的气数；空点或越界返回 0。
    #[must_use]
    pub fn liberties_at(&self, point: Point) -> usize {
        let Some(index) = self.board.index(point) else {
            return 0;
        };
        if self.board.cells().get(index).copied().flatten().is_none() {
            return 0;
        }
        group_and_liberties(self.board.cells(), usize::from(self.board.size()), index).1
    }
}

/// 一局棋的完整状态。
#[derive(Debug, Clone)]
pub struct GameState {
    board: Board,
    config: GameConfig,
    to_move: Color,
    /// 开局行棋方，用于 SGF 导出的 `PL`。
    initial_to_move: Color,
    captures: (u32, u32),
    ko_point: Option<Point>,
    move_number: u32,
    hash: u64,
    /// 上一手之前的局面 Zobrist，用于判定立即回提。
    prev_hash: Option<u64>,
    /// 曾经出现过的局面 Zobrist（含初始局面），用于位置超级劫。
    positions: HashSet<u64>,
    history: Vec<Move>,
    result: Option<GameResult>,
    /// 是否处于双方确认死子的计分阶段。
    scoring: bool,
    /// 开局摆子（含让子），供 SGF 导出。
    setup: Vec<(Point, Color)>,
}

impl GameState {
    /// 从配置创建新对局，黑先。
    #[must_use]
    pub fn new(config: GameConfig) -> Self {
        let board = Board::empty(config.size);
        let hash = zobrist::compute(board.cells());
        Self {
            board,
            config,
            to_move: Color::Black,
            initial_to_move: Color::Black,
            captures: (0, 0),
            ko_point: None,
            move_number: 0,
            hash,
            prev_hash: None,
            positions: HashSet::from([hash]),
            history: Vec::new(),
            result: None,
            scoring: false,
            setup: Vec::new(),
        }
    }

    /// 从配置与开局摆子创建对局。
    ///
    /// 让子局由调用方把 `to_move` 设为白方（让子方为黑方）。
    ///
    /// # Errors
    ///
    /// 摆子越界返回 [`RuleViolation::OutOfBounds`]，重复或占用返回
    /// [`RuleViolation::Occupied`]。
    pub fn new_with_setup(
        config: GameConfig,
        black_setup: &[Point],
        white_setup: &[Point],
        to_move: Color,
    ) -> Result<Self, RuleViolation> {
        let size_usize = usize::from(config.size);
        let mut cells = vec![None; size_usize * size_usize];
        let mut setup = Vec::with_capacity(black_setup.len() + white_setup.len());
        for (points, color) in [(black_setup, Color::Black), (white_setup, Color::White)] {
            for &point in points {
                if point.x >= config.size || point.y >= config.size {
                    return Err(RuleViolation::OutOfBounds);
                }
                let index = usize::from(point.y) * size_usize + usize::from(point.x);
                if cells[index].is_some() {
                    return Err(RuleViolation::Occupied);
                }
                cells[index] = Some(color);
                setup.push((point, color));
            }
        }

        let mut state = Self::new(config);
        state.board.set_cells(cells);
        state.hash = zobrist::compute(state.board.cells());
        state.positions = HashSet::from([state.hash]);
        state.to_move = to_move;
        state.initial_to_move = to_move;
        state.setup = setup;
        Ok(state)
    }

    /// 开局摆子（含让子），顺序为黑先白后、按传入顺序。
    #[must_use]
    pub fn setup(&self) -> &[(Point, Color)] {
        &self.setup
    }

    #[must_use]
    pub fn config(&self) -> &GameConfig {
        &self.config
    }

    /// 更新贴目与计分规则；只影响计分，不改变棋盘、历史、劫规则与行棋方。
    ///
    /// 复盘时校正导入棋谱的 `KM` / `RU` 后，当前局面与「从这手续弈」都必须
    /// 使用同一份配置，否则保存与续弈会得到互相矛盾的贴目/规则。
    pub fn set_scoring_config(&mut self, komi: f32, ruleset: Ruleset) {
        self.config.komi = komi;
        self.config.ruleset = ruleset;
    }

    #[must_use]
    pub fn board(&self) -> &Board {
        &self.board
    }

    #[must_use]
    pub fn to_move(&self) -> Color {
        self.to_move
    }

    /// 开局行棋方（`PL` 语义），不随对局推进改变。
    #[must_use]
    pub fn initial_to_move(&self) -> Color {
        self.initial_to_move
    }

    #[must_use]
    pub fn move_number(&self) -> u32 {
        self.move_number
    }

    /// 返回 (黑方提子数, 白方提子数)。
    #[must_use]
    pub fn captures(&self) -> (u32, u32) {
        self.captures
    }

    #[must_use]
    pub fn last_move(&self) -> Option<Move> {
        self.history.last().copied()
    }

    #[must_use]
    pub fn ko_point(&self) -> Option<Point> {
        self.ko_point
    }

    #[must_use]
    pub fn zobrist(&self) -> u64 {
        self.hash
    }

    /// 判断一手棋是否合法，不修改任何状态。
    #[must_use]
    pub fn is_legal(&self, mv: Move) -> bool {
        if self.result.is_some() || self.scoring {
            return false;
        }
        match mv {
            Move::Play(p) => self.check_play(p).is_ok(),
            Move::Pass | Move::Resign => true,
        }
    }

    /// 当前所有可落子的空点。
    #[must_use]
    pub fn legal_moves(&self) -> Vec<Point> {
        let mut moves = Vec::new();
        if self.result.is_some() || self.scoring {
            return moves;
        }
        let size = self.board.size();
        for y in 0..size {
            for x in 0..size {
                let point = Point::new(x, y);
                if self.board.get(point).is_none() && self.check_play(point).is_ok() {
                    moves.push(point);
                }
            }
        }
        moves
    }

    /// 模拟在 `point` 落子并返回结果；不修改任何状态。
    ///
    /// 合法性判定与 [`GameState::play`] 完全一致。
    ///
    /// # Errors
    ///
    /// 按「对局已结束 → 越界 → 占用 → 自杀 → 劫 → 超级劫」的顺序返回 [`RuleViolation`]。
    pub fn simulate(&self, point: Point) -> Result<MoveSimulation, RuleViolation> {
        if self.result.is_some() || self.scoring {
            return Err(RuleViolation::GameOver);
        }
        let eval = self.check_play(point)?;
        let mut board = Board::empty(self.board.size());
        board.set_cells(eval.cells);
        Ok(MoveSimulation {
            board,
            point,
            color: self.to_move,
            captured: eval.captured.len(),
            ko_point: eval.ko_point,
        })
    }

    /// 执行一手棋；非法走子返回错误且不改变任何状态。
    ///
    /// # Errors
    ///
    /// 按「对局已结束 → 越界 → 占用 → 自杀 → 劫 → 超级劫」的顺序返回 [`RuleViolation`]。
    pub fn play(&mut self, mv: Move) -> Result<MoveOutcome, RuleViolation> {
        if self.result.is_some() || self.scoring {
            return Err(RuleViolation::GameOver);
        }
        match mv {
            Move::Play(point) => self.play_stone(point),
            Move::Pass => Ok(self.pass_move()),
            Move::Resign => Ok(self.resign_move()),
        }
    }

    #[must_use]
    pub fn result(&self) -> Option<&GameResult> {
        self.result.as_ref()
    }

    /// 按当前棋规实时计算分数（含贴目）。
    ///
    /// 未标记死子时按盘面活子计分；中国规则按区域法，日本规则按数目法并计入提子。
    #[must_use]
    pub fn score(&self) -> Score {
        self.score_with(&BTreeSet::new())
    }

    /// 按指定死子集合计分。
    ///
    /// 两种规则都会先移除 `dead_stones` 中实际有子的点：中国规则按区域法
    /// 结算，日本规则把死子计入对方提子。
    #[must_use]
    pub fn score_with(&self, dead_stones: &BTreeSet<Point>) -> Score {
        match self.config.ruleset {
            Ruleset::Chinese => {
                let size = self.board.size();
                let size_usize = usize::from(size);
                let mut cells = self.board.cells().to_vec();
                for &point in dead_stones {
                    if point.x >= size || point.y >= size {
                        continue;
                    }
                    let index = usize::from(point.y) * size_usize + usize::from(point.x);
                    if cells.get(index).copied().flatten().is_some() {
                        cells[index] = None;
                    }
                }
                area_score(&cells, size, self.config.komi, self.captures)
            }
            Ruleset::Japanese => japanese_score(
                self.board.cells(),
                self.board.size(),
                self.config.komi,
                self.captures,
                dead_stones,
            ),
        }
    }

    /// 本地保守死子提议：无眼、被单色围住且对方气数占优的棋块。
    ///
    /// 只用于计分阶段的建议标记，调用方必须允许手动修正；缺少外部引擎时
    /// 作为兜底。纯几何判断，不读引擎、时钟或文件。
    #[must_use]
    pub fn suggest_dead_stones(&self) -> BTreeSet<Point> {
        crate::score::suggested_dead_stones(self.board.cells(), self.board.size())
    }

    /// 是否处于双方确认死子的计分阶段。
    #[must_use]
    pub fn is_scoring(&self) -> bool {
        self.scoring
    }

    /// 计分可视化的地域归属：按 `dead_stones` 移除死子后，返回每个归属明确的空点。
    ///
    /// 与 [`Self::score_with`] 使用同一套地域判定（双活公气不计），只用于展示，
    /// 不改变分数计算。
    #[must_use]
    pub fn territory_points(&self, dead_stones: &BTreeSet<Point>) -> Vec<(Point, Color)> {
        let size = self.board.size();
        let size_usize = usize::from(size);
        let mut cells = self.board.cells().to_vec();
        for &point in dead_stones {
            if point.x >= size || point.y >= size {
                continue;
            }
            let index = usize::from(point.y) * size_usize + usize::from(point.x);
            if cells.get(index).copied().flatten().is_some() {
                cells[index] = None;
            }
        }
        crate::score::territory_points(&cells, size)
    }

    /// 在计分阶段按 `dead_stones` 完成结算，写入结果并结束计分。
    ///
    /// # Errors
    ///
    /// 当前不处于计分阶段时返回 [`RuleViolation::GameOver`]。
    pub fn finalize_score(
        &mut self,
        dead_stones: &BTreeSet<Point>,
    ) -> Result<GameResult, RuleViolation> {
        if !self.scoring {
            return Err(RuleViolation::GameOver);
        }
        let score = self.score_with(dead_stones);
        let result = GameResult {
            winner: score.winner,
            reason: EndReason::ScoreAgreed,
            score,
        };
        self.scoring = false;
        self.result = Some(result.clone());
        Ok(result)
    }

    /// 退出计分阶段继续对弈；已写入的终局结果不受影响。
    ///
    /// 双 `Pass` 后最后一手仍是 `Pass`，因此继续对弈后再次双 `Pass`
    /// 会重新进入计分阶段；劫点保持为空。
    pub fn resume_from_scoring(&mut self) {
        self.scoring = false;
        self.ko_point = None;
    }

    /// 完整的走子序列（含 `Pass` / `Resign`）。
    #[must_use]
    pub fn history(&self) -> &[Move] {
        &self.history
    }

    /// 复盘用局面快照：保留棋盘、行棋方、提子、劫、手数、历史与终局结果，
    /// 只丢弃随时间线性增长的超级劫局面集合。
    ///
    /// 逐手保存这类快照用于复盘跳转时，常驻内存仍受 19 路 722 手上限约束
    /// （见 `weiqi-client/tests/memory_budget.rs`）。该快照只宜用于展示与
    /// 分析；若要继续落子，应改用 [`GameState::replay`] 重建完整状态。
    #[must_use]
    pub fn position_snapshot(&self) -> Self {
        Self {
            board: self.board.clone(),
            config: self.config.clone(),
            to_move: self.to_move,
            initial_to_move: self.initial_to_move,
            captures: self.captures,
            ko_point: self.ko_point,
            move_number: self.move_number,
            hash: self.hash,
            prev_hash: self.prev_hash,
            positions: HashSet::from([self.hash]),
            history: self.history.clone(),
            result: self.result.clone(),
            scoring: self.scoring,
            setup: self.setup.clone(),
        }
    }

    /// 把走子序列重放到新的对局状态。
    ///
    /// # Errors
    ///
    /// 序列中出现非法走子时返回对应的 [`RuleViolation`]。
    pub fn replay(config: GameConfig, moves: &[Move]) -> Result<Self, RuleViolation> {
        let mut state = Self::new(config);
        for &mv in moves {
            state.play(mv)?;
        }
        Ok(state)
    }

    /// 从配置、开局摆子与走子序列重建对局。
    ///
    /// 摆子（含让子）与开局行棋方都会保留，悔棋后重建不会丢失摆子。
    ///
    /// # Errors
    ///
    /// 摆子越界/重叠或走子非法时返回对应的 [`RuleViolation`]。
    pub fn replay_with_setup(
        config: GameConfig,
        setup: &[(Point, Color)],
        to_move: Color,
        moves: &[Move],
    ) -> Result<Self, RuleViolation> {
        let black: Vec<Point> = setup
            .iter()
            .filter(|(_, color)| *color == Color::Black)
            .map(|(point, _)| *point)
            .collect();
        let white: Vec<Point> = setup
            .iter()
            .filter(|(_, color)| *color == Color::White)
            .map(|(point, _)| *point)
            .collect();
        let mut state = Self::new_with_setup(config, &black, &white, to_move)?;
        for &mv in moves {
            state.play(mv)?;
        }
        Ok(state)
    }

    /// 从棋盘记录重建对局：先摆放开局棋子，再从记录的开局行棋方起重放走子。
    ///
    /// # Errors
    ///
    /// 摆子越界/重叠或走子非法时返回对应的 [`RuleViolation`]。
    pub fn replay_record(record: &GameRecord) -> Result<Self, RuleViolation> {
        Self::replay_with_setup(
            record.config.clone(),
            &record.setup,
            record.to_move,
            &record.moves,
        )
    }

    /// 校验落子并生成模拟结果；不修改状态。
    fn check_play(&self, point: Point) -> Result<PlayEval, RuleViolation> {
        let index = self.board.index(point).ok_or(RuleViolation::OutOfBounds)?;
        if self.board.cells().get(index).copied().flatten().is_some() {
            return Err(RuleViolation::Occupied);
        }
        let eval = evaluate_play(self.board.cells(), self.board.size(), index, self.to_move)?;
        let mut candidate = None;
        if self.ko_point == Some(point) || self.config.ko_rule == KoRule::PositionalSuperko {
            let opponent = self.to_move.opposite();
            let mut hash = self.hash;
            for &stone in &eval.captured {
                hash ^= zobrist::stone_hash(stone, opponent);
            }
            hash ^= zobrist::stone_hash(index, self.to_move);
            candidate = Some(hash);
        }
        // 立即回提只有在真正复现上一手之前的局面时才算劫；
        // 倒扑等多子提回不会复现该局面，因而是合法的。
        if self.ko_point == Some(point) && self.prev_hash == candidate {
            return Err(RuleViolation::Ko);
        }
        if self.config.ko_rule == KoRule::PositionalSuperko {
            let candidate = candidate.unwrap_or_default();
            if self.positions.contains(&candidate) {
                return Err(RuleViolation::Superko);
            }
        }
        Ok(eval)
    }

    fn play_stone(&mut self, point: Point) -> Result<MoveOutcome, RuleViolation> {
        let index = self.board.index(point).ok_or(RuleViolation::OutOfBounds)?;
        let eval = self.check_play(point)?;
        let color = self.to_move;
        let opponent = color.opposite();
        let captured_count = eval.captured.len();
        let captured_u32 = u32::try_from(captured_count).unwrap_or(u32::MAX);

        self.prev_hash = Some(self.hash);
        for &stone in &eval.captured {
            self.hash ^= zobrist::stone_hash(stone, opponent);
        }
        self.hash ^= zobrist::stone_hash(index, color);
        match color {
            Color::Black => self.captures.0 += captured_u32,
            Color::White => self.captures.1 += captured_u32,
        }
        self.board.set_cells(eval.cells);
        self.ko_point = eval.ko_point;
        self.to_move = opponent;
        self.move_number += 1;
        self.positions.insert(self.hash);
        self.history.push(Move::Play(point));
        Ok(MoveOutcome::Played {
            captured: captured_count,
        })
    }

    fn pass_move(&mut self) -> MoveOutcome {
        let was_pass = self.last_move() == Some(Move::Pass);
        self.prev_hash = Some(self.hash);
        self.history.push(Move::Pass);
        self.move_number += 1;
        self.ko_point = None;
        self.to_move = self.to_move.opposite();
        self.positions.insert(self.hash);
        if was_pass {
            if self.config.end_mode == EndMode::AgreeDeadStones {
                self.scoring = true;
                MoveOutcome::Scoring
            } else {
                self.finish(EndReason::DoublePass, None);
                MoveOutcome::Finished
            }
        } else {
            MoveOutcome::Passed
        }
    }

    fn resign_move(&mut self) -> MoveOutcome {
        let winner = self.to_move.opposite();
        self.history.push(Move::Resign);
        self.move_number += 1;
        self.finish(EndReason::Resign, Some(winner));
        MoveOutcome::Resigned
    }

    fn finish(&mut self, reason: EndReason, winner: Option<Color>) {
        let score = self.score();
        self.result = Some(GameResult {
            winner: winner.or(score.winner),
            reason,
            score,
        });
    }
}

/// 固定让子（2–9 子）的摆子点，按标准顺序：先四角、再四边、最后天元。
///
/// 5 子为四角加天元，7 子为四角加左右边中点与天元；其余按四角、四边、
/// 天元顺序取点。让子数不足 2 或超过 9 时截断/返回空；小棋盘上重合的点
/// 会自动去重，因此实际返回数可能少于请求数。
#[must_use]
pub fn handicap_points(size: u8, count: u8) -> Vec<Point> {
    let Some([edge, center, far]) = star_axis(size) else {
        return Vec::new();
    };
    let corners = [
        Point::new(edge, far),
        Point::new(far, edge),
        Point::new(edge, edge),
        Point::new(far, far),
    ];
    let sides_and_center = [
        Point::new(edge, center),
        Point::new(far, center),
        Point::new(center, far),
        Point::new(center, edge),
        Point::new(center, center),
    ];
    let tail: Vec<Point> = match count {
        5 => vec![Point::new(center, center)],
        7 => vec![
            Point::new(edge, center),
            Point::new(far, center),
            Point::new(center, center),
        ],
        _ => sides_and_center.to_vec(),
    };
    let mut points: Vec<Point> = Vec::new();
    for point in corners.into_iter().chain(tail) {
        if points.len() >= usize::from(count) {
            break;
        }
        if !points.contains(&point) {
            points.push(point);
        }
    }
    points
}

/// 在 `cells` 的副本上模拟落子：先提掉无气的对方连通块，再检查己方是否有气。
fn evaluate_play(
    cells: &[Option<Color>],
    size: u8,
    index: usize,
    color: Color,
) -> Result<PlayEval, RuleViolation> {
    let size_usize = usize::from(size);
    let mut work = cells.to_vec();
    if let Some(cell) = work.get_mut(index) {
        *cell = Some(color);
    }
    let opponent = color.opposite();
    let mut captured = Vec::new();
    for neighbor in neighbors(index, size_usize) {
        let Some(neighbor) = neighbor else {
            continue;
        };
        if work.get(neighbor).copied().flatten() != Some(opponent) {
            continue;
        }
        let (group, liberties) = group_and_liberties(&work, size_usize, neighbor);
        if liberties == 0 {
            for &stone in &group {
                if let Some(cell) = work.get_mut(stone) {
                    *cell = None;
                }
            }
            captured.extend(group);
        }
    }

    let (_own_group, own_liberties) = group_and_liberties(&work, size_usize, index);
    if own_liberties == 0 {
        return Err(RuleViolation::Suicide);
    }

    let ko_point = if captured.len() == 1 && own_liberties == 1 {
        captured.first().map(|&stone| point_from_index(stone, size))
    } else {
        None
    };

    Ok(PlayEval {
        cells: work,
        captured,
        ko_point,
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::InvalidBoardSize;

    fn arbitrary_move() -> impl Strategy<Value = Move> {
        prop_oneof![
            (0u8..25, 0u8..25).prop_map(|(x, y)| Move::Play(Point::new(x, y))),
            Just(Move::Pass),
            Just(Move::Resign),
        ]
    }

    proptest! {
        /// 任意走子序列下：不 panic、棋盘尺寸不变、Zobrist 与棋盘重算一致、
        /// 提子数单调不减、手数等于历史长度。
        #[test]
        fn random_moves_keep_invariants(
            size in prop::sample::select(vec![9u8, 13, 19]),
            moves in prop::collection::vec(arbitrary_move(), 0..200),
        ) {
            let config = GameConfig::new(size).unwrap();
            let mut state = GameState::new(config);
            let initial_size = state.board().size();
            let mut last_captures = state.captures();
            for mv in moves {
                let _ = state.play(mv);
                prop_assert_eq!(state.board().size(), initial_size);
                prop_assert_eq!(state.zobrist(), zobrist::compute(state.board().cells()));
                let captures = state.captures();
                prop_assert!(captures.0 >= last_captures.0);
                prop_assert!(captures.1 >= last_captures.1);
                last_captures = captures;
                prop_assert_eq!(state.move_number() as usize, state.history().len());
            }
        }
    }

    #[test]
    fn scoring_config_update_keeps_board_and_changes_score_inputs() {
        let mut state = GameState::new(GameConfig::new(9).unwrap());
        state.play(Move::Play(Point::new(2, 2))).unwrap();
        let before = state.board().cells().to_vec();
        let moves = state.move_number();

        state.set_scoring_config(0.0, Ruleset::Japanese);
        assert!(state.config().komi.abs() < f32::EPSILON);
        assert_eq!(state.config().ruleset, Ruleset::Japanese);
        assert_eq!(state.board().cells(), before.as_slice());
        assert_eq!(state.move_number(), moves);
        assert_eq!(state.history().len(), 1);
    }

    // ---- 手工构造局面的辅助函数（可访问私有字段） ----

    fn build_state(
        size: u8,
        stones: &[(Point, Color)],
        to_move: Color,
        ko_rule: KoRule,
        ko_point: Option<Point>,
    ) -> GameState {
        let size_usize = usize::from(size);
        let mut cells = vec![None; size_usize * size_usize];
        for &(point, color) in stones {
            let index = usize::from(point.y) * size_usize + usize::from(point.x);
            cells[index] = Some(color);
        }
        let mut board = Board::empty(size);
        board.set_cells(cells);
        let hash = zobrist::compute(board.cells());
        GameState {
            board,
            config: GameConfig {
                size,
                komi: 7.5,
                ko_rule,
                ruleset: Ruleset::Chinese,
                end_mode: EndMode::Immediate,
                handicap: 0,
            },
            to_move,
            initial_to_move: to_move,
            captures: (0, 0),
            ko_point,
            move_number: 0,
            hash,
            prev_hash: None,
            positions: HashSet::from([hash]),
            history: Vec::new(),
            result: None,
            scoring: false,
            setup: Vec::new(),
        }
    }

    /// 在 `(ox, oy)` 处放置一个劫形；`state1 == true` 表示黑子已在 `q` 位、`p` 位为空。
    fn add_ko_shape(stones: &mut Vec<(Point, Color)>, ox: u8, oy: u8, state1: bool) {
        let at = |x: u8, y: u8| Point::new(ox + x, oy + y);
        for point in [at(0, 1), at(1, 0), at(2, 1)] {
            stones.push((point, Color::Black));
        }
        for point in [at(0, 2), at(2, 2), at(1, 3)] {
            stones.push((point, Color::White));
        }
        if state1 {
            stones.push((at(1, 2), Color::Black));
        } else {
            stones.push((at(1, 1), Color::White));
        }
    }

    fn triple_ko_position(ko_rule: KoRule) -> GameState {
        let mut stones = Vec::new();
        // 三个互不相邻的劫形：1 与 3 处于状态 0，2 处于状态 1。
        add_ko_shape(&mut stones, 0, 0, false);
        add_ko_shape(&mut stones, 6, 0, true);
        add_ko_shape(&mut stones, 3, 4, false);
        build_state(9, &stones, Color::Black, ko_rule, None)
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Snapshot {
        hash: u64,
        move_number: u32,
        to_move: Color,
        captures: (u32, u32),
        ko_point: Option<Point>,
        history_len: usize,
        cells: Vec<Option<Color>>,
    }

    fn snapshot(state: &GameState) -> Snapshot {
        Snapshot {
            hash: state.zobrist(),
            move_number: state.move_number(),
            to_move: state.to_move(),
            captures: state.captures(),
            ko_point: state.ko_point(),
            history_len: state.history().len(),
            cells: state.board().cells().to_vec(),
        }
    }

    fn triple_ko_cycle() -> [Move; 6] {
        [
            Move::Play(Point::new(1, 2)),
            Move::Play(Point::new(7, 1)),
            Move::Play(Point::new(4, 6)),
            Move::Play(Point::new(1, 1)),
            Move::Play(Point::new(7, 2)),
            Move::Play(Point::new(4, 5)),
        ]
    }

    #[test]
    fn positional_superko_rejects_long_cycle() {
        let mut state = triple_ko_position(KoRule::PositionalSuperko);
        let cycle = triple_ko_cycle();
        // 前三劫循环共 6 手，前 5 手都产生全新的历史局面。
        for mv in &cycle[..5] {
            state.play(*mv).unwrap();
        }
        let before = snapshot(&state);
        // 第 6 手让棋盘完整回到初始局面（三劫循环闭合），位置超级劫拒绝。
        assert_eq!(state.play(cycle[5]).unwrap_err(), RuleViolation::Superko);
        assert_eq!(snapshot(&state), before);
        assert!(!state.is_legal(cycle[5]));
    }

    #[test]
    fn simple_ko_allows_long_cycle() {
        let mut state = triple_ko_position(KoRule::Simple);
        let start_hash = state.zobrist();
        for mv in triple_ko_cycle() {
            state.play(mv).unwrap();
        }
        // 六手之后棋盘回到初始局面；简单劫不禁止循环。
        assert_eq!(state.zobrist(), start_hash);
        // 继续重复第一步依然被允许。
        state.play(triple_ko_cycle()[0]).unwrap();
    }

    #[test]
    fn immediate_recapture_is_ko_under_both_rules() {
        for ko_rule in [KoRule::Simple, KoRule::PositionalSuperko] {
            let mut state = triple_ko_position(ko_rule);
            state.play(Move::Play(Point::new(1, 2))).unwrap();
            assert_eq!(state.ko_point(), Some(Point::new(1, 1)));
            let before = snapshot(&state);
            assert_eq!(
                state.play(Move::Play(Point::new(1, 1))).unwrap_err(),
                RuleViolation::Ko
            );
            assert_eq!(snapshot(&state), before);
        }
    }

    #[test]
    fn pass_is_allowed_under_superko() {
        let mut state = triple_ko_position(KoRule::PositionalSuperko);
        state.play(Move::Play(Point::new(1, 2))).unwrap();
        assert_eq!(state.play(Move::Pass).unwrap(), MoveOutcome::Passed);
        // 双 Pass 照常终局。
        assert_eq!(state.play(Move::Pass).unwrap(), MoveOutcome::Finished);
    }

    #[test]
    fn replay_matches_under_both_ko_rules() {
        let moves = [
            Move::Play(Point::new(4, 3)),
            Move::Play(Point::new(4, 4)),
            Move::Play(Point::new(4, 5)),
            Move::Play(Point::new(3, 3)),
            Move::Play(Point::new(5, 4)),
            Move::Play(Point::new(3, 5)),
            Move::Pass,
            Move::Play(Point::new(2, 4)),
            Move::Play(Point::new(3, 4)),
            Move::Pass,
        ];
        let simple = GameState::replay(
            GameConfig::new(9).unwrap().with_ko_rule(KoRule::Simple),
            &moves,
        )
        .unwrap();
        let superko = GameState::replay(GameConfig::new(9).unwrap(), &moves).unwrap();
        assert_eq!(simple.zobrist(), superko.zobrist());
        assert_eq!(simple.history(), superko.history());
        assert_eq!(simple.move_number(), superko.move_number());
    }

    #[test]
    fn replay_with_setup_keeps_handicap_stones() {
        let config = GameConfig::new(19).unwrap().with_handicap(3);
        let setup: Vec<(Point, Color)> = handicap_points(19, 3)
            .into_iter()
            .map(|point| (point, Color::Black))
            .collect();
        let first = Move::Play(Point::new(9, 9));
        let second = Move::Play(Point::new(9, 10));

        let full =
            GameState::replay_with_setup(config.clone(), &setup, Color::White, &[first, second])
                .unwrap();
        assert_eq!(full.setup().len(), 3);
        assert_eq!(full.to_move(), Color::White);
        for &(point, _) in &setup {
            assert_eq!(full.board().get(point), Some(Color::Black));
        }

        // 悔掉最后一手：只重放第一手，摆子与行棋方仍应保留。
        let trimmed = GameState::replay_with_setup(config, &setup, Color::White, &[first]).unwrap();
        assert_eq!(trimmed.setup().len(), 3);
        assert_eq!(trimmed.to_move(), Color::Black);
        for &(point, _) in &setup {
            assert_eq!(trimmed.board().get(point), Some(Color::Black));
        }
    }

    #[test]
    fn one_move_can_capture_multiple_blocks() {
        let stones = [
            (Point::new(0, 1), Color::Black),
            (Point::new(2, 1), Color::Black),
            (Point::new(3, 0), Color::Black),
            (Point::new(0, 0), Color::White),
            (Point::new(2, 0), Color::White),
        ];
        let mut state = build_state(9, &stones, Color::Black, KoRule::Simple, None);
        let outcome = state.play(Move::Play(Point::new(1, 0))).unwrap();
        assert_eq!(outcome, MoveOutcome::Played { captured: 2 });
        assert_eq!(state.board().get(Point::new(0, 0)), None);
        assert_eq!(state.board().get(Point::new(2, 0)), None);
        assert_eq!(state.captures(), (2, 0));
    }

    #[test]
    fn snapback_recaptures_whole_group() {
        // 3x4 的白棋实心块挖去 (2,2),(2,3) 两个眼位，外围被黑棋封死，
        // 因此白棋仅剩这两个眼位之气。
        let mut stones = Vec::new();
        for y in 1..=4u8 {
            for x in 1..=3u8 {
                if (x, y) != (2, 2) && (x, y) != (2, 3) {
                    stones.push((Point::new(x, y), Color::White));
                }
            }
        }
        for x in 1..=3u8 {
            stones.push((Point::new(x, 0), Color::Black));
            stones.push((Point::new(x, 5), Color::Black));
        }
        for y in 1..=4u8 {
            stones.push((Point::new(0, y), Color::Black));
            stones.push((Point::new(4, y), Color::Black));
        }
        let mut state = build_state(9, &stones, Color::Black, KoRule::Simple, None);
        // 黑投 (2,2)：白仅余一气 (2,3)。
        state.play(Move::Play(Point::new(2, 2))).unwrap();
        // 白提回投子，全块只剩一气 (2,2)。
        let outcome = state.play(Move::Play(Point::new(2, 3))).unwrap();
        assert_eq!(outcome, MoveOutcome::Played { captured: 1 });
        assert_eq!(state.ko_point(), Some(Point::new(2, 2)));
        // 倒扑：回提会提掉整块 11 子，并未复现上一手前的局面，因此不是劫。
        let outcome = state.play(Move::Play(Point::new(2, 2))).unwrap();
        assert_eq!(outcome, MoveOutcome::Played { captured: 11 });
        assert_eq!(state.captures(), (11, 1));
        assert_eq!(state.board().get(Point::new(1, 1)), None);
        assert_eq!(state.board().get(Point::new(2, 2)), Some(Color::Black));
    }

    #[test]
    fn neutral_points_are_not_scored() {
        let stones = [
            (Point::new(0, 1), Color::Black),
            (Point::new(1, 0), Color::Black),
            (Point::new(1, 1), Color::White),
        ];
        let state = build_state(9, &stones, Color::Black, KoRule::Simple, None);
        let score = state.score();
        assert_eq!(score.black_stones, 2);
        assert_eq!(score.white_stones, 1);
        // 角上 (0,0) 只接触黑棋，算黑方地域；其余空点同时接触双方，属中立。
        assert_eq!(score.black_territory, 1);
        assert_eq!(score.white_territory, 0);
        assert_eq!(score.black, 3.0);
        assert_eq!(score.white, 1.0 + 7.5);
    }

    #[test]
    fn territory_points_follow_scoring_regions_and_skip_dead_stones() {
        let stones = [
            (Point::new(0, 1), Color::Black),
            (Point::new(1, 0), Color::Black),
            (Point::new(1, 1), Color::White),
        ];
        let state = build_state(9, &stones, Color::Black, KoRule::Simple, None);
        assert_eq!(
            state.territory_points(&BTreeSet::new()),
            vec![(Point::new(0, 0), Color::Black)],
            "只有只接触黑棋的角点算黑地域"
        );

        let mut dead = BTreeSet::new();
        dead.insert(Point::new(1, 0));
        assert!(
            state.territory_points(&dead).is_empty(),
            "判死后角部不再只接触黑棋，应退出地域"
        );
    }

    #[test]
    fn superko_rule_accessible_from_config() {
        let state = GameState::new(GameConfig::new(9).unwrap());
        assert_eq!(state.config().ko_rule, KoRule::PositionalSuperko);
        let state = GameState::new(GameConfig::new(9).unwrap().with_ko_rule(KoRule::Simple));
        assert_eq!(state.config().ko_rule, KoRule::Simple);
    }

    // ---- 单点模拟 API ----

    #[test]
    fn simulate_capture_matches_play() {
        let stones = [
            (Point::new(0, 1), Color::Black),
            (Point::new(2, 1), Color::Black),
            (Point::new(3, 0), Color::Black),
            (Point::new(0, 0), Color::White),
            (Point::new(2, 0), Color::White),
        ];
        let mut state = build_state(9, &stones, Color::Black, KoRule::Simple, None);
        let before = snapshot(&state);
        let simulation = state.simulate(Point::new(1, 0)).unwrap();
        assert_eq!(snapshot(&state), before, "模拟不得改变原状态");

        assert_eq!(simulation.point(), Point::new(1, 0));
        assert_eq!(simulation.color(), Color::Black);
        assert_eq!(simulation.captured(), 2);
        assert_eq!(simulation.ko_point(), None);
        assert_eq!(simulation.board().get(Point::new(0, 0)), None);
        assert_eq!(simulation.board().get(Point::new(2, 0)), None);
        assert_eq!(simulation.board().get(Point::new(1, 0)), Some(Color::Black));
        // 提子后 (1,0) 与 (0,0)、(2,0)、(1,1) 相邻，共 3 气。
        assert_eq!(simulation.liberties_at(Point::new(1, 0)), 3);
        assert_eq!(simulation.liberties_at(Point::new(5, 5)), 0);
        assert_eq!(simulation.liberties_at(Point::new(9, 9)), 0);

        let outcome = state.play(Move::Play(Point::new(1, 0))).unwrap();
        assert_eq!(outcome, MoveOutcome::Played { captured: 2 });
        assert_eq!(state.board().cells(), simulation.board().cells());
        assert_eq!(state.ko_point(), simulation.ko_point());
        assert_eq!(state.captures(), (2, 0));
    }

    #[test]
    fn simulate_rejects_suicide_without_mutating_state() {
        let stones = [
            (Point::new(1, 0), Color::White),
            (Point::new(0, 1), Color::White),
        ];
        let mut state = build_state(9, &stones, Color::Black, KoRule::Simple, None);
        let before = snapshot(&state);
        assert_eq!(
            state.simulate(Point::new(0, 0)).unwrap_err(),
            RuleViolation::Suicide
        );
        assert_eq!(snapshot(&state), before);
        assert_eq!(
            state.play(Move::Play(Point::new(0, 0))).unwrap_err(),
            RuleViolation::Suicide
        );
        assert_eq!(snapshot(&state), before);
    }

    #[test]
    fn simulate_reports_occupied_and_out_of_bounds() {
        let stones = [(Point::new(4, 4), Color::White)];
        let state = build_state(9, &stones, Color::Black, KoRule::Simple, None);
        assert_eq!(
            state.simulate(Point::new(4, 4)).unwrap_err(),
            RuleViolation::Occupied
        );
        assert_eq!(
            state.simulate(Point::new(9, 0)).unwrap_err(),
            RuleViolation::OutOfBounds
        );
    }

    #[test]
    fn simulate_ko_matches_play() {
        for ko_rule in [KoRule::Simple, KoRule::PositionalSuperko] {
            let mut state = triple_ko_position(ko_rule);
            let before = snapshot(&state);
            let simulation = state.simulate(Point::new(1, 2)).unwrap();
            assert_eq!(simulation.ko_point(), Some(Point::new(1, 1)));
            assert_eq!(simulation.captured(), 1);
            assert_eq!(simulation.board().get(Point::new(1, 1)), None);
            assert_eq!(snapshot(&state), before);

            state.play(Move::Play(Point::new(1, 2))).unwrap();
            assert_eq!(state.ko_point(), Some(Point::new(1, 1)));
            let before = snapshot(&state);
            assert_eq!(
                state.simulate(Point::new(1, 1)).unwrap_err(),
                RuleViolation::Ko
            );
            assert_eq!(
                state.play(Move::Play(Point::new(1, 1))).unwrap_err(),
                RuleViolation::Ko
            );
            assert_eq!(snapshot(&state), before);
        }
    }

    #[test]
    fn simulate_superko_matches_play() {
        let mut state = triple_ko_position(KoRule::PositionalSuperko);
        let cycle = triple_ko_cycle();
        for mv in &cycle[..5] {
            state.play(*mv).unwrap();
        }
        let last = match cycle[5] {
            Move::Play(point) => point,
            _ => unreachable!("循环第 6 手是落子"),
        };
        let before = snapshot(&state);
        assert_eq!(state.simulate(last).unwrap_err(), RuleViolation::Superko);
        assert_eq!(snapshot(&state), before);
        assert_eq!(state.play(cycle[5]).unwrap_err(), RuleViolation::Superko);
        assert_eq!(snapshot(&state), before);
    }

    #[test]
    fn simulate_rejects_finished_game() {
        let mut state = build_state(9, &[], Color::Black, KoRule::Simple, None);
        state.play(Move::Pass).unwrap();
        state.play(Move::Pass).unwrap();
        assert!(state.result().is_some());
        assert_eq!(
            state.simulate(Point::new(4, 4)).unwrap_err(),
            RuleViolation::GameOver
        );
    }

    #[test]
    fn simulate_agrees_with_play_legality_sweep() {
        for ko_rule in [KoRule::Simple, KoRule::PositionalSuperko] {
            let state = triple_ko_position(ko_rule);
            for y in 0..9u8 {
                for x in 0..9u8 {
                    let point = Point::new(x, y);
                    let mut probe = state.clone();
                    let played = probe.play(Move::Play(point));
                    let simulated = state.simulate(point);
                    assert_eq!(simulated.is_ok(), played.is_ok(), "({x},{y})");
                    match (&simulated, &played) {
                        (Ok(sim), Ok(MoveOutcome::Played { captured })) => {
                            assert_eq!(sim.captured(), *captured, "({x},{y})");
                            assert_eq!(sim.board().cells(), probe.board().cells(), "({x},{y})");
                            assert_eq!(sim.ko_point(), probe.ko_point(), "({x},{y})");
                        }
                        (Err(sim), Err(play)) => assert_eq!(sim, play, "({x},{y})"),
                        _ => panic!("({x},{y}) 模拟与落子结果不一致"),
                    }
                }
            }
        }
    }

    // ---- 计分阶段 ----

    #[test]
    fn double_pass_enters_scoring_then_finalizes() {
        let config = GameConfig::new(9)
            .unwrap()
            .with_end_mode(EndMode::AgreeDeadStones);
        let mut state = GameState::new(config);
        assert_eq!(state.play(Move::Pass).unwrap(), MoveOutcome::Passed);
        assert_eq!(state.play(Move::Pass).unwrap(), MoveOutcome::Scoring);
        assert!(state.is_scoring());
        assert!(state.result().is_none());
        // 计分阶段禁止继续落子。
        assert!(!state.is_legal(Move::Play(Point::new(4, 4))));
        assert_eq!(
            state.play(Move::Play(Point::new(4, 4))).unwrap_err(),
            RuleViolation::GameOver
        );
        assert!(state.legal_moves().is_empty());

        let result = state.finalize_score(&BTreeSet::new()).unwrap();
        assert_eq!(result.reason, EndReason::ScoreAgreed);
        assert_eq!(result.winner, Some(Color::White));
        assert_eq!(state.result(), Some(&result));
        assert!(!state.is_scoring());
        assert_eq!(state.score(), result.score);
        // 结算后对局结束。
        assert_eq!(state.play(Move::Pass).unwrap_err(), RuleViolation::GameOver);
    }

    #[test]
    fn resume_from_scoring_allows_play_to_continue() {
        let config = GameConfig::new(9)
            .unwrap()
            .with_end_mode(EndMode::AgreeDeadStones);
        let mut state = GameState::new(config);
        state.play(Move::Pass).unwrap();
        assert_eq!(state.play(Move::Pass).unwrap(), MoveOutcome::Scoring);
        state.resume_from_scoring();
        assert!(!state.is_scoring());
        assert!(state.result().is_none());
        assert!(state.is_legal(Move::Play(Point::new(4, 4))));
        state.play(Move::Play(Point::new(4, 4))).unwrap();
        // 再双 Pass 会重新进入计分阶段。
        state.play(Move::Pass).unwrap();
        assert_eq!(state.play(Move::Pass).unwrap(), MoveOutcome::Scoring);
    }

    #[test]
    fn chinese_scoring_removes_dead_stones() {
        // 5x5 满盘：白棋包围位于 (0,0) 的一颗黑子。
        let mut stones = Vec::new();
        for y in 0..5u8 {
            for x in 0..5u8 {
                let color = if (x, y) == (0, 0) {
                    Color::Black
                } else {
                    Color::White
                };
                stones.push((Point::new(x, y), color));
            }
        }
        let state = build_state(5, &stones, Color::Black, KoRule::Simple, None);
        let live = state.score_with(&BTreeSet::new());
        let dead = BTreeSet::from([Point::new(0, 0)]);
        let marked = state.score_with(&dead);

        // 死黑子既让黑方少一颗子，又让该点成为白方地域。
        assert_eq!(marked.black, live.black - 1.0);
        assert_eq!(marked.white, live.white + 1.0);
        assert_eq!(marked.black_stones, live.black_stones - 1);
        assert_eq!(marked.white_territory, live.white_territory + 1);

        // finalize_score 必须采用同一口径。
        let mut state = state;
        state.scoring = true;
        let result = state.finalize_score(&dead).unwrap();
        assert_eq!(result.score, marked);
    }

    #[test]
    fn finalize_score_requires_scoring_state() {
        let mut state = GameState::new(GameConfig::new(9).unwrap());
        assert_eq!(
            state.finalize_score(&BTreeSet::new()).unwrap_err(),
            RuleViolation::GameOver
        );
    }

    // ---- 摆子与让子 ----

    #[test]
    fn new_with_setup_places_stones_and_white_moves_first() {
        let config = GameConfig::new(19).unwrap().with_handicap(3);
        let stones = handicap_points(19, 3);
        assert_eq!(stones.len(), 3);
        let state = GameState::new_with_setup(config.clone(), &stones, &[], Color::White).unwrap();
        assert_eq!(state.to_move(), Color::White);
        assert_eq!(state.captures(), (0, 0));
        assert!(state.history().is_empty());
        assert!(state.result().is_none());
        assert_eq!(state.config().handicap, 3);
        assert_eq!(state.setup().len(), 3);
        for point in stones {
            assert_eq!(state.board().get(point), Some(Color::Black));
        }
        assert_eq!(state.zobrist(), zobrist::compute(state.board().cells()));
    }

    #[test]
    fn new_with_setup_rejects_bounds_and_duplicates() {
        let config = GameConfig::new(9).unwrap();
        assert_eq!(
            GameState::new_with_setup(config.clone(), &[Point::new(9, 0)], &[], Color::White)
                .unwrap_err(),
            RuleViolation::OutOfBounds
        );
        assert_eq!(
            GameState::new_with_setup(
                config.clone(),
                &[Point::new(3, 3)],
                &[Point::new(3, 3)],
                Color::White
            )
            .unwrap_err(),
            RuleViolation::Occupied
        );
    }

    #[test]
    fn handicap_points_follow_standard_order() {
        let three = handicap_points(19, 3);
        assert_eq!(three.len(), 3);
        // 标准顺序：右下（D4）、右上（Q16）、左上（D16）。
        assert_eq!(three[0], Point::new(3, 15));
        assert_eq!(three[1], Point::new(15, 3));
        assert_eq!(three[2], Point::new(3, 3));

        for size in [5u8, 7, 9, 11, 13, 19] {
            let points = handicap_points(size, 9);
            assert_eq!(points.len(), 9, "{size} 路应有 9 个让子点");
            let mut unique = points.clone();
            unique.sort_by_key(|point| (point.y, point.x));
            unique.dedup();
            assert_eq!(unique.len(), 9, "{size} 路让子点不应重复");
        }
        assert!(handicap_points(4, 2).is_empty());
    }

    #[test]
    fn handicap_five_and_seven_follow_standard_layout() {
        let five = handicap_points(19, 5);
        assert_eq!(five.len(), 5);
        for corner in [
            Point::new(3, 3),
            Point::new(15, 3),
            Point::new(3, 15),
            Point::new(15, 15),
        ] {
            assert!(five.contains(&corner), "5 子应含四角");
        }
        assert!(five.contains(&Point::new(9, 9)), "5 子应含天元");
        assert!(!five.contains(&Point::new(3, 9)), "5 子不含左右边中点");

        let seven = handicap_points(19, 7);
        assert_eq!(seven.len(), 7);
        for corner in [
            Point::new(3, 3),
            Point::new(15, 3),
            Point::new(3, 15),
            Point::new(15, 15),
        ] {
            assert!(seven.contains(&corner), "7 子应含四角");
        }
        assert!(seven.contains(&Point::new(3, 9)), "7 子应含左边中点");
        assert!(seven.contains(&Point::new(15, 9)), "7 子应含右边中点");
        assert!(seven.contains(&Point::new(9, 9)), "7 子应含天元");
        assert!(!seven.contains(&Point::new(9, 3)), "7 子不含上边中点");
        assert!(!seven.contains(&Point::new(9, 15)), "7 子不含下边中点");
    }

    #[test]
    fn star_points_available_for_all_supported_sizes() {
        for size in [5u8, 7, 9, 11, 13, 19] {
            let state = GameState::new(GameConfig::new(size).unwrap());
            assert_eq!(state.board().star_points().len(), 9, "{size} 路");
        }
        // 19 路保留传统星位。
        let nineteen = GameState::new(GameConfig::new(19).unwrap());
        for point in [
            Point::new(3, 3),
            Point::new(9, 9),
            Point::new(15, 15),
            Point::new(3, 15),
            Point::new(15, 3),
        ] {
            assert!(nineteen.board().star_points().contains(&point));
        }
    }

    #[test]
    fn board_sizes_from_2_to_52_are_accepted() {
        assert!(GameConfig::with_komi(2, 7.5).is_ok());
        assert!(GameConfig::with_komi(5, 7.5).is_ok());
        assert!(GameConfig::with_komi(52, 7.5).is_ok());
        assert!(matches!(
            GameConfig::with_komi(1, 7.5),
            Err(InvalidBoardSize(1))
        ));
        assert!(matches!(
            GameConfig::with_komi(53, 7.5),
            Err(InvalidBoardSize(53))
        ));
    }
}
