//! KataGo Analysis 引擎适配：每行一个 JSON 请求 / 响应。
//!
//! 请求携带 `id` 与完整主线走子；响应按 `id` 关联，迟到响应被丢弃。
//! 超时或崩溃时重启一次后重试，再次失败返回错误。

use std::time::Duration;

use serde_json::{Value, json};
use weiqi_core::{Color, GameState, Move, Point};
use weiqi_engine::{Analysis, Budget, Candidate, Engine, EngineError};

use crate::coords;
use crate::gtp::request_timeout;
use crate::transport::{ChildFactory, LineTransport, TransportFactory};

/// Analysis 响应中保留的候选点上限。
pub const MAX_CANDIDATES: usize = 10;

/// KataGo Analysis 配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisConfig {
    /// 棋盘尺寸。
    pub size: u8,
    /// 贴目（以字符串保存，避免 `Eq` 比较浮点）。
    pub komi: String,
}

impl AnalysisConfig {
    #[must_use]
    pub fn new(size: u8, komi: f32) -> Self {
        Self {
            size,
            komi: komi.to_string(),
        }
    }
}

/// KataGo Analysis 引擎。
pub struct KataGoAnalysis<F: TransportFactory> {
    factory: F,
    transport: F::Transport,
    config: AnalysisConfig,
    next_id: u64,
}

impl KataGoAnalysis<ChildFactory> {
    /// 按 argv 启动 KataGo Analysis 进程。
    ///
    /// # Errors
    ///
    /// argv 为空或进程启动失败时返回 [`EngineError`]。
    pub fn spawn(command: &[String], size: u8, komi: f32) -> Result<Self, EngineError> {
        let factory = ChildFactory::from_command(command)?;
        Self::connect(factory, AnalysisConfig::new(size, komi))
    }
}

/// 引擎 JSON 使用的颜色记号。
const fn color_name(color: Color) -> &'static str {
    match color {
        Color::Black => "B",
        Color::White => "W",
    }
}

impl<F: TransportFactory> KataGoAnalysis<F> {
    /// 启动传输；Analysis 引擎没有 GTP 式握手。
    ///
    /// # Errors
    ///
    /// 进程启动失败时返回 [`EngineError`]。
    pub fn connect(mut factory: F, config: AnalysisConfig) -> Result<Self, EngineError> {
        let transport = factory.spawn()?;
        Ok(Self {
            factory,
            transport,
            config,
            next_id: 0,
        })
    }

    fn restart(&mut self) -> Result<(), EngineError> {
        self.transport = self.factory.spawn()?;
        Ok(())
    }

    /// 发送一次分析请求并等待同 id 的响应。
    fn analyze_once(
        &mut self,
        id: &str,
        state: &GameState,
        budget: Budget,
        timeout: Duration,
    ) -> Result<Analysis, EngineError> {
        let turns = [state.move_number()];
        let request = self.build_request(id, state, &turns, budget)?;
        self.transport.send_line(&request)?;
        let response = self.read_response(id, timeout)?;
        parse_analysis(&response, state.config().size)
    }

    /// 一次请求多个 turn，并按 `turnNumber` 把响应映射回 `states`。
    ///
    /// 返回顶层 `Err` 表示尚未收到任何结果就发生了传输失败（可重启重试）；
    /// 单个 turn 的失败留在结果向量中。
    fn analyze_batch_once(
        &mut self,
        id: &str,
        states: &[GameState],
        budget: Budget,
        timeout: Duration,
    ) -> Result<Vec<Result<Analysis, EngineError>>, EngineError> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        let size = states[0].config().size;
        let longest = states
            .iter()
            .max_by_key(|state| state.history().len())
            .expect("states is non-empty");
        let mut turns: Vec<u32> = Vec::new();
        for state in states {
            let turn = state.move_number();
            if !turns.contains(&turn) {
                turns.push(turn);
            }
        }
        let request = self.build_request(id, longest, &turns, budget)?;
        self.transport.send_line(&request)?;

