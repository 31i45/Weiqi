//! 引擎后台线程：把可能阻塞的引擎调用移出渲染循环。
//!
//! `main` 通过 [`EngineService::submit`] 投递请求，每轮循环用
//! [`EngineService::try_recv`] 取回 [`EngineEvent`]。队列有界，且只保留
//! 每个种类最新的请求；迟到的响应由应用按请求 id 丢弃（取消语义）。

use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use weiqi_engine::{Engine, EngineError};

use crate::app_core::{EngineEvent, EngineKind, EngineRequest, EngineResponse};

/// 请求队列容量；应用同时最多只有一个在途请求。
const REQUEST_QUEUE: usize = 8;
/// 事件队列容量；主循环每轮都会排空。
const EVENT_QUEUE: usize = 16;

/// 拥有后台线程的引擎服务。
pub struct EngineService {
    requests: SyncSender<EngineRequest>,
    /// 事件发送端的克隆，用于在请求队列满时直接回报失败。
    events_tx: SyncSender<EngineEvent>,
    events: Receiver<EngineEvent>,
    _thread: JoinHandle<()>,
}

impl EngineService {
    /// 在后台线程中运行 `engine`。线程在服务被丢弃、请求通道关闭后退出。
    #[must_use]
    pub fn spawn(engine: Box<dyn Engine + Send>) -> Self {
        let (requests, request_rx) = mpsc::sync_channel(REQUEST_QUEUE);
        let (event_tx, events) = mpsc::sync_channel(EVENT_QUEUE);
        let events_tx = event_tx.clone();
        let thread = thread::spawn(move || worker(engine, request_rx, event_tx));
        Self {
            requests,
            events_tx,
            events,
            _thread: thread,
        }
    }

