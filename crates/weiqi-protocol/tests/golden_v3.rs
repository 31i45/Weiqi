//! v3 golden fixtures 的编解码往返测试。
//!
//! 对每条 fixture：解析为对应的 v3 类型，再序列化回 JSON，要求与原始 fixture
//! 在 JSON 值层面完全一致（字段顺序无关）。这确保线路格式不会在实现中漂移。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use weiqi_protocol::{ClientMessage, PROTOCOL_VERSION, ServerMessage};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v3")
}

fn load_text(file: &str) -> String {
    fs::read_to_string(fixture_dir().join(file))
        .unwrap_or_else(|error| panic!("read {file}: {error}"))
}

struct Entry {
    file: String,
    direction: String,
    kind: String,
}

fn entries() -> Vec<Entry> {
    let text = load_text("manifest.json");
    let manifest: Value = serde_json::from_str(&text).expect("parse manifest");
    assert_eq!(
        manifest["protocol_version"].as_u64(),
        Some(u64::from(PROTOCOL_VERSION)),
        "manifest 的协议版本必须与 PROTOCOL_VERSION 一致"
    );
    manifest["fixtures"]
        .as_array()
        .expect("manifest.fixtures")
        .iter()
        .map(|entry| Entry {
            file: entry["file"].as_str().expect("file").to_owned(),
            direction: entry["direction"].as_str().expect("direction").to_owned(),
            kind: entry["type"].as_str().expect("type").to_owned(),
        })
        .collect()
}

#[test]
fn client_fixtures_roundtrip() {
    for entry in entries()
        .into_iter()
        .filter(|entry| entry.direction == "client_to_server")
    {
        let text = load_text(&entry.file);
        let expected: Value = serde_json::from_str(&text).expect("parse fixture");
        let message: ClientMessage = serde_json::from_value(expected.clone())
            .unwrap_or_else(|error| panic!("{}: 反序列化失败: {error}", entry.file));
        let actual = serde_json::to_value(&message).expect("serialize");
        assert_eq!(actual, expected, "{}: 往返后线路格式漂移", entry.file);
    }
}

#[test]
fn server_fixtures_roundtrip() {
    for entry in entries()
        .into_iter()
        .filter(|entry| entry.direction == "server_to_client")
    {
        let text = load_text(&entry.file);
        let expected: Value = serde_json::from_str(&text).expect("parse fixture");
        let message: ServerMessage = serde_json::from_value(expected.clone())
            .unwrap_or_else(|error| panic!("{}: 反序列化失败: {error}", entry.file));
        let actual = serde_json::to_value(&message).expect("serialize");
        assert_eq!(actual, expected, "{}: 往返后线路格式漂移", entry.file);
    }
}

#[test]
fn fixture_types_match_variant_tags() {
    for entry in entries() {
        let expected: Value = serde_json::from_str(&load_text(&entry.file)).expect("parse");
        assert_eq!(
            expected["type"].as_str(),
            Some(entry.kind.as_str()),
            "{}: type 字段与 manifest 不一致",
            entry.file
        );
    }
}
