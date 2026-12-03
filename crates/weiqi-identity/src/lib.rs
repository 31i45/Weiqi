//! 免注册身份：本地 Ed25519 设备密钥、PlayerId 派生与机器码采集。
//!
//! 身份以本地密钥对为准，机器码仅用于展示/辅助识别，不参与签名验签判定。

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::prelude::{BASE64_STANDARD, Engine as _};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

/// 身份文件名。
const IDENTITY_FILE: &str = "identity.json";
/// 当前身份文件格式版本。
const IDENTITY_VERSION: u32 = 1;
/// PlayerId 使用的 blake3 十六进制前缀长度。
const PLAYER_ID_LEN: usize = 12;

/// 玩家标识，由公钥派生，可安全公开。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerId(String);

impl PlayerId {
    /// 由 32 字节公钥派生：`blake3(public_key)` 十六进制小写取前 12 字符。
    pub fn from_public_key(public_key: &[u8; 32]) -> Self {
        let hex = blake3::hash(public_key).to_hex();
        let id = hex.as_str().chars().take(PLAYER_ID_LEN).collect();
        Self(id)
    }

    /// 返回 PlayerId 字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PlayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 机器码：`value` 为明文（仅本地保留），`hash` 为 `blake3(value)` 的十六进制。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineCode {
    /// 机器码明文。
    pub value: String,
    /// 机器码明文的 blake3 十六进制摘要。
    pub hash: String,
}

/// 采集机器码。失败时以 `"unknown"` 兜底，不返回错误。
pub fn machine_code() -> MachineCode {
    let mut value = raw_machine_code();
    if value.trim().is_empty() {
        value = String::from("unknown");
    }
    let hash = blake3::hash(value.as_bytes()).to_hex().to_string();
    MachineCode { value, hash }
}

/// 组合 OS、CPU 架构与系统机器标识/主机名，得到机器码明文。
fn raw_machine_code() -> String {
    let system_id = machine_uid::get()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let host = hostname().unwrap_or_else(|| String::from("unknown"));
    let identity = system_id.unwrap_or(host);

    format!(
        "{}|{}|{}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        identity
    )
}

/// 主机名兜底采集。
fn hostname() -> Option<String> {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|key| std::env::var(key).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// 身份模块错误。
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// 文件系统错误。
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON 序列化/反序列化错误。
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// 密钥材料不合法或公钥/私钥不匹配。
    #[error("invalid key material")]
    InvalidKey,
    /// base64 解码错误。
    #[error("invalid base64: {0}")]
    Base64(String),
    /// 签名校验失败。
    #[error("signature verification failed")]
    VerificationFailed,
}

// `std::io::Error` 与 `serde_json::Error` 均未实现 `Clone`，
// 这里按错误信息重建，保留原有的可读描述。
impl Clone for IdentityError {
    fn clone(&self) -> Self {
        match self {
            Self::Io(err) => Self::Io(std::io::Error::new(err.kind(), err.to_string())),
            Self::Json(err) => Self::Json(serde_json::Error::io(std::io::Error::other(
                err.to_string(),
            ))),
            Self::InvalidKey => Self::InvalidKey,
            Self::Base64(message) => Self::Base64(message.clone()),
            Self::VerificationFailed => Self::VerificationFailed,
        }
    }
}

/// 持久化的身份文件格式。
#[derive(Debug, Serialize, Deserialize)]
struct IdentityFile {
    version: u32,
    public_key: String,
    secret_key: String,
    player_id: String,
    display_name: String,
    created_at: u64,
    machine_code_hash: String,
}

/// 设备身份：本地 Ed25519 密钥对及其派生信息。
#[derive(Debug, Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
    player_id: PlayerId,
    display_name: String,
    machine_code_hash: String,
}

impl DeviceIdentity {
    /// 在平台配置目录 `weiqi/` 中加载或创建身份。
    pub fn load_or_create() -> Result<Self, IdentityError> {
        Self::load_or_create_in(&platform_config_dir()?)
    }

    /// 在指定目录中加载或创建身份（测试/自定义目录）。
    pub fn load_or_create_in(dir: &Path) -> Result<Self, IdentityError> {
        std::fs::create_dir_all(dir)?;
        let path = Self::identity_path(dir);
        if path.exists() {
            Self::load(&path)
        } else {
            Self::create(&path)
        }
    }

    /// 返回身份文件路径：`dir/identity.json`。
    pub fn identity_path(dir: &Path) -> PathBuf {
        dir.join(IDENTITY_FILE)
    }

    /// 返回玩家标识。
    pub fn player_id(&self) -> &PlayerId {
        &self.player_id
    }

