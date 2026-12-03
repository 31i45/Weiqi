//! 监督者状态机骨架（架构 §7.2）：只做状态转移，不启动进程、不读写时钟。

/// 监督者状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorState {
    Unavailable,
    Starting,
    Ready,
    Busy,
    Restarting,
    Failed,
}

/// 驱动状态机的事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorEvent {
    /// 收到配置，开始启动。
    Configure,
    /// 握手成功。
    HandshakeOk,
    /// 握手失败。
    HandshakeFailed,
    /// 发起一次引擎请求。
    Request,
    /// 请求正常返回。
    Response,
    /// 请求期间崩溃或超时。
    Crash,
    /// 重启并完成握手 / 局面重放。
    RestartSucceeded,
    /// 重启失败。
    RestartFailed,
    /// 放弃监督，回到未配置状态。
    GiveUp,
}

/// 允许的自动重启次数：架构要求崩溃后只重启一次。
pub const MAX_RESTARTS: u8 = 1;

/// 引擎监督者骨架。
#[derive(Debug, Clone)]
pub struct Supervisor {
    state: SupervisorState,
    restarts_left: u8,
}

impl Supervisor {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: SupervisorState::Unavailable,
            restarts_left: MAX_RESTARTS,
        }
    }

    #[must_use]
    pub fn state(&self) -> SupervisorState {
        self.state
    }

    /// 剩余自动重启次数。
    #[must_use]
    pub fn restarts_left(&self) -> u8 {
        self.restarts_left
    }

    /// 应用一个事件；只有合法转移才会改变状态并返回 `true`。
    pub fn apply(&mut self, event: SupervisorEvent) -> bool {
        let next = match (self.state, event) {
            (SupervisorState::Unavailable, SupervisorEvent::Configure) => SupervisorState::Starting,
            (SupervisorState::Starting, SupervisorEvent::HandshakeOk) => SupervisorState::Ready,
            (SupervisorState::Starting, SupervisorEvent::HandshakeFailed)
            | (SupervisorState::Busy, SupervisorEvent::Crash) => {
                if self.restarts_left == 0 {
                    SupervisorState::Failed
                } else {
                    self.restarts_left -= 1;
                    SupervisorState::Restarting
                }
            }
            (SupervisorState::Ready, SupervisorEvent::Request) => SupervisorState::Busy,
            (SupervisorState::Busy, SupervisorEvent::Response) => SupervisorState::Ready,
            (SupervisorState::Restarting, SupervisorEvent::RestartSucceeded) => {
                SupervisorState::Ready
            }
            (SupervisorState::Restarting, SupervisorEvent::RestartFailed) => {
                SupervisorState::Failed
            }
            (SupervisorState::Failed, SupervisorEvent::GiveUp) => {
                self.restarts_left = MAX_RESTARTS;
                SupervisorState::Unavailable
            }
            _ => return false,
        };
        self.state = next;
        true
    }
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [SupervisorState; 6] = [
        SupervisorState::Unavailable,
        SupervisorState::Starting,
        SupervisorState::Ready,
        SupervisorState::Busy,
        SupervisorState::Restarting,
        SupervisorState::Failed,
    ];

    const EVENTS: [SupervisorEvent; 9] = [
        SupervisorEvent::Configure,
        SupervisorEvent::HandshakeOk,
        SupervisorEvent::HandshakeFailed,
        SupervisorEvent::Request,
        SupervisorEvent::Response,
        SupervisorEvent::Crash,
        SupervisorEvent::RestartSucceeded,
        SupervisorEvent::RestartFailed,
        SupervisorEvent::GiveUp,
    ];

    fn supervisor_in(state: SupervisorState, restarts_left: u8) -> Supervisor {
        Supervisor {
            state,
            restarts_left,
        }
    }

    /// 合法转移表，与实现独立书写，避免“测试照抄实现”。
    fn expected(state: SupervisorState, event: SupervisorEvent) -> Option<SupervisorState> {
        use SupervisorEvent as E;
        use SupervisorState as S;
        match (state, event) {
            (S::Unavailable, E::Configure) => Some(S::Starting),
            (S::Starting, E::HandshakeOk) => Some(S::Ready),
            (S::Starting, E::HandshakeFailed) | (S::Busy, E::Crash) => Some(S::Restarting),
            (S::Ready, E::Request) => Some(S::Busy),
            (S::Busy, E::Response) => Some(S::Ready),
            (S::Restarting, E::RestartSucceeded) => Some(S::Ready),
            (S::Restarting, E::RestartFailed) => Some(S::Failed),
            (S::Failed, E::GiveUp) => Some(S::Unavailable),
            _ => None,
        }
    }

    #[test]
    fn every_state_event_pair_matches_the_transition_table() {
        for state in STATES {
            for event in EVENTS {
                let mut supervisor = supervisor_in(state, MAX_RESTARTS);
                let changed = supervisor.apply(event);
                match expected(state, event) {
                    Some(next) => {
                        assert!(changed, "{state:?} + {event:?} 应当合法");
                        assert_eq!(supervisor.state(), next, "{state:?} + {event:?}");
                    }
                    None => {
                        assert!(!changed, "{state:?} + {event:?} 不应改变状态");
                        assert_eq!(supervisor.state(), state);
                        assert_eq!(supervisor.restarts_left(), MAX_RESTARTS);
                    }
                }
            }
        }
    }

    #[test]
    fn crash_consumes_the_single_restart_then_fails() {
        let mut supervisor = Supervisor::new();
        assert!(supervisor.apply(SupervisorEvent::Configure));
        assert!(supervisor.apply(SupervisorEvent::HandshakeOk));
        assert!(supervisor.apply(SupervisorEvent::Request));
        assert!(supervisor.apply(SupervisorEvent::Crash));
        assert_eq!(supervisor.state(), SupervisorState::Restarting);
        assert_eq!(supervisor.restarts_left(), 0);
        assert!(supervisor.apply(SupervisorEvent::RestartSucceeded));
        assert!(supervisor.apply(SupervisorEvent::Request));
        assert!(supervisor.apply(SupervisorEvent::Crash));
        assert_eq!(supervisor.state(), SupervisorState::Failed);
    }

    #[test]
    fn give_up_returns_to_unavailable_with_fresh_restarts() {
        let mut supervisor = supervisor_in(SupervisorState::Failed, 0);
        assert!(supervisor.apply(SupervisorEvent::GiveUp));
        assert_eq!(supervisor.state(), SupervisorState::Unavailable);
        assert_eq!(supervisor.restarts_left(), MAX_RESTARTS);
    }

    #[test]
    fn duplicate_events_are_rejected() {
        let mut supervisor = Supervisor::new();
        assert!(supervisor.apply(SupervisorEvent::Configure));
        assert!(!supervisor.apply(SupervisorEvent::Configure));
        assert_eq!(supervisor.state(), SupervisorState::Starting);
    }
}
