//! 随包引擎（sidecar / full 包）清单：`engines/manifest.json` 的解析与校验。
//!
//! 清单记录名称、argv、模型、每个文件的 SHA-256、许可与来源。发现顺序为
//! 可执行文件同目录 `engines/manifest.json`、配置目录 `engines/manifest.json`；
//! 用户显式 `engines.json` 永远优先。任何清单解析失败、哈希不匹配或路径越界
//! 都会被忽略并向用户打印警告，**绝不执行未校验的文件**。
//!
//! 相对路径首先按清单所在目录解析；仅当清单位于名为 `engines` 的目录时，
//! 才额外按包根目录（其父目录）解析，兼容 `<pkg>/engines/manifest.json`
//! 布局。其它目录中的清单只能解析自身目录内的文件，不能越界到兄弟目录。

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine_config::{EngineBackend, EngineLoad, EngineRecord, EngineStore};
use crate::engine_discovery::sha256_file;

/// 支持的清单格式版本。
pub const MANIFEST_SCHEMA: u32 = 1;
/// 清单文件名。
pub const MANIFEST_FILE: &str = "manifest.json";
/// sidecar 约定目录名。
pub const ENGINES_DIR: &str = "engines";

/// `engines/manifest.json` 顶层结构。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidecarManifest {
    /// 格式版本；必须为 [`MANIFEST_SCHEMA`]。
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// 引擎名称；与显式配置重名时显式配置优先。
    pub name: String,
    /// 直接传给系统的 argv；列在 `sha256` 中的参数会解析为绝对路径。
    pub command: Vec<String>,
    /// 模型文件的相对路径；必须列在 `sha256` 中。
    pub model: String,
    /// 相对路径 → 小写十六进制 SHA-256。
    #[serde(default)]
    pub sha256: BTreeMap<String, String>,
    /// 许可说明，例如 `MIT + KataGo Neural Network License`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// 官方来源 URL。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// 可选的 Human SL 档位（`rank_20k`…`rank_9d`）；Human SL 包使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_sl_profile: Option<String>,
}

const fn default_schema() -> u32 {
    MANIFEST_SCHEMA
}

/// 已解析并校验通过的随包引擎。
#[derive(Debug, Clone, PartialEq)]
pub struct Sidecar {
    /// 原始清单。
    pub manifest: SidecarManifest,
    /// 清单文件路径。
    pub manifest_path: PathBuf,
    /// 包根目录（用于展示许可与复制）。
    pub package_root: PathBuf,
    /// 已解析为绝对路径的 argv。
    pub command: Vec<String>,
    /// 已解析为绝对路径的模型。
    pub model: PathBuf,
    resolved: BTreeMap<String, PathBuf>,
}

impl Sidecar {
    /// 清单中每个相对路径对应的实际文件。
    #[must_use]
    pub fn files(&self) -> &BTreeMap<String, PathBuf> {
        &self.resolved
    }

    /// 全部已校验文件的总字节数。
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.resolved
            .values()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len())
            .sum()
    }

    /// 第三方声明目录；存在 `LICENSES/` 时返回其路径。
    #[must_use]
    pub fn licenses_dir(&self) -> Option<PathBuf> {
        let mut bases = vec![self.package_root.clone()];
        if let Some(dir) = self.manifest_path.parent() {
            if dir != self.package_root {
                bases.push(dir.to_path_buf());
            }
        }
        bases
            .into_iter()
            .map(|base| base.join("LICENSES"))
            .find(|dir| dir.is_dir())
    }

    /// 转换为运行时引擎记录；随包引擎默认启用。
    #[must_use]
    pub fn to_record(&self) -> EngineRecord {
        EngineRecord {
            name: self.manifest.name.clone(),
            command: self.command.clone(),
            model: Some(self.model.clone()),
            backend: EngineBackend::Cpu,
            threads: None,
            visits: None,
            time_ms: None,
            playout_doubling: None,
            human_sl_profile: self.manifest.human_sl_profile.clone(),
            enabled: true,
        }
    }
}

