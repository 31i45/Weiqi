//! 本地人机原生 GUI 的可测试实现。
//!
//! 二进制入口 `src/main.rs` 只负责参数解析、版本输出与窗口生命周期。

pub mod app;
pub mod board;
pub mod engine_manager;
pub mod engine_setup;
pub mod fonts;
pub mod input;
pub mod l10n;
pub mod review;
pub mod session;
pub mod setup;
pub mod sound;
pub mod style;
pub mod theme;
