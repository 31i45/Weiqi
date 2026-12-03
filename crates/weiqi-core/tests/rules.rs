use weiqi_core::{
    Color, EndReason, GameConfig, GameState, InvalidBoardSize, Move, MoveOutcome, Point,
    RuleViolation,
};

fn p(x: u8, y: u8) -> Point {
    Point::new(x, y)
}

fn game(size: u8) -> GameState {
    GameState::new(GameConfig::new(size).unwrap())
}

fn play_all(state: &mut GameState, moves: &[Move]) {
    for &mv in moves {
        state.play(mv).unwrap();
    }
}

#[test]
fn corner_capture_removes_stone() {
    let mut g = game(9);
    play_all(&mut g, &[Move::Play(p(1, 0)), Move::Play(p(0, 0))]);
    // 白棋在角上只剩 (0,1) 一气，黑棋填上即提子。
    let outcome = g.play(Move::Play(p(0, 1))).unwrap();
    assert_eq!(outcome, MoveOutcome::Played { captured: 1 });
    assert_eq!(g.board().get(p(0, 0)), None);
    assert_eq!(g.board().get(p(0, 1)), Some(Color::Black));
    assert_eq!(g.captures(), (1, 0));
    assert_eq!(g.last_move(), Some(Move::Play(p(0, 1))));
}

#[test]
fn edge_capture_removes_stone() {
    let mut g = game(9);
    play_all(
        &mut g,
        &[
            Move::Play(p(1, 4)),
            Move::Play(p(0, 4)),
            Move::Play(p(0, 3)),
            Move::Pass,
        ],
    );
    // 白棋在左边 (0,4)，气只剩 (0,5)。
    let outcome = g.play(Move::Play(p(0, 5))).unwrap();
    assert_eq!(outcome, MoveOutcome::Played { captured: 1 });
    assert_eq!(g.board().get(p(0, 4)), None);
    assert_eq!(g.captures(), (1, 0));
}

#[test]
fn white_can_capture_black() {
    let mut g = game(9);
    play_all(
        &mut g,
        &[Move::Play(p(0, 0)), Move::Play(p(1, 0)), Move::Pass],
    );
    let outcome = g.play(Move::Play(p(0, 1))).unwrap();
    assert_eq!(outcome, MoveOutcome::Played { captured: 1 });
    assert_eq!(g.board().get(p(0, 0)), None);
    assert_eq!(g.captures(), (0, 1));
}

#[test]
fn multi_stone_capture_frees_captured_point() {
    let mut g = game(9);
    play_all(
        &mut g,
        &[
            Move::Play(p(0, 1)),
            Move::Play(p(1, 1)),
            Move::Play(p(1, 0)),
            Move::Play(p(2, 1)),
            Move::Play(p(1, 2)),
            Move::Pass,
            Move::Play(p(3, 1)),
            Move::Pass,
            Move::Play(p(2, 0)),
            Move::Pass,
        ],
    );
    let outcome = g.play(Move::Play(p(2, 2))).unwrap();
    assert_eq!(outcome, MoveOutcome::Played { captured: 2 });
    assert_eq!(g.captures(), (2, 0));
    assert_eq!(g.board().get(p(1, 1)), None);
    assert_eq!(g.board().get(p(2, 1)), None);
    // 被提点重新变为空点，白棋可以在其中之一落子。
    assert!(g.is_legal(Move::Play(p(1, 1))));
    assert_eq!(
        g.play(Move::Play(p(1, 1))).unwrap(),
        MoveOutcome::Played { captured: 0 }
    );
}

#[test]
fn suicide_is_rejected_and_state_unchanged() {
    let mut g = game(9);
    play_all(
        &mut g,
        &[
            Move::Play(p(8, 8)),
            Move::Play(p(0, 1)),
            Move::Play(p(8, 7)),
            Move::Play(p(1, 0)),
        ],
    );
    let snapshot = (
        g.zobrist(),
        g.move_number(),
        g.to_move(),
        g.captures(),
        g.history().len(),
        g.last_move(),
        g.ko_point(),
    );
    assert_eq!(
        g.play(Move::Play(p(0, 0))).unwrap_err(),
        RuleViolation::Suicide
    );
    assert!(!g.is_legal(Move::Play(p(0, 0))));
    let after = (
        g.zobrist(),
        g.move_number(),
        g.to_move(),
        g.captures(),
        g.history().len(),
        g.last_move(),
        g.ko_point(),
    );
    assert_eq!(after, snapshot);
}

