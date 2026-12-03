//! 验收级端到端场景：完整人机终局、日本让子死子计分、复盘分支保存再导入。
//!
//! 这些用例走公开 API（`LocalApp` / `ReviewApp` / `Effect`），补充单元测试
//! 之外的产品闭环；不依赖外部引擎、网络或终端。

use std::time::Instant;

use weiqi_bot::{BotCatalog, BotEngine};
use weiqi_client::app_core::{App, Effect, EngineEvent, EngineRequest, EngineResponse, Event, Key};
use weiqi_client::app_local::LocalApp;
use weiqi_client::app_review::ReviewApp;
use weiqi_client::library;
use weiqi_core::{Color, EndMode, EndReason, GameConfig, GameState, Point, Ruleset, TimeControl};
use weiqi_engine::Engine;

/// 用内置纯 Rust 档位回应一次引擎请求。
fn reply(app: &mut LocalApp, engine: &mut BotEngine, request: &EngineRequest) {
    let result = engine
        .genmove(&request.states[0], request.budget)
        .map(EngineResponse::Move);
    app.update(Event::Engine(EngineEvent {
        id: request.id,
        result,
    }));
}

/// 处理一批副作用中的引擎请求（人机对局只会有 Genmove）。
fn answer_engines(app: &mut LocalApp, engine: &mut BotEngine, effects: Vec<Effect>) {
    for effect in effects {
        if let Effect::Engine(request) = effect {
            reply(app, engine, &request);
        }
    }
}

#[test]
fn human_vs_pure_rust_plays_a_full_game_to_scoring() {
    let config = GameConfig::with_komi(9, 5.5)
        .expect("valid config")
        .with_ruleset(Ruleset::Japanese)
        .with_end_mode(EndMode::AgreeDeadStones);
    let mut app = LocalApp::with_ai(
        config,
        TimeControl::unlimited(),
        Some(weiqi_ai::AiConfig {
            level: weiqi_ai::AiLevel::Normal,
            seed: 3,
        }),
        Color::White,
    );
    let profile = BotCatalog::builtin()
        .get("kyu_10k")
        .expect("builtin profile")
        .clone();
    let mut engine = BotEngine::new(profile, 3);

    // AI 执黑先行。
    let effects = app.update(Event::Tick(Instant::now()));
    answer_engines(&mut app, &mut engine, effects);
    assert_eq!(app.game().move_number(), 1);

    // 人类始终 Pass，AI 用纯 Rust 档位下到双 Pass 进入计分（最多 81 个点）。
    for _ in 0..250 {
        if app.is_scoring() || app.result_text().is_some() {
            break;
        }
        if app.game().to_move() == app.human_color() {
            app.update(Event::Key(Key::Pass));
            let effects = app.update(Event::Key(Key::Enter));
            answer_engines(&mut app, &mut engine, effects);
        } else {
            let effects = app.update(Event::Tick(Instant::now()));
            answer_engines(&mut app, &mut engine, effects);
        }
    }

    assert!(
        app.is_scoring() || app.result_text().is_some(),
        "game must reach scoring or finish, moves={}",
        app.game().move_number()
    );
    if app.is_scoring() {
        app.update(Event::Key(Key::Enter));
        assert!(
            app.result_text().is_some(),
            "confirming score ends the game"
        );
    }
    assert!(
        app.view().result.is_some(),
        "final result panel must be present"
    );
}