/// 一次发现结果：通过校验的清单与需要展示的警告。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SidecarLoad {
    /// 通过校验的随包引擎。
    pub sidecars: Vec<Sidecar>,
    /// 被忽略的清单及原因。
    pub warnings: Vec<String>,
}

/// 默认搜索路径：可执行文件同目录 → 配置目录。
#[must_use]
pub fn default_manifest_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            collect_engine_manifests(dir, &mut paths);
        }
    }
    if let Ok(config) = EngineStore::default_path() {
        if let Some(dir) = config.parent() {
            collect_engine_manifests(dir, &mut paths);
        }
    }
    paths
}

/// 收集 `<base>/engines/manifest.json` 与 `<base>/engines/*/manifest.json`。
///
/// 只扫描一层，避免任意递归；结果排序，保证重名时“先到先得”的顺序稳定。
fn collect_engine_manifests(base: &Path, paths: &mut Vec<PathBuf>) {
    let engines = base.join(ENGINES_DIR);
    let main = engines.join(MANIFEST_FILE);
    if main.is_file() && !paths.contains(&main) {
        paths.push(main);
    }
    let Ok(entries) = std::fs::read_dir(&engines) else {
        return;
    };
    let mut candidates = entries
        .flatten()
        .map(|entry| entry.path().join(MANIFEST_FILE))
        .filter(|candidate| candidate.is_file())
        .collect::<Vec<_>>();
    candidates.sort();
    for candidate in candidates {
        if !paths.contains(&candidate) {
            paths.push(candidate);
        }
    }
}

/// 按默认路径发现随包引擎。
#[must_use]
pub fn discover() -> SidecarLoad {
    discover_in(&default_manifest_paths())
}

/// 按给定清单路径发现随包引擎；缺失的清单静默跳过。
#[must_use]
pub fn discover_in(paths: &[PathBuf]) -> SidecarLoad {
    let mut load = SidecarLoad::default();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        match load_manifest(path) {
            Ok(sidecar) => {
                if load
                    .sidecars
                    .iter()
                    .any(|existing| existing.manifest.name == sidecar.manifest.name)
                {
                    load.warnings.push(format!(
                        "bundled engine '{}' at {} ignored: duplicate name (first manifest wins)",
                        sidecar.manifest.name,
                        path.display()
                    ));
                    continue;
                }
                load.sidecars.push(sidecar);
            }
            Err(err) => load.warnings.push(format!(
                "bundled engine manifest {} ignored: {err}",
                path.display()
            )),
        }
    }
    load
}

/// 在包根目录、`engines/` 目录或清单文件路径中定位 `manifest.json`。
///
/// # Errors
///
/// 路径不存在或找不到清单时返回可读原因。
pub fn locate_manifest(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        if path.file_name() == Some(OsStr::new(MANIFEST_FILE)) {
            return Ok(path.to_path_buf());
        }
        return Err(format!(
            "'{}' is not a {MANIFEST_FILE} file or package directory",
            path.display()
        ));
    }
    if path.is_dir() {
        for candidate in [
            path.join(ENGINES_DIR).join(MANIFEST_FILE),
            path.join(MANIFEST_FILE),
        ] {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        return Err(format!(
            "no {MANIFEST_FILE} found under {} (expected {ENGINES_DIR}/{MANIFEST_FILE} or {MANIFEST_FILE})",
            path.display()
        ));
    }
    Err(format!("'{}' does not exist", path.display()))
}

/// 解析、校验清单并计算全部文件的 SHA-256。
///
/// # Errors
///
/// 清单 JSON 非法、版本不支持、文件缺失、哈希不匹配、路径遍历或命令参数
/// 未列入 `sha256` 时返回可读原因。
pub fn load_manifest(path: &Path) -> Result<Sidecar, String> {
    let bytes = std::fs::read(path)
        .map_err(|err| format!("cannot read manifest {}: {err}", path.display()))?;
    let manifest: SidecarManifest = serde_json::from_slice(&bytes)
        .map_err(|err| format!("invalid JSON in {}: {err}", path.display()))?;
    build_sidecar(path, manifest)
}