#[test]
fn capture_makes_otherwise_suicidal_move_legal() {
    let mut g = game(9);
    play_all(
        &mut g,
        &[
            Move::Play(p(2, 0)),
            Move::Play(p(1, 0)),
            Move::Play(p(1, 1)),
            Move::Play(p(0, 1)),
            Move::Play(p(0, 2)),
            Move::Pass,
        ],
    );
    // 黑棋落 (0,0) 后自身看似无气，但同时提掉相邻两颗白子。
    let outcome = g.play(Move::Play(p(0, 0))).unwrap();
    assert_eq!(outcome, MoveOutcome::Played { captured: 2 });
    assert_eq!(g.board().get(p(1, 0)), None);
    assert_eq!(g.board().get(p(0, 1)), None);
    assert_eq!(g.board().get(p(0, 0)), Some(Color::Black));
}

fn ko_position() -> GameState {
    let mut g = game(9);
    play_all(
        &mut g,
        &[
            Move::Play(p(4, 3)),
            Move::Play(p(4, 4)),
            Move::Play(p(4, 5)),
            Move::Play(p(3, 3)),
            Move::Play(p(5, 4)),
            Move::Play(p(3, 5)),
            Move::Pass,
            Move::Play(p(2, 4)),
            // 黑棋提掉 (4,4) 一子，自身只剩一气，形成简单劫。
            Move::Play(p(3, 4)),
        ],
    );
    g
}

#[test]
fn simple_ko_immediate_recapture_rejected() {
    let mut g = ko_position();
    assert_eq!(g.ko_point(), Some(p(4, 4)));
    assert_eq!(g.to_move(), Color::White);
    assert_eq!(g.board().get(p(4, 4)), None);
    let before = (g.zobrist(), g.move_number(), g.captures());
    assert_eq!(g.play(Move::Play(p(4, 4))).unwrap_err(), RuleViolation::Ko);
    assert_eq!((g.zobrist(), g.move_number(), g.captures()), before);
}

#[test]
fn ko_is_cleared_after_move_elsewhere() {
    let mut g = ko_position();
    g.play(Move::Play(p(7, 7))).unwrap();
    assert_eq!(g.ko_point(), None);
    g.play(Move::Play(p(0, 0))).unwrap();
    let outcome = g.play(Move::Play(p(4, 4))).unwrap();
    assert_eq!(outcome, MoveOutcome::Played { captured: 1 });
    // 新的劫点随之产生。
    assert_eq!(g.ko_point(), Some(p(3, 4)));
}

#[test]
fn ko_is_cleared_after_pass() {
    let mut g = ko_position();
    g.play(Move::Pass).unwrap();
    assert_eq!(g.ko_point(), None);
    g.play(Move::Play(p(0, 0))).unwrap();
    let outcome = g.play(Move::Play(p(4, 4))).unwrap();
    assert_eq!(outcome, MoveOutcome::Played { captured: 1 });
}

#[test]
fn double_pass_finishes_game() {
    let mut g = game(9);
    assert_eq!(g.play(Move::Pass).unwrap(), MoveOutcome::Passed);
    assert_eq!(g.play(Move::Pass).unwrap(), MoveOutcome::Finished);
    let result = g.result().unwrap();
    assert_eq!(result.reason, EndReason::DoublePass);
    assert_eq!(result.winner, Some(Color::White));
    assert_eq!(result.score.black, 0.0);
    assert_eq!(result.score.white, 7.5);
    assert_eq!(result.score, g.score());
    // 终局后任何走子都被拒绝。
    assert_eq!(
        g.play(Move::Play(p(0, 0))).unwrap_err(),
        RuleViolation::GameOver
    );
    assert!(!g.is_legal(Move::Pass));
    assert!(g.legal_moves().is_empty());
}

#[test]
fn resign_ends_game() {
    let mut g = game(9);
    g.play(Move::Play(p(4, 4))).unwrap();
    assert_eq!(g.play(Move::Resign).unwrap(), MoveOutcome::Resigned);
    let result = g.result().unwrap();
    assert_eq!(result.reason, EndReason::Resign);
    assert_eq!(result.winner, Some(Color::Black));
    assert_eq!(g.play(Move::Pass).unwrap_err(), RuleViolation::GameOver);
}

#[test]
fn empty_19x19_double_pass_white_wins_by_komi() {
    let mut g = GameState::new(GameConfig::default());
    assert_eq!(g.config().size, 19);
    assert_eq!(g.config().komi, 7.5);
    g.play(Move::Pass).unwrap();
    g.play(Move::Pass).unwrap();
    let score = g.score();
    assert_eq!(score.black, 0.0);
    assert_eq!(score.white, 7.5);
    assert_eq!(score.black_stones, 0);
    assert_eq!(score.white_stones, 0);
    assert_eq!(g.result().unwrap().winner, Some(Color::White));
    assert_eq!(g.result().unwrap().score, score);
}

