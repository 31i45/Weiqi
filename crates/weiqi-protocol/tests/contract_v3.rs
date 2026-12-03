//! v3 协议契约：golden fixtures 的目录完整性、类型声明与关键字段校验。
//!
//! 这是 Phase 0 的契约基线：只校验数据本身，不依赖尚未实现的 v3 DTO。
//! Phase 3 实现 v3 类型后，应新增“序列化结果 == fixture”的往返测试。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// 必须携带 `game_id` 与 `seq` 的增量对局消息。
const SEQ_MESSAGES: [&str; 4] = ["state", "clock", "move_accepted", "game_over"];
/// 必须携带完整 `moves` 与嵌套 `state.seq` 的消息。
const FULL_MESSAGES: [&str; 2] = ["game_start", "resumed"];

struct Fixture {
    file: String,
    direction: String,
    kind: String,
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v3")
}

fn manifest() -> Value {
    let text = fs::read_to_string(fixture_dir().join("manifest.json")).expect("read manifest");
    serde_json::from_str(&text).expect("parse manifest")
}

fn fixtures() -> Vec<Fixture> {
    manifest()["fixtures"]
        .as_array()
        .expect("manifest.fixtures must be an array")
        .iter()
        .map(|entry| Fixture {
            file: entry["file"].as_str().expect("file").to_owned(),
            direction: entry["direction"].as_str().expect("direction").to_owned(),
            kind: entry["type"].as_str().expect("type").to_owned(),
        })
        .collect()
}

fn load(file: &str) -> Value {
    let text = fs::read_to_string(fixture_dir().join(file))
        .unwrap_or_else(|error| panic!("read {file}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {file}: {error}"))
}

#[test]
fn manifest_declares_protocol_version_three() {
    assert_eq!(manifest()["protocol_version"].as_u64(), Some(3));
}

#[test]
fn every_fixture_is_listed_exactly_once() {
    let listed: BTreeSet<String> = fixtures().into_iter().map(|fixture| fixture.file).collect();

    let on_disk: BTreeSet<String> = fs::read_dir(fixture_dir())
        .expect("read fixture dir")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json") && name != "manifest.json")
        .collect();

    assert_eq!(
        listed, on_disk,
        "manifest 与目录中的 fixtures 必须一一对应，禁止孤儿文件"
    );
}

#[test]
fn message_types_are_unique_and_match_fixture_content() {
    let mut seen = BTreeSet::new();
    for fixture in fixtures() {
        assert!(
            matches!(
                fixture.direction.as_str(),
                "client_to_server" | "server_to_client"
            ),
            "{}: 未知方向 {}",
            fixture.file,
            fixture.direction
        );
        assert!(
            seen.insert(fixture.kind.clone()),
            "重复的消息类型 {}",
            fixture.kind
        );
        assert_eq!(
            load(&fixture.file)["type"].as_str(),
            Some(fixture.kind.as_str()),
            "{}: type 与 manifest 声明不一致",
            fixture.file
        );
    }
}

#[test]
fn both_directions_are_covered() {
    let fixtures = fixtures();
    assert!(
        fixtures
            .iter()
            .any(|fixture| fixture.direction == "client_to_server"),
        "缺少客户端 → 服务端 fixture"
    );
    assert!(
        fixtures
            .iter()
            .any(|fixture| fixture.direction == "server_to_client"),
        "缺少服务端 → 客户端 fixture"
    );
}

#[test]
fn game_messages_carry_game_id_and_seq() {
    for fixture in fixtures() {
        let value = load(&fixture.file);
        if SEQ_MESSAGES.contains(&fixture.kind.as_str()) {
            assert!(
                value.get("game_id").and_then(Value::as_str).is_some(),
                "{}: 缺少 game_id",
                fixture.file
            );
            assert!(
                value.get("seq").and_then(Value::as_u64).is_some(),
                "{}: 缺少 seq",
                fixture.file
            );
        }
        if FULL_MESSAGES.contains(&fixture.kind.as_str()) {
            assert!(
                value.get("game_id").and_then(Value::as_str).is_some(),
                "{}: 缺少 game_id",
                fixture.file
            );
            assert!(
                value.get("moves").and_then(Value::as_array).is_some(),
                "{}: 缺少 moves",
                fixture.file
            );
            assert!(
                value["state"].get("seq").and_then(Value::as_u64).is_some(),
                "{}: 缺少 state.seq",
                fixture.file
            );
        }
        if fixture.kind == "error" {
            assert!(
                value.get("code").and_then(Value::as_str).is_some(),
                "{}: 缺少 code",
                fixture.file
            );
        }
    }
}
