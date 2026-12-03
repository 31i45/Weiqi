//! GTP（Go Text Protocol）适配器。
//!
//! 通过 [`TransportFactory`] 拉起子进程，握手后按局面同步并请求走子。
//! 超时或崩溃时杀掉进程、重启一次并重放局面；再次失败返回错误，
//! 由客户端回退启发式并提示用户（架构 §7.2）。

use std::time::Duration;

use weiqi_core::{Color, GameState, Move};
use weiqi_engine::{
    Analysis, Budget, Engine, EngineError, Supervisor, SupervisorEvent, SupervisorState,
};

use crate::coords;
use crate::transport::{ChildFactory, LineTransport, TransportFactory};

/// 握手超时（架构 §7.2）。
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// 单次请求在预算之外的宽容时间。
pub const REQUEST_GRACE_MS: u64 = 2_000;

/// GTP 引擎配置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GtpConfig {
    /// 棋盘尺寸。
    pub size: u8,
    /// 贴目。
    pub komi: f32,
}

/// 握手后下发给引擎的 KataGo 强度参数（`kata-set-param <key> <value>`）。
///
/// 参数名约定：`maxVisits`、`maxTime`（秒）、`numSearchThreads`、
/// `playoutDoublingAdvantage`、`humanSLProfile`。是否设置由调用方决定；
/// 默认空参数不会发送任何额外命令。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GtpOptions {
    /// 按顺序发送的参数。
    pub params: Vec<(String, String)>,
}

/// 通用 GTP 引擎：`F` 负责在崩溃后重新拉起传输。
pub struct GtpEngine<F: TransportFactory> {
    factory: F,
    transport: F::Transport,
    config: GtpConfig,
    options: GtpOptions,
    supervisor: Supervisor,
    /// 引擎侧已同步的走子（不含 `Resign`）。
    synced: Vec<Move>,
}

impl GtpEngine<ChildFactory> {
    /// 按 argv 启动真实 GTP 进程并完成握手（不设置强度参数）。
    ///
    /// # Errors
    ///
    /// argv 为空、进程启动失败、握手失败或超时时返回 [`EngineError`]。
    pub fn spawn(command: &[String], size: u8, komi: f32) -> Result<Self, EngineError> {
        Self::spawn_with_options(command, size, komi, GtpOptions::default())
    }

    /// 按 argv 启动真实 GTP 进程，并在握手后下发强度参数。
    ///
    /// # Errors
    ///
    /// argv 为空、进程启动失败、握手失败或超时时返回 [`EngineError`]。
    pub fn spawn_with_options(
        command: &[String],
        size: u8,
        komi: f32,
        options: GtpOptions,
    ) -> Result<Self, EngineError> {
        let factory = ChildFactory::from_command(command)?;
        Self::connect_with_options(factory, GtpConfig { size, komi }, options)
    }
}

impl<F: TransportFactory> GtpEngine<F> {
    /// 启动传输并完成 GTP 握手（不设置强度参数）。
    ///
    /// # Errors
    ///
    /// 启动、握手或协议解析失败时返回 [`EngineError`]。
    pub fn connect(factory: F, config: GtpConfig) -> Result<Self, EngineError> {
        Self::connect_with_options(factory, config, GtpOptions::default())
    }

    /// 启动传输、完成 GTP 握手，并逐条下发强度参数。
    ///
    /// # Errors
    ///
    /// 启动、握手或协议解析失败时返回 [`EngineError`]。
    pub fn connect_with_options(
        mut factory: F,
        config: GtpConfig,
        options: GtpOptions,
    ) -> Result<Self, EngineError> {
        let mut transport = factory.spawn()?;
        let mut supervisor = Supervisor::new();
        supervisor.apply(SupervisorEvent::Configure);
        match Self::handshake(&mut transport, config, &options) {
            Ok(()) => {
                supervisor.apply(SupervisorEvent::HandshakeOk);
                Ok(Self {
                    factory,
                    transport,
                    config,
                    options,
                    supervisor,
                    synced: Vec::new(),
                })
            }
            Err(err) => {
                transport.shutdown();
                Err(err)
            }
        }
    }

    /// 当前监督者状态。
    #[must_use]
    pub fn state(&self) -> SupervisorState {
        self.supervisor.state()
    }