    /// 返回 Ed25519 公钥字节。
    pub fn public_key(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// 返回标准 base64 编码的公钥。
    pub fn public_key_base64(&self) -> String {
        BASE64_STANDARD.encode(self.public_key())
    }

    /// 返回显示名，默认 `player-<player_id>`。
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// 返回创建时记录的机器码哈希。
    pub fn machine_code_hash(&self) -> &str {
        &self.machine_code_hash
    }

    /// 对消息签名，返回 64 字节签名。
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// 对消息签名，返回标准 base64 编码的签名。
    pub fn signature_base64(&self, message: &[u8]) -> String {
        BASE64_STANDARD.encode(self.sign(message))
    }

    /// 首次创建身份并原子写入文件。
    fn create(path: &Path) -> Result<Self, IdentityError> {
        let mut secret = [0u8; 32];
        OsRng.fill_bytes(&mut secret);
        let signing_key = SigningKey::from_bytes(&secret);
        let public_key = signing_key.verifying_key().to_bytes();
        let player_id = PlayerId::from_public_key(&public_key);
        let display_name = format!("player-{player_id}");
        let machine_code_hash = machine_code().hash;

        let file = IdentityFile {
            version: IDENTITY_VERSION,
            public_key: BASE64_STANDARD.encode(public_key),
            secret_key: BASE64_STANDARD.encode(signing_key.to_bytes()),
            player_id: player_id.as_str().to_string(),
            display_name: display_name.clone(),
            created_at: unix_now(),
            machine_code_hash: machine_code_hash.clone(),
        };
        write_identity_file(path, &file)?;

        Ok(Self {
            signing_key,
            player_id,
            display_name,
            machine_code_hash,
        })
    }

    /// 从已有身份文件加载并校验一致性。
    fn load(path: &Path) -> Result<Self, IdentityError> {
        let contents = std::fs::read(path)?;
        let file: IdentityFile = serde_json::from_slice(&contents)?;

        if file.version != IDENTITY_VERSION {
            return Err(IdentityError::InvalidKey);
        }

        let public_key = decode_fixed::<32>(&file.public_key)?;
        let secret_key = decode_fixed::<32>(&file.secret_key)?;

        let signing_key = SigningKey::from_bytes(&secret_key);
        let derived_public_key = signing_key.verifying_key().to_bytes();
        if derived_public_key != public_key {
            return Err(IdentityError::InvalidKey);
        }

        let player_id = PlayerId::from_public_key(&derived_public_key);
        if player_id.as_str() != file.player_id {
            return Err(IdentityError::InvalidKey);
        }

        let display_name = if file.display_name.trim().is_empty() {
            format!("player-{player_id}")
        } else {
            file.display_name
        };
        let machine_code_hash = if file.machine_code_hash.trim().is_empty() {
            machine_code().hash
        } else {
            file.machine_code_hash
        };

        Ok(Self {
            signing_key,
            player_id,
            display_name,
            machine_code_hash,
        })
    }
}

/// 验证 Ed25519 签名。
pub fn verify_signature(
    public_key_base64: &str,
    message: &[u8],
    signature_base64: &str,
) -> Result<(), IdentityError> {
    let public_key = decode_fixed::<32>(public_key_base64)?;
    let verifying_key =
        VerifyingKey::from_bytes(&public_key).map_err(|_| IdentityError::InvalidKey)?;
    let signature_bytes = decode_fixed::<64>(signature_base64)?;
    let signature = Signature::from_bytes(&signature_bytes);
    verifying_key
        .verify(message, &signature)
        .map_err(|_| IdentityError::VerificationFailed)
}

/// 拼接挑战应答消息：`nonce` 字节后直接接 `server_version` 字节。
pub fn auth_message(nonce: &str, server_version: &str) -> Vec<u8> {
    let mut message = Vec::with_capacity(nonce.len() + server_version.len());
    message.extend_from_slice(nonce.as_bytes());
    message.extend_from_slice(server_version.as_bytes());
    message
}

/// 一次性 nonce 存储，用于挑战应答防重放。
#[derive(Debug)]
pub struct NonceStore {
    ttl: Duration,
    entries: Mutex<HashMap<String, Instant>>,
}

impl NonceStore {
    /// 创建带有条目存活时间的 nonce 存储。
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// 生成并记录一个 32 字节随机 nonce（base64 编码）。
    pub fn issue(&self) -> String {
        let nonce = BASE64_STANDARD.encode(random_bytes_32());
        let now = Instant::now();
        let mut entries = self.lock_entries();
        purge_expired(&mut entries, now, self.ttl);
        entries.insert(nonce.clone(), now);
        nonce
    }

