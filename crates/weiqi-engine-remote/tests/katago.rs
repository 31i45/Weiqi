//! 真实 KataGo 冒烟测试：默认 `#[ignore]`，CI 不依赖外部引擎。
//!
//! 手动运行（参数按空白切分，不经过 shell；含空格的路径请放在无空格目录）：
//!
//! ```text
//! KATAGO_BIN="katago gtp -model model.bin.gz -config gtp.cfg" \
//!   cargo test -p weiqi-engine-remote --test katago -- --ignored
//! ```
//!
//! 优先读取 `KATAGO_BIN`（spec 命名），其次兼容旧名 `KATAGO_CMD`；
//! 两者都未设置时测试直接跳过。

use weiqi_core::{GameConfig, GameState, Move};
use weiqi_engine::{Budget, Engine};
use weiqi_engine_remote::GtpEngine;

/// 读取 KataGo 命令：优先 `KATAGO_BIN`，其次 `KATAGO_CMD`。
///
/// 返回命令文本与来源环境变量名；未设置或为空白时返回 `None`。
fn katago_command() -> Option<(String, &'static str)> {
    for name in ["KATAGO_BIN", "KATAGO_CMD"] {
        if let Ok(value) = std::env::var(name) {
            if !value.trim().is_empty() {
                return Some((value, name));
            }
        }
    }
    None
}

#[test]
#[ignore = "requires KATAGO_BIN (or legacy KATAGO_CMD) pointing to a working KataGo GTP command"]
fn real_katago_gtp_plays_a_move() {
    let Some((command, source)) = katago_command() else {
        eprintln!(
            "skipping: set KATAGO_BIN (preferred) or KATAGO_CMD, \
             e.g. 'katago gtp -model model.bin.gz -config gtp.cfg'"
        );
        return;
    };
    eprintln!("using {source} for KataGo command");
    let argv: Vec<String> = command.split_whitespace().map(str::to_string).collect();
    let mut engine = GtpEngine::spawn(&argv, 9, 7.5).expect("KataGo handshake");
    let state = GameState::new(GameConfig::new(9).expect("config"));
    let mv = engine
        .genmove(
            &state,
            Budget {
                visits: 32,
                time_ms: 2_000,
                threads: 1,
            },
        )
        .expect("genmove");
    assert!(!matches!(mv, Move::Resign));
}
