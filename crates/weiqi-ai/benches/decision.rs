//! `weiqi-ai` 单次决策基准：19 路多个局面与种子，打印平均/最大耗时，
//! 并断言 release 下每次决策 < 50 ms。
//!
//! 运行：`cargo bench -p weiqi-ai`（不依赖 criterion）。

use std::hint::black_box;
use std::time::{Duration, Instant};

use weiqi_ai::{AiConfig, AiLevel, choose_move};
use weiqi_core::{GameConfig, GameState, Move, Point};

/// 单次 19 路决策的时间预算。
const BUDGET: Duration = Duration::from_millis(50);

fn play(x: u8, y: u8) -> Move {
    Move::Play(Point::new(x, y))
}

fn sparse_moves(size: u8, count: usize) -> Vec<Move> {
    (0..size)
        .step_by(2)
        .flat_map(|y| (0..size).step_by(2).map(move |x| play(x, y)))
        .take(count)
        .collect()
}

fn mid_game_moves() -> Vec<Move> {
    vec![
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
        play(5, 13),
        play(13, 5),
        play(7, 7),
        play(11, 11),
        play(7, 11),
    ]
}

fn positions() -> Vec<(&'static str, GameState)> {
    let config = GameConfig::new(19).expect("19 路是合法尺寸");
    let build =
        |moves: &[Move]| GameState::replay(config.clone(), moves).expect("基准局面应当合法");
    vec![
        ("empty19", GameState::new(config.clone())),
        ("sparse40", build(&sparse_moves(19, 40))),
        ("sparse100", build(&sparse_moves(19, 100))),
        ("mid20", build(&mid_game_moves())),
    ]
}

fn main() {
    let positions = positions();
    let levels = [AiLevel::Easy, AiLevel::Normal, AiLevel::Hard];
    let mut runs: u32 = 0;
    let mut total = Duration::ZERO;
    let mut worst = Duration::ZERO;
    let mut worst_label = String::new();

    for (name, state) in &positions {
        let mut position_max = Duration::ZERO;
        for level in levels {
            for seed in 0..10u64 {
                let config = AiConfig { level, seed };
                let start = Instant::now();
                let chosen = black_box(choose_move(black_box(state), config));
                let elapsed = start.elapsed();
                assert!(
                    chosen.is_some(),
                    "{name} {level:?} seed={seed} 应返回合法点"
                );
                position_max = position_max.max(elapsed);
                total += elapsed;
                runs += 1;
                if elapsed > worst {
                    worst = elapsed;
                    worst_label = format!("{name} {level:?} seed={seed}");
                }
            }
        }
        println!("{name:<10} max={position_max:?}");
    }

    let average = total / runs;
    println!("summary: runs={runs} avg={average:?} max={worst:?} ({worst_label})");
    assert!(
        worst < BUDGET,
        "单次决策 {worst:?} 超过预算 {BUDGET:?}（{worst_label}）"
    );
}
