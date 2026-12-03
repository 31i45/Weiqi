//! 可选的自建 HTTP 引擎适配器：把用户自己的 KataGo 包装成简单 JSON 服务。
//!
//! 内置客户端只支持 **明文 HTTP/1.1 且限制 localhost**，因此棋谱不会离开本机；
//! 需要远程访问时请在本机运行 TLS 反向代理。HTTPS 不会被静默降级为明文。
//!
//! 启用方式（默认关闭）：
//!
//! - `WEIQI_ENGINE_HTTP_URL=http://127.0.0.1:8080`
//! - `WEIQI_ENGINE_HTTP_TOKEN=<可选令牌>`（只写入 `Authorization` 头，不打印）
//! - `WEIQI_ENGINE_HTTP_TIMEOUT_MS=<可选超时，默认 20000>`
//!
//! 协议：
//!
//! ```text
//! POST /v1/genmove  {board_size, komi, rules, moves, budget_ms} -> {move}
//! POST /v1/analyze  {board_size, komi, rules, moves, budget_ms, max_visits}
//!                  -> {winrate, score_lead, candidates[, ownership]}
//! ```
//!
//! 请求中的 `moves` 使用 `D4` / `Q16` 形式（列字母跳过 `I`，行号从下往上）；
//! 响应中的 `move` 同时接受该形式、SGF 坐标（`dp`）、`pass` 与 `resign`。
//! 服务端必须返回 `Content-Length`（不支持 chunked），响应体上限 1 MiB。
//!
//! 失败、超时或格式错误由调用方回退本地引擎或纯 Rust。

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use weiqi_core::{GameState, Move, Point, Ruleset};
use weiqi_engine::{Analysis, Budget, Candidate, Engine, EngineError};

/// 设置引擎 URL 的环境变量。
pub const URL_ENV: &str = "WEIQI_ENGINE_HTTP_URL";
/// 设置可选令牌的环境变量；令牌不会出现在日志或错误信息中。
pub const TOKEN_ENV: &str = "WEIQI_ENGINE_HTTP_TOKEN";
/// 设置请求超时（毫秒）的环境变量。
pub const TIMEOUT_ENV: &str = "WEIQI_ENGINE_HTTP_TIMEOUT_MS";

/// 默认请求超时。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);
/// 超时下限，避免零超时导致所有请求立即失败。
pub const MIN_TIMEOUT: Duration = Duration::from_millis(50);
/// 超时上限。
pub const MAX_TIMEOUT: Duration = Duration::from_secs(120);
/// 预算之外的宽容时间。
pub const REQUEST_GRACE: Duration = Duration::from_secs(2);
/// 响应体大小上限（1 MiB）。
pub const MAX_RESPONSE_BYTES: u64 = 1 << 20;
/// 请求体大小上限（1 MiB）。
pub const MAX_REQUEST_BYTES: usize = 1 << 20;
/// HTTP 头大小上限。
const MAX_HEADER_BYTES: usize = 8 * 1024;

/// HTTP 引擎连接配置。
///
/// `Debug` 会隐藏令牌，避免误把令牌写进日志。
#[derive(Clone, PartialEq, Eq)]
pub struct HttpConfig {
    base_url: String,
    token: Option<String>,
    timeout: Duration,
}

