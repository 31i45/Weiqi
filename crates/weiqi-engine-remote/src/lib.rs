//! 外部引擎适配器（可选）：通过子进程接入 GTP 与 KataGo Analysis JSON。
//!
//! 本 crate 不随默认分发包捆绑任何引擎；调用方传入本机 argv，
//! 进程直接由系统启动，不经过 shell（架构 §7.4）。

mod analysis;
mod coords;
mod gtp;
mod transport;

pub use analysis::{AnalysisConfig, KataGoAnalysis, MAX_CANDIDATES};
pub use coords::{color_marker, parse_gtp, to_gtp};
pub use gtp::{
    GtpConfig, GtpEngine, GtpOptions, HANDSHAKE_TIMEOUT, REQUEST_GRACE_MS, request_timeout,
};
pub use transport::{ChildFactory, ChildTransport, LineTransport, TransportFactory};
