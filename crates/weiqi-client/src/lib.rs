//! `weiqi` 客户端的可测试实现：TUI 状态机、渲染与网络层。
//!
//! 二进制入口 [`main`](../../src/main.rs) 只负责参数解析与终端生命周期。

pub mod app_core;
pub mod app_local;
pub mod app_online;
pub mod app_review;
pub mod autosave;
pub mod coach;
pub mod convert;
pub mod engine_config;
pub mod engine_discovery;
pub mod engine_service;
pub mod engine_sidecar;
pub mod fallback_engine;
pub mod i18n;
pub mod library;
pub mod local;
pub mod local_data;
pub mod local_settings;
pub mod net;
pub mod profile;
pub mod ui;
