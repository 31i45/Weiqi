//! 纯 Rust 档位自对弈校准与 KataGo 锚点校准（默认忽略，手动执行）。
//!
//! 自对弈校准：9 路、固定种子、每对 40 局、交替黑白，最多 120 手后按区域法
//! 分数判胜。断言强档对相邻弱档胜率落在 55%–75%，且整条阶梯顺序单调。
//!
//! KataGo 校准：设置 `KATAGO_BIN` 或 `KATAGO_CMD` 后，按环境变量指定的棋盘
//! 尺寸、手数上限、visits 与纯 Rust 档位（默认 19 路 / 500 手 / 50 visits /
//! `kyu_10k`）对弈，逐档打印胜率。CI 不执行，结果需在具备模型与算力的机器上
//! 人工记录到 `docs/calibration.md`。
//!
//! 运行：
//! `cargo test -p weiqi-bot --test calibration -- --ignored --nocapture`
//!
//! 2026-11-28 实测（release、固定种子、每对 40 局；Task 8 战术安全改动后）：
//!
//! | 强档 | 弱档 | 胜率 |
//! | --- | --- | --- |
//! | beginner_25k | beginner_30k | 55.0% |
//! | novice_20k | beginner_25k | 62.5% |
//! | kyu_15k | novice_20k | 67.5% |
//! | kyu_10k | kyu_15k | 60.0% |
//!
//! 结果为固定种子下的确定性样本，刷新时请重跑本测试。

use std::path::Path;
use std::time::{Duration, Instant};

use weiqi_bot::{BotCatalog, BotEngine, BotProfile, EngineAvailability, plan_for};
use weiqi_core::{Color, GameConfig, GameState};
use weiqi_engine::{Budget, Engine};
use weiqi_engine_remote::{GtpEngine, GtpOptions};

/// 每对局数；40 局让 2.5% 的粒度足以落入目标区间。
const GAMES: usize = 40;
/// 单手数上限，超过后按当前分数判胜。
const MAX_MOVES: u32 = 120;
/// 基准种子；每局递增以覆盖不同开局。
const BASE_SEED: u64 = 2_026;
/// 相邻档位胜率的下限。
const MIN_RATE: f64 = 0.55;
/// 相邻档位胜率的上限。
const MAX_RATE: f64 = 0.75;

/// 纯 Rust 档位由弱到强。
const LADDER: [&str; 5] = [
    "beginner_30k",
    "beginner_25k",
    "novice_20k",
    "kyu_15k",
    "kyu_10k",
];

/// 下一局并返回胜者；未分胜负时按 `state.score()` 判定。
fn play_game(black: &BotProfile, white: &BotProfile, seed: u64) -> Option<Color> {
    let config = GameConfig::with_komi(9, 7.5).expect("9 路是合法尺寸");
    let mut state = GameState::new(config);
    let mut black_engine = BotEngine::new(black.clone(), seed);
    let mut white_engine = BotEngine::new(white.clone(), seed ^ 0x5A5A_A5A5);

    for _ in 0..MAX_MOVES {
        if state.result().is_some() {
            break;
        }
        let engine = if state.to_move() == Color::Black {
            &mut black_engine
        } else {
            &mut white_engine
        };
        let Ok(mv) = engine.genmove(&state, Budget::default()) else {
            break;
        };
        if state.play(mv).is_err() {
            break;
        }
    }

    state
        .result()
        .and_then(|result| result.winner)
        .or_else(|| state.score().winner)
}

/// 统计 `strong` 对 `weak` 的胜率（和棋算半胜），并返回耗时。
fn winrate(strong: &BotProfile, weak: &BotProfile) -> (f64, Duration) {
    let started = Instant::now();
    let mut points = 0.0f64;
    for game in 0..GAMES {
        let seed = BASE_SEED + game as u64;
        let strong_is_black = game % 2 == 0;
        let winner = if strong_is_black {
            play_game(strong, weak, seed)
        } else {
            play_game(weak, strong, seed)
        };
        let strong_color = if strong_is_black {
            Color::Black
        } else {
            Color::White
        };
        match winner {
            Some(color) if color == strong_color => points += 1.0,
            None => points += 0.5,
            _ => {}
        }
    }
    (points / GAMES as f64, started.elapsed())
}

