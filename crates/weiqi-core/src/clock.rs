//! 纯逻辑对局时钟：由调用方喂入经过时间，不读取系统时间。
//!
//! 支持不限时、绝对限时、读秒、Fischer 与加拿大制；`main == 0` 表示不限时。

use std::time::Duration;

use crate::Color;

/// 时间制类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeSystem {
    /// 不限时。
    #[default]
    None,
    /// 绝对限时：只用主时限，用完判负。
    Absolute,
    /// 主时限 + 每手若干次读秒。
    Byoyomi,
    /// Fischer：每手落子后给行棋方加固定秒数。
    Fischer,
    /// 加拿大制：主时限用完后每 N 手共享 M 秒。
    Canadian,
}

/// 时间制。`main` 为零表示不限时。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TimeControl {
    /// 主时限。
    pub main: Duration,
    /// 读秒周期长度；Fischer 制为每手加秒；加拿大制为每周期时长。
    pub byoyomi: Duration,
    /// 读秒周期数；加拿大制为每周期手数（子数）。
    pub periods: u32,
    /// 时间制类型。
    pub system: TimeSystem,
}

impl TimeControl {
    /// 不限时时间制。
    #[must_use]
    pub fn unlimited() -> Self {
        Self {
            main: Duration::ZERO,
            byoyomi: Duration::ZERO,
            periods: 0,
            system: TimeSystem::None,
        }
    }

    /// 绝对限时：只用主时限。
    #[must_use]
    pub fn absolute(main: Duration) -> Self {
        Self {
            main,
            byoyomi: Duration::ZERO,
            periods: 0,
            system: TimeSystem::Absolute,
        }
    }

    /// 读秒制：主时限 + `periods` 次 `period` 读秒。
    #[must_use]
    pub fn byoyomi(main: Duration, period: Duration, periods: u32) -> Self {
        Self {
            main,
            byoyomi: period,
            periods,
            system: TimeSystem::Byoyomi,
        }
    }

    /// Fischer 制：主时限 + 每手加秒。
    #[must_use]
    pub fn fischer(main: Duration, increment: Duration) -> Self {
        Self {
            main,
            byoyomi: increment,
            periods: 0,
            system: TimeSystem::Fischer,
        }
    }

    /// 加拿大制：主时限 + 每 `stones` 手共享 `period` 秒。
    #[must_use]
    pub fn canadian(main: Duration, period: Duration, stones: u32) -> Self {
        Self {
            main,
            byoyomi: period,
            periods: stones,
            system: TimeSystem::Canadian,
        }
    }

    /// 归一化：主时限为零即不限时；显式未指定时间制但带读秒时按读秒处理。
    ///
    /// 显式指定的时间制不会被改写。
    #[must_use]
    pub fn normalized(self) -> Self {
        if self.main.is_zero() {
            return Self::unlimited();
        }
        if self.system == TimeSystem::None && !self.byoyomi.is_zero() {
            return Self {
                system: TimeSystem::Byoyomi,
                ..self
            };
        }
        self
    }
}

/// 一次时钟推进产生的事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockEvent {
    /// 正常计时，无状态迁移。
    Running,
    /// 主时限耗尽，进入读秒或加拿大制周期。
    ByoyomiStarted { color: Color },
    /// 第 `periods_left` 个读秒周期已耗尽。
    PeriodUsed { color: Color, periods_left: u32 },
    /// 当前方超时。
    Timeout { color: Color },
}

/// 某一方的时钟快照。
///
/// `periods_left` 在读秒制中是剩余读秒次数，在加拿大制中是本周期剩余手数；
/// `in_byoyomi` 在读秒制中表示正在读秒，在加拿大制中表示正在一个周期内。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerClockView {
    pub main_left: Duration,
    pub byoyomi_left: Duration,
    pub periods_left: u32,
    pub in_byoyomi: bool,
    pub unlimited: bool,
}

