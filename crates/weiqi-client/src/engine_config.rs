//! 本地引擎配置：`engines.json` 的读写、校验与运行期解析。
//!
//! 配置文件只记录用户显式导入的 GTP 引擎（argv、模型路径、档位默认强度）；
//! 不随包分发任何引擎。档位（[`BotProfile`]）声明强度需求，运行时通过
//! [`prepare_engine`] 解析到具体引擎；不可用时返回带原因的错误，由调用方
//! 降级到纯 Rust 档位。
//!
//! 写入采用同目录临时文件 + 重命名；损坏的 JSON 会先备份为 `.bak`，
//! 再以空配置继续，避免阻止启动。

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use weiqi_bot::{Backend, BotEngine, BotProfile, EngineAvailability, MovePolicy, Rank};
use weiqi_engine::{Budget, Engine};

/// 配置文件格式版本。
pub const STORE_VERSION: u32 = 1;
/// 配置文件名。
pub const ENGINES_FILE: &str = "engines.json";
/// 覆盖配置目录的环境变量。
pub const CONFIG_DIR_ENV: &str = "WEIQI_CONFIG_DIR";

const MAX_THREADS: u16 = 256;
const MAX_VISITS: u32 = 10_000_000;
const MAX_TIME_MS: u32 = 600_000;

#[cfg(feature = "external-engine")]
pub use weiqi_engine_remote::GtpOptions;

/// 未编译 `external-engine` 时保留同名参数类型，使 [`options_for`] 在默认构建可用。
#[cfg(not(feature = "external-engine"))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GtpOptions {
    /// 按顺序发送的 `kata-set-param` 参数。
    pub params: Vec<(String, String)>,
}

/// 引擎后端预设；只影响配置展示与用户预期，不改变 argv。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineBackend {
    /// CPU 预设。
    #[default]
    Cpu,
    /// GPU 预设。
    Gpu,
}

impl fmt::Display for EngineBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        })
    }
}

/// 一条本地引擎记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineRecord {
    /// 唯一名称。
    pub name: String,
    /// 直接传给系统的 argv（不经过 shell）。
    pub command: Vec<String>,
    /// 模型文件路径；仅用于校验与展示，不自动追加到 argv。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<PathBuf>,
    /// 后端预设。
    #[serde(default)]
    pub backend: EngineBackend,
    /// 搜索线程数默认值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<u16>,
    /// 访问次数默认值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visits: Option<u32>,
    /// 单步时间上限（毫秒）默认值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u32>,
    /// `playoutDoublingAdvantage` 默认值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playout_doubling: Option<f32>,
    /// Human SL 档位（`rank_20k`…`rank_1k`、`rank_1d`…`rank_9d`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_sl_profile: Option<String>,
    /// 是否启用。
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl EngineRecord {
    /// 校验单条记录；名称唯一性由 [`EngineStore::validate`] 检查。
    ///
    /// # Errors
    ///
    /// 名称/argv 为空、模型不存在或数值越界时返回可读原因。
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err(String::from("engine name must not be empty"));
        }
        if self.command.is_empty() {
            return Err(format!("engine '{}': command must not be empty", self.name));
        }
        if self.command[0].trim().is_empty() {
            return Err(format!(
                "engine '{}': command program must not be empty",
                self.name
            ));
        }
        if let Some(model) = &self.model {
            if !model.exists() {
                return Err(format!(
                    "engine '{}': model {} does not exist",
                    self.name,
                    model.display()
                ));
            }
        }
        if let Some(threads) = self.threads {
            if !(1..=MAX_THREADS).contains(&threads) {
                return Err(format!(
                    "engine '{}': threads must be 1..={MAX_THREADS}",
                    self.name
                ));
            }
        }
        if let Some(visits) = self.visits {
            if !(1..=MAX_VISITS).contains(&visits) {
                return Err(format!(
                    "engine '{}': visits must be 1..={MAX_VISITS}",
                    self.name
                ));
            }
        }
        if let Some(time_ms) = self.time_ms {
            if !(1..=MAX_TIME_MS).contains(&time_ms) {
                return Err(format!(
                    "engine '{}': time-ms must be 1..={MAX_TIME_MS}",
                    self.name
                ));
            }
        }
        if let Some(profile) = &self.human_sl_profile {
            if !valid_human_sl_profile(profile) {
                return Err(format!(
                    "engine '{}': invalid human SL profile '{profile}' (expected rank_20k..rank_1k or rank_1d..rank_9d)",
                    self.name
                ));
            }
        }
        Ok(())
    }

    /// 是否可用于覆盖同名随包引擎：字段合法，且命令程序可解析。
    ///
    /// 与 [`Self::validate`] 不同，这里还会检查 `command[0]` 能否在
    /// 绝对路径、`WEIQI_ENGINE_PATH` 或 `PATH` 中解析到。失效的用户记录
    /// 不应继续遮住随包引擎。
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.validate().is_ok()
            && self
                .command
                .first()
                .is_some_and(|program| crate::engine_discovery::resolve_program(program).is_ok())
    }
}