impl fmt::Debug for HttpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpConfig")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl HttpConfig {
    /// 从环境变量读取配置；未设置 URL 时返回 `None`。
    ///
    /// 返回值中的 `Err` 表示 URL 非法或指向非 localhost，调用方应忽略并回退。
    #[must_use]
    pub fn from_env() -> Option<Result<Self, String>> {
        let url = std::env::var(URL_ENV).ok()?;
        if url.trim().is_empty() {
            return None;
        }
        let token = std::env::var(TOKEN_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty());
        let timeout = std::env::var(TIMEOUT_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .map(|millis| Duration::from_millis(u64::from(millis)));
        Some(Self::new(url, token, timeout.unwrap_or(DEFAULT_TIMEOUT)))
    }

    /// 校验并构造配置。
    ///
    /// # Errors
    ///
    /// URL 不是 `http://localhost` 系地址、包含用户信息/查询串，或令牌含换行
    /// （HTTP 头注入）时返回可读原因。
    pub fn new(
        base_url: impl Into<String>,
        token: Option<String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let base_url = base_url.into();
        let base_url = base_url.trim().to_owned();
        if base_url.is_empty() {
            return Err(String::from("HTTP engine URL must not be empty"));
        }
        parse_endpoint(&base_url)?;
        let token = token.map(|token| token.trim().to_owned());
        if let Some(token) = &token {
            if token.contains('\r') || token.contains('\n') {
                return Err(String::from(
                    "HTTP engine token must not contain CR/LF characters",
                ));
            }
        }
        let token = token.filter(|token| !token.is_empty());
        Ok(Self {
            base_url,
            token,
            timeout: timeout.clamp(MIN_TIMEOUT, MAX_TIMEOUT),
        })
    }

    /// 引擎基础 URL。
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// 是否配置了令牌（不返回令牌本身）。
    #[must_use]
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }
}

/// 已解析的 localhost 端点。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    connect_host: String,
    host_header: String,
    port: u16,
    prefix: String,
}

impl Endpoint {
    fn path(&self, path: &str) -> String {
        format!("{}{path}", self.prefix)
    }
}

fn parse_endpoint(url: &str) -> Result<Endpoint, String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        if url.starts_with("https://") {
            String::from(
                "HTTPS is not supported by the built-in localhost-only HTTP client; \
                 use http://127.0.0.1:<port> or a local TLS proxy",
            )
        } else {
            format!("unsupported HTTP engine URL '{url}': expected http://127.0.0.1:<port>")
        }
    })?;
    if rest.is_empty() {
        return Err(String::from("HTTP engine URL has no host"));
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err(String::from(
            "HTTP engine URL must not contain userinfo (user:password@host)",
        ));
    }
    if path.contains('?') || path.contains('#') {
        return Err(String::from(
            "HTTP engine URL must not contain a query string or fragment",
        ));
    }
    let (host, port) = split_authority(authority)?;
    let lowered = host.to_ascii_lowercase();
    if !matches!(lowered.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return Err(format!(
            "refusing non-localhost engine host '{host}': the built-in HTTP client is localhost-only"
        ));
    }
    let prefix = path.trim_end_matches('/').to_owned();
    let host_header = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Ok(Endpoint {
        connect_host: host,
        host_header,
        port,
        prefix,
    })
}

fn split_authority(authority: &str) -> Result<(String, u16), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(String::from("invalid IPv6 host in HTTP engine URL"));
        };
        let host = &rest[..end];
        let remainder = &rest[end + 1..];
        let port = if remainder.is_empty() {
            80
        } else {
            let port = remainder
                .strip_prefix(':')
                .ok_or_else(|| String::from("invalid HTTP engine URL authority"))?;
            parse_port(port)?
        };
        return Ok((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Ok((host.to_owned(), parse_port(port)?)),
        None => Ok((authority.to_owned(), 80)),
    }
}

fn parse_port(port: &str) -> Result<u16, String> {
    let parsed = port
        .parse::<u16>()
        .map_err(|_| format!("invalid port '{port}' in HTTP engine URL"))?;
    if parsed == 0 {
        return Err(String::from("HTTP engine port must be 1..=65535"));
    }
    Ok(parsed)
}

/// 自建 HTTP 引擎客户端，实现 [`Engine`]。
#[derive(Clone)]
pub struct HttpEngine {
    endpoint: Endpoint,
    token: Option<String>,
    timeout: Duration,
}