#[test]
fn star_points_counts_and_positions() {
    for size in [9u8, 13, 19] {
        let stars = game(size).board().star_points();
        assert_eq!(stars.len(), 9, "{size} 路应有 9 个星位");
    }
    let nine = game(9).board().star_points();
    for point in [
        p(2, 2),
        p(2, 4),
        p(2, 6),
        p(4, 2),
        p(4, 4),
        p(4, 6),
        p(6, 2),
        p(6, 4),
        p(6, 6),
    ] {
        assert!(nine.contains(&point));
    }
    let thirteen = game(13).board().star_points();
    for point in [p(3, 3), p(6, 6), p(9, 9), p(3, 9), p(9, 3)] {
        assert!(thirteen.contains(&point));
    }
    let nineteen = game(19).board().star_points();
    for point in [p(3, 3), p(9, 9), p(15, 15), p(3, 15), p(15, 3)] {
        assert!(nineteen.contains(&point));
    }
}

#[test]
fn invalid_board_sizes_are_rejected() {
    for size in [0u8, 1, 53, 255] {
        assert_eq!(GameConfig::new(size), Err(InvalidBoardSize(size)));
    }
    // 2–52 均合法（本地 CLI 会再限制到 5–19）。
    for size in [2u8, 5, 9, 13, 19, 52] {
        assert!(GameConfig::new(size).is_ok(), "{size}");
    }
    assert!(GameConfig::with_komi(13, 5.5).is_ok());
    let config = GameConfig::new(9).unwrap();
    assert_eq!(config.size, 9);
    assert_eq!(config.komi, 7.5);
    assert_eq!(config.ruleset, weiqi_core::Ruleset::Chinese);
    assert_eq!(config.end_mode, weiqi_core::EndMode::Immediate);
    assert_eq!(config.handicap, 0);
}

#[test]
fn area_score_counts_territory_and_komi() {
    let mut g = game(9);
    // 黑棋围住 (1,1) 一点；其余空点同时接触黑白，属中立。
    play_all(
        &mut g,
        &[
            Move::Play(p(0, 1)),
            Move::Play(p(8, 8)),
            Move::Play(p(1, 0)),
            Move::Play(p(8, 7)),
            Move::Play(p(2, 1)),
            Move::Play(p(8, 6)),
            Move::Play(p(1, 2)),
        ],
    );
    // 黑棋围住 (1,1)，且角上的 (0,0) 也仅接触黑棋，二者都算黑方地域。
    let score = g.score();
    assert_eq!(score.black_stones, 4);
    assert_eq!(score.white_stones, 3);
    assert_eq!(score.black_territory, 2);
    assert_eq!(score.white_territory, 0);
    assert_eq!(score.black, 6.0);
    assert_eq!(score.white, 3.0 + 7.5);
    assert_eq!(score.winner, Some(Color::White));
}

#[test]
fn legal_moves_exclude_occupied_and_suicide() {
    let mut g = game(9);
    g.play(Move::Play(p(4, 4))).unwrap();
    let legal = g.legal_moves();
    assert_eq!(legal.len(), 80);
    assert!(!legal.contains(&p(4, 4)));

    // 构造白棋被黑棋完全包围的局部，验证自杀点被排除。
    let mut h = game(9);
    play_all(
        &mut h,
        &[
            Move::Play(p(0, 1)),
            Move::Play(p(8, 8)),
            Move::Play(p(1, 0)),
            Move::Play(p(8, 7)),
            Move::Play(p(1, 1)),
        ],
    );
    assert!(!h.legal_moves().contains(&p(0, 0)));
}

#[test]
fn illegal_moves_do_not_change_state() {
    let mut g = game(9);
    g.play(Move::Play(p(4, 4))).unwrap();
    let snapshot = (
        g.zobrist(),
        g.move_number(),
        g.to_move(),
        g.captures(),
        g.history().len(),
        g.last_move(),
        g.ko_point(),
    );
    assert_eq!(
        g.play(Move::Play(p(4, 4))).unwrap_err(),
        RuleViolation::Occupied
    );
    assert_eq!(
        g.play(Move::Play(p(9, 0))).unwrap_err(),
        RuleViolation::OutOfBounds
    );
    assert_eq!(
        g.play(Move::Play(p(0, 9))).unwrap_err(),
        RuleViolation::OutOfBounds
    );
    let after = (
        g.zobrist(),
        g.move_number(),
        g.to_move(),
        g.captures(),
        g.history().len(),
        g.last_move(),
        g.ko_point(),
    );
    assert_eq!(after, snapshot);
}