/// `engines.json` 顶层结构。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineStore {
    /// 文件格式版本。
    #[serde(default = "default_version")]
    pub version: u32,
    /// 全部引擎记录。
    #[serde(default)]
    pub engines: Vec<EngineRecord>,
    /// 未知字段（可能来自更高版本），原样保留以避免跨版本丢数据。
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for EngineStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            engines: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// 读取结果：配置与可选的恢复警告。
#[derive(Debug, Clone, PartialEq)]
pub struct EngineLoad {
    /// 解析出的配置；缺失或损坏时为空配置。
    pub store: EngineStore,
    /// 需要向用户展示的警告（目录不可用、文件损坏等）。
    pub warning: Option<String>,
}

impl EngineStore {
    /// 默认配置文件路径：`$WEIQI_CONFIG_DIR/engines.json`，否则平台配置目录。
    ///
    /// # Errors
    ///
    /// 平台没有约定配置目录时返回可读错误。
    pub fn default_path() -> Result<PathBuf, String> {
        if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV) {
            if !dir.is_empty() {
                return Ok(engines_file(Path::new(&dir)));
            }
        }
        weiqi_identity::config_dir()
            .map(|dir| engines_file(&dir))
            .map_err(|err| err.to_string())
    }

    /// 从默认路径读取；缺失返回空配置。
    #[must_use]
    pub fn load() -> EngineLoad {
        match Self::default_path() {
            Ok(path) => Self::load_from(&path),
            Err(err) => EngineLoad {
                store: Self::default(),
                warning: Some(format!("cannot resolve engine config directory: {err}")),
            },
        }
    }

    /// 从指定路径读取；非法 JSON 备份为 `.bak` 后返回空配置。
    #[must_use]
    pub fn load_from(path: &Path) -> EngineLoad {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return EngineLoad {
                    store: Self::default(),
                    warning: None,
                };
            }
            Err(err) => {
                return EngineLoad {
                    store: Self::default(),
                    warning: Some(format!("failed to read {}: {err}", path.display())),
                };
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(store) => EngineLoad {
                store,
                warning: None,
            },
            Err(err) => {
                let backup = backup_path(path);
                let warning = match std::fs::rename(path, &backup) {
                    Ok(()) => format!(
                        "invalid engine config {}, backed up to {}: {err}",
                        path.display(),
                        backup.display()
                    ),
                    Err(rename_err) => format!(
                        "invalid engine config {}: {err}; failed to back up: {rename_err}",
                        path.display()
                    ),
                };
                EngineLoad {
                    store: Self::default(),
                    warning: Some(warning),
                }
            }
        }
    }

    /// 校验后写入默认路径。
    ///
    /// # Errors
    ///
    /// 配置非法或写入失败时返回可读错误。
    pub fn save(&self) -> Result<(), String> {
        let path = Self::default_path()?;
        self.save_to(&path)
    }

    /// 校验后用临时文件 + 重命名原子写入指定路径。
    ///
    /// # Errors
    ///
    /// 配置非法、目录不可创建或写入失败时返回可读错误。
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let data = serde_json::to_vec_pretty(self).map_err(|err| err.to_string())?;
        let dir = path
            .parent()
            .ok_or_else(|| format!("invalid engine config path '{}'", path.display()))?;
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("failed to create {}: {err}", dir.display()))?;
        let tmp = dir.join(format!(".{ENGINES_FILE}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, &data)
            .map_err(|err| format!("failed to write {}: {err}", tmp.display()))?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("failed to write {}: {err}", path.display()));
        }
        Ok(())
    }

    /// 校验整个配置：每条记录合法且名称唯一。
    ///
    /// # Errors
    ///
    /// 任一条记录非法或名称重复时返回可读原因。
    pub fn validate(&self) -> Result<(), String> {
        let mut names = HashSet::new();
        for (index, record) in self.engines.iter().enumerate() {
            record
                .validate()
                .map_err(|err| format!("engine #{}: {err}", index + 1))?;
            if !names.insert(record.name.trim().to_owned()) {
                return Err(format!("duplicate engine name '{}'", record.name));
            }
        }
        Ok(())
    }

    /// 按名称查找记录。
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&EngineRecord> {
        self.engines.iter().find(|record| record.name == name)
    }

    /// 第一条启用且通过校验、匹配 `kind` 的记录。
    #[must_use]
    pub fn enabled_record(&self, kind: &Backend) -> Option<&EngineRecord> {
        self.engines.iter().find(|record| {
            record.enabled && record.validate().is_ok() && matches_kind(record, kind)
        })
    }

    /// 当前可用后端；要求记录启用且通过校验。
    #[must_use]
    pub fn availability(&self) -> EngineAvailability {
        let usable = |human_sl: bool| {
            self.engines.iter().any(|record| {
                record.enabled
                    && record.validate().is_ok()
                    && record.human_sl_profile.is_some() == human_sl
            })
        };
        EngineAvailability {
            katago: usable(false),
            human_sl: usable(true),
        }
    }
}