        let mut results: Vec<Option<Result<Analysis, EngineError>>> =
            states.iter().map(|_| None).collect();
        let mut remaining = states.len();
        while remaining > 0 {
            let line = match self.transport.read_line(timeout) {
                Ok(line) => line,
                Err(err) => {
                    if results.iter().all(Option::is_none) {
                        return Err(err);
                    }
                    fill_pending(&mut results, err);
                    break;
                }
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line)
                .map_err(|err| EngineError::Protocol(format!("invalid analysis JSON: {err}")))?;
            if let Some(message) = value.get("error").and_then(Value::as_str) {
                let err = EngineError::Protocol(format!("analysis engine: {message}"));
                if results.iter().all(Option::is_none) {
                    return Err(err);
                }
                fill_pending(&mut results, err);
                break;
            }
            if response_id(&value).as_deref() != Some(id) {
                continue;
            }
            let Some(turn) = value
                .get("turnNumber")
                .and_then(Value::as_u64)
                .and_then(|turn| u32::try_from(turn).ok())
            else {
                continue;
            };
            let Some(index) = states
                .iter()
                .enumerate()
                .position(|(index, state)| state.move_number() == turn && results[index].is_none())
            else {
                // 迟到或未知 turn：忽略。
                continue;
            };
            results[index] = Some(parse_analysis(&value, size));
            remaining -= 1;
        }

        Ok(results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| {
                    Err(EngineError::Protocol(String::from(
                        "analysis response missing turn",
                    )))
                })
            })
            .collect())
    }

    fn build_request(
        &self,
        id: &str,
        state: &GameState,
        turns: &[u32],
        budget: Budget,
    ) -> Result<String, EngineError> {
        let size = state.config().size;
        // 让子/摆子局的先手可能是白方，走子颜色必须从开局行棋方推出来，
        // 不能假设第一手总是黑棋。
        let initial_to_move = state.initial_to_move();
        let moves: Vec<Value> = state
            .history()
            .iter()
            .enumerate()
            .filter_map(|(index, mv)| {
                let color = if index % 2 == 0 {
                    initial_to_move
                } else {
                    initial_to_move.opposite()
                };
                let vertex = match mv {
                    Move::Play(point) => coords::to_gtp(*point, size),
                    Move::Pass => String::from("pass"),
                    Move::Resign => return None,
                };
                Some(json!([color_name(color), vertex]))
            })
            .collect();
        // 摆子（含让子）不是走子；必须作为 initialStones 传入，否则分析局面错误。
        let initial_stones: Vec<Value> = state
            .setup()
            .iter()
            .map(|&(point, color)| json!([color_name(color), coords::to_gtp(point, size)]))
            .collect();
        // KataGo 的 analysis JSON 要求 komi 是数字；GTP 的字符串写法会被
        // 拒绝为 “Must be a integer or half-integer from -150.0 to 150.0”。
        let komi: f64 =
            self.config.komi.parse().map_err(|_| {
                EngineError::Protocol(format!("invalid komi '{}'", self.config.komi))
            })?;
        let mut payload = json!({
            "id": id,
            "moves": moves,
            "initialStones": initial_stones,
            "initialPlayer": color_name(initial_to_move),
            "rules": state.config().ruleset.engine_name(),
            "komi": komi,
            "boardXSize": self.config.size,
            "boardYSize": self.config.size,
            "analyzeTurns": turns,
            // 复盘需要归属热图；KataGo 默认不返回 ownership。
            "includeOwnership": true,
        });
        // 把调用方的预算真正传给 KataGo：优先访问数，否则用时间（秒）。
        // 旧版 KataGo（如内置 b6c96）的 analysis 模式不认识 `maxTime`，会只回
        // 一条 warning 而零搜索；因此时间预算同时换算成 maxVisits 兜底。
        if let Some(object) = payload.as_object_mut() {
            if budget.visits > 0 {
                object.insert(String::from("maxVisits"), json!(budget.visits));
            } else if budget.time_ms > 0 {
                let estimated = budget.time_ms.saturating_mul(40) / 1000;
                object.insert(String::from("maxVisits"), json!(estimated.max(1)));
                object.insert(
                    String::from("maxTime"),
                    json!(f64::from(budget.time_ms) / 1000.0),
                );
            }
        }
        serde_json::to_string(&payload).map_err(|err| {
            EngineError::Protocol(format!("failed to encode analysis request: {err}"))
        })
    }

    /// 读取一行 JSON，丢弃 id 不匹配的迟到响应。
    fn read_response(&mut self, id: &str, timeout: Duration) -> Result<Value, EngineError> {
        loop {
            let line = self.transport.read_line(timeout)?;
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line)
                .map_err(|err| EngineError::Protocol(format!("invalid analysis JSON: {err}")))?;
            if let Some(message) = value.get("error").and_then(Value::as_str) {
                return Err(EngineError::Protocol(format!("analysis engine: {message}")));
            }
            // 旧版本对不认识的字段只回 warning；跳过，继续等真正的分析结果。
            if value.get("rootInfo").is_none() && value.get("warning").is_some() {
                continue;
            }
            if response_id(&value).as_deref() == Some(id) {
                return Ok(value);
            }
        }
    }
}

