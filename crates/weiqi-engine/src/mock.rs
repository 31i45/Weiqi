//! 可编排的测试引擎。

use std::collections::VecDeque;

use weiqi_core::{GameState, Move};

use crate::{Analysis, Budget, Engine, EngineError};

/// 按预设队列返回结果的引擎，用于端口与监督者测试。
///
/// 队列耗尽后返回 [`EngineError::Unavailable`]；每次调用都会记录预算与次数，
/// 便于断言客户端确实通过端口发起了请求。
#[derive(Debug, Clone, Default)]
pub struct MockEngine {
    genmove: VecDeque<Result<Move, EngineError>>,
    analyze: VecDeque<Result<Analysis, EngineError>>,
    genmove_calls: u32,
    analyze_calls: u32,
    last_budget: Option<Budget>,
}

impl MockEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个 `genmove` 结果。
    pub fn push_genmove(&mut self, result: Result<Move, EngineError>) -> &mut Self {
        self.genmove.push_back(result);
        self
    }

    /// 追加一个 `analyze` 结果。
    pub fn push_analyze(&mut self, result: Result<Analysis, EngineError>) -> &mut Self {
        self.analyze.push_back(result);
        self
    }

    /// `genmove` 的累计调用次数。
    #[must_use]
    pub fn genmove_calls(&self) -> u32 {
        self.genmove_calls
    }

    /// `analyze` 的累计调用次数。
    #[must_use]
    pub fn analyze_calls(&self) -> u32 {
        self.analyze_calls
    }

    /// 最近一次请求使用的预算。
    #[must_use]
    pub fn last_budget(&self) -> Option<Budget> {
        self.last_budget
    }
}

impl Engine for MockEngine {
    fn genmove(&mut self, _state: &GameState, budget: Budget) -> Result<Move, EngineError> {
        self.genmove_calls += 1;
        self.last_budget = Some(budget);
        self.genmove
            .pop_front()
            .unwrap_or(Err(EngineError::Unavailable))
    }

    fn analyze(&mut self, _state: &GameState, budget: Budget) -> Result<Analysis, EngineError> {
        self.analyze_calls += 1;
        self.last_budget = Some(budget);
        self.analyze
            .pop_front()
            .unwrap_or(Err(EngineError::Unavailable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use weiqi_core::{GameConfig, Point};

    fn state() -> GameState {
        GameState::new(GameConfig::new(9).unwrap())
    }

    #[test]
    fn queued_results_are_returned_in_order() {
        let mut engine = MockEngine::new();
        engine
            .push_genmove(Ok(Move::Play(Point::new(2, 2))))
            .push_genmove(Err(EngineError::Timeout));

        let budget = Budget::default();
        assert_eq!(
            engine.genmove(&state(), budget),
            Ok(Move::Play(Point::new(2, 2)))
        );
        assert_eq!(engine.genmove(&state(), budget), Err(EngineError::Timeout));
        assert_eq!(
            engine.genmove(&state(), budget),
            Err(EngineError::Unavailable)
        );
        assert_eq!(engine.genmove_calls(), 3);
        assert_eq!(engine.last_budget(), Some(budget));
    }

    #[test]
    fn analyze_results_are_queue_driven() {
        let mut engine = MockEngine::new();
        let analysis = Analysis {
            winrate: 0.6,
            score_lead: 3.5,
            candidates: vec![crate::Candidate {
                point: Point::new(4, 4),
                visits: 100,
                winrate: 0.6,
                score_lead: 3.5,
                pv: Vec::new(),
            }],
            ownership: Vec::new(),
        };
        engine.push_analyze(Ok(analysis.clone()));

        assert_eq!(engine.analyze(&state(), Budget::default()), Ok(analysis));
        assert_eq!(
            engine.analyze(&state(), Budget::default()),
            Err(EngineError::Unavailable)
        );
        assert_eq!(engine.analyze_calls(), 2);
    }
}