/// 由记录构造用于测试/试走的档位；不够成档位目录的一部分。
#[must_use]
pub fn profile_for_record(record: &EngineRecord) -> BotProfile {
    let backend = match &record.human_sl_profile {
        Some(profile) => Backend::HumanSl {
            profile: profile.clone(),
            visits: record.visits,
            time_ms: record.time_ms,
        },
        None => Backend::KataGo {
            visits: record.visits,
            time_ms: record.time_ms,
            playout_doubling: record.playout_doubling,
        },
    };
    BotProfile {
        id: record.name.clone(),
        name: record.name.clone(),
        name_en: record.name.clone(),
        rank: Rank::Max,
        backend,
        policy: MovePolicy {
            blunder_rate: 0.0,
            temperature: 0.0,
            candidate_pool: 1,
        },
        budget: Budget {
            visits: record.visits.unwrap_or(0),
            time_ms: record.time_ms.unwrap_or(2_000),
            threads: record.threads.unwrap_or(1),
        },
    }
}

/// 把档位强度需求与记录默认值映射为 GTP 参数。
///
/// 参数顺序固定为 `maxVisits`、`maxTime`、`numSearchThreads`、
/// `playoutDoublingAdvantage`、`humanSLProfile`；未设置的参数不下发。
#[must_use]
pub fn options_for(record: &EngineRecord, profile: &BotProfile) -> GtpOptions {
    let (visits, time_ms, playout, human) = match &profile.backend {
        Backend::Heuristic { .. } => (None, None, None, None),
        Backend::KataGo {
            visits,
            time_ms,
            playout_doubling,
        } => (*visits, *time_ms, *playout_doubling, None),
        Backend::HumanSl {
            profile,
            visits,
            time_ms,
        } => (*visits, *time_ms, None, Some(profile.as_str())),
    };

    let visits = visits.or(record.visits);
    let time_ms = time_ms.or(record.time_ms);
    let playout = playout.or(record.playout_doubling);
    let human = human.or(record.human_sl_profile.as_deref());

    let mut params = Vec::new();
    if let Some(visits) = visits {
        params.push((String::from("maxVisits"), visits.to_string()));
    }
    if let Some(time_ms) = time_ms {
        params.push((String::from("maxTime"), seconds(time_ms)));
    }
    if let Some(threads) = record.threads {
        params.push((String::from("numSearchThreads"), threads.to_string()));
    }
    if let Some(playout) = playout {
        params.push((
            String::from("playoutDoublingAdvantage"),
            playout.to_string(),
        ));
    }
    if let Some(human) = human {
        params.push((String::from("humanSLProfile"), human.to_owned()));
    }
    GtpOptions { params }
}