impl<F: TransportFactory> Engine for KataGoAnalysis<F> {
    fn genmove(&mut self, _state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
        Err(EngineError::Unavailable)
    }

    fn analyze(&mut self, state: &GameState, budget: Budget) -> Result<Analysis, EngineError> {
        let id = self.next_id.to_string();
        self.next_id += 1;
        let timeout = request_timeout(budget);
        match self.analyze_once(&id, state, budget, timeout) {
            Ok(analysis) => Ok(analysis),
            Err(EngineError::Timeout | EngineError::Crash) => {
                self.restart()?;
                self.analyze_once(&id, state, budget, timeout)
            }
            Err(err) => Err(err),
        }
    }

    fn analyze_batch(
        &mut self,
        states: &[GameState],
        budget: Budget,
    ) -> Vec<Result<Analysis, EngineError>> {
        if states.is_empty() {
            return Vec::new();
        }
        let id = self.next_id.to_string();
        self.next_id += 1;
        let timeout = batch_timeout(budget, states.len());
        match self.analyze_batch_once(&id, states, budget, timeout) {
            Ok(results) => results,
            Err(EngineError::Timeout | EngineError::Crash) => {
                let retried = self
                    .restart()
                    .and_then(|()| self.analyze_batch_once(&id, states, budget, timeout));
                retried.unwrap_or_else(|err| vec![Err(err); states.len()])
            }
            Err(err) => vec![Err(err); states.len()],
        }
    }
}

impl<F: TransportFactory> Drop for KataGoAnalysis<F> {
    fn drop(&mut self) {
        self.transport.shutdown();
    }
}