fn build_sidecar(path: &Path, manifest: SidecarManifest) -> Result<Sidecar, String> {
    if manifest.schema != MANIFEST_SCHEMA {
        return Err(format!(
            "unsupported manifest schema {} (expected {MANIFEST_SCHEMA})",
            manifest.schema
        ));
    }
    if manifest.name.trim().is_empty() {
        return Err(String::from("manifest name must not be empty"));
    }
    if manifest.command.is_empty() || manifest.command[0].trim().is_empty() {
        return Err(String::from("manifest command must not be empty"));
    }
    if manifest.sha256.is_empty() {
        return Err(String::from("manifest sha256 must list at least one file"));
    }
    let manifest_dir = path
        .parent()
        .ok_or_else(|| format!("invalid manifest path '{}'", path.display()))?;
    let roots = resolution_roots(manifest_dir);
    let package_root = package_root(manifest_dir);

    let mut resolved = BTreeMap::new();
    for (relative, expected) in &manifest.sha256 {
        let file = resolve_relative(&roots, relative)?;
        let actual = sha256_file(&file)
            .map_err(|err| format!("cannot hash '{relative}' ({}): {err}", file.display()))?;
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!(
                "sha256 mismatch for '{relative}': expected {}, got {actual}",
                expected.trim()
            ));
        }
        resolved.insert(relative.clone(), file);
    }

    if !resolved.contains_key(&manifest.command[0]) {
        return Err(format!(
            "command program '{}' is not covered by sha256; refusing to execute an unverified binary",
            manifest.command[0]
        ));
    }
    let mut command = Vec::with_capacity(manifest.command.len());
    let mut expects_hashed_value = false;
    for arg in &manifest.command {
        if expects_hashed_value {
            expects_hashed_value = false;
            if !resolved.contains_key(arg) {
                return Err(format!(
                    "path argument '{arg}' is not covered by sha256; refusing to run with an unverified file"
                ));
            }
        }
        if let Some(resolved_path) = resolved.get(arg) {
            command.push(resolved_path.display().to_string());
        } else if looks_like_path(arg) {
            return Err(format!(
                "command argument '{arg}' looks like a path but is not covered by sha256"
            ));
        } else {
            command.push(arg.clone());
            if is_path_flag(arg) {
                expects_hashed_value = true;
            }
        }
    }
    if expects_hashed_value {
        return Err(String::from(
            "manifest command ends with a path flag that has no value",
        ));
    }
    let model = resolved
        .get(&manifest.model)
        .ok_or_else(|| format!("model '{}' is not covered by sha256", manifest.model))?
        .clone();

    Ok(Sidecar {
        manifest,
        manifest_path: path.to_path_buf(),
        package_root,
        command,
        model,
        resolved,
    })
}

fn resolution_roots(manifest_dir: &Path) -> Vec<PathBuf> {
    let mut roots = vec![manifest_dir.to_path_buf()];
    // 标准布局 `<pkg>/engines/manifest.json` 与扩展布局
    // `<pkg>/engines/<name>/manifest.json` 都允许按包根目录解析。
    // 其它任意目录中的清单只能使用自身目录，避免解析到兄弟目录（包外）文件。
    if let Some(root) = package_dir_for_manifest(manifest_dir) {
        if root != manifest_dir && !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

fn package_root(manifest_dir: &Path) -> PathBuf {
    package_dir_for_manifest(manifest_dir).unwrap_or_else(|| manifest_dir.to_path_buf())
}

fn package_dir_for_manifest(manifest_dir: &Path) -> Option<PathBuf> {
    if manifest_dir.file_name() == Some(OsStr::new(ENGINES_DIR)) {
        return manifest_dir.parent().map(Path::to_path_buf);
    }
    let parent = manifest_dir.parent()?;
    if parent.file_name() == Some(OsStr::new(ENGINES_DIR)) {
        return parent.parent().map(Path::to_path_buf);
    }
    None
}

fn resolve_relative(roots: &[PathBuf], relative: &str) -> Result<PathBuf, String> {
    if relative.trim().is_empty() {
        return Err(String::from("manifest path must not be empty"));
    }
    let path = Path::new(relative);
    if path.is_absolute() {
        return Err(format!("manifest path '{relative}' must be relative"));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(format!(
                    "manifest path '{relative}' contains path traversal or an absolute component"
                ));
            }
        }
    }
    let roots_display = roots
        .iter()
        .map(|root| root.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    for root in roots {
        let candidate = root.join(path);
        if !candidate.is_file() {
            continue;
        }
        let canonical_root = root
            .canonicalize()
            .map_err(|err| format!("cannot canonicalize {}: {err}", root.display()))?;
        let canonical = candidate
            .canonicalize()
            .map_err(|err| format!("cannot canonicalize {}: {err}", candidate.display()))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(format!(
                "manifest path '{relative}' resolves outside the package directory"
            ));
        }
        return Ok(canonical);
    }
    Err(format!(
        "manifest file '{relative}' not found (searched {roots_display})"
    ))
}