/// 按档位准备引擎：纯 Rust 始终可用，外部后端解析到已启用记录。
///
/// # Errors
///
/// 外部后端没有可用记录，或编译时未启用 `external-engine`、进程启动失败时，
/// 返回带原因的可读错误；调用方应降级到纯 Rust 档位。
pub fn prepare_engine(
    profile: &BotProfile,
    store: &EngineStore,
    size: u8,
    komi: f32,
    seed: u64,
) -> Result<Box<dyn Engine + Send>, String> {
    if !profile.requires_engine() {
        return Ok(Box::new(BotEngine::new(profile.clone(), seed)));
    }
    if let Some(engine) = http_provider() {
        return Ok(engine);
    }
    let record = store
        .enabled_record(&profile.backend)
        .ok_or_else(|| missing_engine_reason(profile, store))?;
    spawn_record(record, profile, size, komi)
}

/// 按 `WEIQI_ENGINE_HTTP_URL` 构造可选的自建 HTTP 引擎。
///
/// 未设置、配置非法或未编译 `http-engine` 时返回 `None`，继续使用本地记录；
/// 配置非法只打印一次警告（不含令牌），不会中断对局。
#[cfg(all(feature = "http-engine", not(test)))]
fn http_provider() -> Option<Box<dyn Engine + Send>> {
    let config = match weiqi_engine_http::HttpConfig::from_env()? {
        Ok(config) => config,
        Err(err) => {
            eprintln!("warning: ignoring {}: {err}", weiqi_engine_http::URL_ENV);
            return None;
        }
    };
    match weiqi_engine_http::HttpEngine::new(config) {
        Ok(engine) => Some(Box::new(engine)),
        Err(err) => {
            eprintln!("warning: ignoring {}: {err}", weiqi_engine_http::URL_ENV);
            None
        }
    }
}

// 单元测试不读取 `WEIQI_ENGINE_HTTP_URL`，避免环境变量影响确定性断言；
// HTTP 适配器本身在 `weiqi-engine-http` 中有完整测试。
#[cfg(any(not(feature = "http-engine"), test))]
const fn http_provider() -> Option<Box<dyn Engine + Send>> {
    None
}

/// 按档位准备分析引擎：复用同后端已启用记录的 argv，把 `gtp` 子命令换成 `analysis`。
///
/// # Errors
///
/// 没有可用记录、argv 中没有精确的 `gtp` 参数、未编译 `external-engine`
/// 或进程启动失败时返回可读错误；调用方应回退到纯 Rust 提示。
pub fn prepare_analysis_engine(
    profile: &BotProfile,
    store: &EngineStore,
    size: u8,
    komi: f32,
) -> Result<Box<dyn Engine + Send>, String> {
    if let Some(engine) = http_provider() {
        return Ok(engine);
    }
    let record = store
        .enabled_record(&profile.backend)
        .ok_or_else(|| missing_engine_reason(profile, store))?;
    let command = analysis_command(&record.command)
        .map_err(|err| format!("engine '{}': {err}", record.name))?;
    let command = suppress_file_logs(&command);
    #[cfg(feature = "external-engine")]
    {
        weiqi_engine_remote::KataGoAnalysis::spawn(&command, size, komi)
            .map(|engine| Box::new(engine) as Box<dyn Engine + Send>)
            .map_err(|err| format!("failed to start analysis engine '{}': {err}", record.name))
    }
    #[cfg(not(feature = "external-engine"))]
    {
        let _ = (command, size, komi);
        Err(String::from(
            "external-engine feature is not compiled in; rebuild with `cargo build --features external-engine`",
        ))
    }
}