    /// 消费 nonce：存在且未过期则移除并返回 true，否则返回 false。
    pub fn consume(&self, nonce: &str) -> bool {
        let now = Instant::now();
        let mut entries = self.lock_entries();
        purge_expired(&mut entries, now, self.ttl);
        entries.remove(nonce).is_some()
    }

    /// 当前未过期 nonce 数量。
    pub fn len(&self) -> usize {
        let now = Instant::now();
        let mut entries = self.lock_entries();
        purge_expired(&mut entries, now, self.ttl);
        entries.len()
    }

    /// 是否没有未过期 nonce。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock_entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 移除超出 TTL 的 nonce。
fn purge_expired(entries: &mut HashMap<String, Instant>, now: Instant, ttl: Duration) {
    entries.retain(|_, issued| now.saturating_duration_since(*issued) <= ttl);
}

/// 生成 32 字节随机数；系统熵源异常时用时间与计数器哈希兜底，避免 panic。
fn random_bytes_32() -> [u8; 32] {
    static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

    let mut bytes = [0_u8; 32];
    if OsRng.try_fill_bytes(&mut bytes).is_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let counter = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut hasher = blake3::Hasher::new();
        hasher.update(&nanos.to_le_bytes());
        hasher.update(&counter.to_le_bytes());
        hasher.update(&std::process::id().to_le_bytes());
        bytes.copy_from_slice(hasher.finalize().as_bytes());
    }
    bytes
}

/// 解码固定长度 base64 字节数组。
fn decode_fixed<const N: usize>(encoded: &str) -> Result<[u8; N], IdentityError> {
    let raw = BASE64_STANDARD
        .decode(encoded)
        .map_err(|err| IdentityError::Base64(err.to_string()))?;
    raw.try_into().map_err(|_| IdentityError::InvalidKey)
}

/// 原子写入身份文件（同目录临时文件 + 重命名）。
fn write_identity_file(path: &Path, file: &IdentityFile) -> Result<(), IdentityError> {
    let data = serde_json::to_vec_pretty(file)?;

    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?;
    let tmp = dir.join(format!(".identity-{}.tmp", std::process::id()));

    std::fs::write(&tmp, &data)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }

    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }

    Ok(())
}

/// 平台配置根目录（Windows：`%APPDATA%`）。
#[cfg(target_os = "windows")]
fn config_root() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// 平台配置根目录（macOS：`~/Library/Application Support`）。
#[cfg(target_os = "macos")]
fn config_root() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))
}

/// 平台配置根目录（Unix：`$XDG_CONFIG_HOME` 或 `~/.config`）。
#[cfg(all(unix, not(target_os = "macos")))]
fn config_root() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

/// 未知平台没有约定配置目录。
#[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
fn config_root() -> Option<PathBuf> {
    None
}

/// 平台配置目录下的 `weiqi/` 目录。
fn platform_config_dir() -> Result<PathBuf, IdentityError> {
    config_root().map(|root| root.join("weiqi")).ok_or_else(|| {
        IdentityError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no platform config directory available",
        ))
    })
}

/// 本应用的平台配置目录（Windows `%APPDATA%\weiqi`、macOS
/// `~/Library/Application Support/weiqi`、Unix `$XDG_CONFIG_HOME/weiqi`）。
///
/// 供身份文件之外的本地配置（如 `engines.json`）复用；目录本身不保证已创建。
///
/// # Errors
///
/// 平台没有约定配置目录时返回 [`IdentityError::Io`]。
pub fn config_dir() -> Result<PathBuf, IdentityError> {
    platform_config_dir()
}