/// 可持久化的时钟快照，供本地自动存档与续局使用。
///
/// 只包含恢复所需的数据；`unlimited` 由时间制推导，恢复时忽略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockSnapshot {
    /// 当前计时的行棋方。
    pub to_move: Color,
    /// 黑方剩余时间。
    pub black: PlayerClockView,
    /// 白方剩余时间。
    pub white: PlayerClockView,
    /// 已超时的一方（终局后不应继续存档）。
    pub timed_out: Option<Color>,
}

#[derive(Debug, Clone, Copy)]
struct PlayerState {
    main_left: Duration,
    byoyomi_left: Duration,
    periods_left: u32,
    in_byoyomi: bool,
}

impl PlayerState {
    fn fresh(control: TimeControl) -> Self {
        let (byoyomi_left, periods_left) = match control.system {
            TimeSystem::Byoyomi | TimeSystem::Canadian => (control.byoyomi, control.periods),
            TimeSystem::None | TimeSystem::Absolute | TimeSystem::Fischer => (Duration::ZERO, 0),
        };
        Self {
            main_left: control.main,
            byoyomi_left,
            periods_left,
            in_byoyomi: false,
        }
    }
}

/// 一局棋的双方向时钟。
#[derive(Debug, Clone)]
pub struct GameClock {
    control: TimeControl,
    to_move: Color,
    black: PlayerState,
    white: PlayerState,
    timed_out: Option<Color>,
}

impl GameClock {
    /// 创建时钟，黑先，双方满时限。
    #[must_use]
    pub fn new(control: TimeControl) -> Self {
        let control = control.normalized();
        Self {
            control,
            to_move: Color::Black,
            black: PlayerState::fresh(control),
            white: PlayerState::fresh(control),
            timed_out: None,
        }
    }

    #[must_use]
    pub fn control(&self) -> TimeControl {
        self.control
    }

    #[must_use]
    pub fn to_move(&self) -> Color {
        self.to_move
    }

    #[must_use]
    pub fn remaining(&self, color: Color) -> PlayerClockView {
        self.view(color)
    }

    /// 导出可持久化的时钟快照。
    #[must_use]
    pub fn snapshot(&self) -> ClockSnapshot {
        ClockSnapshot {
            to_move: self.to_move,
            black: self.view(Color::Black),
            white: self.view(Color::White),
            timed_out: self.timed_out,
        }
    }

    /// 从快照恢复时钟；越界数值按时间制钳制，避免损坏存档造成非法状态。
    #[must_use]
    pub fn restore(control: TimeControl, snapshot: ClockSnapshot) -> Self {
        let control = control.normalized();
        Self {
            control,
            to_move: snapshot.to_move,
            black: restore_player(control, snapshot.black),
            white: restore_player(control, snapshot.white),
            timed_out: snapshot.timed_out,
        }
    }

    /// 校正当前行棋方但保留双方剩余时间；仅供本地悔棋后让时钟与棋盘一致。
    pub fn sync_to_move(&mut self, color: Color) {
        self.to_move = color;
    }

    /// 推进 `elapsed` 时间，返回本次推进的关键事件。
    ///
    /// 一次推进跨越多个读秒周期时会循环处理；事件优先级为
    /// `Timeout` > `PeriodUsed` > `ByoyomiStarted` > `Running`。
    pub fn tick(&mut self, elapsed: Duration) -> ClockEvent {
        if let Some(color) = self.timed_out {
            return ClockEvent::Timeout { color };
        }
        match self.control.system {
            TimeSystem::None => ClockEvent::Running,
            TimeSystem::Absolute | TimeSystem::Fischer => self.tick_main_only(elapsed),
            TimeSystem::Byoyomi => self.tick_byoyomi(elapsed),
            TimeSystem::Canadian => self.tick_canadian(elapsed),
        }
    }