/// 把 GTP argv 中的 `gtp` 子命令替换为 `analysis`；必须存在精确匹配的参数。
fn analysis_command(command: &[String]) -> Result<Vec<String>, String> {
    let mut converted = command.to_vec();
    let Some(index) = converted.iter().position(|arg| arg == "gtp") else {
        return Err(String::from(
            "command has no 'gtp' subcommand to convert to 'analysis'",
        ));
    };
    converted[index] = String::from("analysis");
    // GTP 配置通常没有 analysis 模式必需的 `numAnalysisThreads`；缺省会导致
    // KataGo 直接退出（stderr: Could not find key 'numAnalysisThreads'）。
    // 只补这一个键，保留用户自己的线程/搜索配置。
    if !converted
        .iter()
        .any(|arg| arg.contains("numAnalysisThreads="))
    {
        converted.push(String::from("-override-config"));
        converted.push(String::from("numAnalysisThreads=1"));
    }
    Ok(converted)
}

/// 关闭 KataGo 的文件日志：追加 `-override-config logDir=`。
///
/// 随包 `default.cfg` 的 `logDir = .` 会让每个引擎进程在启动目录写一个
/// `*.log`，正常对局一天就能堆积上百个文件；空 `logDir` 实测（KataGo
/// v1.15.3）既接受参数也不创建文件，同时避免安装目录只读时启动失败。
/// 用户若自己传了 `logDir=` 则原样保留，便于诊断。
fn suppress_file_logs(command: &[String]) -> Vec<String> {
    if command.iter().any(|arg| arg.contains("logDir=")) {
        return command.to_vec();
    }
    let mut command = command.to_vec();
    command.push(String::from("-override-config"));
    command.push(String::from("logDir="));
    command
}

/// 用一条记录启动 GTP 引擎并下发强度参数（`engine test` 也走这里）。
///
/// # Errors
///
/// 未编译 `external-engine`、进程启动或握手失败时返回可读错误。
pub fn spawn_record(
    record: &EngineRecord,
    profile: &BotProfile,
    size: u8,
    komi: f32,
) -> Result<Box<dyn Engine + Send>, String> {
    #[cfg(feature = "external-engine")]
    {
        let options = options_for(record, profile);
        let command = suppress_file_logs(&record.command);
        weiqi_engine_remote::GtpEngine::spawn_with_options(&command, size, komi, options)
            .map(|engine| Box::new(engine) as Box<dyn Engine + Send>)
            .map_err(|err| format!("failed to start engine '{}': {err}", record.name))
    }
    #[cfg(not(feature = "external-engine"))]
    {
        let _ = (record, profile, size, komi);
        Err(String::from(
            "external-engine feature is not compiled in; rebuild with `cargo build --features external-engine`",
        ))
    }
}

const fn default_enabled() -> bool {
    true
}

const fn default_version() -> u32 {
    STORE_VERSION
}

