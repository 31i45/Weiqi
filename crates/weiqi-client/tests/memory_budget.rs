//! 单局内存预算门（架构 §13：≤ 4 MiB，含复盘快照）。
//!
//! 用 [`stats_alloc`] 在独立测试二进制里包住系统分配器，真实测量
//! `ReviewApp::load` 返回后仍然存活的堆内存：走子序列、逐手 `GameState`
//! 快照与分析缓存。区域内的临时分配（SGF 解析、重放中间态）在结束前释放，
//! 因此净增量即「单局常驻内存」。
//!
//! 运行：`cargo test -p weiqi-client --test memory_budget -- --nocapture`

use std::alloc::System;

use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use weiqi_client::app_review::ReviewApp;
use weiqi_core::{GameConfig, GameState, Move, sgf};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// 单局常驻内存预算：4 MiB。
const BUDGET: isize = 4 * 1024 * 1024;

/// 用「每次落第一个合法点」生成一局 19 路棋，返回 SGF 文本与实际手数。
fn build_game(max_moves: usize) -> (String, usize) {
    let config = GameConfig::new(19).expect("19 路是合法尺寸");
    let mut state = GameState::new(config);
    let mut played = 0;
    while played < max_moves {
        let legal = state.legal_moves();
        let Some(&point) = legal.first() else {
            break;
        };
        state
            .play(Move::Play(point))
            .expect("legal_moves 返回的点必须可落子");
        played += 1;
    }
    let text = sgf::write(&sgf::from_state(&state));
    (text, played)
}

/// 返回载入整局后的净堆增量（字节）与手数。
fn measure(text: &str) -> (isize, usize) {
    let region = Region::new(GLOBAL);
    let app = ReviewApp::load(text).expect("生成的 SGF 应当可以复盘");
    let stats = region.change();
    let net =
        stats.bytes_allocated as isize - stats.bytes_deallocated as isize + stats.bytes_reallocated;
    let moves = app.total();
    // 保证在测量完成前 app 不被释放。
    std::hint::black_box(&app);
    (net, moves)
}

#[test]
fn review_memory_stays_within_budget() {
    // 现实上限：约 400 手。
    let (realistic, realistic_moves) = build_game(400);
    let (realistic_bytes, loaded_moves) = measure(&realistic);
    assert_eq!(loaded_moves, realistic_moves);
    println!(
        "review {loaded_moves} moves: {} KiB",
        realistic_bytes / 1024
    );

    // 协议上限：2 × 19² = 722 手。
    let (max, max_moves) = build_game(722);
    let (max_bytes, loaded_max) = measure(&max);
    assert_eq!(loaded_max, max_moves);
    println!("review {loaded_max} moves: {} KiB", max_bytes / 1024);

    assert!(
        realistic_bytes <= BUDGET,
        "400 手复盘常驻 {} KiB 超过预算 {} KiB",
        realistic_bytes / 1024,
        BUDGET / 1024
    );
    assert!(
        max_bytes <= BUDGET,
        "722 手复盘常驻 {} KiB 超过预算 {} KiB",
        max_bytes / 1024,
        BUDGET / 1024
    );
}