impl fmt::Debug for HttpEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpEngine")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl HttpEngine {
    /// 按配置构造客户端。
    ///
    /// # Errors
    ///
    /// URL 非法或不是 localhost 时返回可读原因。
    pub fn new(config: HttpConfig) -> Result<Self, String> {
        let endpoint = parse_endpoint(&config.base_url)?;
        Ok(Self {
            endpoint,
            token: config.token,
            timeout: config.timeout,
        })
    }

    /// 从环境变量构造；未设置 URL 时返回 `None`。
    #[must_use]
    pub fn from_env() -> Option<Result<Self, String>> {
        Some(HttpConfig::from_env()?.and_then(Self::new))
    }

    fn request_timeout(&self, budget_ms: u32) -> Duration {
        if budget_ms == 0 {
            return self.timeout;
        }
        let budget = Duration::from_millis(u64::from(budget_ms)).saturating_add(REQUEST_GRACE);
        self.timeout.min(budget).max(MIN_TIMEOUT)
    }

    fn post_json<T, R>(&self, path: &str, body: &T, budget_ms: u32) -> Result<R, EngineError>
    where
        T: Serialize,
        R: DeserializeOwned,
    {
        let payload = serde_json::to_vec(body)
            .map_err(|err| EngineError::Protocol(format!("cannot encode request: {err}")))?;
        if payload.len() > MAX_REQUEST_BYTES {
            return Err(EngineError::Protocol(format!(
                "request body exceeds {MAX_REQUEST_BYTES} bytes"
            )));
        }
        let timeout = self.request_timeout(budget_ms);
        let mut stream = connect(&self.endpoint, timeout)?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(io_to_engine_error)?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(io_to_engine_error)?;

        let mut request = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.endpoint.path(path),
            self.endpoint.host_header,
            payload.len()
        );
        if let Some(token) = &self.token {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .map_err(io_to_engine_error)?;
        stream.write_all(&payload).map_err(io_to_engine_error)?;
        stream.flush().map_err(io_to_engine_error)?;

        let mut reader = BufReader::new(stream);
        let header = read_header(&mut reader)?;
        let status = parse_status(&header)?;
        if status != 200 {
            return Err(EngineError::Protocol(format!(
                "HTTP engine returned status {status} for {path}"
            )));
        }
        let body = read_body(&mut reader, &header)?;
        serde_json::from_slice(&body).map_err(|err| {
            EngineError::Protocol(format!("invalid JSON from HTTP engine for {path}: {err}"))
        })
    }
}

fn connect(endpoint: &Endpoint, timeout: Duration) -> Result<TcpStream, EngineError> {
    let addresses = (endpoint.connect_host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(io_to_engine_error)?;
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.map_or(EngineError::Unavailable, io_to_engine_error))
}

fn io_to_engine_error(err: io::Error) -> EngineError {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => EngineError::Timeout,
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::NotConnected
        | io::ErrorKind::AddrNotAvailable => EngineError::Unavailable,
        _ => EngineError::Protocol(format!("HTTP transport error: {err}")),
    }
}

fn read_header(reader: &mut impl BufRead) -> Result<Vec<u8>, EngineError> {
    let mut header = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).map_err(|err| {
            if err.kind() == io::ErrorKind::UnexpectedEof {
                EngineError::Protocol(String::from(
                    "HTTP engine closed the connection before a response header",
                ))
            } else {
                io_to_engine_error(err)
            }
        })?;
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") {
            return Ok(header);
        }
        if header.len() > MAX_HEADER_BYTES {
            return Err(EngineError::Protocol(format!(
                "HTTP response header exceeds {MAX_HEADER_BYTES} bytes"
            )));
        }
    }
}

fn parse_status(header: &[u8]) -> Result<u16, EngineError> {
    let text = std::str::from_utf8(header)
        .map_err(|_| EngineError::Protocol(String::from("HTTP response header is not UTF-8")))?;
    let line = text
        .lines()
        .next()
        .ok_or_else(|| EngineError::Protocol(String::from("empty HTTP response")))?;
    let mut parts = line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| EngineError::Protocol(String::from("missing HTTP status line")))?;
    if !version.starts_with("HTTP/1.") {
        return Err(EngineError::Protocol(format!(
            "unsupported HTTP version '{version}'"
        )));
    }
    parts
        .next()
        .ok_or_else(|| EngineError::Protocol(String::from("missing HTTP status code")))?
        .parse::<u16>()
        .map_err(|_| EngineError::Protocol(String::from("invalid HTTP status code")))
}