fn engines_file(dir: &Path) -> PathBuf {
    dir.join(ENGINES_FILE)
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn matches_kind(record: &EngineRecord, kind: &Backend) -> bool {
    match kind {
        Backend::Heuristic { .. } => false,
        Backend::KataGo { .. } => record.human_sl_profile.is_none(),
        Backend::HumanSl { .. } => record.human_sl_profile.is_some(),
    }
}

fn missing_engine_reason(profile: &BotProfile, store: &EngineStore) -> String {
    let what = match profile.backend {
        Backend::KataGo { .. } => "KataGo",
        Backend::HumanSl { .. } => "KataGo Human SL",
        Backend::Heuristic { .. } => "heuristic",
    };
    let configured = store
        .engines
        .iter()
        .any(|record| matches_kind(record, &profile.backend));
    if configured {
        format!("no usable {what} engine: configured records are disabled or invalid")
    } else {
        format!("no {what} engine configured; run `weiqi engine add ...`")
    }
}

/// `rank_(1..=20)k` 或 `rank_(1..=9)d`，不允许前导零。
fn valid_human_sl_profile(profile: &str) -> bool {
    let Some(rest) = profile.strip_prefix("rank_") else {
        return false;
    };
    if let Some(number) = rest.strip_suffix('k') {
        in_range(number, 1, 20)
    } else if let Some(number) = rest.strip_suffix('d') {
        in_range(number, 1, 9)
    } else {
        false
    }
}

fn in_range(number: &str, min: u8, max: u8) -> bool {
    if number.is_empty() || number.starts_with('0') {
        return false;
    }
    number
        .parse::<u8>()
        .is_ok_and(|value| (min..=max).contains(&value))
}

fn seconds(time_ms: u32) -> String {
    let value = f64::from(time_ms) / 1_000.0;
    format!("{value}")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use weiqi_bot::BotCatalog;
    use weiqi_core::{GameConfig, GameState, Move};

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-engine-config-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn record(name: &str) -> EngineRecord {
        EngineRecord {
            name: name.to_owned(),
            command: vec![String::from("katago"), String::from("gtp")],
            model: None,
            backend: EngineBackend::Cpu,
            threads: None,
            visits: None,
            time_ms: None,
            playout_doubling: None,
            human_sl_profile: None,
            enabled: true,
        }
    }

    fn store(records: Vec<EngineRecord>) -> EngineStore {
        EngineStore {
            version: STORE_VERSION,
            engines: records,
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn default_path_uses_engines_json() {
        if let Ok(path) = EngineStore::default_path() {
            assert_eq!(
                path.file_name().and_then(|name| name.to_str()),
                Some(ENGINES_FILE)
            );
        }
        assert_eq!(
            engines_file(Path::new("config")),
            PathBuf::from("config").join(ENGINES_FILE)
        );
    }

    #[test]
    fn missing_file_loads_empty_without_warning() {
        let dir = TestDir::new();
        let loaded = EngineStore::load_from(&dir.path().join(ENGINES_FILE));
        assert_eq!(loaded.store, EngineStore::default());
        assert_eq!(loaded.warning, None);
    }

    #[test]
    fn invalid_json_is_backed_up() {
        let dir = TestDir::new();
        let path = dir.path().join(ENGINES_FILE);
        std::fs::write(&path, b"{ not json").expect("write corrupt config");

        let loaded = EngineStore::load_from(&path);
        assert_eq!(loaded.store, EngineStore::default());
        let warning = loaded.warning.expect("warning");
        assert!(warning.contains("backed up"), "{warning}");
        assert!(!path.exists(), "corrupt file should be moved away");
        let backup = dir.path().join(format!("{ENGINES_FILE}.bak"));
        assert_eq!(
            std::fs::read(backup).expect("backup"),
            b"{ not json".to_vec()
        );
    }

    #[test]
    fn save_roundtrips_atomically() {
        let dir = TestDir::new();
        let path = dir.path().join(ENGINES_FILE);
        let mut katago = record("katago");
        katago.model = Some(dir.path().join("net.bin.gz"));
        std::fs::write(katago.model.as_ref().expect("model"), b"model").expect("write model");
        katago.threads = Some(4);
        katago.visits = Some(800);
        katago.time_ms = Some(2_000);
        katago.playout_doubling = Some(1.5);
        let expected = store(vec![katago]);

        expected.save_to(&path).expect("save");
        assert_eq!(EngineStore::load_from(&path).store, expected);

        let leftovers: Vec<PathBuf> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn preserves_unknown_fields() {
        let dir = TestDir::new();
        let path = dir.path().join(ENGINES_FILE);
        std::fs::write(&path, br#"{"version":1,"engines":[],"future":"keep"}"#).expect("write");

        let loaded = EngineStore::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(
            loaded.store.extra.get("future"),
            Some(&serde_json::Value::String(String::from("keep")))
        );

        loaded.store.save_to(&path).expect("save");
        let reloaded = EngineStore::load_from(&path);
        assert_eq!(reloaded.store, loaded.store);
        assert_eq!(
            reloaded.store.extra.get("future"),
            Some(&serde_json::Value::String(String::from("keep")))
        );
    }

    #[test]
    fn validation_enforces_ranges() {
        assert!(record("ok").validate().is_ok());

        let mut empty_name = record(" ");
        assert!(empty_name.validate().is_err());
        empty_name.name = String::from("ok");
        empty_name.command.clear();
        assert!(empty_name.validate().is_err());

        let mut threads = record("threads");
        threads.threads = Some(0);
        assert!(threads.validate().is_err());
        threads.threads = Some(1);
        assert!(threads.validate().is_ok());
        threads.threads = Some(MAX_THREADS);
        assert!(threads.validate().is_ok());
        threads.threads = Some(MAX_THREADS + 1);
        assert!(threads.validate().is_err());

        let mut visits = record("visits");
        visits.visits = Some(0);
        assert!(visits.validate().is_err());
        visits.visits = Some(MAX_VISITS + 1);
        assert!(visits.validate().is_err());
        visits.visits = Some(MAX_VISITS);
        assert!(visits.validate().is_ok());

        let mut time = record("time");
        time.time_ms = Some(0);
        assert!(time.validate().is_err());
        time.time_ms = Some(MAX_TIME_MS + 1);
        assert!(time.validate().is_err());
        time.time_ms = Some(MAX_TIME_MS);
        assert!(time.validate().is_ok());
    }

    #[test]
    fn validation_checks_model_existence() {
        let dir = TestDir::new();
        let mut missing = record("missing");
        missing.model = Some(dir.path().join("absent.bin.gz"));
        assert!(missing.validate().is_err());

        let model = dir.path().join("present.bin.gz");
        std::fs::write(&model, b"model").expect("write model");
        missing.model = Some(model);
        assert!(missing.validate().is_ok());
    }

    #[test]
    fn validation_accepts_expected_human_sl_profiles() {
        for profile in ["rank_20k", "rank_1k", "rank_1d", "rank_9d"] {
            let mut item = record("human");
            item.human_sl_profile = Some(profile.to_owned());
            assert!(item.validate().is_ok(), "{profile}");
        }
        for profile in [
            "rank_0k", "rank_21k", "rank_10d", "rank_01k", "rank_", "rank_5", "human_5k",
        ] {
            let mut item = record("human");
            item.human_sl_profile = Some(profile.to_owned());
            assert!(item.validate().is_err(), "{profile}");
        }
    }

    #[test]
    fn store_rejects_duplicate_names() {
        let duplicate = store(vec![record("katago"), record("katago")]);
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn availability_requires_enabled_valid_records() {
        let dir = TestDir::new();
        let model = dir.path().join("net.bin.gz");
        std::fs::write(&model, b"model").expect("write model");

        let mut kata = record("katago");
        kata.model = Some(model.clone());
        let mut human = record("katago-human");
        human.human_sl_profile = Some(String::from("rank_5k"));
        human.model = Some(model);

        let both = store(vec![kata.clone(), human.clone()]);
        assert_eq!(
            both.availability(),
            EngineAvailability {
                katago: true,
                human_sl: true,
            }
        );
        assert!(
            both.enabled_record(&Backend::KataGo {
                visits: None,
                time_ms: None,
                playout_doubling: None,
            })
            .is_some()
        );

        let mut disabled = kata;
        disabled.enabled = false;
        let none = store(vec![disabled]);
        assert_eq!(
            none.availability(),
            EngineAvailability {
                katago: false,
                human_sl: false,
            }
        );

        let mut broken = record("broken");
        broken.model = Some(dir.path().join("absent.bin.gz"));
        let invalid = store(vec![broken]);
        assert!(!invalid.availability().katago);
    }

    #[test]
    fn options_map_profile_strength_to_kata_params() {
        let mut katago = record("katago");
        katago.threads = Some(4);
        let profile = BotProfile {
            id: String::from("dan_1d"),
            name: String::from("初段"),
            name_en: String::from("1 dan"),
            rank: Rank::Value(1),
            backend: Backend::KataGo {
                visits: Some(800),
                time_ms: Some(2_000),
                playout_doubling: Some(1.5),
            },
            policy: MovePolicy {
                blunder_rate: 0.0,
                temperature: 0.0,
                candidate_pool: 1,
            },
            budget: Budget {
                visits: 800,
                time_ms: 2_000,
                threads: 1,
            },
        };
        let options = options_for(&katago, &profile);
        assert_eq!(
            options.params,
            vec![
                (String::from("maxVisits"), String::from("800")),
                (String::from("maxTime"), String::from("2")),
                (String::from("numSearchThreads"), String::from("4")),
                (
                    String::from("playoutDoublingAdvantage"),
                    String::from("1.5")
                ),
            ]
        );

        let mut human = record("katago-human");
        human.human_sl_profile = Some(String::from("rank_5k"));
        human.time_ms = Some(1_500);
        let human_profile = profile_for_record(&human);
        let options = options_for(&human, &human_profile);
        assert_eq!(
            options.params,
            vec![
                (String::from("maxTime"), String::from("1.5")),
                (String::from("humanSLProfile"), String::from("rank_5k")),
            ]
        );
    }

    #[test]
    fn heuristic_profile_gets_no_strength_params() {
        let record = record("katago");
        let profile = BotCatalog::builtin()
            .get("kyu_10k")
            .cloned()
            .expect("builtin profile");
        assert!(options_for(&record, &profile).params.is_empty());
    }

    #[test]
    fn analysis_command_replaces_exact_gtp_argument() {
        let command: Vec<String> = ["katago", "gtp", "-model", "net.gz"]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect();
        assert_eq!(
            analysis_command(&command).expect("convert"),
            [
                "katago",
                "analysis",
                "-model",
                "net.gz",
                "-override-config",
                "numAnalysisThreads=1"
            ]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
        );

        let already_configured: Vec<String> =
            ["katago", "gtp", "-override-config", "numAnalysisThreads=2"]
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect();
        assert_eq!(
            analysis_command(&already_configured).expect("convert"),
            [
                "katago",
                "analysis",
                "-override-config",
                "numAnalysisThreads=2"
            ]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>(),
            "已有线程配置时不得重复追加"
        );

        let no_gtp: Vec<String> = ["katago", "analysis"]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect();
        let error = analysis_command(&no_gtp).expect_err("must require gtp");
        assert!(error.contains("no 'gtp'"), "{error}");
    }

    #[test]
    fn engine_command_suppresses_file_logs_once() {
        let command: Vec<String> = ["katago", "gtp", "-config", "default.cfg"]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect();
        assert_eq!(
            suppress_file_logs(&command),
            [
                "katago",
                "gtp",
                "-config",
                "default.cfg",
                "-override-config",
                "logDir="
            ]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
        );

        let explicit: Vec<String> = ["katago", "gtp", "-override-config", "logDir=C:\\logs"]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect();
        assert_eq!(
            suppress_file_logs(&explicit),
            explicit,
            "用户显式指定的日志目录不得被覆盖"
        );
    }

    #[test]
    fn prepare_analysis_engine_reports_missing_engine() {
        let store = EngineStore::default();
        let katago = BotCatalog::builtin()
            .get("dan_1d")
            .cloned()
            .expect("builtin profile");
        let error = match prepare_analysis_engine(&katago, &store, 9, 7.5) {
            Ok(_) => panic!("missing engine must fail"),
            Err(error) => error,
        };
        assert!(error.contains("no KataGo engine"), "{error}");
    }

    #[test]
    fn prepare_engine_falls_back_or_errors() {
        let store = EngineStore::default();
        let heuristic = BotCatalog::builtin()
            .get("novice_20k")
            .cloned()
            .expect("builtin profile");
        let mut engine = prepare_engine(&heuristic, &store, 9, 7.5, 7).expect("heuristic engine");
        let state = GameState::new(GameConfig::with_komi(9, 7.5).expect("config"));
        assert!(matches!(
            engine.genmove(&state, Budget::default()),
            Ok(Move::Play(_) | Move::Pass)
        ));

        let katago = BotCatalog::builtin()
            .get("dan_1d")
            .cloned()
            .expect("builtin profile");
        let error = match prepare_engine(&katago, &store, 9, 7.5, 7) {
            Ok(_) => panic!("KataGo profile must not be available"),
            Err(error) => error,
        };
        assert!(error.contains("no KataGo engine"), "{error}");
    }

    #[test]
    fn profile_for_record_uses_human_sl_backend() {
        let mut record = record("human");
        record.human_sl_profile = Some(String::from("rank_5k"));
        record.visits = Some(50);
        let profile = profile_for_record(&record);
        assert_eq!(
            profile.backend,
            Backend::HumanSl {
                profile: String::from("rank_5k"),
                visits: Some(50),
                time_ms: None,
            }
        );
        assert_eq!(profile.budget.visits, 50);
    }
}
