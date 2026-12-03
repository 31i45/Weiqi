//! 真实 KataGo Analysis 回归测试。
//!
//! 需要本机 KataGo 完整包；通过环境变量启用：
//! - `WEIQI_TEST_KATAGO_EXE`
//! - `WEIQI_TEST_KATAGO_MODEL`
//! - `WEIQI_TEST_KATAGO_CFG`
//!
//! 运行：`cargo test -p weiqi-engine-remote --test live_analysis -- --ignored --nocapture`
use weiqi_core::{GameConfig, GameState, Move, Point};
use weiqi_engine::{Budget, Engine};
use weiqi_engine_remote::KataGoAnalysis;

fn command() -> Vec<String> {
    let read = |key: &str| {
        std::env::var(key).unwrap_or_else(|_| panic!("missing environment variable {key}"))
    };
    vec![
        read("WEIQI_TEST_KATAGO_EXE"),
        String::from("analysis"),
        String::from("-model"),
        read("WEIQI_TEST_KATAGO_MODEL"),
        String::from("-config"),
        read("WEIQI_TEST_KATAGO_CFG"),
        String::from("-override-config"),
        String::from("numAnalysisThreads=1"),
    ]
}

#[test]
#[ignore = "需要本机 KataGo 与分析模式配置"]
fn live_analysis_returns_winrate_candidates_and_ownership() {
    let mut engine = KataGoAnalysis::spawn(&command(), 19, 7.5).expect("spawn analysis");
    let state = GameState::new(GameConfig::new(19).expect("config"));

    // 时间预算必须真正产生搜索：旧版 KataGo 不认识 maxTime，只回 warning。
    let timed = engine
        .analyze(
            &state,
            Budget {
                visits: 0,
                time_ms: 1_000,
                threads: 1,
            },
        )
        .expect("timed analysis");
    assert!(!timed.candidates.is_empty(), "应返回候选点");
    assert_eq!(timed.ownership.len(), 19 * 19, "应返回归属数据");
    assert!((0.0..=1.0).contains(&timed.winrate));

    let mut after = state.clone();
    after
        .play(Move::Play(Point::new(3, 3)))
        .expect("legal move");
    let batch = engine.analyze_batch(
        &[state, after],
        Budget {
            visits: 50,
            time_ms: 0,
            threads: 1,
        },
    );
    assert_eq!(batch.len(), 2);
    for (index, result) in batch.iter().enumerate() {
        let analysis = result.as_ref().unwrap_or_else(|err| {
            panic!("batch turn {index} failed: {err:?}");
        });
        assert!(!analysis.candidates.is_empty());
    }
}