fn read_body(reader: &mut impl BufRead, header: &[u8]) -> Result<Vec<u8>, EngineError> {
    let text = String::from_utf8_lossy(header);
    let mut content_length = None;
    for line in text.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if let Ok(length) = value.parse::<u64>() {
                if length > MAX_RESPONSE_BYTES {
                    return Err(EngineError::Protocol(format!(
                        "HTTP response exceeds {MAX_RESPONSE_BYTES} bytes"
                    )));
                }
                content_length = Some(length);
            }
        }
        if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            return Err(EngineError::Protocol(String::from(
                "chunked HTTP responses are not supported; send Content-Length",
            )));
        }
    }
    if let Some(length) = content_length {
        let length = usize::try_from(length).map_err(|_| {
            EngineError::Protocol(String::from("HTTP response Content-Length is too large"))
        })?;
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).map_err(io_to_engine_error)?;
        return Ok(body);
    }
    let mut body = Vec::new();
    reader
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(io_to_engine_error)?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(EngineError::Protocol(format!(
            "HTTP response exceeds {MAX_RESPONSE_BYTES} bytes"
        )));
    }
    Ok(body)
}

#[derive(Debug, Serialize)]
struct GenmoveRequest<'a> {
    board_size: u8,
    komi: f32,
    rules: &'a str,
    moves: Vec<String>,
    budget_ms: u32,
}

#[derive(Debug, Deserialize)]
struct GenmoveResponse {
    #[serde(rename = "move")]
    mv: String,
}

#[derive(Debug, Serialize)]
struct AnalyzeRequest<'a> {
    board_size: u8,
    komi: f32,
    rules: &'a str,
    moves: Vec<String>,
    budget_ms: u32,
    max_visits: u32,
}

#[derive(Debug, Deserialize)]
struct AnalyzeResponse {
    winrate: f32,
    score_lead: f32,
    #[serde(default)]
    candidates: Vec<CandidateResponse>,
}

#[derive(Debug, Deserialize)]
struct CandidateResponse {
    #[serde(rename = "move")]
    mv: String,
    #[serde(default)]
    visits: u32,
    #[serde(default)]
    winrate: f32,
    #[serde(default)]
    score_lead: f32,
}

impl Engine for HttpEngine {
    fn genmove(&mut self, state: &GameState, budget: Budget) -> Result<Move, EngineError> {
        if state.result().is_some() {
            return Err(EngineError::Unavailable);
        }
        let request = GenmoveRequest {
            board_size: state.config().size,
            komi: state.config().komi,
            rules: rules_name(state.config().ruleset),
            moves: request_moves(state),
            budget_ms: budget.time_ms,
        };
        let response: GenmoveResponse = self.post_json("/v1/genmove", &request, budget.time_ms)?;
        parse_move(&response.mv, state.config().size).ok_or_else(|| {
            EngineError::Protocol(format!(
                "HTTP engine returned invalid move '{}'",
                response.mv
            ))
        })
    }

    fn analyze(&mut self, state: &GameState, budget: Budget) -> Result<Analysis, EngineError> {
        if state.result().is_some() {
            return Err(EngineError::Unavailable);
        }
        let request = AnalyzeRequest {
            board_size: state.config().size,
            komi: state.config().komi,
            rules: rules_name(state.config().ruleset),
            moves: request_moves(state),
            budget_ms: budget.time_ms,
            max_visits: budget.visits,
        };
        let response: AnalyzeResponse = self.post_json("/v1/analyze", &request, budget.time_ms)?;
        let mut candidates = Vec::new();
        for item in response.candidates {
            if let Some(Move::Play(point)) = parse_move(&item.mv, state.config().size) {
                candidates.push(Candidate {
                    point,
                    visits: item.visits,
                    winrate: item.winrate,
                    score_lead: item.score_lead,
                    pv: Vec::new(),
                });
            }
        }
        Ok(Analysis {
            winrate: response.winrate,
            score_lead: response.score_lead,
            candidates,
            ownership: Vec::new(),
        })
    }
}