    /// GTP 握手：`protocol_version` / `name` / 棋盘与贴目设置 / 强度参数。
    fn handshake<T: LineTransport>(
        transport: &mut T,
        config: GtpConfig,
        options: &GtpOptions,
    ) -> Result<(), EngineError> {
        let version = request(transport, "protocol_version", HANDSHAKE_TIMEOUT)?;
        version
            .trim()
            .parse::<u32>()
            .map_err(|_| EngineError::Handshake(format!("invalid protocol_version '{version}'")))?;
        request(transport, "name", HANDSHAKE_TIMEOUT)?;
        request(
            transport,
            &format!("boardsize {}", config.size),
            HANDSHAKE_TIMEOUT,
        )?;
        request(transport, "clear_board", HANDSHAKE_TIMEOUT)?;
        request(
            transport,
            &format!("komi {}", config.komi),
            HANDSHAKE_TIMEOUT,
        )?;
        for (key, value) in &options.params {
            request(
                transport,
                &format!("kata-set-param {key} {value}"),
                HANDSHAKE_TIMEOUT,
            )?;
        }
        Ok(())
    }

    fn request(&mut self, command: &str, timeout: Duration) -> Result<String, EngineError> {
        request(&mut self.transport, command, timeout)
    }

    /// 让引擎棋盘与 `state` 一致：能增量补下就补下，否则清盘重放。
    fn sync(&mut self, state: &GameState, timeout: Duration) -> Result<(), EngineError> {
        let history: Vec<Move> = state
            .history()
            .iter()
            .copied()
            .filter(|mv| !matches!(mv, Move::Resign))
            .collect();
        if !history.starts_with(&self.synced) {
            self.synced.clear();
            self.request("clear_board", timeout)?;
        }
        for (index, mv) in history.iter().enumerate().skip(self.synced.len()) {
            let color = if index % 2 == 0 {
                Color::Black
            } else {
                Color::White
            };
            self.request(&play_command(*mv, color, self.config.size), timeout)?;
        }
        self.synced = history;
        Ok(())
    }

    fn genmove_once(&mut self, state: &GameState, timeout: Duration) -> Result<Move, EngineError> {
        self.sync(state, timeout)?;
        let color = coords::color_marker(state.to_move());
        let response = self.request(&format!("genmove {color}"), timeout)?;
        let mv = coords::parse_gtp(&response, self.config.size)?;
        if !matches!(mv, Move::Resign) {
            self.synced.push(mv);
        }
        Ok(mv)
    }

    /// 崩溃 / 超时后重启一次并重新握手。
    fn restart(&mut self) -> Result<(), EngineError> {
        self.transport.shutdown();
        self.supervisor.apply(SupervisorEvent::Crash);
        if self.supervisor.state() != SupervisorState::Restarting {
            return Err(EngineError::Crash);
        }
        let mut transport = match self.factory.spawn() {
            Ok(transport) => transport,
            Err(err) => {
                self.supervisor.apply(SupervisorEvent::RestartFailed);
                return Err(err);
            }
        };
        match Self::handshake(&mut transport, self.config, &self.options) {
            Ok(()) => {
                self.transport = transport;
                self.synced.clear();
                self.supervisor.apply(SupervisorEvent::RestartSucceeded);
                Ok(())
            }
            Err(err) => {
                transport.shutdown();
                self.supervisor.apply(SupervisorEvent::RestartFailed);
                Err(err)
            }
        }
    }
}

impl<F: TransportFactory> Engine for GtpEngine<F> {
    fn genmove(&mut self, state: &GameState, budget: Budget) -> Result<Move, EngineError> {
        if self.supervisor.state() == SupervisorState::Failed {
            return Err(EngineError::Unavailable);
        }
        let timeout = request_timeout(budget);
        self.supervisor.apply(SupervisorEvent::Request);
        match self.genmove_once(state, timeout) {
            Ok(mv) => {
                self.supervisor.apply(SupervisorEvent::Response);
                Ok(mv)
            }
            Err(err) if restartable(&err) => {
                self.restart()?;
                self.supervisor.apply(SupervisorEvent::Request);
                match self.genmove_once(state, timeout) {
                    Ok(mv) => {
                        self.supervisor.apply(SupervisorEvent::Response);
                        Ok(mv)
                    }
                    Err(err) => {
                        // 第二次失败即放弃：消费最后一次重启额度后进入 Failed。
                        self.supervisor.apply(SupervisorEvent::Crash);
                        Err(err)
                    }
                }
            }
            Err(err) => Err(err),
        }
    }