fn response_id(value: &Value) -> Option<String> {
    match value.get("id")? {
        Value::String(id) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

/// 批量请求的超时：单回合请求超时 + 额外回合的预算时间。
fn batch_timeout(budget: Budget, count: usize) -> Duration {
    let extra_rounds = u64::try_from(count.saturating_sub(1)).unwrap_or(u64::MAX);
    let extra = u64::from(budget.time_ms).saturating_mul(extra_rounds);
    request_timeout(budget).saturating_add(Duration::from_millis(extra))
}

/// 把尚未填写的槽位统一填成同一个错误。
fn fill_pending(results: &mut [Option<Result<Analysis, EngineError>>], err: EngineError) {
    for slot in results.iter_mut().filter(|slot| slot.is_none()) {
        *slot = Some(Err(err.clone()));
    }
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

/// 解析 KataGo 的 `ownership` 数组。
///
/// KataGo 以 `x + y * size` 行优先排列，`y = 0` 为底行；内部棋盘坐标
/// `y = 0` 为顶行，因此这里做一次垂直翻转。长度不匹配或含非数字时
/// 忽略整个字段，返回空向量。
fn parse_ownership(value: &Value, size: u8) -> Vec<f32> {
    let Some(raw) = value.get("ownership").and_then(Value::as_array) else {
        return Vec::new();
    };
    let expected = usize::from(size) * usize::from(size);
    if raw.len() != expected {
        return Vec::new();
    }
    let mut ownership = vec![0.0f32; expected];
    for (index, item) in raw.iter().enumerate() {
        let Some(number) = item.as_f64() else {
            return Vec::new();
        };
        let x = index % usize::from(size);
        let y_bottom = index / usize::from(size);
        let y_top = usize::from(size) - 1 - y_bottom;
        ownership[y_top * usize::from(size) + x] = (number as f32).clamp(-1.0, 1.0);
    }
    ownership
}

/// 解析候选点的 `pv` 数组（GTP 顶点）；无效项跳过，缺失时为空。
fn parse_pv(info: &Value, size: u8) -> Vec<Point> {
    let Some(raw) = info.get("pv").and_then(Value::as_array) else {
        return Vec::new();
    };
    raw.iter()
        .filter_map(Value::as_str)
        .filter_map(|vertex| match coords::parse_gtp(vertex, size) {
            Ok(Move::Play(point)) => Some(point),
            _ => None,
        })
        .collect()
}

/// 把 KataGo Analysis 响应映射为 [`Analysis`]。
fn parse_analysis(value: &Value, size: u8) -> Result<Analysis, EngineError> {
    let root = value.get("rootInfo").ok_or_else(|| {
        let raw = value.to_string();
        let snippet: String = raw.chars().take(400).collect();
        EngineError::Protocol(format!("analysis response has no rootInfo: {snippet}"))
    })?;
    let winrate = number(root, "winrate")
        .ok_or_else(|| EngineError::Protocol(String::from("analysis rootInfo has no winrate")))?;
    let score_lead = number(root, "scoreLead").unwrap_or(0.0);
    let mut candidates = Vec::new();
    if let Some(infos) = value.get("moveInfos").and_then(Value::as_array) {
        for info in infos {
            let Some(raw) = info.get("move").and_then(Value::as_str) else {
                continue;
            };
            let Ok(Move::Play(point)) = coords::parse_gtp(raw, size) else {
                continue;
            };
            candidates.push(Candidate {
                point,
                visits: info
                    .get("visits")
                    .and_then(Value::as_u64)
                    .map_or(0, |visits| visits.min(u64::from(u32::MAX)) as u32),
                winrate: number(info, "winrate").unwrap_or(0.0) as f32,
                score_lead: number(info, "scoreLead").unwrap_or(0.0) as f32,
                pv: parse_pv(info, size),
            });
            if candidates.len() == MAX_CANDIDATES {
                break;
            }
        }
    }
    Ok(Analysis {
        winrate: winrate as f32,
        score_lead: score_lead as f32,
        candidates,
        ownership: parse_ownership(value, size),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use weiqi_core::{GameConfig, Point};

    use super::*;

    type Script = VecDeque<Result<String, EngineError>>;

    struct ScriptedTransport {
        log: Arc<Mutex<Vec<String>>>,
        responses: Script,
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
            let responses = self
                .scripts
                .lock()
                .expect("scripts")
                .pop_front()
                .ok_or_else(|| EngineError::Spawn(String::from("no script left")))?;
            Ok(ScriptedTransport {
                log: Arc::clone(&self.log),
                responses,
            })
        }
    }

    struct Harness {
        factory: ScriptedFactory,
        log: Arc<Mutex<Vec<String>>>,
    }

    fn harness(scripts: Vec<Vec<Result<String, EngineError>>>) -> Harness {
        let log = Arc::new(Mutex::new(Vec::new()));
        Harness {
            factory: ScriptedFactory {
                log: Arc::clone(&log),
                scripts: Arc::new(Mutex::new(
                    scripts.into_iter().map(VecDeque::from).collect(),
                )),
            },
            log,
        }
    }

    fn ok(line: &str) -> Result<String, EngineError> {
        Ok(line.to_string())
    }

    fn engine(harness: Harness) -> KataGoAnalysis<ScriptedFactory> {
        KataGoAnalysis::connect(harness.factory, AnalysisConfig::new(19, 7.5)).expect("connect")
    }

    fn response(id: u64, winrate: f64) -> String {
        json!({
            "id": id.to_string(),
            "turnNumber": 2,
            "rootInfo": { "winrate": winrate, "scoreLead": 1.5 },
            "moveInfos": [
                { "move": "Q16", "visits": 120, "winrate": 0.62, "scoreLead": 2.0, "order": 0 },
                { "move": "pass", "visits": 40, "winrate": 0.30, "scoreLead": 0.0, "order": 1 },
                { "move": "D4", "visits": 80, "winrate": 0.58, "scoreLead": 1.0, "order": 2 }
            ]
        })
        .to_string()
    }

    fn state(moves: &[Move]) -> GameState {
        GameState::replay(GameConfig::new(19).expect("config"), moves).expect("replay")
    }

    #[test]
    fn request_contains_moves_rules_and_turn() {
        let h = harness(vec![vec![ok(&response(0, 0.6))]]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h);
        let moves = [Move::Play(Point::new(3, 15)), Move::Play(Point::new(15, 3))];
        engine
            .analyze(
                &state(&moves),
                Budget {
                    visits: 0,
                    time_ms: 400,
                    threads: 1,
                },
            )
            .expect("analysis");

        let sent = log.lock().expect("log");
        assert_eq!(sent.len(), 1);
        let request: Value = serde_json::from_str(&sent[0]).expect("json request");
        assert_eq!(request["id"], "0");
        assert_eq!(request["moves"], json!([["B", "D4"], ["W", "Q16"]]));
        assert_eq!(request["rules"], "chinese");
        assert_eq!(request["boardXSize"], 19);
        assert_eq!(request["analyzeTurns"], json!([2]));
        assert_eq!(request["maxTime"], 0.4);
    }

    #[test]
    fn request_carries_setup_stones_and_white_to_move() {
        let h = harness(vec![vec![ok(&response(0, 0.6))]]);
        let log = Arc::clone(&h.log);
        let mut engine =
            KataGoAnalysis::connect(h.factory, AnalysisConfig::new(9, 0.5)).expect("connect");
        let config = GameConfig::with_komi(9, 0.5)
            .expect("config")
            .with_handicap(2);
        let setup = [
            (Point::new(2, 6), Color::Black),
            (Point::new(6, 2), Color::Black),
        ];
        let moves = [Move::Play(Point::new(4, 4)), Move::Play(Point::new(5, 5))];
        let state =
            GameState::replay_with_setup(config, &setup, Color::White, &moves).expect("state");
        engine
            .analyze(
                &state,
                Budget {
                    visits: 16,
                    time_ms: 0,
                    threads: 1,
                },
            )
            .expect("analysis");

        let sent = log.lock().expect("log");
        let request: Value = serde_json::from_str(&sent[0]).expect("json request");
        assert_eq!(
            request["initialStones"],
            json!([["B", "C3"], ["B", "G7"]]),
            "让子摆子必须作为 initialStones 传给 KataGo"
        );
        assert_eq!(request["initialPlayer"], "W", "让子局应由白方先行");
        assert_eq!(
            request["moves"],
            json!([["W", "E5"], ["B", "F4"]]),
            "走子颜色必须从开局行棋方推导"
        );
    }

    #[test]
    fn request_prefers_visit_limit_over_time() {
        let h = harness(vec![vec![ok(&response(0, 0.6))]]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h);
        engine
            .analyze(
                &state(&[]),
                Budget {
                    visits: 64,
                    time_ms: 1_000,
                    threads: 1,
                },
            )
            .expect("analysis");
        let sent = log.lock().expect("log");
        let request: Value = serde_json::from_str(&sent[0]).expect("json request");
        assert_eq!(request["maxVisits"], 64);
        assert!(request.get("maxTime").is_none());
    }

    #[test]
    fn response_maps_root_info_and_skips_pass_candidates() {
        let h = harness(vec![vec![ok(&response(0, 0.6))]]);
        let mut engine = engine(h);
        let analysis = engine
            .analyze(&state(&[]), Budget::default())
            .expect("analysis");
        assert!((analysis.winrate - 0.6).abs() < f32::EPSILON);
        assert!((analysis.score_lead - 1.5).abs() < f32::EPSILON);
        assert_eq!(analysis.candidates.len(), 2, "pass must be skipped");
        assert_eq!(analysis.candidates[0].point, Point::new(15, 3));
        assert_eq!(analysis.candidates[0].visits, 120);
        assert_eq!(analysis.candidates[1].point, Point::new(3, 15));
        assert!(analysis.ownership.is_empty(), "missing ownership is fine");
        assert!(analysis.candidates[0].pv.is_empty(), "missing pv is fine");
    }

    #[test]
    fn response_parses_ownership_vertically_and_pv() {
        let mut ownership = vec![0.0f64; 81];
        // KataGo 行优先、底行在前：索引 0 是左下角，对应内部 (0, 8)。
        ownership[0] = 1.0;
        ownership[80] = -1.0;
        let response = json!({
            "id": "0",
            "turnNumber": 0,
            "rootInfo": { "winrate": 0.55, "scoreLead": 2.0 },
            "ownership": ownership,
            "moveInfos": [
                { "move": "D4", "visits": 10, "winrate": 0.55, "scoreLead": 2.0,
                  "pv": ["D4", "E5", "pass", "Q9"] },
                { "move": "C3", "visits": 5, "winrate": 0.5, "scoreLead": 1.0,
                  "pv": ["C3", "bad", "E5"] }
            ]
        })
        .to_string();
        let h = harness(vec![vec![ok(&response)]]);
        let mut engine = engine(h);
        let board9 = GameState::replay(GameConfig::new(9).expect("config"), &[]).expect("replay");
        let analysis = engine
            .analyze(&board9, Budget::default())
            .expect("analysis");
        assert_eq!(analysis.ownership.len(), 81);
        assert!((analysis.ownership[8 * 9] - 1.0).abs() < f32::EPSILON);
        assert!((analysis.ownership[8] + 1.0).abs() < f32::EPSILON);
        // PV 按 GTP 顶点解析，pass 与越界项被跳过。
        assert_eq!(
            analysis.candidates[0].pv,
            vec![Point::new(3, 5), Point::new(4, 4)],
            "pv should keep only legal board moves"
        );
        assert_eq!(
            analysis.candidates[1].pv,
            vec![Point::new(2, 6), Point::new(4, 4)]
        );
    }

    #[test]
    fn malformed_ownership_is_ignored_without_failing() {
        let response = json!({
            "id": "0",
            "turnNumber": 0,
            "rootInfo": { "winrate": 0.5, "scoreLead": 0.0 },
            "ownership": [1.0, 2.0],
            "moveInfos": []
        })
        .to_string();
        let h = harness(vec![vec![ok(&response)]]);
        let mut engine = engine(h);
        let analysis = engine
            .analyze(&state(&[]), Budget::default())
            .expect("analysis still succeeds");
        assert!(analysis.ownership.is_empty());
    }

    #[test]
    fn late_response_with_other_id_is_dropped() {
        let h = harness(vec![vec![ok(&response(99, 0.1)), ok(&response(0, 0.7))]]);
        let mut engine = engine(h);
        let analysis = engine
            .analyze(&state(&[]), Budget::default())
            .expect("analysis");
        assert!((analysis.winrate - 0.7).abs() < f32::EPSILON);
    }

    #[test]
    fn engine_error_field_is_protocol_error() {
        let h = harness(vec![vec![ok(r#"{"id":"0","error":"bad rules"}"#)]]);
        let mut engine = engine(h);
        let err = engine
            .analyze(&state(&[]), Budget::default())
            .expect_err("error response");
        assert!(matches!(err, EngineError::Protocol(_)), "{err:?}");
    }

    #[test]
    fn missing_root_info_is_protocol_error() {
        let h = harness(vec![vec![ok(r#"{"id":"0","moveInfos":[]}"#)]]);
        let mut engine = engine(h);
        let err = engine
            .analyze(&state(&[]), Budget::default())
            .expect_err("missing root");
        assert!(matches!(err, EngineError::Protocol(_)), "{err:?}");
    }

    #[test]
    fn timeout_restarts_once_and_retries_same_id() {
        let h = harness(vec![
            vec![Err(EngineError::Timeout)],
            vec![ok(&response(0, 0.55))],
        ]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h);
        let analysis = engine
            .analyze(&state(&[]), Budget::default())
            .expect("retry succeeds");
        assert!((analysis.winrate - 0.55).abs() < f32::EPSILON);
        let sent = log.lock().expect("log");
        assert_eq!(sent.len(), 2);
        assert_eq!(
            serde_json::from_str::<Value>(&sent[1]).expect("json")["id"],
            "0"
        );
    }

    #[test]
    fn repeated_crash_returns_error() {
        let h = harness(vec![
            vec![Err(EngineError::Crash)],
            vec![Err(EngineError::Crash)],
        ]);
        let mut engine = engine(h);
        assert_eq!(
            engine.analyze(&state(&[]), Budget::default()),
            Err(EngineError::Crash)
        );
    }

    fn turn_response(id: u64, turn: u32, winrate: f64) -> String {
        json!({
            "id": id.to_string(),
            "turnNumber": turn,
            "rootInfo": { "winrate": winrate, "scoreLead": 0.0 },
            "moveInfos": []
        })
        .to_string()
    }

    #[test]
    fn batch_sends_one_request_with_all_turns_and_longest_history() {
        let h = harness(vec![vec![
            ok(&turn_response(0, 4, 0.8)),
            ok(&turn_response(0, 0, 0.4)),
            ok(&turn_response(0, 2, 0.6)),
        ]]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h);
        let moves = [
            Move::Play(Point::new(3, 15)),
            Move::Play(Point::new(15, 3)),
            Move::Play(Point::new(3, 3)),
            Move::Play(Point::new(15, 15)),
        ];
        let states = [state(&[]), state(&moves[..2]), state(&moves)];
        let results = engine.analyze_batch(&states, Budget::default());
        assert_eq!(results.len(), 3);
        assert!((results[0].as_ref().expect("turn 0").winrate - 0.4).abs() < f32::EPSILON);
        assert!((results[1].as_ref().expect("turn 2").winrate - 0.6).abs() < f32::EPSILON);
        assert!((results[2].as_ref().expect("turn 4").winrate - 0.8).abs() < f32::EPSILON);

        let sent = log.lock().expect("log");
        assert_eq!(sent.len(), 1, "batch must use a single request");
        let request: Value = serde_json::from_str(&sent[0]).expect("json request");
        assert_eq!(request["analyzeTurns"], json!([0, 2, 4]));
        assert_eq!(
            request["moves"],
            json!([["B", "D4"], ["W", "Q16"], ["B", "D16"], ["W", "Q4"]])
        );
    }

    #[test]
    fn batch_ignores_unknown_turns_and_ids() {
        let h = harness(vec![vec![
            ok(&turn_response(99, 2, 0.1)),
            ok(&turn_response(0, 7, 0.2)),
            ok(&turn_response(0, 2, 0.7)),
        ]]);
        let mut engine = engine(h);
        let moves = [Move::Play(Point::new(3, 15)), Move::Play(Point::new(15, 3))];
        let results = engine.analyze_batch(&[state(&moves)], Budget::default());
        assert!((results[0].as_ref().expect("turn 2").winrate - 0.7).abs() < f32::EPSILON);
    }

    #[test]
    fn batch_partial_timeout_keeps_received_results() {
        let h = harness(vec![vec![
            ok(&turn_response(0, 0, 0.6)),
            Err(EngineError::Timeout),
        ]]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h);
        let moves = [Move::Play(Point::new(3, 15)), Move::Play(Point::new(15, 3))];
        let results = engine.analyze_batch(&[state(&[]), state(&moves)], Budget::default());
        assert!((results[0].as_ref().expect("turn 0").winrate - 0.6).abs() < f32::EPSILON);
        assert_eq!(results[1], Err(EngineError::Timeout));
        assert_eq!(
            log.lock().expect("log").len(),
            1,
            "partial failure must not retry"
        );
    }

    #[test]
    fn batch_retries_once_after_total_timeout() {
        let h = harness(vec![
            vec![Err(EngineError::Timeout)],
            vec![ok(&turn_response(0, 0, 0.4)), ok(&turn_response(0, 2, 0.5))],
        ]);
        let log = Arc::clone(&h.log);
        let mut engine = engine(h);
        let moves = [Move::Play(Point::new(3, 15)), Move::Play(Point::new(15, 3))];
        let results = engine.analyze_batch(&[state(&[]), state(&moves)], Budget::default());
        assert!((results[0].as_ref().expect("turn 0").winrate - 0.4).abs() < f32::EPSILON);
        assert!((results[1].as_ref().expect("turn 2").winrate - 0.5).abs() < f32::EPSILON);
        let sent = log.lock().expect("log");
        assert_eq!(sent.len(), 2);
        for line in sent.iter() {
            let request: Value = serde_json::from_str(line).expect("json");
            assert_eq!(request["id"], "0", "retry must reuse the id");
        }
    }

    #[test]
    fn genmove_is_not_supported_by_analysis_engine() {
        let h = harness(vec![Vec::new()]);
        let mut engine = engine(h);
        assert_eq!(
            engine.genmove(&state(&[]), Budget::default()),
            Err(EngineError::Unavailable)
        );
    }
}