#[test]
fn japanese_handicap_dead_stone_changes_the_final_score() {
    let config = GameConfig::with_komi(9, 0.5)
        .expect("valid config")
        .with_ruleset(Ruleset::Japanese)
        .with_end_mode(EndMode::AgreeDeadStones)
        .with_handicap(4);
    let black = [
        Point::new(2, 2),
        Point::new(6, 2),
        Point::new(2, 6),
        Point::new(6, 6),
    ];
    let state =
        GameState::new_with_setup(config.clone(), &black, &[], Color::White).expect("handicap");
    let mut app =
        LocalApp::with_ai_state(config, TimeControl::unlimited(), None, Color::White, state);

    // 白先；双方连续停一手进入计分阶段（每次 Pass 需 Enter 确认）。
    app.update(Event::Key(Key::Pass));
    app.update(Event::Key(Key::Enter));
    app.update(Event::Key(Key::Pass));
    app.update(Event::Key(Key::Enter));
    assert!(app.is_scoring(), "double pass must enter scoring");

    let live = app.game().score_with(&std::collections::BTreeSet::new());
    app.move_cursor(-100, -100);
    assert!(app.game().board().get(Point::new(0, 0)).is_none());
    app.move_cursor(2, 2);
    app.update(Event::Key(Key::DeadStone));
    assert!(app.dead_stones().contains(&Point::new(2, 2)));

    let dead = app.game().score_with(app.dead_stones());
    assert_eq!(
        dead.white_prisoners,
        live.white_prisoners + 1,
        "a dead handicap stone becomes a white prisoner under Japanese rules"
    );
    assert!(app.view().scoring.is_some());

    let effects = app.update(Event::Key(Key::Enter));
    assert!(!app.is_scoring());
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::LocalFinished(_))),
        "agreeing the score must archive the game"
    );
    let result = app.game().result().expect("final result");
    assert_eq!(result.reason, EndReason::ScoreAgreed);
    assert!(app.view().result.is_some());
}

#[test]
fn archived_game_can_be_reopened_for_review() {
    let dir = std::env::temp_dir().join(format!("weiqi-acceptance-library-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let record = weiqi_core::GameRecord::new(
        GameConfig::with_komi(9, 6.5).expect("config"),
        vec![
            weiqi_core::Move::Play(Point::new(4, 4)),
            weiqi_core::Move::Pass,
        ],
    );
    let meta = library::ArchiveMeta {
        human: Color::Black,
        opponent: Some("kyu_10k"),
        result: Some("B+3.5"),
        played_at: 1_795_824_000,
    };
    let entry = library::archive(&dir, &record, &meta).expect("archive");
    let game = library::read(&dir, &entry.id).expect("read archived game");
    assert_eq!(game.id, entry.id);
    let review = ReviewApp::load(&game.text).expect("open archived game in review");
    assert_eq!(review.total(), 2);
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn review_variation_survives_save_and_reimport() {
    let sample = "(;FF[4]GM[1]SZ[9]KM[7.5];B[ee];W[ef];B[de])";
    let mut review = ReviewApp::load(sample).expect("load sample");
    review.to_end();
    assert_eq!(review.total(), 3);

    review
        .play_variation(Point::new(2, 2))
        .expect("variation must be legal");
    assert!(review.total() > 3, "variation adds a node");

    let path = std::env::temp_dir().join(format!(
        "weiqi-acceptance-review-{}-{:?}.sgf",
        std::process::id(),
        std::thread::current().id()
    ));
    review.set_save_path(Some(path.clone()));
    let effect = review
        .update(Event::Key(Key::Save))
        .into_iter()
        .next()
        .expect("save must emit an effect");
    let Effect::SaveSgfTree { tree, .. } = effect else {
        panic!("review must save the whole tree");
    };
    std::fs::write(&path, weiqi_sgf::write_tree(&tree)).expect("write tree");
    let text = std::fs::read_to_string(&path).expect("read tree");
    std::fs::remove_file(&path).expect("cleanup");

    let reloaded = ReviewApp::load(&text).expect("reimport variation");
    assert_eq!(reloaded.total(), review.total());
    assert!(
        reloaded.total() > 3,
        "branch must be preserved through save/reimport"
    );
    assert!(
        reloaded.branch_indicator().is_some() || reloaded.total() > 3,
        "reloaded tree keeps the variation"
    );
}