#[test]
fn replay_reproduces_state() {
    let config = GameConfig::new(9).unwrap();
    let moves = [
        Move::Play(p(4, 3)),
        Move::Play(p(4, 4)),
        Move::Play(p(4, 5)),
        Move::Play(p(3, 3)),
        Move::Play(p(5, 4)),
        Move::Play(p(3, 5)),
        Move::Pass,
        Move::Play(p(2, 4)),
        Move::Play(p(3, 4)),
        Move::Pass,
    ];
    let mut original = GameState::new(config.clone());
    play_all(&mut original, &moves);

    let replayed = GameState::replay(config, &moves).unwrap();
    assert_eq!(replayed.zobrist(), original.zobrist());
    assert_eq!(replayed.move_number(), original.move_number());
    assert_eq!(replayed.to_move(), original.to_move());
    assert_eq!(replayed.captures(), original.captures());
    assert_eq!(replayed.ko_point(), original.ko_point());
    assert_eq!(replayed.history(), original.history());
    assert_eq!(replayed.board().size(), 9);
    assert_eq!(replayed.board().get(p(4, 4)), None);

    // 非法序列重放返回错误，而不是 panic。
    assert_eq!(
        GameState::replay(GameConfig::new(9).unwrap(), &[Move::Play(p(9, 9))]).unwrap_err(),
        RuleViolation::OutOfBounds
    );
}

#[test]
fn pass_switches_turn_and_records_last_move() {
    let mut g = game(9);
    assert_eq!(g.last_move(), None);
    assert_eq!(g.to_move(), Color::Black);
    g.play(Move::Pass).unwrap();
    assert_eq!(g.to_move(), Color::White);
    assert_eq!(g.last_move(), Some(Move::Pass));
    assert_eq!(g.move_number(), 1);
    assert_eq!(g.history(), &[Move::Pass]);
}

#[test]
fn position_snapshot_keeps_position_and_history() {
    let mut g = game(9);
    play_all(
        &mut g,
        &[Move::Play(p(2, 2)), Move::Play(p(2, 3)), Move::Pass],
    );

    let snapshot = g.position_snapshot();
    assert_eq!(snapshot.board().get(p(2, 2)), Some(Color::Black));
    assert_eq!(snapshot.board().get(p(2, 3)), Some(Color::White));
    assert_eq!(snapshot.to_move(), g.to_move());
    assert_eq!(snapshot.move_number(), g.move_number());
    assert_eq!(snapshot.captures(), g.captures());
    assert_eq!(snapshot.ko_point(), g.ko_point());
    assert_eq!(snapshot.zobrist(), g.zobrist());
    assert_eq!(snapshot.last_move(), g.last_move());

    // 历史保留（last_move / 导出 SGF 仍可用），因此快照只服务展示与分析。
    assert_eq!(snapshot.history(), g.history());
}

#[test]
fn japanese_dead_stone_scoring_through_game_state() {
    use std::collections::BTreeSet;

    use weiqi_core::Ruleset;

    // 5x5：黑墙 x=1、白墙 x=3；白方地域 x=4 内有一颗死黑子 (4,2)。
    let config = GameConfig::with_komi(5, 0.0)
        .unwrap()
        .with_ruleset(Ruleset::Japanese);
    let mut black_setup: Vec<Point> = (0..5u8).map(|y| p(1, y)).collect();
    black_setup.push(p(4, 2));
    let white_setup: Vec<Point> = (0..5u8).map(|y| p(3, y)).collect();
    let state =
        GameState::new_with_setup(config, &black_setup, &white_setup, Color::Black).unwrap();

    // 未标记死子时，白方地域被死黑子切断为中立，黑方仍得 5 点地域。
    let live = state.score();
    assert_eq!(live.black, 5.0);
    assert_eq!(live.white, 0.0);

    // 标记死黑子后，白方地域补满 5 点并获得 1 个提子（死子）。
    let dead = BTreeSet::from([p(4, 2)]);
    let score = state.score_with(&dead);
    assert_eq!(score.black_prisoners, 0);
    assert_eq!(score.white_prisoners, 1);
    assert_eq!(score.black, 5.0);
    assert_eq!(score.white, 6.0);
    assert_eq!(score.winner, Some(Color::White));
}

#[test]
fn handicap_three_stones_white_moves_first() {
    let config = GameConfig::new(19).unwrap().with_handicap(3);
    let stones = weiqi_core::handicap_points(19, 3);
    assert_eq!(stones.len(), 3);
    let state = GameState::new_with_setup(config, &stones, &[], Color::White).unwrap();
    assert_eq!(state.to_move(), Color::White);
    assert_eq!(state.setup().len(), 3);
    assert_eq!(state.config().handicap, 3);
    assert!(state.history().is_empty());
    assert!(state.result().is_none());
}