    /// 投递请求；队列满时立即回报 [`EngineError::Unavailable`]，
    /// 避免调用方在从未收到事件的情况下永久等待。
    pub fn submit(&self, request: EngineRequest) {
        match self.requests.try_send(request) {
            Ok(()) => {}
            Err(TrySendError::Full(request)) => {
                // 事件通道若也满则只能忽略：主循环本就会丢弃过期事件。
                let _ = self.events_tx.try_send(EngineEvent {
                    id: request.id,
                    result: Err(EngineError::Unavailable),
                });
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// 非阻塞取回一个已完成事件。
    #[must_use]
    pub fn try_recv(&self) -> Option<EngineEvent> {
        self.events.try_recv().ok()
    }

    /// 在超时内等待一个事件；超时或线程退出时返回 `None`。
    #[must_use]
    pub fn recv_timeout(&self, timeout: Duration) -> Option<EngineEvent> {
        self.events.recv_timeout(timeout).ok()
    }
}

fn worker(
    mut engine: Box<dyn Engine + Send>,
    requests: Receiver<EngineRequest>,
    events: SyncSender<EngineEvent>,
) {
    let mut genmove = None;
    let mut analysis = None;
    // 引擎在一次调用中 panic 后标记为 poisoned：本次返回 Crash，后续请求
    // 直接返回 Unavailable，避免在可能损坏的引擎状态上反复触发 panic。
    let mut poisoned = false;
    while let Ok(first) = requests.recv() {
        enqueue(&mut genmove, &mut analysis, first);
        let disconnected = loop {
            match requests.try_recv() {
                Ok(request) => enqueue(&mut genmove, &mut analysis, request),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        // 先服务走子请求，再服务最新的分析请求。
        for request in [genmove.take(), analysis.take()].into_iter().flatten() {
            let result = if poisoned {
                Err(EngineError::Unavailable)
            } else {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute(&mut *engine, &request)
                })) {
                    Ok(result) => result,
                    Err(_) => {
                        poisoned = true;
                        Err(EngineError::Crash)
                    }
                }
            };
            if events
                .send(EngineEvent {
                    id: request.id,
                    result,
                })
                .is_err()
            {
                return;
            }
        }
        if disconnected {
            break;
        }
    }
}

/// 同类请求只保留最新的一条。
fn enqueue(
    genmove: &mut Option<EngineRequest>,
    analysis: &mut Option<EngineRequest>,
    request: EngineRequest,
) {
    match request.kind {
        EngineKind::Genmove => *genmove = Some(request),
        EngineKind::Analyze | EngineKind::AnalyzeBatch => *analysis = Some(request),
    }
}

fn execute(
    engine: &mut dyn Engine,
    request: &EngineRequest,
) -> Result<EngineResponse, EngineError> {
    match request.kind {
        EngineKind::Genmove => engine
            .genmove(&request.states[0], request.budget)
            .map(EngineResponse::Move),
        EngineKind::Analyze => engine
            .analyze(&request.states[0], request.budget)
            .map(EngineResponse::Analysis),
        EngineKind::AnalyzeBatch => Ok(EngineResponse::Analyses(
            engine.analyze_batch(&request.states, request.budget),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex};

    use weiqi_core::{GameConfig, GameState, Move, Point};
    use weiqi_engine::{Analysis, Budget, EngineError};

    use super::*;

    use crate::app_core::EnginePurpose;

    fn state() -> GameState {
        GameState::new(GameConfig::new(9).expect("config"))
    }

    fn request(id: u64, kind: EngineKind) -> EngineRequest {
        EngineRequest {
            id,
            kind,
            purpose: EnginePurpose::Genmove,
            profile: None,
            states: vec![state()],
            budget: Budget::default(),
        }
    }

    struct ReplyEngine;

    impl Engine for ReplyEngine {
        fn genmove(&mut self, _state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
            Ok(Move::Play(Point::new(4, 4)))
        }

        fn analyze(
            &mut self,
            _state: &GameState,
            _budget: Budget,
        ) -> Result<Analysis, EngineError> {
            Ok(Analysis {
                winrate: 0.5,
                score_lead: 0.0,
                candidates: Vec::new(),
                ownership: Vec::new(),
            })
        }
    }

    fn wait_for(service: &EngineService, id: u64) -> EngineEvent {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(event) = service.recv_timeout(Duration::from_millis(50)) {
                if event.id == id {
                    return event;
                }
            }
            assert!(std::time::Instant::now() < deadline, "event {id} timed out");
        }
    }

    #[test]
    fn genmove_returns_move_with_same_id() {
        let service = EngineService::spawn(Box::new(ReplyEngine));
        service.submit(request(7, EngineKind::Genmove));
        let event = wait_for(&service, 7);
        assert!(matches!(event.result, Ok(EngineResponse::Move(_))));
    }

    #[test]
    fn analyze_returns_analysis_with_same_id() {
        let service = EngineService::spawn(Box::new(ReplyEngine));
        service.submit(request(3, EngineKind::Analyze));
        let event = wait_for(&service, 3);
        assert!(matches!(event.result, Ok(EngineResponse::Analysis(_))));
    }

    #[test]
    fn analyze_batch_returns_one_result_per_state() {
        let service = EngineService::spawn(Box::new(ReplyEngine));
        let mut batch = request(4, EngineKind::AnalyzeBatch);
        batch.states.push(state());
        service.submit(batch);
        let event = wait_for(&service, 4);
        match event.result {
            Ok(EngineResponse::Analyses(results)) => assert_eq!(results.len(), 2),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    /// 首次分析阻塞，便于验证排队中的旧分析请求会被新请求替换。
    struct GateEngine {
        entered: SyncSender<()>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Engine for GateEngine {
        fn genmove(&mut self, _state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
            Err(EngineError::Unavailable)
        }

        fn analyze(
            &mut self,
            _state: &GameState,
            _budget: Budget,
        ) -> Result<Analysis, EngineError> {
            let _ = self.entered.send(());
            let (lock, condvar) = &*self.gate;
            let mut open = lock.lock().expect("gate");
            while !*open {
                open = condvar.wait(open).expect("gate wait");
            }
            Ok(Analysis {
                winrate: 0.5,
                score_lead: 0.0,
                candidates: Vec::new(),
                ownership: Vec::new(),
            })
        }
    }

    /// 阻塞走子，便于占住 worker 并把请求队列灌满。
    struct BlockingGenmoveEngine {
        entered: SyncSender<()>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Engine for BlockingGenmoveEngine {
        fn genmove(&mut self, _state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
            let _ = self.entered.send(());
            let (lock, condvar) = &*self.gate;
            let mut open = lock.lock().expect("gate");
            while !*open {
                open = condvar.wait(open).expect("gate wait");
            }
            Ok(Move::Play(Point::new(4, 4)))
        }

        fn analyze(
            &mut self,
            _state: &GameState,
            _budget: Budget,
        ) -> Result<Analysis, EngineError> {
            Ok(Analysis {
                winrate: 0.5,
                score_lead: 0.0,
                candidates: Vec::new(),
                ownership: Vec::new(),
            })
        }
    }

    /// 每次调用都 panic 的引擎，用于演练进程内崩溃。
    struct PanicEngine;

    impl Engine for PanicEngine {
        fn genmove(&mut self, _state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
            panic!("engine crashed in genmove");
        }

        fn analyze(
            &mut self,
            _state: &GameState,
            _budget: Budget,
        ) -> Result<Analysis, EngineError> {
            panic!("engine crashed in analyze");
        }
    }

    #[test]
    fn panicking_engine_is_contained_and_poisoned() {
        let service = EngineService::spawn(Box::new(PanicEngine));
        service.submit(request(11, EngineKind::Genmove));
        let first = wait_for(&service, 11);
        assert!(
            matches!(first.result, Err(EngineError::Crash)),
            "panic 应映射为 Crash，实际 {:?}",
            first.result
        );

        // 后续请求不再进入可能已损坏的引擎，直接降级为 Unavailable。
        service.submit(request(12, EngineKind::Genmove));
        let second = wait_for(&service, 12);
        assert!(
            matches!(second.result, Err(EngineError::Unavailable)),
            "poisoned 后应返回 Unavailable，实际 {:?}",
            second.result
        );
    }

    #[test]
    fn only_latest_queued_analysis_is_kept() {
        let (entered_tx, entered_rx) = mpsc::sync_channel(4);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let service = EngineService::spawn(Box::new(GateEngine {
            entered: entered_tx,
            gate: Arc::clone(&gate),
        }));

        service.submit(request(0, EngineKind::Analyze));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first analysis started");
        service.submit(request(1, EngineKind::Analyze));
        service.submit(request(2, EngineKind::Analyze));

        {
            let (lock, condvar) = &*gate;
            *lock.lock().expect("gate") = true;
            condvar.notify_all();
        }

        assert_eq!(wait_for(&service, 0).id, 0);
        assert_eq!(wait_for(&service, 2).id, 2);
        assert!(
            service.recv_timeout(Duration::from_millis(100)).is_none(),
            "superseded request 1 must not run"
        );
    }

    #[test]
    fn full_request_queue_reports_unavailable_instead_of_dropping() {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let service = EngineService::spawn(Box::new(BlockingGenmoveEngine {
            entered: entered_tx,
            gate: Arc::clone(&gate),
        }));

        // id 0 占住 worker：其 drain 循环已结束，队列此刻为空。
        service.submit(request(0, EngineKind::Genmove));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first genmove started");

        // 队列容量 8，后续 11 条请求必然有部分被 try_send 拒绝。
        for id in 1..=11 {
            service.submit(request(id, EngineKind::Genmove));
        }

        {
            let (lock, condvar) = &*gate;
            *lock.lock().expect("gate") = true;
            condvar.notify_all();
        }

        // 带超时排空事件，避免线程异常时挂死。
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut moved = Vec::new();
        let mut unavailable = Vec::new();
        while let Some(event) = service.recv_timeout(Duration::from_millis(300)) {
            match event.result {
                Ok(EngineResponse::Move(_)) => moved.push(event.id),
                Err(EngineError::Unavailable) => unavailable.push(event.id),
                other => panic!("unexpected result for id {}: {other:?}", event.id),
            }
            assert!(
                std::time::Instant::now() < deadline,
                "draining events timed out"
            );
        }

        assert!(
            moved.contains(&0),
            "id 0 should complete normally: {moved:?}"
        );
        assert!(
            moved.iter().any(|&id| (1..=11).contains(&id)),
            "the last queued genmove should complete normally: {moved:?}"
        );
        assert!(
            unavailable.iter().any(|&id| id >= 9),
            "a rejected request must report Unavailable: {unavailable:?}"
        );
    }
}