    /// 绝对限时 / Fischer 制：只消费主时限，耗尽即超时。
    fn tick_main_only(&mut self, elapsed: Duration) -> ClockEvent {
        let color = self.to_move;
        let expired = {
            let state = self.state_mut(color);
            if elapsed < state.main_left {
                state.main_left -= elapsed;
                return ClockEvent::Running;
            }
            state.main_left = Duration::ZERO;
            true
        };
        if expired {
            self.timed_out = Some(color);
            ClockEvent::Timeout { color }
        } else {
            ClockEvent::Running
        }
    }

    /// 读秒制：主时限耗尽后按周期循环。
    fn tick_byoyomi(&mut self, elapsed: Duration) -> ClockEvent {
        let color = self.to_move;
        let period = self.control.byoyomi;
        let mut remaining = elapsed;
        let mut event = ClockEvent::Running;
        let mut expired = false;
        {
            let state = self.state_mut(color);
            if !state.in_byoyomi {
                if remaining < state.main_left {
                    state.main_left -= remaining;
                    return ClockEvent::Running;
                }
                remaining -= state.main_left;
                state.main_left = Duration::ZERO;
                state.in_byoyomi = true;
                // 主时限耗尽：读秒为零（或没有读秒周期）即判超时。
                if period.is_zero() || state.periods_left == 0 {
                    state.periods_left = 0;
                    expired = true;
                } else {
                    state.byoyomi_left = period;
                    event = ClockEvent::ByoyomiStarted { color };
                }
            } else if period.is_zero() || state.periods_left == 0 {
                state.periods_left = 0;
                expired = true;
            }

            // 在读秒周期中消费剩余时间。
            if !expired {
                loop {
                    if remaining < state.byoyomi_left {
                        state.byoyomi_left -= remaining;
                        break;
                    }
                    remaining -= state.byoyomi_left;
                    state.byoyomi_left = Duration::ZERO;
                    if state.periods_left <= 1 {
                        state.periods_left = 0;
                        expired = true;
                        break;
                    }
                    state.periods_left -= 1;
                    state.byoyomi_left = period;
                    event = ClockEvent::PeriodUsed {
                        color,
                        periods_left: state.periods_left,
                    };
                }
            }
        }
        if expired {
            self.timed_out = Some(color);
            return ClockEvent::Timeout { color };
        }
        event
    }

    /// 加拿大制：主时限耗尽后进入一个共享周期；周期时间用完即超时。
    ///
    /// 只有落子会减少本周期剩余手数并在用尽后重置周期。
    fn tick_canadian(&mut self, elapsed: Duration) -> ClockEvent {
        let color = self.to_move;
        let period = self.control.byoyomi;
        let stones = self.control.periods;
        let mut remaining = elapsed;
        let expired = {
            let state = self.state_mut(color);
            if !state.in_byoyomi {
                if remaining < state.main_left {
                    state.main_left -= remaining;
                    return ClockEvent::Running;
                }
                remaining -= state.main_left;
                state.main_left = Duration::ZERO;
                if period.is_zero() || stones == 0 {
                    state.periods_left = 0;
                    true
                } else {
                    state.in_byoyomi = true;
                    state.byoyomi_left = period;
                    state.periods_left = stones;
                    if remaining < state.byoyomi_left {
                        state.byoyomi_left -= remaining;
                        return ClockEvent::ByoyomiStarted { color };
                    }
                    state.byoyomi_left = Duration::ZERO;
                    state.periods_left = 0;
                    true
                }
            } else if remaining < state.byoyomi_left {
                state.byoyomi_left -= remaining;
                false
            } else {
                state.byoyomi_left = Duration::ZERO;
                state.periods_left = 0;
                true
            }
        };
        if expired {
            self.timed_out = Some(color);
            ClockEvent::Timeout { color }
        } else {
            ClockEvent::Running
        }
    }