const fn rules_name(ruleset: Ruleset) -> &'static str {
    match ruleset {
        Ruleset::Chinese => "chinese",
        Ruleset::Japanese => "japanese",
    }
}

fn request_moves(state: &GameState) -> Vec<String> {
    let size = state.config().size;
    state
        .history()
        .iter()
        .map(|mv| move_to_coord(mv, size))
        .collect()
}

fn move_to_coord(mv: &Move, size: u8) -> String {
    match mv {
        Move::Play(point) => {
            let column = go_column_name(point.x);
            let row = size.saturating_sub(point.y);
            format!("{column}{row}")
        }
        Move::Pass => String::from("pass"),
        Move::Resign => String::from("resign"),
    }
}

/// 人类可读列名：`A`–`H`、`J`–`Z`（跳过 `I`）。
fn go_column_name(column: u8) -> char {
    const LETTERS: &[u8] = b"ABCDEFGHJKLMNOPQRSTUVWXYZ";
    match LETTERS.get(column as usize) {
        Some(letter) => *letter as char,
        None => sgf_char(column).to_ascii_uppercase(),
    }
}

/// SGF 坐标字符：`a`–`z` 表示 0–25，`A`–`Z` 表示 26–51。
const fn sgf_char(value: u8) -> char {
    if value < 26 {
        (b'a' + value) as char
    } else {
        (b'A' + value - 26) as char
    }
}

fn parse_move(raw: &str, size: u8) -> Option<Move> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("pass") || raw.eq_ignore_ascii_case("tt") {
        return Some(Move::Pass);
    }
    if raw.eq_ignore_ascii_case("resign") {
        return Some(Move::Resign);
    }
    parse_sgf_point(raw, size).or_else(|| parse_go_point(raw, size))
}

/// SGF 坐标：恰好两个字母，`a`–`z` 表示 0–25，`A`–`Z` 表示 26–51。
fn parse_sgf_point(raw: &str, size: u8) -> Option<Move> {
    let mut chars = raw.chars();
    let x = coord_value(chars.next()?)?;
    let y = coord_value(chars.next()?)?;
    if chars.next().is_some() || x >= size || y >= size {
        return None;
    }
    Some(Move::Play(Point::new(x, y)))
}

/// 人类可读坐标：列字母（跳过 `I`）+ 从下往上的行号，例如 `D4`、`Q16`。
fn parse_go_point(raw: &str, size: u8) -> Option<Move> {
    let split = raw.find(|ch: char| ch.is_ascii_digit())?;
    let (letters, row) = raw.split_at(split);
    if letters.is_empty() || row.is_empty() {
        return None;
    }
    let column = go_column(letters)?;
    let row = row.parse::<u8>().ok()?;
    if row == 0 || row > size || column >= size {
        return None;
    }
    Some(Move::Play(Point::new(column, size - row)))
}

fn go_column(letters: &str) -> Option<u8> {
    let mut chars = letters.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    if chars.next().is_some() || !letter.is_ascii_uppercase() || letter == 'I' {
        return None;
    }
    let base = letter as u8 - b'A';
    Some(if base > 8 { base - 1 } else { base })
}

