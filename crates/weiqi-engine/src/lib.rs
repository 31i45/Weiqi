//! 引擎端口与监督者骨架：定义引擎边界类型，不包含任何 IO 或子进程。
//!
//! Phase 2 只提供端口、[`MockEngine`] 与监督者状态机；外部引擎（GTP / KataGo）
//! 在 Phase 5 通过独立适配器接入。

mod mock;
mod supervisor;

use std::fmt;

use weiqi_core::{GameState, Move, Point};

pub use mock::MockEngine;
pub use supervisor::{MAX_RESTARTS, Supervisor, SupervisorEvent, SupervisorState};

/// 单次引擎请求的资源预算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// 访问 / 模拟次数上限；`0` 表示由引擎自行决定。
    pub visits: u32,
    /// 时间上限（毫秒）。
    pub time_ms: u32,
    /// 线程数。
    pub threads: u16,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            visits: 0,
            time_ms: 2_000,
            threads: 1,
        }
    }
}

/// 引擎错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// 引擎不可用（未配置、已放弃，或该引擎不提供此能力）。
    Unavailable,
    /// 子进程启动失败。
    Spawn(String),
    /// 握手失败。
    Handshake(String),
    /// 请求超时。
    Timeout,
    /// 子进程崩溃。
    Crash,
    /// 协议或输出格式错误。
    Protocol(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => write!(f, "engine unavailable"),
            Self::Spawn(message) => write!(f, "engine spawn failed: {message}"),
            Self::Handshake(message) => write!(f, "engine handshake failed: {message}"),
            Self::Timeout => write!(f, "engine request timed out"),
            Self::Crash => write!(f, "engine process crashed"),
            Self::Protocol(message) => write!(f, "engine protocol error: {message}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// 单个候选点。
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub point: Point,
    pub visits: u32,
    pub winrate: f32,
    pub score_lead: f32,
    /// 主要变化（PV）；缺失时为空。
    pub pv: Vec<Point>,
}

/// 局面分析结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    pub winrate: f32,
    pub score_lead: f32,
    pub candidates: Vec<Candidate>,
    /// 归属图，按行优先（`y * size + x`，`y = 0` 为顶行）排列。
    ///
    /// 取值 `-1.0..=1.0`，正数表示黑方控制、负数表示白方控制；缺失时为空。
    pub ownership: Vec<f32>,
}

/// 引擎端口（架构 §6 冻结签名）。
pub trait Engine {
    /// 为当前行棋方选择一手棋。
    ///
    /// # Errors
    ///
    /// 引擎不可用、超时或协议失败时返回 [`EngineError`]。
    fn genmove(&mut self, state: &GameState, budget: Budget) -> Result<Move, EngineError>;

    /// 分析当前局面。
    ///
    /// # Errors
    ///
    /// 引擎不可用、超时或协议失败时返回 [`EngineError`]。
    fn analyze(&mut self, state: &GameState, budget: Budget) -> Result<Analysis, EngineError>;

    /// 批量分析多个局面，返回值与 `states` 一一对应。
    ///
    /// 默认实现逐个调用 [`Engine::analyze`]；支持单次多局面的引擎
    /// （如 KataGo 的 `analyzeTurns`）可覆盖此方法以减少往返。
    /// 单个局面的失败不影响其他局面。
    fn analyze_batch(
        &mut self,
        states: &[GameState],
        budget: Budget,
    ) -> Vec<Result<Analysis, EngineError>> {
        states
            .iter()
            .map(|state| self.analyze(state, budget))
            .collect()
    }
}