    /// 落子后调用：重置当前方读秒/减少加拿大制剩余手数，Fischer 加秒，然后切换。
    ///
    /// 超时后不再加秒或切换。
    pub fn apply_move(&mut self) {
        if self.timed_out.is_some() {
            return;
        }
        let color = self.to_move;
        let control = self.control;
        let state = self.state_mut(color);
        match control.system {
            TimeSystem::None | TimeSystem::Absolute => {}
            TimeSystem::Byoyomi => {
                if state.in_byoyomi {
                    state.byoyomi_left = control.byoyomi;
                }
            }
            TimeSystem::Fischer => {
                state.main_left = state.main_left.saturating_add(control.byoyomi);
            }
            TimeSystem::Canadian => {
                if state.in_byoyomi {
                    state.periods_left = state.periods_left.saturating_sub(1);
                    if state.periods_left == 0 {
                        state.byoyomi_left = control.byoyomi;
                        state.periods_left = control.periods;
                    }
                }
            }
        }
        self.to_move = self.to_move.opposite();
    }

    fn state_mut(&mut self, color: Color) -> &mut PlayerState {
        match color {
            Color::Black => &mut self.black,
            Color::White => &mut self.white,
        }
    }

    fn player(&self, color: Color) -> &PlayerState {
        match color {
            Color::Black => &self.black,
            Color::White => &self.white,
        }
    }

    fn view(&self, color: Color) -> PlayerClockView {
        let state = self.player(color);
        PlayerClockView {
            main_left: state.main_left,
            byoyomi_left: state.byoyomi_left,
            periods_left: state.periods_left,
            in_byoyomi: state.in_byoyomi,
            unlimited: self.control.system == TimeSystem::None,
        }
    }
}