#[test]
#[ignore = "纯 Rust 档位自对弈校准，手动执行"]
fn pure_rust_ladder_is_monotonic() {
    let catalog = BotCatalog::builtin();
    let availability = EngineAvailability {
        katago: false,
        human_sl: false,
    };
    let profiles: Vec<BotProfile> = LADDER
        .iter()
        .map(|id| {
            plan_for(&catalog, id, availability)
                .expect("内置纯 Rust 档位应存在")
                .profile
        })
        .collect();

    let mut results = Vec::new();
    for pair in profiles.windows(2) {
        let weak = &pair[0];
        let strong = &pair[1];
        let (rate, elapsed) = winrate(strong, weak);
        println!(
            "{} ({}, blunder={:.2}, temp={:.2}, pool={}) vs {} ({}): {:.1}%  [{} 局 / {:.2?}]",
            strong.id,
            strong.rank,
            strong.policy.blunder_rate,
            strong.policy.temperature,
            strong.policy.candidate_pool,
            weak.id,
            weak.rank,
            rate * 100.0,
            GAMES,
            elapsed
        );
        results.push((strong.id.clone(), rate, elapsed));
    }

    let total: Duration = results.iter().map(|(_, _, elapsed)| *elapsed).sum();
    println!(
        "合计 {} 对 / {} 局，耗时 {:.2?}",
        results.len(),
        GAMES * results.len(),
        total
    );

    for (id, rate, _) in &results {
        let out_of_range = *rate < MIN_RATE || *rate > MAX_RATE;
        assert!(
            !out_of_range,
            "{id} 对相邻弱档胜率 {:.1}% 不在 55%–75% 区间",
            rate * 100.0
        );
        assert!(
            *rate > 0.5,
            "{id} 对相邻弱档胜率 {:.1}% 未超过 50%，阶梯不单调",
            rate * 100.0
        );
    }
}

/// KataGo 对局的默认手数上限；可用 `CALIBRATION_MAX_MOVES` 覆盖。
const MAX_MOVES_19: u32 = 500;

/// 读取环境变量并解析；未设置或为空时返回 `default`，非法值直接给出可行动错误。
fn env_parsed<T>(name: &str, default: T) -> T
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match std::env::var(name) {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse() {
            Ok(value) => value,
            Err(err) => panic!("环境变量 {name}={raw:?} 解析失败（{err}），请修正后重跑"),
        },
        _ => default,
    }
}

/// 读取 KataGo 命令：优先 `KATAGO_CMD`（按空白拆分），否则 `KATAGO_BIN gtp`。
fn katago_command() -> Option<Vec<String>> {
    if let Ok(command) = std::env::var("KATAGO_CMD") {
        let argv: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
        if !argv.is_empty() {
            return Some(argv);
        }
    }
    if let Ok(binary) = std::env::var("KATAGO_BIN") {
        if !binary.trim().is_empty() {
            return Some(vec![binary, "gtp".to_owned()]);
        }
    }
    None
}