/// 当前 Unix 秒数。
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用临时目录，结束时清理。
    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-identity-test-{}-{}",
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

    #[test]
    fn load_or_create_is_stable_across_calls() {
        let dir = TestDir::new();
        let first = DeviceIdentity::load_or_create_in(dir.path()).expect("create identity");
        let second = DeviceIdentity::load_or_create_in(dir.path()).expect("load identity");

        assert_eq!(first.player_id(), second.player_id());
        assert_eq!(first.public_key(), second.public_key());
        assert_eq!(first.display_name(), second.display_name());
        assert_eq!(
            first.display_name(),
            format!("player-{}", first.player_id())
        );

        let path = DeviceIdentity::identity_path(dir.path());
        assert!(path.exists());
        let contents = std::fs::read_to_string(&path).expect("read identity file");
        let value: serde_json::Value = serde_json::from_str(&contents).expect("parse identity");
        assert_eq!(value["version"], 1);
        assert_eq!(value["player_id"], first.player_id().as_str());
        assert_eq!(value["public_key"], first.public_key_base64());
        assert!(value["created_at"].as_u64().is_some());
        assert!(value["machine_code_hash"].as_str().is_some());
    }

    #[test]
    fn tampered_public_key_is_rejected() {
        let dir = TestDir::new();
        DeviceIdentity::load_or_create_in(dir.path()).expect("create identity");
        let path = DeviceIdentity::identity_path(dir.path());

        let mut other_secret = [0u8; 32];
        OsRng.fill_bytes(&mut other_secret);
        let other = SigningKey::from_bytes(&other_secret);
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read identity"))
                .expect("parse identity");
        value["public_key"] =
            serde_json::Value::String(BASE64_STANDARD.encode(other.verifying_key().to_bytes()));
        std::fs::write(&path, serde_json::to_vec_pretty(&value).expect("serialize"))
            .expect("write tampered identity");

        let error = DeviceIdentity::load_or_create_in(dir.path()).expect_err("must reject");
        assert!(matches!(error, IdentityError::InvalidKey));
    }

    #[cfg(unix)]
    #[test]
    fn identity_file_is_private_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDir::new();
        DeviceIdentity::load_or_create_in(dir.path()).expect("create identity");
        let metadata = std::fs::metadata(DeviceIdentity::identity_path(dir.path()))
            .expect("identity metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn signatures_verify_and_reject_tampering() {
        let dir = TestDir::new();
        let identity = DeviceIdentity::load_or_create_in(dir.path()).expect("create identity");
        let message = b"weiqi challenge";
        let signature = identity.signature_base64(message);

        verify_signature(&identity.public_key_base64(), message, &signature)
            .expect("valid signature");

        let mut raw = BASE64_STANDARD
            .decode(&signature)
            .expect("decode signature");
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        let tampered = BASE64_STANDARD.encode(&raw);
        assert!(matches!(
            verify_signature(&identity.public_key_base64(), message, &tampered),
            Err(IdentityError::VerificationFailed)
        ));

        assert!(matches!(
            verify_signature(&identity.public_key_base64(), b"other message", &signature),
            Err(IdentityError::VerificationFailed)
        ));

        let other_dir = TestDir::new();
        let other = DeviceIdentity::load_or_create_in(other_dir.path()).expect("other identity");
        assert!(matches!(
            verify_signature(&other.public_key_base64(), message, &signature),
            Err(IdentityError::VerificationFailed)
        ));
    }

    #[test]
    fn nonce_store_consumes_once() {
        let store = NonceStore::new(Duration::from_secs(60));
        assert!(store.is_empty());

        let nonce = store.issue();
        assert_eq!(store.len(), 1);
        assert!(store.consume(&nonce));
        assert!(!store.consume(&nonce));
        assert_eq!(store.len(), 0);
        assert!(store.is_empty());
    }

    #[test]
    fn nonce_store_expires_entries() {
        let store = NonceStore::new(Duration::from_millis(1));
        let nonce = store.issue();

        std::thread::sleep(Duration::from_millis(20));
        assert!(!store.consume(&nonce));
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn nonce_len_tracks_consume() {
        let store = NonceStore::new(Duration::from_secs(60));
        let first = store.issue();
        let _second = store.issue();
        assert_eq!(store.len(), 2);

        assert!(store.consume(&first));
        assert_eq!(store.len(), 1);
        assert!(!store.is_empty());
    }

    #[test]
    fn recreating_after_deletion_yields_new_identity() {
        let dir = TestDir::new();
        let first = DeviceIdentity::load_or_create_in(dir.path()).expect("create identity");
        let path = DeviceIdentity::identity_path(dir.path());
        std::fs::remove_file(&path).expect("remove identity file");

        let second = DeviceIdentity::load_or_create_in(dir.path()).expect("recreate identity");
        assert_ne!(first.player_id(), second.player_id());
        assert_ne!(first.public_key(), second.public_key());
        assert!(path.exists());
    }

    #[test]
    fn machine_code_is_deterministic_and_hashed() {
        let first = machine_code();
        let second = machine_code();

        assert!(!first.value.is_empty());
        assert_eq!(first.hash, second.hash);
        assert_eq!(first.hash.len(), 64);
        assert!(first.hash.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(first.hash.chars().all(|c| !c.is_ascii_uppercase()));
    }

    #[test]
    fn config_dir_wraps_platform_directory() {
        // 支持平台必定存在配置目录；未知平台允许返回错误。
        if let Ok(dir) = config_dir() {
            assert_eq!(
                dir.file_name().and_then(|name| name.to_str()),
                Some("weiqi")
            );
            assert!(dir.is_absolute());
        }
    }

    #[test]
    fn auth_message_concatenates_bytes() {
        assert_eq!(auth_message("n", "1"), b"n1".to_vec());
    }
}