/// 按时间制钳制快照数值；读秒/加拿大周期状态在无对应规则时自动失效。
fn restore_player(control: TimeControl, view: PlayerClockView) -> PlayerState {
    let has_main = !control.main.is_zero();
    match control.system {
        TimeSystem::None => PlayerState {
            main_left: Duration::ZERO,
            byoyomi_left: Duration::ZERO,
            periods_left: 0,
            in_byoyomi: false,
        },
        TimeSystem::Absolute => PlayerState {
            main_left: view.main_left.min(control.main),
            byoyomi_left: Duration::ZERO,
            periods_left: 0,
            in_byoyomi: false,
        },
        TimeSystem::Fischer => PlayerState {
            // 加秒会累积，剩余时间可以超过初始主时限，因此不钳制。
            main_left: view.main_left,
            byoyomi_left: Duration::ZERO,
            periods_left: 0,
            in_byoyomi: false,
        },
        TimeSystem::Byoyomi => {
            let in_byoyomi =
                view.in_byoyomi && has_main && !control.byoyomi.is_zero() && view.periods_left > 0;
            PlayerState {
                main_left: view.main_left.min(control.main),
                byoyomi_left: if in_byoyomi {
                    view.byoyomi_left.min(control.byoyomi)
                } else {
                    control.byoyomi
                },
                periods_left: view.periods_left.min(control.periods),
                in_byoyomi,
            }
        }
        TimeSystem::Canadian => {
            let in_byoyomi = view.in_byoyomi
                && has_main
                && !control.byoyomi.is_zero()
                && control.periods > 0
                && view.periods_left > 0;
            PlayerState {
                main_left: view.main_left.min(control.main),
                byoyomi_left: if in_byoyomi {
                    view.byoyomi_left.min(control.byoyomi)
                } else {
                    control.byoyomi
                },
                periods_left: if in_byoyomi {
                    view.periods_left.min(control.periods)
                } else {
                    control.periods
                },
                in_byoyomi,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    fn control(main: u64, byoyomi: u64, periods: u32) -> TimeControl {
        TimeControl {
            main: secs(main),
            byoyomi: secs(byoyomi),
            periods,
            system: TimeSystem::Byoyomi,
        }
    }

    #[test]
    fn main_then_byoyomi_then_timeout() {
        let mut clock = GameClock::new(control(10, 5, 2));
        // 11 秒：主时限 10 秒耗尽，剩余 1 秒进入读秒，不误判超时。
        assert_eq!(
            clock.tick(secs(11)),
            ClockEvent::ByoyomiStarted {
                color: Color::Black
            }
        );
        let view = clock.remaining(Color::Black);
        assert_eq!(view.main_left, Duration::ZERO);
        assert_eq!(view.byoyomi_left, secs(4));
        assert_eq!(view.periods_left, 2);
        assert!(view.in_byoyomi);
        assert!(!view.unlimited);

        // 再用掉 4 秒恰好耗尽第 1 个周期。
        assert_eq!(
            clock.tick(secs(4)),
            ClockEvent::PeriodUsed {
                color: Color::Black,
                periods_left: 1
            }
        );
        // 再用掉 5 秒耗尽最后一个周期 → 超时。
        assert_eq!(
            clock.tick(secs(5)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
        // 超时后幂等。
        assert_eq!(
            clock.tick(secs(100)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
        assert_eq!(clock.remaining(Color::Black).periods_left, 0);
        // 超时后 apply_move 不再切换。
        clock.apply_move();
        assert_eq!(clock.to_move(), Color::Black);
    }

    #[test]
    fn apply_move_resets_byoyomi_and_switches() {
        let mut clock = GameClock::new(control(10, 5, 3));
        clock.tick(secs(12)); // 进入读秒，byoyomi_left = 3
        assert_eq!(clock.remaining(Color::Black).byoyomi_left, secs(3));
        clock.apply_move();
        assert_eq!(clock.to_move(), Color::White);
        // 刚落子一方的读秒被重置为完整 5 秒，供其下一手使用。
        assert_eq!(clock.remaining(Color::Black).byoyomi_left, secs(5));
        assert!(clock.remaining(Color::Black).in_byoyomi);
        // 白方尚未进入读秒。
        assert_eq!(clock.remaining(Color::White).main_left, secs(10));
        assert!(!clock.remaining(Color::White).in_byoyomi);
    }

    #[test]
    fn unlimited_always_running() {
        let mut clock = GameClock::new(TimeControl::unlimited());
        assert_eq!(clock.tick(secs(1_000_000)), ClockEvent::Running);
        let view = clock.remaining(Color::Black);
        assert!(view.unlimited);
        assert!(!view.in_byoyomi);
        clock.apply_move();
        assert_eq!(clock.to_move(), Color::White);
        assert_eq!(clock.tick(secs(1)), ClockEvent::Running);
    }

    #[test]
    fn one_tick_spans_multiple_periods() {
        let mut clock = GameClock::new(control(10, 5, 3));
        // 先恰好耗尽主时限进入读秒。
        clock.tick(secs(10));
        // 12 秒：用掉 5 秒第 1 周期（剩 7），再用掉 5 秒第 2 周期（剩 2），
        // 最后剩 2 秒仍在第 3 周期内。
        assert_eq!(
            clock.tick(secs(12)),
            ClockEvent::PeriodUsed {
                color: Color::Black,
                periods_left: 1
            }
        );
        let view = clock.remaining(Color::Black);
        assert_eq!(view.byoyomi_left, secs(3));
        assert_eq!(view.periods_left, 1);
        // 再用 3 秒耗尽最后一个周期 → 超时。
        assert_eq!(
            clock.tick(secs(3)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
    }

    #[test]
    fn zero_byoyomi_times_out_at_main_end() {
        let mut clock = GameClock::new(control(10, 0, 2));
        assert_eq!(clock.tick(secs(5)), ClockEvent::Running);
        assert_eq!(
            clock.tick(secs(5)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
        assert_eq!(
            clock.tick(secs(1)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
    }

    #[test]
    fn remaining_tracks_decrements() {
        let mut clock = GameClock::new(control(10, 5, 2));
        clock.tick(secs(3));
        assert_eq!(clock.remaining(Color::Black).main_left, secs(7));
        assert_eq!(clock.remaining(Color::White).main_left, secs(10));
        assert_eq!(clock.to_move(), Color::Black);
        clock.apply_move();
        clock.tick(secs(2));
        assert_eq!(clock.remaining(Color::White).main_left, secs(8));
        assert_eq!(clock.remaining(Color::Black).main_left, secs(7));
    }

    #[test]
    fn sync_to_move_only_changes_side() {
        let mut clock = GameClock::new(control(10, 5, 2));
        clock.tick(secs(3));
        clock.sync_to_move(Color::White);
        assert_eq!(clock.to_move(), Color::White);
        assert_eq!(clock.remaining(Color::Black).main_left, secs(7));
        assert_eq!(clock.remaining(Color::White).main_left, secs(10));
    }

    #[test]
    fn snapshot_restore_round_trips() {
        let control = control(10, 5, 2);
        let mut clock = GameClock::new(control);
        clock.tick(secs(11));
        clock.apply_move();
        clock.tick(secs(2));

        let snapshot = clock.snapshot();
        assert_eq!(snapshot.to_move, Color::White);
        let restored = GameClock::restore(control, snapshot);
        assert_eq!(restored.snapshot(), snapshot);
        assert_eq!(restored.to_move(), Color::White);
        assert_eq!(restored.remaining(Color::Black).main_left, Duration::ZERO);
        assert_eq!(restored.remaining(Color::Black).byoyomi_left, secs(5));
        assert_eq!(restored.remaining(Color::White).main_left, secs(8));
    }

    #[test]
    fn restore_clamps_corrupt_values() {
        let control = control(10, 5, 2);
        let mut view = GameClock::new(control).remaining(Color::Black);
        view.main_left = secs(10_000);
        view.byoyomi_left = secs(9_999);
        view.periods_left = 99;
        view.in_byoyomi = true;
        let snapshot = ClockSnapshot {
            to_move: Color::White,
            black: view,
            white: view,
            timed_out: None,
        };
        let restored = GameClock::restore(control, snapshot);
        let black = restored.remaining(Color::Black);
        assert_eq!(black.main_left, secs(10));
        assert_eq!(black.byoyomi_left, secs(5));
        assert_eq!(black.periods_left, 2);
        assert!(black.in_byoyomi);
        assert_eq!(restored.to_move(), Color::White);
    }

    #[test]
    fn restore_drops_byoyomi_without_periods() {
        let control = control(10, 5, 0);
        let mut view = GameClock::new(control).remaining(Color::Black);
        view.in_byoyomi = true;
        view.byoyomi_left = secs(3);
        let snapshot = ClockSnapshot {
            to_move: Color::Black,
            black: view,
            white: view,
            timed_out: None,
        };
        let restored = GameClock::restore(control, snapshot);
        assert!(!restored.remaining(Color::Black).in_byoyomi);
        assert_eq!(restored.remaining(Color::Black).byoyomi_left, secs(5));
    }

    #[test]
    fn unlimited_snapshot_ignores_time_fields() {
        let control = TimeControl::unlimited();
        let mut view = GameClock::new(control).remaining(Color::Black);
        view.main_left = secs(42);
        let snapshot = ClockSnapshot {
            to_move: Color::Black,
            black: view,
            white: view,
            timed_out: None,
        };
        let restored = GameClock::restore(control, snapshot);
        assert_eq!(restored.remaining(Color::Black).main_left, Duration::ZERO);
        assert!(restored.remaining(Color::Black).unlimited);
    }

    #[test]
    fn normalized_maps_legacy_byoyomi_and_keeps_explicit_systems() {
        let legacy = TimeControl {
            main: secs(10),
            byoyomi: secs(5),
            periods: 2,
            system: TimeSystem::None,
        };
        assert_eq!(legacy.normalized().system, TimeSystem::Byoyomi);

        let fischer = TimeControl::fischer(secs(10), secs(5));
        assert_eq!(fischer.normalized(), fischer);
        assert_eq!(
            TimeControl::absolute(secs(10)).normalized().system,
            TimeSystem::Absolute
        );
        assert_eq!(
            TimeControl::unlimited().normalized().system,
            TimeSystem::None
        );
    }

    #[test]
    fn absolute_times_out_at_zero() {
        let mut clock = GameClock::new(TimeControl::absolute(secs(10)));
        assert_eq!(clock.tick(secs(9)), ClockEvent::Running);
        assert_eq!(clock.remaining(Color::Black).main_left, secs(1));
        assert_eq!(
            clock.tick(secs(1)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
        assert_eq!(
            clock.tick(secs(1)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
    }

    #[test]
    fn fischer_adds_increment_before_switching() {
        let mut clock = GameClock::new(TimeControl::fischer(secs(10), secs(5)));
        clock.tick(secs(4));
        assert_eq!(clock.remaining(Color::Black).main_left, secs(6));
        clock.apply_move();
        // 落子方先获得加秒，再切换行棋方。
        assert_eq!(clock.to_move(), Color::White);
        assert_eq!(clock.remaining(Color::Black).main_left, secs(11));
        clock.tick(secs(3));
        assert_eq!(clock.remaining(Color::White).main_left, secs(7));
        clock.apply_move();
        assert_eq!(clock.remaining(Color::White).main_left, secs(12));
        assert_eq!(clock.to_move(), Color::Black);
    }

    #[test]
    fn fischer_does_not_add_after_timeout() {
        let mut clock = GameClock::new(TimeControl::fischer(secs(1), secs(30)));
        assert_eq!(
            clock.tick(secs(1)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
        clock.apply_move();
        assert_eq!(clock.to_move(), Color::Black);
        assert_eq!(clock.remaining(Color::Black).main_left, Duration::ZERO);
    }

    #[test]
    fn canadian_resets_period_after_stones() {
        let mut clock = GameClock::new(TimeControl::canadian(secs(10), secs(30), 3));
        assert_eq!(
            clock.tick(secs(10)),
            ClockEvent::ByoyomiStarted {
                color: Color::Black
            }
        );
        let view = clock.remaining(Color::Black);
        assert!(view.in_byoyomi);
        assert_eq!(view.byoyomi_left, secs(30));
        assert_eq!(view.periods_left, 3);

        // 每次落子消耗本周期 1 手；用完后重置周期时间与手数。
        clock.apply_move(); // 黑 3 -> 2
        assert_eq!(clock.remaining(Color::Black).periods_left, 2);
        clock.apply_move(); // 白 3 -> 2
        clock.apply_move(); // 黑 2 -> 1
        assert_eq!(clock.remaining(Color::Black).periods_left, 1);
        clock.apply_move(); // 白 2 -> 1
        clock.apply_move(); // 黑 1 -> 0，重置周期
        assert_eq!(clock.remaining(Color::Black).periods_left, 3);
        assert_eq!(clock.remaining(Color::Black).byoyomi_left, secs(30));
    }

    #[test]
    fn canadian_period_runs_out_into_timeout() {
        let mut clock = GameClock::new(TimeControl::canadian(secs(10), secs(30), 3));
        clock.tick(secs(10));
        assert_eq!(clock.tick(secs(29)), ClockEvent::Running);
        assert_eq!(clock.remaining(Color::Black).byoyomi_left, secs(1));
        assert_eq!(
            clock.tick(secs(1)),
            ClockEvent::Timeout {
                color: Color::Black
            }
        );
        assert_eq!(clock.remaining(Color::Black).periods_left, 0);
    }

    #[test]
    fn snapshot_round_trips_for_every_system() {
        let controls = [
            TimeControl::unlimited(),
            TimeControl::absolute(secs(10)),
            TimeControl::byoyomi(secs(10), secs(5), 2),
            TimeControl::fischer(secs(10), secs(3)),
            TimeControl::canadian(secs(10), secs(20), 4),
        ];
        for control in controls {
            let mut clock = GameClock::new(control);
            clock.tick(secs(2));
            clock.apply_move();
            clock.tick(secs(1));
            let snapshot = clock.snapshot();
            let restored = GameClock::restore(control, snapshot);
            assert_eq!(restored.snapshot(), snapshot, "system {:?}", control.system);
            assert_eq!(restored.control(), control.normalized());
        }
    }
}