/// 纯 Rust 各档位对 KataGo 固定 visits 的锚点校准（可参数化）。
///
/// 环境变量（均可选）：
/// - `KATAGO_CMD`（完整命令，含 `gtp`）或 `KATAGO_BIN`（自动追加 `gtp`）；
/// - `KATAGO_VISITS`：KataGo 每手 visits，默认 50；
/// - `CALIBRATION_GAMES`：每个档位的局数，默认 20；
/// - `CALIBRATION_BOARD`：棋盘尺寸，默认 19；
/// - `CALIBRATION_MAX_MOVES`：单手数上限，默认 500；
/// - `CALIBRATION_BOTS`：逗号分隔的纯 Rust 档位 id，默认 `kyu_10k`，按顺序逐个对弈。
///
/// 命令按空白拆分，因此路径含空格时请用 `KATAGO_CMD` 自行处理。
/// 每个档位输出一行「bot × visits × size × games」汇总；等级估算依赖硬件与锚点表，
/// 不在此处虚构。
#[test]
#[ignore = "需要本机 KataGo（KATAGO_BIN / KATAGO_CMD），CI 不执行"]
fn pure_rust_vs_katago_fixed_visits() {
    let Some(command) = katago_command() else {
        println!("未设置 KATAGO_BIN / KATAGO_CMD，跳过 KataGo 校准");
        return;
    };
    let visits: u32 = env_parsed("KATAGO_VISITS", 50);
    let games: usize = env_parsed("CALIBRATION_GAMES", 20);
    let board: u8 = env_parsed("CALIBRATION_BOARD", 19);
    let max_moves: u32 = env_parsed("CALIBRATION_MAX_MOVES", MAX_MOVES_19);
    let config = GameConfig::with_komi(board, 7.5)
        .unwrap_or_else(|err| panic!("CALIBRATION_BOARD={board} 不是合法棋盘尺寸：{err}"));

    let catalog = BotCatalog::builtin();
    let requested_bots = std::env::var("CALIBRATION_BOTS")
        .ok()
        .filter(|raw| !raw.trim().is_empty())
        .unwrap_or_else(|| String::from("kyu_10k"));
    let mut bots = Vec::new();
    for id in requested_bots
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        match catalog.get(id) {
            Some(profile) => bots.push(profile.clone()),
            None => println!(
                "错误：CALIBRATION_BOTS 含未知档位 id '{id}'，可用档位：{}；已跳过该 id",
                catalog.ids().join(", ")
            ),
        }
    }
    if bots.is_empty() {
        panic!(
            "CALIBRATION_BOTS 中没有可用的纯 Rust 档位，可用档位：{}",
            catalog.ids().join(", ")
        );
    }

    let requested = GtpOptions {
        params: vec![("maxVisits".to_owned(), visits.to_string())],
    };
    let mut katago = GtpEngine::spawn_with_options(&command, board, 7.5, requested)
        .expect("KataGo 应能启动并完成 GTP 握手");
    println!(
        "配置：{board} 路 × KataGo {visits} visits × 每个档位 {games} 局 × 手数上限 {max_moves}，\
         纯 Rust 档位：{}",
        bots.iter()
            .map(|bot| bot.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );

    let budget = Budget {
        visits,
        time_ms: 10_000,
        threads: 1,
    };
    for bot in &bots {
        let started = Instant::now();
        let mut points = 0.0f64;
        let mut reached_cap = 0usize;
        for game in 0..games {
            let bot_is_black = game % 2 == 0;
            let mut state = GameState::new(config.clone());
            let mut bot_engine = BotEngine::new(bot.clone(), BASE_SEED + game as u64);
            let mut ply = 0u32;
            while state.result().is_none() && ply < max_moves {
                let bot_turn = (state.to_move() == Color::Black) == bot_is_black;
                let chosen = if bot_turn {
                    bot_engine.genmove(&state, Budget::default())
                } else {
                    katago.genmove(&state, budget)
                };
                let Ok(mv) = chosen else {
                    println!("{} 第 {game} 局第 {ply} 手引擎失败，按当前局面判胜", bot.id);
                    break;
                };
                if state.play(mv).is_err() {
                    println!(
                        "{} 第 {game} 局第 {ply} 手返回非法走子 {mv:?}，按当前局面判胜",
                        bot.id
                    );
                    break;
                }
                ply += 1;
            }

            if state.result().is_none() && ply >= max_moves {
                reached_cap += 1;
            }
            let bot_color = if bot_is_black {
                Color::Black
            } else {
                Color::White
            };
            let winner = state
                .result()
                .and_then(|result| result.winner)
                .or_else(|| state.score().winner);
            match winner {
                Some(color) if color == bot_color => points += 1.0,
                None => points += 0.5,
                _ => {}
            }
            println!(
                "{} 第 {game} 局（纯 Rust 执{}）{ply} 手，胜者 {:?}",
                bot.id,
                if bot_is_black { "黑" } else { "白" },
                winner
            );
        }

        let rate = points / games as f64;
        println!(
            "汇总：纯 Rust {} × KataGo {} visits × {} 路 × {} 局：胜率 {:.1}%，耗时 {:.2?}，\
             {} / {} 局触顶 {} 手",
            bot.id,
            visits,
            board,
            games,
            rate * 100.0,
            started.elapsed(),
            reached_cap,
            games,
            max_moves
        );
    }
    println!(
        "估算等级：未内置锚点表（受硬件与模型影响），请结合固定 visits 的锚点对局人工判读，\
         不要直接把本胜率写成段位。"
    );
}