fn looks_like_path(arg: &str) -> bool {
    arg.contains('/') || arg.contains('\\') || Path::new(arg).is_absolute()
}

/// 携带文件路径的 KataGo 参数；其值必须在 `sha256` 中。
fn is_path_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-model" | "--model" | "-config" | "--config" | "-override-config" | "--override-config"
    )
}

impl EngineStore {
    /// 读取显式配置并合并通过校验的随包引擎。
    ///
    /// 显式 `engines.json` 重名时优先；非法清单只产生警告，不影响启动。
    #[must_use]
    pub fn load_with_sidecar() -> EngineLoad {
        Self::merge_sidecars(Self::load(), discover())
    }

    /// 合并显式配置与随包引擎；测试与自定义发现路径共用。
    #[must_use]
    pub fn merge_sidecars(explicit: EngineLoad, sidecars: SidecarLoad) -> EngineLoad {
        let mut store = explicit.store;
        let mut warnings: Vec<String> = explicit.warning.into_iter().collect();
        warnings.extend(sidecars.warnings);
        for sidecar in sidecars.sidecars {
            let record = sidecar.to_record();
            if let Some(index) = store
                .engines
                .iter()
                .position(|existing| existing.name == record.name)
            {
                if store.engines[index].is_usable() {
                    continue;
                }
                if record.is_usable() {
                    warnings.push(format!(
                        "engine '{}' from engines.json is unavailable; using bundled engine at {}",
                        record.name,
                        sidecar.manifest_path.display()
                    ));
                    store.engines[index] = record;
                } else {
                    warnings.push(format!(
                        "bundled engine '{}' ignored: unavailable",
                        record.name
                    ));
                }
                continue;
            }
            if record.is_usable() {
                store.engines.push(record);
            } else {
                warnings.push(format!(
                    "bundled engine '{}' ignored: unavailable",
                    record.name
                ));
            }
        }
        EngineLoad {
            store,
            warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;
    use sha2::{Digest, Sha256};

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-sidecar-test-{}-{}",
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

    fn sha256_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    struct Package {
        manifest_path: PathBuf,
        model_path: PathBuf,
    }

    fn fake_package(dir: &Path) -> Package {
        let root = dir;
        std::fs::create_dir_all(root.join("engines/katago")).expect("katago dir");
        std::fs::create_dir_all(root.join("engines/models")).expect("models dir");
        std::fs::write(root.join("engines/katago/katago"), b"fake-binary").expect("binary");
        std::fs::write(
            root.join("engines/katago/default.cfg"),
            b"numSearchThreads = 1",
        )
        .expect("config");
        std::fs::write(root.join("engines/models/tiny.bin.gz"), b"fake-model").expect("model");
        std::fs::create_dir_all(root.join("LICENSES")).expect("licenses");
        std::fs::write(root.join("LICENSES/KataGo.txt"), b"license text").expect("license");

        let manifest = json!({
            "schema": 1,
            "name": "katago-cpu",
            "command": [
                "engines/katago/katago",
                "gtp",
                "-model",
                "engines/models/tiny.bin.gz",
                "-config",
                "engines/katago/default.cfg"
            ],
            "model": "engines/models/tiny.bin.gz",
            "sha256": {
                "engines/katago/katago": sha256_hex(b"fake-binary"),
                "engines/katago/default.cfg": sha256_hex(b"numSearchThreads = 1"),
                "engines/models/tiny.bin.gz": sha256_hex(b"fake-model")
            },
            "license": "MIT + KataGo Neural Network License",
            "source": "https://example.invalid/katago"
        });
        let manifest_path = root.join("engines/manifest.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).expect("manifest json"),
        )
        .expect("write manifest");
        Package {
            manifest_path,
            model_path: root.join("engines/models/tiny.bin.gz"),
        }
    }

    fn record(name: &str) -> EngineRecord {
        EngineRecord {
            name: name.to_owned(),
            command: vec![String::from("explicit"), String::from("gtp")],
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

    #[test]
    fn valid_manifest_is_resolved_and_verified() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());

        let sidecar = load_manifest(&package.manifest_path).expect("valid manifest");
        assert_eq!(sidecar.manifest.name, "katago-cpu");
        assert_eq!(sidecar.files().len(), 3);
        assert!(sidecar.total_bytes() > 0);
        assert_eq!(
            sidecar
                .licenses_dir()
                .and_then(|path| path.file_name().map(|name| name.to_owned())),
            Some(std::ffi::OsString::from("LICENSES"))
        );
        assert!(sidecar.command[0].ends_with("katago"));
        assert_eq!(
            sidecar.model,
            package.model_path.canonicalize().expect("canonical")
        );

        let record = sidecar.to_record();
        assert_eq!(record.name, "katago-cpu");
        assert!(record.enabled);
        assert!(record.validate().is_ok());

        let discovered = discover_in(std::slice::from_ref(&package.manifest_path));
        assert_eq!(discovered.sidecars.len(), 1);
        assert!(discovered.warnings.is_empty(), "{:?}", discovered.warnings);
    }

    #[test]
    fn tampered_file_is_ignored_with_warning() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        std::fs::write(&package.model_path, b"tampered").expect("tamper");

        let discovered = discover_in(std::slice::from_ref(&package.manifest_path));
        assert!(discovered.sidecars.is_empty());
        assert_eq!(discovered.warnings.len(), 1);
        assert!(
            discovered.warnings[0].contains("sha256 mismatch"),
            "{:?}",
            discovered.warnings
        );
    }

    #[test]
    fn invalid_json_is_ignored_with_warning() {
        let dir = TestDir::new();
        let path = dir.path().join("engines");
        std::fs::create_dir_all(&path).expect("engines dir");
        let manifest = path.join(MANIFEST_FILE);
        std::fs::write(&manifest, b"{ not json").expect("write invalid");

        let discovered = discover_in(&[manifest]);
        assert!(discovered.sidecars.is_empty());
        assert!(
            discovered.warnings[0].contains("invalid JSON"),
            "{:?}",
            discovered.warnings
        );
    }

    #[test]
    fn path_traversal_is_rejected() {
        let dir = TestDir::new();
        std::fs::write(dir.path().join("outside.bin"), b"outside").expect("outside");
        let manifest_dir = dir.path().join("engines");
        std::fs::create_dir_all(&manifest_dir).expect("engines dir");
        let manifest = json!({
            "schema": 1,
            "name": "evil",
            "command": ["../outside.bin"],
            "model": "../outside.bin",
            "sha256": { "../outside.bin": sha256_hex(b"outside") }
        });
        let path = manifest_dir.join(MANIFEST_FILE);
        std::fs::write(&path, serde_json::to_vec(&manifest).expect("json")).expect("write");

        let error = load_manifest(&path).expect_err("traversal must be rejected");
        assert!(
            error.contains("traversal") || error.contains("outside"),
            "{error}"
        );
    }

    #[test]
    fn unverified_path_argument_is_rejected() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&package.manifest_path).expect("read manifest"))
                .expect("manifest json");
        manifest["command"]
            .as_array_mut()
            .expect("command array")
            .push(json!("engines/katago/unlisted.cfg"));
        std::fs::write(
            &package.manifest_path,
            serde_json::to_vec(&manifest).expect("json"),
        )
        .expect("write");

        let error = load_manifest(&package.manifest_path).expect_err("unverified path");
        assert!(error.contains("not covered by sha256"), "{error}");
    }

    #[test]
    fn unverified_model_flag_value_is_rejected() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&package.manifest_path).expect("read manifest"))
                .expect("manifest json");
        let command = manifest["command"].as_array_mut().expect("command array");
        let position = command
            .iter()
            .position(|arg| arg.as_str() == Some("-model"))
            .expect("model flag");
        command[position + 1] = json!("evil.bin");
        std::fs::write(
            &package.manifest_path,
            serde_json::to_vec(&manifest).expect("json"),
        )
        .expect("write");

        let error = load_manifest(&package.manifest_path).expect_err("unverified model");
        assert!(error.contains("not covered by sha256"), "{error}");
    }

    #[test]
    fn unverified_override_config_value_is_rejected() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&package.manifest_path).expect("read manifest"))
                .expect("manifest json");
        manifest["command"]
            .as_array_mut()
            .expect("command array")
            .extend([
                json!("-override-config"),
                json!("engines/katago/override.cfg"),
            ]);
        std::fs::write(
            &package.manifest_path,
            serde_json::to_vec(&manifest).expect("json"),
        )
        .expect("write");

        let error = load_manifest(&package.manifest_path).expect_err("unverified override");
        assert!(error.contains("not covered by sha256"), "{error}");

        let override_path = dir.path().join("engines/katago/override.cfg");
        std::fs::write(&override_path, b"numSearchThreads = 2").expect("override config");
        manifest["sha256"]["engines/katago/override.cfg"] =
            json!(sha256_hex(b"numSearchThreads = 2"));
        std::fs::write(
            &package.manifest_path,
            serde_json::to_vec(&manifest).expect("json"),
        )
        .expect("write");

        let sidecar = load_manifest(&package.manifest_path).expect("covered override config");
        assert!(
            sidecar
                .command
                .iter()
                .any(|arg| arg.ends_with("override.cfg")),
            "{:?}",
            sidecar.command
        );
    }

    #[test]
    fn manifest_outside_engines_dir_cannot_resolve_sibling_files() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        // 标准 `engines/` 布局仍可解析到包根目录。
        assert!(load_manifest(&package.manifest_path).is_ok());

        // 普通子目录中的清单不得解析到兄弟目录（包外）文件。
        std::fs::write(dir.path().join("shared.bin"), b"shared").expect("shared");
        let manifest_dir = dir.path().join("config");
        std::fs::create_dir_all(&manifest_dir).expect("config dir");
        std::fs::write(manifest_dir.join("engine.exe"), b"engine").expect("engine");
        let manifest = json!({
            "schema": 1,
            "name": "sneaky",
            "command": ["engine.exe", "gtp"],
            "model": "shared.bin",
            "sha256": {
                "engine.exe": sha256_hex(b"engine"),
                "shared.bin": sha256_hex(b"shared")
            }
        });
        let path = manifest_dir.join(MANIFEST_FILE);
        std::fs::write(&path, serde_json::to_vec(&manifest).expect("json")).expect("write");

        let error = load_manifest(&path).expect_err("sibling file must not resolve");
        assert!(error.contains("not found"), "{error}");
    }

    #[test]
    fn human_sl_profile_is_preserved_in_record() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&package.manifest_path).expect("read manifest"))
                .expect("manifest json");
        manifest["human_sl_profile"] = json!("rank_5k");
        std::fs::write(
            &package.manifest_path,
            serde_json::to_vec(&manifest).expect("json"),
        )
        .expect("write");

        let sidecar = load_manifest(&package.manifest_path).expect("manifest");
        let record = sidecar.to_record();
        assert_eq!(record.human_sl_profile.as_deref(), Some("rank_5k"));
        assert!(record.validate().is_ok());
    }

    #[test]
    fn explicit_config_wins_on_name_conflict() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        let sidecar = load_manifest(&package.manifest_path).expect("manifest");

        let program = std::env::current_exe()
            .expect("current exe")
            .display()
            .to_string();
        let mut explicit_record = record("katago-cpu");
        explicit_record.command[0] = program.clone();
        let explicit = EngineLoad {
            store: EngineStore {
                version: crate::engine_config::STORE_VERSION,
                engines: vec![explicit_record],
                extra: std::collections::BTreeMap::new(),
            },
            warning: None,
        };
        let merged = EngineStore::merge_sidecars(
            explicit,
            SidecarLoad {
                sidecars: vec![sidecar],
                warnings: Vec::new(),
            },
        );
        assert_eq!(merged.store.engines.len(), 1);
        assert_eq!(merged.store.engines[0].command[0], program);
        assert_eq!(merged.warning, None);
    }

    #[test]
    fn invalid_explicit_record_falls_back_to_bundled() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        let sidecar = load_manifest(&package.manifest_path).expect("manifest");
        let bundled_program = sidecar.to_record().command[0].clone();

        let mut broken = record("katago-cpu");
        broken.command[0] = dir.path().join("missing-katago").display().to_string();
        broken.model = Some(dir.path().join("missing-model.bin.gz"));

        let merged = EngineStore::merge_sidecars(
            EngineLoad {
                store: EngineStore {
                    version: crate::engine_config::STORE_VERSION,
                    engines: vec![broken],
                    extra: std::collections::BTreeMap::new(),
                },
                warning: None,
            },
            SidecarLoad {
                sidecars: vec![sidecar],
                warnings: Vec::new(),
            },
        );
        assert_eq!(merged.store.engines.len(), 1);
        assert_eq!(merged.store.engines[0].command[0], bundled_program);
        assert!(merged.store.engines[0].is_usable());
        let warning = merged.warning.expect("warning");
        assert!(warning.contains("using bundled engine"), "{warning}");
    }

    #[test]
    fn locate_manifest_accepts_package_root_and_engines_dir() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        assert_eq!(
            locate_manifest(dir.path()).expect("package root"),
            package.manifest_path
        );
        assert_eq!(
            locate_manifest(&dir.path().join("engines")).expect("engines dir"),
            package.manifest_path
        );
        assert_eq!(
            locate_manifest(&package.manifest_path).expect("manifest file"),
            package.manifest_path
        );
        assert!(locate_manifest(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn subdir_manifest_can_reference_package_root_and_is_discovered() {
        let dir = TestDir::new();
        let package = fake_package(dir.path());
        let human_dir = dir.path().join("engines/human-sl");
        std::fs::create_dir_all(&human_dir).expect("human dir");
        std::fs::write(human_dir.join("human.bin.gz"), b"fake-human").expect("human model");
        let manifest = json!({
            "schema": 1,
            "name": "katago-human",
            "command": [
                "engines/katago/katago",
                "gtp",
                "-model",
                "engines/models/tiny.bin.gz",
                "-human-model",
                "engines/human-sl/human.bin.gz",
                "-config",
                "engines/katago/default.cfg"
            ],
            "model": "engines/models/tiny.bin.gz",
            "sha256": {
                "engines/katago/katago": sha256_hex(b"fake-binary"),
                "engines/katago/default.cfg": sha256_hex(b"numSearchThreads = 1"),
                "engines/models/tiny.bin.gz": sha256_hex(b"fake-model"),
                "engines/human-sl/human.bin.gz": sha256_hex(b"fake-human")
            },
            "human_sl_profile": "rank_5k"
        });
        let sub_manifest = human_dir.join(MANIFEST_FILE);
        std::fs::write(
            &sub_manifest,
            serde_json::to_vec_pretty(&manifest).expect("manifest json"),
        )
        .expect("write subdir manifest");

        let sidecar = load_manifest(&sub_manifest).expect("subdir manifest");
        assert_eq!(sidecar.manifest.name, "katago-human");
        assert!(sidecar.command[0].ends_with("katago"));
        assert_eq!(
            sidecar.model,
            package.model_path.canonicalize().expect("canonical model")
        );
        assert_eq!(
            sidecar.manifest.human_sl_profile.as_deref(),
            Some("rank_5k")
        );

        let load = discover_in(&[package.manifest_path, sub_manifest]);
        assert_eq!(load.sidecars.len(), 2);
        assert!(load.warnings.is_empty());
    }
}