fn coord_value(value: char) -> Option<u8> {
    match value {
        'a'..='z' => Some(value as u8 - b'a'),
        'A'..='Z' => Some(value as u8 - b'A' + 26),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread::{self, JoinHandle};

    use weiqi_core::GameConfig;

    use super::*;

    fn state(size: u8) -> GameState {
        GameState::new(GameConfig::with_komi(size, 7.5).expect("config"))
    }

    fn engine_for(url: &str, timeout: Duration) -> HttpEngine {
        HttpEngine::new(
            HttpConfig::new(url, Some(String::from("secret-token")), timeout)
                .expect("valid localhost config"),
        )
        .expect("engine")
    }

    struct MockServer {
        url: String,
        received: Receiver<String>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockServer {
        fn start(status: &'static str, body: &'static str, delay: Duration) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
            let address = listener.local_addr().expect("mock address");
            let (sender, received) = mpsc::channel();
            let handle = thread::spawn(move || {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let request = read_request(&mut stream).unwrap_or_default();
                let _ = sender.send(request);
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            });
            Self {
                url: format!("http://{address}"),
                received,
                handle: Some(handle),
            }
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_request(stream: &mut TcpStream) -> io::Result<String> {
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = stream.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            if let Some(position) = data.windows(4).position(|window| window == b"\r\n\r\n") {
                let header_end = position + 4;
                let header = String::from_utf8_lossy(&data[..position]).to_string();
                let length = header
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while data.len() < header_end + length {
                    let read = stream.read(&mut buffer)?;
                    if read == 0 {
                        break;
                    }
                    data.extend_from_slice(&buffer[..read]);
                }
                break;
            }
        }
        Ok(String::from_utf8_lossy(&data).to_string())
    }

    #[test]
    fn genmove_posts_json_and_parses_move() {
        let server = MockServer::start("200 OK", "{\"move\":\"E5\"}", Duration::ZERO);
        let mut engine = engine_for(&server.url, Duration::from_secs(2));
        let budget = Budget {
            time_ms: 100,
            ..Budget::default()
        };
        let mv = engine.genmove(&state(9), budget).expect("genmove");
        assert_eq!(mv, Move::Play(Point::new(4, 4)));

        let request = server
            .received
            .recv_timeout(Duration::from_secs(2))
            .expect("captured request");
        assert!(
            request.starts_with("POST /v1/genmove HTTP/1.1"),
            "{request}"
        );
        assert!(
            request.contains("Authorization: Bearer secret-token"),
            "{request}"
        );
        assert!(
            request.contains("Content-Type: application/json"),
            "{request}"
        );
        assert!(request.contains("\"board_size\":9"), "{request}");
        assert!(request.contains("\"rules\":\"chinese\""), "{request}");
        assert!(request.contains("\"budget_ms\":100"), "{request}");
    }

    #[test]
    fn analyze_posts_visits_and_parses_candidates() {
        let server = MockServer::start(
            "200 OK",
            "{\"winrate\":0.52,\"score_lead\":1.3,\"candidates\":[\
             {\"move\":\"E5\",\"visits\":10,\"winrate\":0.5,\"score_lead\":0.1}],\
             \"ownership\":[0.0]}",
            Duration::ZERO,
        );
        let mut engine = engine_for(&server.url, Duration::from_secs(2));
        let budget = Budget {
            visits: 200,
            time_ms: 100,
            ..Budget::default()
        };
        let analysis = engine.analyze(&state(9), budget).expect("analyze");
        assert!((analysis.winrate - 0.52).abs() < f32::EPSILON);
        assert!((analysis.score_lead - 1.3).abs() < f32::EPSILON);
        assert_eq!(
            analysis.candidates,
            vec![Candidate {
                point: Point::new(4, 4),
                visits: 10,
                winrate: 0.5,
                score_lead: 0.1,
                pv: Vec::new(),
            }]
        );

        let request = server
            .received
            .recv_timeout(Duration::from_secs(2))
            .expect("captured request");
        assert!(
            request.starts_with("POST /v1/analyze HTTP/1.1"),
            "{request}"
        );
        assert!(request.contains("\"max_visits\":200"), "{request}");
    }

    #[test]
    fn timeout_is_reported_as_timeout() {
        let server = MockServer::start("200 OK", "{\"move\":\"E5\"}", Duration::from_millis(500));
        let mut engine = engine_for(&server.url, Duration::from_millis(100));
        let error = engine
            .genmove(&state(9), Budget::default())
            .expect_err("timeout");
        assert_eq!(error, EngineError::Timeout);
    }

    #[test]
    fn bad_json_is_reported_as_protocol_error() {
        let server = MockServer::start("200 OK", "not json", Duration::ZERO);
        let mut engine = engine_for(&server.url, Duration::from_secs(2));
        let error = engine
            .genmove(&state(9), Budget::default())
            .expect_err("bad json");
        assert!(matches!(error, EngineError::Protocol(_)), "{error:?}");
    }

    #[test]
    fn config_rejects_remote_and_https_hosts() {
        for url in [
            "https://127.0.0.1:8080",
            "http://example.com:8080",
            "http://192.168.1.10:8080",
            "http://user:pass@127.0.0.1:8080",
            "http://127.0.0.1:8080?x=1",
            "ftp://127.0.0.1:8080",
        ] {
            assert!(
                HttpConfig::new(url, None, DEFAULT_TIMEOUT).is_err(),
                "{url} should be rejected"
            );
        }
        for url in [
            "http://127.0.0.1:8080",
            "http://localhost:8080/api",
            "http://[::1]:8080",
        ] {
            assert!(
                HttpConfig::new(url, None, DEFAULT_TIMEOUT).is_ok(),
                "{url} should be accepted"
            );
        }
    }

    #[test]
    fn token_is_redacted_and_crlf_rejected() {
        let config = HttpConfig::new(
            "http://127.0.0.1:8080",
            Some(String::from("super-secret")),
            DEFAULT_TIMEOUT,
        )
        .expect("config");
        let debug = format!("{config:?}");
        assert!(!debug.contains("super-secret"), "{debug}");
        assert!(debug.contains("redacted"), "{debug}");
        assert!(config.has_token());
        let engine = HttpEngine::new(config).expect("engine");
        let engine_debug = format!("{engine:?}");
        assert!(!engine_debug.contains("super-secret"), "{engine_debug}");
        assert!(engine_debug.contains("redacted"), "{engine_debug}");

        assert!(
            HttpConfig::new(
                "http://127.0.0.1:8080",
                Some(String::from("bad\r\nHeader: x")),
                DEFAULT_TIMEOUT
            )
            .is_err()
        );
    }

    #[test]
    fn coordinates_roundtrip() {
        for (size, x, y) in [(9, 0, 0), (9, 4, 4), (19, 3, 15), (19, 15, 3), (19, 18, 0)] {
            let mv = Move::Play(Point::new(x, y));
            let encoded = move_to_coord(&mv, size);
            assert_eq!(parse_move(&encoded, size), Some(mv), "{encoded}");
        }
        assert_eq!(
            parse_move("dp", 19),
            Some(Move::Play(Point::new(3, 15))),
            "SGF 坐标"
        );
        assert_eq!(parse_move("pass", 9), Some(Move::Pass));
        assert_eq!(parse_move("tt", 9), Some(Move::Pass));
        assert_eq!(parse_move("resign", 9), Some(Move::Resign));
        assert_eq!(
            parse_move("D4", 19),
            Some(Move::Play(Point::new(3, 15))),
            "标准围棋坐标从下往上"
        );
        assert_eq!(
            parse_move("Q16", 19),
            Some(Move::Play(Point::new(15, 3))),
            "列字母跳过 I"
        );
        assert_eq!(parse_move("E5", 9), Some(Move::Play(Point::new(4, 4))));
        assert_eq!(parse_move("I5", 9), None, "I 不作为列字母");
        assert_eq!(parse_move("A0", 9), None);
        assert_eq!(parse_move("A20", 19), None);
        assert_eq!(parse_move("E5x", 9), None);
        assert_eq!(parse_move("", 9), None);
    }

    #[test]
    fn moves_history_is_encoded_for_requests() {
        let mut board = state(9);
        board.play(Move::Play(Point::new(2, 2))).expect("move");
        board.play(Move::Pass).expect("pass");
        assert_eq!(
            request_moves(&board),
            vec![String::from("C7"), String::from("pass")]
        );
    }
}