/// Human SL 相邻档位阶梯校准（默认忽略）：两个真实 KataGo 进程各带一个
/// `humanSLProfile` 对弈，用来观察 Human SL 档位之间是否真的拉开差距。
///
/// 环境变量：
/// - `KATAGO_CMD` / `KATAGO_BIN`：基础命令，与 [`pure_rust_vs_katago_fixed_visits`] 相同；
/// - `HUMAN_SL_MODEL`：Human SL 模型路径；命令中缺少 `-human-model` 时自动追加；
/// - `HUMAN_SL_PROFILES`：逗号分隔、由弱到强的档位，默认 `rank_10k,rank_5k,rank_1k,rank_5d`；
/// - `HUMAN_SL_GAMES`：每对局数，默认 20；
/// - `HUMAN_SL_BOARD`：棋盘尺寸，默认 9；
/// - `HUMAN_SL_VISITS`：每手 visits，默认 50；
/// - `HUMAN_SL_MAX_MOVES`：单手数上限，默认 120。
///
/// 只输出相对胜率与实际局数，不写死人类段位；样本不足时仅作观察，不作权威结论。
#[test]
#[ignore = "需要本机 KataGo + Human SL 模型（KATAGO_CMD / HUMAN_SL_MODEL），CI 不执行"]
fn human_sl_ladder_calibration() {
    let Some(mut argv) = katago_command() else {
        println!("未设置 KATAGO_BIN / KATAGO_CMD，跳过 Human SL 校准");
        return;
    };
    let human_model = match std::env::var("HUMAN_SL_MODEL") {
        Ok(raw) if !raw.trim().is_empty() => raw,
        _ => {
            println!("未设置 HUMAN_SL_MODEL（如 b18c384nbt-humanv0.bin.gz），跳过 Human SL 校准");
            return;
        }
    };
    if !Path::new(&human_model).is_file() {
        panic!("HUMAN_SL_MODEL={human_model} 不是已存在的文件");
    }
    if !argv.iter().any(|arg| arg == "-human-model") {
        argv.push(String::from("-human-model"));
        argv.push(human_model.clone());
    }

    let profiles: Vec<String> = std::env::var("HUMAN_SL_PROFILES")
        .ok()
        .filter(|raw| !raw.trim().is_empty())
        .unwrap_or_else(|| String::from("rank_10k,rank_5k,rank_1k,rank_5d"))
        .split(',')
        .map(str::trim)
        .filter(|profile| !profile.is_empty())
        .map(str::to_owned)
        .collect();
    if profiles.len() < 2 {
        panic!("HUMAN_SL_PROFILES 至少需要两个档位，当前：{profiles:?}");
    }

    let games: usize = env_parsed("HUMAN_SL_GAMES", 20);
    let board: u8 = env_parsed("HUMAN_SL_BOARD", 9);
    let visits: u32 = env_parsed("HUMAN_SL_VISITS", 50);
    let max_moves: u32 = env_parsed("HUMAN_SL_MAX_MOVES", MAX_MOVES);
    let config = GameConfig::with_komi(board, 7.5)
        .unwrap_or_else(|err| panic!("HUMAN_SL_BOARD={board} 不是合法棋盘尺寸：{err}"));
    let budget = Budget {
        visits,
        time_ms: 10_000,
        threads: 1,
    };
    let options = |profile: &str| GtpOptions {
        params: vec![
            (String::from("maxVisits"), visits.to_string()),
            (String::from("humanSLProfile"), profile.to_owned()),
        ],
    };
    println!(
        "配置：{board} 路 × {visits} visits × 每对 {games} 局 × 手数上限 {max_moves}，\
         档位（弱→强）：{}",
        profiles.join(" → ")
    );

    for pair in profiles.windows(2) {
        let (weak, strong) = (&pair[0], &pair[1]);
        let mut weak_engine = GtpEngine::spawn_with_options(&argv, board, 7.5, options(weak))
            .unwrap_or_else(|err| panic!("{weak} 引擎启动失败：{err}"));
        let mut strong_engine = GtpEngine::spawn_with_options(&argv, board, 7.5, options(strong))
            .unwrap_or_else(|err| panic!("{strong} 引擎启动失败：{err}"));

        let started = Instant::now();
        let mut points = 0.0f64;
        let mut reached_cap = 0usize;
        for game in 0..games {
            let strong_is_black = game % 2 == 0;
            let mut state = GameState::new(config.clone());
            let mut ply = 0u32;
            while state.result().is_none() && ply < max_moves {
                let strong_turn = (state.to_move() == Color::Black) == strong_is_black;
                let chosen = if strong_turn {
                    strong_engine.genmove(&state, budget)
                } else {
                    weak_engine.genmove(&state, budget)
                };
                let Ok(mv) = chosen else {
                    println!("{strong} vs {weak} 第 {game} 局第 {ply} 手引擎失败，按当前局面判胜");
                    break;
                };
                if state.play(mv).is_err() {
                    println!(
                        "{strong} vs {weak} 第 {game} 局第 {ply} 手返回非法走子 {mv:?}，按当前局面判胜"
                    );
                    break;
                }
                ply += 1;
            }

            if state.result().is_none() && ply >= max_moves {
                reached_cap += 1;
            }
            let strong_color = if strong_is_black {
                Color::Black
            } else {
                Color::White
            };
            let winner = state
                .result()
                .and_then(|result| result.winner)
                .or_else(|| state.score().winner);
            match winner {
                Some(color) if color == strong_color => points += 1.0,
                None => points += 0.5,
                _ => {}
            }
            println!(
                "{strong}（执{}）vs {weak}：{ply} 手，胜者 {:?}",
                if strong_is_black { "黑" } else { "白" },
                winner
            );
        }

        let rate = points / games as f64;
        println!(
            "汇总：Human SL {strong} vs {weak} × {board} 路 × {games} 局：强档胜率 {:.1}%，\
             耗时 {:.2?}，{reached_cap}/{games} 局触顶 {max_moves} 手",
            rate * 100.0,
            started.elapsed()
        );
    }
    println!("说明：Human SL 档位定义来自官方模型；本测试只验证相对强弱，不宣称权威人类段位。");
}