    fn analyze(&mut self, _state: &GameState, _budget: Budget) -> Result<Analysis, EngineError> {
        Err(EngineError::Unavailable)
    }
}

impl<F: TransportFactory> Drop for GtpEngine<F> {
    fn drop(&mut self) {
        self.transport.shutdown();
    }
}

/// 请求超时 = 预算时间 + 宽容时间，且至少 2 秒。
#[must_use]
pub fn request_timeout(budget: Budget) -> Duration {
    Duration::from_millis(u64::from(budget.time_ms) + REQUEST_GRACE_MS)
}

fn restartable(err: &EngineError) -> bool {
    matches!(err, EngineError::Timeout | EngineError::Crash)
}

fn play_command(mv: Move, color: Color, size: u8) -> String {
    let marker = coords::color_marker(color);
    match mv {
        Move::Play(point) => {
            let vertex = coords::to_gtp(point, size);
            format!("play {marker} {vertex}")
        }
        Move::Pass => format!("play {marker} pass"),
        // 引擎侧不执行认输；调用方在终局后不会再请求。
        Move::Resign => format!("play {marker} pass"),
    }
}

/// 发送一条 GTP 命令并读取 `=` / `?` 响应，跳过日志行。
fn request<T: LineTransport>(
    transport: &mut T,
    command: &str,
    timeout: Duration,
) -> Result<String, EngineError> {
    transport.send_line(command)?;
    loop {
        let line = transport.read_line(timeout)?;
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix('=') {
            return Ok(rest.trim_start().to_string());
        }
        if let Some(rest) = line.strip_prefix('?') {
            return Err(EngineError::Protocol(format!(
                "{command}: {}",
                rest.trim_start()
            )));
        }
        // 不是 GTP 响应（引擎日志等），继续读下一行。
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use weiqi_core::GameConfig;
    use weiqi_core::Point;

    use super::*;

    type Script = Vec<Result<String, EngineError>>;

    fn ok(line: &str) -> Result<String, EngineError> {
        Ok(line.to_string())
    }

    fn handshake_script() -> Script {
        vec![ok("= 2"), ok("= Mock GTP"), ok("="), ok("="), ok("=")]
    }

    struct ScriptedTransport {
        log: Arc<Mutex<Vec<String>>>,
        responses: VecDeque<Result<String, EngineError>>,
    }

    impl LineTransport for ScriptedTransport {
        fn send_line(&mut self, line: &str) -> Result<(), EngineError> {
            self.log.lock().expect("log").push(line.to_string());
            Ok(())
        }

        fn read_line(&mut self, _timeout: Duration) -> Result<String, EngineError> {
            self.responses
                .pop_front()
                .unwrap_or(Err(EngineError::Crash))
        }

        fn shutdown(&mut self) {}
    }

    struct ScriptedFactory {
        log: Arc<Mutex<Vec<String>>>,
        scripts: Arc<Mutex<VecDeque<Script>>>,
    }

    impl TransportFactory for ScriptedFactory {
        type Transport = ScriptedTransport;

        fn spawn(&mut self) -> Result<Self::Transport, EngineError> {
            let script = self
                .scripts
                .lock()
                .expect("scripts")
                .pop_front()
                .ok_or_else(|| EngineError::Spawn(String::from("no script left")))?;
            Ok(ScriptedTransport {
                log: Arc::clone(&self.log),
                responses: script.into(),
            })
        }
    }

    struct Harness {
        factory: ScriptedFactory,
        log: Arc<Mutex<Vec<String>>>,
    }

    fn harness(scripts: Vec<Script>) -> Harness {
        let log = Arc::new(Mutex::new(Vec::new()));
        Harness {
            factory: ScriptedFactory {
                log: Arc::clone(&log),
                scripts: Arc::new(Mutex::new(VecDeque::from(scripts))),
            },
            log,
        }
    }

    fn engine(harness: Harness, size: u8) -> GtpEngine<ScriptedFactory> {
        GtpEngine::connect(harness.factory, GtpConfig { size, komi: 7.5 }).expect("handshake")
    }

    fn commands(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        log.lock().expect("log").clone()
    }

    fn state(size: u8, moves: &[Move]) -> GameState {
        GameState::replay(GameConfig::new(size).expect("config"), moves).expect("replay")
    }

    #[test]
    fn handshake_sends_protocol_and_board_setup() {
        let h = harness(vec![handshake_script()]);
        let log = Arc::clone(&h.log);
        let _engine = engine(h, 19);
        assert_eq!(
            commands(&log),
            vec![
                "protocol_version",
                "name",
                "boardsize 19",
                "clear_board",
                "komi 7.5"
            ]
        );
    }

    #[test]
    fn handshake_sends_strength_params_after_board_setup() {
        let options = GtpOptions {
            params: vec![
                (String::from("maxVisits"), String::from("800")),
                (String::from("maxTime"), String::from("2")),
                (String::from("humanSLProfile"), String::from("rank_5k")),
            ],
        };
        let mut script = handshake_script();
        script.extend([ok("="), ok("="), ok("=")]);
        let h = harness(vec![script]);
        let log = Arc::clone(&h.log);
        let _engine =
            GtpEngine::connect_with_options(h.factory, GtpConfig { size: 9, komi: 6.5 }, options)
                .expect("handshake");
        assert_eq!(
            commands(&log),
            vec![
                "protocol_version",
                "name",
                "boardsize 9",
                "clear_board",
                "komi 6.5",
                "kata-set-param maxVisits 800",
                "kata-set-param maxTime 2",
                "kata-set-param humanSLProfile rank_5k",
            ]
        );
    }

    #[test]
    fn restart_reapplies_strength_params() {
        let options = GtpOptions {
            params: vec![(String::from("maxVisits"), String::from("50"))],
        };
        let mut first = handshake_script();
        first.extend([ok("="), Err(EngineError::Timeout)]);
        let mut second = handshake_script();
        second.extend([ok("="), ok("= Q16")]);
        let h = harness(vec![first, second]);
        let log = Arc::clone(&h.log);
        let mut engine = GtpEngine::connect_with_options(
            h.factory,
            GtpConfig {
                size: 19,
                komi: 7.5,
            },
            options,
        )
        .expect("handshake");
        engine
            .genmove(&state(19, &[]), Budget::default())
            .expect("restart succeeds");
        let log = commands(&log);
        assert_eq!(
            log.iter()
                .filter(|line| *line == "kata-set-param maxVisits 50")
                .count(),
            2,
            "{log:?}"
        );
    }

    #[test]
    fn genmove_parses_vertex_and_tracks_engine_move() {
        let mut script = handshake_script();
        script.push(ok("= Q16"));
        let h = harness(vec![script]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h, 19);
        let mv = engine
            .genmove(&state(19, &[]), Budget::default())
            .expect("genmove");
        assert_eq!(mv, Move::Play(Point::new(15, 3)));
        assert_eq!(
            commands(&log),
            vec![
                "protocol_version",
                "name",
                "boardsize 19",
                "clear_board",
                "komi 7.5",
                "genmove B"
            ]
        );
    }

    #[test]
    fn sync_replays_history_before_genmove() {
        let moves = [
            Move::Play(Point::new(3, 15)),
            Move::Play(Point::new(15, 3)),
            Move::Play(Point::new(2, 2)),
        ];
        let mut script = handshake_script();
        script.extend([ok("="), ok("="), ok("="), ok("= D4")]);
        let h = harness(vec![script]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h, 19);
        let mv = engine
            .genmove(&state(19, &moves), Budget::default())
            .expect("genmove");
        assert_eq!(mv, Move::Play(Point::new(3, 15)));
        let log = commands(&log);
        // 握手已清盘，空镜像时直接增量补下，无需再次 clear_board。
        assert_eq!(log[5], "play B D4");
        assert_eq!(log[6], "play W Q16");
        assert_eq!(log[7], "play B C17");
        assert_eq!(log[8], "genmove W");
        assert_eq!(log.iter().filter(|line| *line == "clear_board").count(), 1);
    }

    #[test]
    fn sync_clears_board_when_history_diverges() {
        let mut script = handshake_script();
        // 第一局：补下 B D4，再 genmove。
        script.extend([ok("="), ok("= D4")]);
        // 新的对局与引擎镜像不兼容：clear_board + 重放 + genmove。
        script.extend([ok("="), ok("="), ok("= C3")]);
        let h = harness(vec![script]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h, 19);

        let first_state = state(19, &[Move::Play(Point::new(3, 15))]);
        engine
            .genmove(&first_state, Budget::default())
            .expect("first move");
        let other_state = state(19, &[Move::Play(Point::new(15, 3))]);
        let mv = engine
            .genmove(&other_state, Budget::default())
            .expect("second move");
        assert_eq!(mv, Move::Play(Point::new(2, 16)));

        let log = commands(&log);
        assert_eq!(
            log.iter().filter(|line| *line == "clear_board").count(),
            2,
            "{log:?}"
        );
        assert!(log.contains(&String::from("play B Q16")), "{log:?}");
    }

    #[test]
    fn timeout_restarts_once_and_completes() {
        let mut first = handshake_script();
        first.push(Err(EngineError::Timeout));
        let mut second = handshake_script();
        second.push(ok("= Q16"));
        let h = harness(vec![first, second]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h, 19);
        let mv = engine
            .genmove(&state(19, &[]), Budget::default())
            .expect("second attempt succeeds");
        assert_eq!(mv, Move::Play(Point::new(15, 3)));
        let log = commands(&log);
        assert_eq!(log.iter().filter(|line| *line == "name").count(), 2);
        assert_eq!(log.iter().filter(|line| *line == "genmove B").count(), 2);
    }

    #[test]
    fn repeated_crash_gives_up_after_single_restart() {
        let mut first = handshake_script();
        first.push(Err(EngineError::Crash));
        let mut second = handshake_script();
        second.push(Err(EngineError::Crash));
        let h = harness(vec![first, second]);
        let mut engine = engine(h, 19);
        assert_eq!(
            engine.genmove(&state(19, &[]), Budget::default()),
            Err(EngineError::Crash)
        );
        assert_eq!(engine.state(), SupervisorState::Failed);
        // 已放弃后不再尝试启动新进程。
        assert_eq!(
            engine.genmove(&state(19, &[]), Budget::default()),
            Err(EngineError::Unavailable)
        );
    }

    #[test]
    fn protocol_error_is_not_retried() {
        let mut script = handshake_script();
        script.push(ok("? illegal move"));
        let h = harness(vec![script]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h, 19);
        let err = engine
            .genmove(&state(19, &[]), Budget::default())
            .expect_err("protocol error");
        assert!(matches!(err, EngineError::Protocol(_)), "{err:?}");
        assert_eq!(commands(&log).iter().filter(|l| *l == "name").count(), 1);
    }

    #[test]
    fn invalid_vertex_is_protocol_error() {
        let mut script = handshake_script();
        script.push(ok("= Z99"));
        let h = harness(vec![script]);
        let mut engine = engine(h, 19);
        assert!(matches!(
            engine.genmove(&state(19, &[]), Budget::default()),
            Err(EngineError::Protocol(_))
        ));
    }

    #[test]
    fn bad_handshake_reports_handshake_error() {
        let h = harness(vec![vec![ok("= not-a-number")]]);
        let result = GtpEngine::connect(
            h.factory,
            GtpConfig {
                size: 19,
                komi: 7.5,
            },
        );
        assert!(matches!(result, Err(EngineError::Handshake(_))));
    }

    #[test]
    fn analyze_is_not_supported_by_gtp() {
        let h = harness(vec![handshake_script()]);
        let mut engine = engine(h, 19);
        assert_eq!(
            engine.analyze(&state(19, &[]), Budget::default()),
            Err(EngineError::Unavailable)
        );
    }

    #[test]
    fn request_timeout_includes_grace() {
        assert_eq!(
            request_timeout(Budget {
                visits: 0,
                time_ms: 1_000,
                threads: 1
            }),
            Duration::from_millis(3_000)
        );
    }
}
