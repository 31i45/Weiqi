//! 主引擎运行期失败时的纯 Rust 兜底。
//!
//! [`FallbackEngine`] 包装一个主引擎（KataGo / Human SL）与一个纯 Rust
//! [`BotEngine`]。正常路径只调用主引擎；主引擎崩溃、超时或不可用时记录一次
//! 可读原因，改由兜底引擎应答，保证对局状态与手数不丢失。兜底引擎自身失败时
//! 仍返回其错误，由上层决定如何提示。

use std::sync::mpsc::Sender;

use weiqi_bot::BotEngine;
use weiqi_core::{GameState, Move};
use weiqi_engine::{Analysis, Budget, Engine, EngineError};

/// 包装主引擎与纯 Rust 兜底引擎。
///
/// 主引擎返回错误时才会调用兜底引擎；不会 panic。
pub struct FallbackEngine {
    primary: Box<dyn Engine + Send>,
    fallback: BotEngine,
    label: String,
    /// 可选的一次性回退通知通道，供 TUI 在状态栏展示。
    notice: Option<Sender<String>>,
    /// 是否已发送过回退通知：同一进程内只提示一次，避免每手刷屏。
    notified: bool,
    /// 主引擎在某次调用中 panic 后置位：后续请求直接走兜底，避免反复触发 panic。
    /// 致命错误（超时/不可用/崩溃）在兜底应答后同样置位，避免每手重复等待。
    primary_failed: bool,
}

impl FallbackEngine {
    /// 用主引擎、纯 Rust 兜底与展示标签创建包装。
    #[must_use]
    pub fn new(
        primary: Box<dyn Engine + Send>,
        fallback: BotEngine,
        label: impl Into<String>,
    ) -> Self {
        Self {
            primary,
            fallback,
            label: label.into(),
            notice: None,
            notified: false,
            primary_failed: false,
        }
    }

    /// 创建包装，并在**首次**回退时向 `notice` 发送一条可读提示。
    #[must_use]
    pub fn new_with_notice(
        primary: Box<dyn Engine + Send>,
        fallback: BotEngine,
        label: impl Into<String>,
        notice: Sender<String>,
    ) -> Self {
        Self {
            primary,
            fallback,
            label: label.into(),
            notice: Some(notice),
            notified: false,
            primary_failed: false,
        }
    }

    /// 主引擎失败的展示标签。
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// 记录一次可读的失败原因与回退目标；仅首次回退时发送通知。
    fn report(&mut self, error: &EngineError) {
        let target = self.fallback.profile().id.clone();
        eprintln!(
            "warning: engine '{}' failed ({error}); falling back to pure-Rust '{}'",
            self.label, target
        );
        if self.notified {
            return;
        }
        self.notified = true;
        if let Some(notice) = &self.notice {
            // 发送失败（接收端已丢弃）不影响对局，忽略即可。
            let _ = notice.send(format!("engine fell back to pure-Rust ({target})"));
        }
    }
}

/// 是否应在本会话内永久切换到兜底引擎。
///
/// 超时、不可用与崩溃通常意味着主引擎在当前进程内不可再依赖，继续重试只会
/// 每手重复 4–10 秒卡顿，因此回退成功后置位。`Protocol`/`Spawn`/`Handshake`
/// 保持不置位：单次输出异常可能是瞬时的，且不会带来长期等待，保留主引擎
/// 以便恢复，避免一次抖动就永久降级。
fn should_latch(error: &EngineError) -> bool {
    matches!(
        error,
        EngineError::Timeout | EngineError::Unavailable | EngineError::Crash
    )
}

impl Engine for FallbackEngine {
    fn genmove(&mut self, state: &GameState, budget: Budget) -> Result<Move, EngineError> {
        let mut latch = false;
        if !self.primary_failed {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.primary.genmove(state, budget)
            })) {
                Ok(Ok(mv)) => return Ok(mv),
                Ok(Err(error)) => {
                    self.report(&error);
                    latch = should_latch(&error);
                }
                Err(_) => {
                    self.report(&EngineError::Crash);
                    latch = true;
                }
            }
        }
        let result = self.fallback.genmove(state, budget);
        if latch {
            self.primary_failed = true;
        }
        result
    }

    fn analyze(&mut self, state: &GameState, budget: Budget) -> Result<Analysis, EngineError> {
        let mut latch = false;
        if !self.primary_failed {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.primary.analyze(state, budget)
            })) {
                Ok(Ok(analysis)) => return Ok(analysis),
                Ok(Err(error)) => {
                    self.report(&error);
                    latch = should_latch(&error);
                }
                Err(_) => {
                    self.report(&EngineError::Crash);
                    latch = true;
                }
            }
        }
        let result = self.fallback.analyze(state, budget);
        if latch {
            self.primary_failed = true;
        }
        result
    }

    /// 逐项经 [`Engine::analyze`] 处理，使主引擎不支持的批量分析也能逐项回退。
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

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex};

    use super::*;
    use weiqi_bot::BotCatalog;
    use weiqi_core::{GameConfig, Point};
    use weiqi_engine::MockEngine;

    /// 可共享计数的 MockEngine 包装；用于断言主引擎是否被再次调用。
    struct SharedEngine(Arc<Mutex<MockEngine>>);

    impl Engine for SharedEngine {
        fn genmove(&mut self, state: &GameState, budget: Budget) -> Result<Move, EngineError> {
            self.0.lock().expect("mock lock").genmove(state, budget)
        }

        fn analyze(&mut self, state: &GameState, budget: Budget) -> Result<Analysis, EngineError> {
            self.0.lock().expect("mock lock").analyze(state, budget)
        }
    }

    fn shared(primary: MockEngine) -> (Arc<Mutex<MockEngine>>, Box<SharedEngine>) {
        let shared = Arc::new(Mutex::new(primary));
        (Arc::clone(&shared), Box::new(SharedEngine(shared)))
    }

    fn state() -> GameState {
        GameState::new(GameConfig::with_komi(9, 7.5).expect("config"))
    }

    fn finished_state() -> GameState {
        GameState::replay(
            GameConfig::with_komi(9, 7.5).expect("config"),
            &[Move::Pass, Move::Pass],
        )
        .expect("finished game")
    }

    fn fallback_engine(primary: Box<dyn Engine + Send>, label: &str) -> FallbackEngine {
        let catalog = BotCatalog::builtin();
        let profile = catalog.get("kyu_10k").expect("builtin profile").clone();
        FallbackEngine::new(primary, BotEngine::new(profile, 7), label)
    }

    fn fallback_engine_with_notice(
        primary: Box<dyn Engine + Send>,
        label: &str,
    ) -> (FallbackEngine, Receiver<String>) {
        let catalog = BotCatalog::builtin();
        let profile = catalog.get("kyu_10k").expect("builtin profile").clone();
        let (notice, receiver) = mpsc::channel();
        (
            FallbackEngine::new_with_notice(primary, BotEngine::new(profile, 7), label, notice),
            receiver,
        )
    }

    #[test]
    fn genmove_falls_back_on_crash_timeout_and_unavailable() {
        for error in [
            EngineError::Crash,
            EngineError::Timeout,
            EngineError::Unavailable,
        ] {
            let mut primary = MockEngine::new();
            primary.push_genmove(Err(error));
            let mut engine = fallback_engine(Box::new(primary), "dan_1d");
            let state = state();
            let legal = state.legal_moves();
            match engine.genmove(&state, Budget::default()) {
                Ok(Move::Play(point)) => assert!(legal.contains(&point), "{point:?} 应为合法点"),
                Ok(Move::Pass) => assert!(legal.is_empty(), "有合法点却 Pass"),
                Ok(other) => panic!("不应返回 {other:?}"),
                Err(err) => panic!("兜底应成功，实际 {err}"),
            }
        }
    }

    #[test]
    fn fatal_primary_error_latches_and_stops_calling_primary() {
        let mut primary = MockEngine::new();
        primary.push_genmove(Err(EngineError::Timeout));
        let (calls, boxed) = shared(primary);
        let mut engine = fallback_engine(boxed, "dan_1d");
        let state = state();

        assert!(engine.genmove(&state, Budget::default()).is_ok());
        assert_eq!(calls.lock().expect("lock").genmove_calls(), 1);

        // 第二次请求：主引擎队列已空，若仍调用会返回 Unavailable 并计数；
        // 置位后必须直接走兜底。
        assert!(engine.genmove(&state, Budget::default()).is_ok());
        assert_eq!(
            calls.lock().expect("lock").genmove_calls(),
            1,
            "致命错误后不得再次调用主引擎"
        );
    }

    #[test]
    fn fatal_analyze_error_latches_across_calls() {
        let mut primary = MockEngine::new();
        primary.push_analyze(Err(EngineError::Unavailable));
        let (calls, boxed) = shared(primary);
        let mut engine = fallback_engine(boxed, "dan_1d");
        let state = state();

        assert!(engine.analyze(&state, Budget::default()).is_ok());
        assert!(engine.analyze(&state, Budget::default()).is_ok());
        assert_eq!(
            calls.lock().expect("lock").analyze_calls(),
            1,
            "分析引擎致命错误后不得再次调用"
        );
    }

    #[test]
    fn successful_primary_call_does_not_latch() {
        let mut primary = MockEngine::new();
        primary
            .push_genmove(Ok(Move::Play(Point::new(2, 2))))
            .push_genmove(Ok(Move::Play(Point::new(3, 3))));
        let (calls, boxed) = shared(primary);
        let mut engine = fallback_engine(boxed, "dan_1d");
        let state = state();

        assert_eq!(
            engine.genmove(&state, Budget::default()),
            Ok(Move::Play(Point::new(2, 2)))
        );
        assert_eq!(
            engine.genmove(&state, Budget::default()),
            Ok(Move::Play(Point::new(3, 3)))
        );
        assert_eq!(
            calls.lock().expect("lock").genmove_calls(),
            2,
            "正常成功不应置位，第二次仍走主引擎"
        );
    }

    #[test]
    fn analyze_falls_back_on_primary_errors() {
        let mut primary = MockEngine::new();
        primary.push_analyze(Err(EngineError::Crash));
        let mut engine = fallback_engine(Box::new(primary), "dan_1d");
        let state = state();
        let legal = state.legal_moves();
        let analysis = engine.analyze(&state, Budget::default()).expect("兜底分析");
        assert!(!analysis.candidates.is_empty());
        for candidate in &analysis.candidates {
            assert!(legal.contains(&candidate.point));
            assert_eq!(candidate.visits, 0, "启发式候选应标记 visits=0");
        }
    }

    #[test]
    fn analyze_batch_falls_back_per_state() {
        // 主引擎无排队结果 → 每项都返回 Unavailable，逐项回退。
        let mut engine = fallback_engine(Box::new(MockEngine::new()), "dan_1d");
        let states = vec![state(), state(), state()];
        let results = engine.analyze_batch(&states, Budget::default());
        assert_eq!(results.len(), states.len());
        for (result, state) in results.iter().zip(&states) {
            let analysis = result.as_ref().expect("每项都应回退成功");
            assert!(!analysis.candidates.is_empty());
            let legal = state.legal_moves();
            for candidate in &analysis.candidates {
                assert!(legal.contains(&candidate.point));
            }
        }
    }

    #[test]
    fn healthy_primary_is_not_overridden() {
        // 终局时兜底引擎会返回 Unavailable；主引擎成功即证明未走兜底。
        let finished = finished_state();
        let mut primary = MockEngine::new();
        primary.push_genmove(Ok(Move::Play(Point::new(2, 2))));
        primary.push_analyze(Ok(Analysis {
            winrate: 0.61,
            score_lead: 1.5,
            candidates: Vec::new(),
            ownership: Vec::new(),
        }));
        let mut engine = fallback_engine(Box::new(primary), "dan_1d");
        assert_eq!(
            engine.genmove(&finished, Budget::default()),
            Ok(Move::Play(Point::new(2, 2)))
        );
        let analysis = engine
            .analyze(&finished, Budget::default())
            .expect("主引擎结果");
        assert!((analysis.winrate - 0.61).abs() < f32::EPSILON);
    }

    #[test]
    fn fallback_failure_returns_error() {
        let finished = finished_state();
        let mut primary = MockEngine::new();
        primary.push_genmove(Err(EngineError::Crash));
        primary.push_analyze(Err(EngineError::Crash));
        let mut engine = fallback_engine(Box::new(primary), "dan_1d");
        assert_eq!(
            engine.genmove(&finished, Budget::default()),
            Err(EngineError::Unavailable)
        );
        assert_eq!(
            engine.analyze(&finished, Budget::default()),
            Err(EngineError::Unavailable)
        );
    }

    #[test]
    fn label_is_exposed() {
        let engine = fallback_engine(Box::new(MockEngine::new()), "dan_1d (1d, katago)");
        assert_eq!(engine.label(), "dan_1d (1d, katago)");
    }

    /// 进程内主引擎 panic，用于验证兜底仍然接管。
    struct PanicPrimary;

    impl Engine for PanicPrimary {
        fn genmove(&mut self, _state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
            panic!("primary crashed in genmove");
        }

        fn analyze(
            &mut self,
            _state: &GameState,
            _budget: Budget,
        ) -> Result<Analysis, EngineError> {
            panic!("primary crashed in analyze");
        }
    }

    #[test]
    fn panicking_primary_falls_back_and_stays_poisoned() {
        let mut engine = fallback_engine(Box::new(PanicPrimary), "dan_1d");
        let state = state();
        let legal = state.legal_moves();
        // 连续两次：第一次捕获 panic 并兜底，第二次直接走兜底。
        for _ in 0..2 {
            match engine.genmove(&state, Budget::default()) {
                Ok(Move::Play(point)) => assert!(legal.contains(&point), "{point:?} 应为合法点"),
                Ok(Move::Pass) => assert!(legal.is_empty(), "有合法点却 Pass"),
                other => panic!("兜底应成功，实际 {other:?}"),
            }
        }
        let analysis = engine.analyze(&state, Budget::default()).expect("兜底分析");
        assert!(!analysis.candidates.is_empty());
    }

    #[test]
    fn primary_error_notifies_exactly_once_with_target_id() {
        let mut primary = MockEngine::new();
        primary.push_genmove(Err(EngineError::Crash));
        let (mut engine, notices) = fallback_engine_with_notice(Box::new(primary), "kyu_5k");
        let state = state();
        // 第二次请求仍会失败并回退，但不得重复通知。
        engine.genmove(&state, Budget::default()).expect("首次兜底");
        engine.genmove(&state, Budget::default()).expect("二次兜底");

        let message = notices.try_recv().expect("应收到一次回退通知");
        assert_eq!(message, "engine fell back to pure-Rust (kyu_10k)");
        assert!(message.contains("kyu_10k"), "{message}");
        assert!(
            notices.try_recv().is_err(),
            "同一进程只应通知一次，实际收到第二条"
        );
    }

    #[test]
    fn healthy_primary_never_notifies() {
        let mut primary = MockEngine::new();
        primary.push_genmove(Ok(Move::Play(Point::new(2, 2))));
        let (mut engine, notices) = fallback_engine_with_notice(Box::new(primary), "dan_1d");
        engine
            .genmove(&state(), Budget::default())
            .expect("主引擎结果");
        assert!(notices.try_recv().is_err(), "正常路径不得出现回退通知");
    }

    #[test]
    fn panicking_primary_notifies_exactly_once() {
        let (mut engine, notices) = fallback_engine_with_notice(Box::new(PanicPrimary), "dan_1d");
        let state = state();
        for _ in 0..2 {
            engine.genmove(&state, Budget::default()).expect("兜底应手");
        }
        let analysis = engine.analyze(&state, Budget::default()).expect("兜底分析");
        assert!(!analysis.candidates.is_empty());

        let message = notices.try_recv().expect("应收到一次回退通知");
        assert!(message.contains("kyu_10k"), "{message}");
        assert!(notices.try_recv().is_err(), "已 poisoned 后不得重复通知");
    }
}
