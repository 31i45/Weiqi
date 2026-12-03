//! `weiqi engine`：本地引擎配置、发现、校验与 full 包导入。

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};
use weiqi_bot::BotCatalog;
use weiqi_client::engine_config::{self, EngineRecord, EngineStore};
use weiqi_client::engine_discovery;
use weiqi_client::engine_sidecar;
use weiqi_client::local_data;
use weiqi_core::{GameConfig, GameState, Move};
use weiqi_engine::Budget;

use crate::cli::EngineCommands;
use crate::run::local::backend_label;

/// 单次下载允许的最大体积（512 MiB），同时传给 curl 的 `--max-filesize`。
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// 执行 `weiqi engine` 子命令。
pub(crate) fn run_engine(command: EngineCommands) -> Result<()> {
    match command {
        EngineCommands::List => engine_list(),
        EngineCommands::Discover { name } => engine_discover(name.as_deref()),
        EngineCommands::Add {
            name,
            cmd,
            model,
            backend,
            threads,
            visits,
            time_ms,
            playout_doubling,
            human_sl_profile,
            disable,
        } => engine_add(EngineRecord {
            name,
            command: cmd,
            model,
            backend: backend.backend(),
            threads,
            visits,
            time_ms,
            playout_doubling,
            human_sl_profile,
            enabled: !disable,
        }),
        EngineCommands::Remove { name } => engine_remove(&name),
        EngineCommands::Test { name, size, komi } => engine_test(&name, size, komi),
        EngineCommands::Licenses => engine_licenses(),
        EngineCommands::Profiles => engine_profiles(),
        EngineCommands::Setup {
            from_dir,
            url,
            sha256,
            name,
            dest,
            verify,
            size,
            komi,
        } => engine_setup(from_dir, url, sha256, name, dest, verify, size, komi),
    }
}

/// 打印配置路径或文件名。
pub(crate) fn config_path_display() -> String {
    EngineStore::default_path().map_or_else(
        |_| String::from(engine_config::ENGINES_FILE),
        |path| path.display().to_string(),
    )
}

/// 读取配置并打印警告；随包引擎合并进来，显式配置优先。
pub(crate) fn load_store() -> EngineStore {
    let loaded = EngineStore::load_with_sidecar();
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
    }
    loaded.store
}

/// 只读取用户显式配置；写入类命令不得把随包记录持久化。
pub(crate) fn load_explicit_store() -> EngineStore {
    let loaded = EngineStore::load();
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
    }
    loaded.store
}

pub(crate) fn display_optional<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| String::from("-"), |value| value.to_string())
}

pub(crate) fn engine_list() -> Result<()> {
    let store = load_store();
    if store.engines.is_empty() {
        println!(
            "no engines configured; run `weiqi engine add --name katago --cmd katago --cmd gtp --cmd -model --cmd net.gz`"
        );
        return Ok(());
    }
    println!(
        "{:<16} {:<8} {:<8} {:<10} {:<10} {:<12} COMMAND",
        "NAME", "BACKEND", "ENABLED", "VISITS", "TIME(ms)", "HUMAN-SL"
    );
    for record in &store.engines {
        println!(
            "{:<16} {:<8} {:<8} {:<10} {:<10} {:<12} {}",
            record.name,
            record.backend,
            if record.enabled { "yes" } else { "no" },
            display_optional(record.visits),
            display_optional(record.time_ms),
            record.human_sl_profile.as_deref().unwrap_or("-"),
            record.command.join(" "),
        );
    }
    for record in &store.engines {
        let Some(program) = record.command.first() else {
            continue;
        };
        match engine_discovery::resolve_program(program) {
            Ok(path) => println!("  resolved {:<16} {}", record.name, path.display()),
            Err(_) => println!(
                "  resolved {:<16} MISSING ({program}); set {} or re-add with an absolute path",
                record.name,
                engine_discovery::ENGINE_PATH_ENV
            ),
        }
    }
    if let Err(err) = store.validate() {
        eprintln!("warning: engine config is invalid: {err}");
    }
    Ok(())
}

pub(crate) fn engine_discover(filter: Option<&str>) -> Result<()> {
    let mut found = engine_discovery::discover();
    if let Some(filter) = filter {
        found.retain(|entry| entry.name.eq_ignore_ascii_case(filter));
    }
    if found.is_empty() {
        match filter {
            Some(name) => println!(
                "no '{name}' found in {} or PATH",
                engine_discovery::ENGINE_PATH_ENV
            ),
            None => println!(
                "no known engines found in {} or PATH; install one or point {} at its directory",
                engine_discovery::ENGINE_PATH_ENV,
                engine_discovery::ENGINE_PATH_ENV
            ),
        }
        return Ok(());
    }
    println!("discovered {} engine(s):", found.len());
    for entry in found {
        let size = std::fs::metadata(&entry.path).map_or(0, |meta| meta.len());
        println!(
            "  {:<10} {} ({size} bytes)",
            entry.name,
            entry.path.display()
        );
    }
    println!("import with `weiqi engine add`; this app never downloads engines or models.");
    Ok(())
}

pub(crate) fn engine_add(record: EngineRecord) -> Result<()> {
    let mut store = load_explicit_store();
    if store.find(&record.name).is_some() {
        bail!(
            "engine '{}' already exists; remove it first (`weiqi engine remove --name {}`)",
            record.name,
            record.name
        );
    }
    if let Err(err) = record.validate() {
        bail!("{err}");
    }
    let program = record.command[0].clone();
    let resolved =
        engine_discovery::resolve_program(&program).map_err(|err| anyhow::anyhow!("{err}"))?;
    let digest = engine_discovery::sha256_file(&resolved)
        .map_err(|err| anyhow::anyhow!("failed to hash {}: {err}", resolved.display()))?;
    store.engines.push(record);
    if let Err(err) = store.save() {
        bail!("{err}");
    }
    let name = store
        .engines
        .last()
        .map_or("", |record| record.name.as_str());
    println!("added engine '{name}' to {}", config_path_display());
    println!("  resolved: {}", resolved.display());
    println!("  sha256:   {digest}");
    println!("  {}", engine_discovery::license_notice(&program));
    Ok(())
}

pub(crate) fn engine_remove(name: &str) -> Result<()> {
    let mut store = load_explicit_store();
    let Some(index) = store.engines.iter().position(|record| record.name == name) else {
        bail!("engine '{name}' not found");
    };
    store.engines.remove(index);
    if let Err(err) = store.save() {
        bail!("{err}");
    }
    println!("removed engine '{name}'");
    Ok(())
}

pub(crate) fn engine_test(name: &str, size: u8, komi: f32) -> Result<()> {
    let store = load_store();
    let Some(record) = store.find(name).cloned() else {
        bail!("engine '{name}' not found");
    };
    if let Err(err) = record.validate() {
        bail!("engine '{name}' is invalid: {err}");
    }
    let profile = engine_config::profile_for_record(&record);
    let mut engine = engine_config::spawn_record(&record, &profile, size, komi)
        .map_err(|err| anyhow::anyhow!(err))?;
    let state = GameState::new(GameConfig::with_komi(size, komi)?);
    let budget = Budget {
        visits: record.visits.unwrap_or(0),
        time_ms: record.time_ms.unwrap_or(2_000),
        threads: record.threads.unwrap_or(1),
    };
    let mv = engine
        .genmove(&state, budget)
        .map_err(|err| anyhow::anyhow!("engine '{}' failed after handshake: {err}", record.name))?;
    println!(
        "engine '{name}' OK: handshake succeeded; genmove on {size}x{size} (komi {komi}) -> {}",
        describe_move(mv)
    );
    Ok(())
}

pub(crate) fn describe_move(mv: Move) -> String {
    match mv {
        Move::Play(point) => format!("({}, {})", point.x + 1, point.y + 1),
        Move::Pass => String::from("pass"),
        Move::Resign => String::from("resign"),
    }
}

/// 打印官方下载地址；不内置任何公共免费端点，也不自动联网。
pub(crate) fn print_download_instructions() {
    println!("official sources (verify SHA-256 and licenses yourself):");
    println!("  KataGo releases: https://github.com/lightvector/KataGo/releases");
    println!("  KataGo networks: https://katagotraining.org/networks/");
    println!("  network license: https://katagotraining.org/network_license/");
    println!(
        "full package layout: engines/manifest.json + engines/katago/ + engines/models/ + LICENSES/"
    );
    println!(
        "use packaging/assemble-full.ps1 or packaging/assemble-full.sh to assemble one with verified hashes"
    );
}

/// `weiqi engine licenses`：展示随包清单的许可、来源与第三方声明路径。
pub(crate) fn engine_licenses() -> Result<()> {
    let discovered = engine_sidecar::discover();
    for warning in &discovered.warnings {
        eprintln!("warning: {warning}");
    }
    if discovered.sidecars.is_empty() {
        println!("no bundled engine manifest found");
        for path in engine_sidecar::default_manifest_paths() {
            println!("  checked {}", path.display());
        }
        println!(
            "run `weiqi engine setup --from-dir <dir>` to import a full package, or `weiqi engine add` for a custom engine"
        );
        return Ok(());
    }
    for sidecar in &discovered.sidecars {
        println!("bundled engine: {}", sidecar.manifest.name);
        println!("  manifest: {}", sidecar.manifest_path.display());
        println!(
            "  license:  {}",
            sidecar.manifest.license.as_deref().unwrap_or("-")
        );
        println!(
            "  source:   {}",
            sidecar.manifest.source.as_deref().unwrap_or("-")
        );
        match sidecar.licenses_dir() {
            Some(dir) => println!("  notices:  {}", dir.display()),
            None => println!("  notices:  (no LICENSES/ directory in this package)"),
        }
        println!(
            "  files:    {} verified ({} bytes)",
            sidecar.files().len(),
            sidecar.total_bytes()
        );
    }
    Ok(())
}

/// `weiqi engine profiles`：档位等级、后端、预算、可用性与降级原因。
pub(crate) fn engine_profiles() -> Result<()> {
    let store = load_store();
    let catalog = BotCatalog::builtin();
    let statuses = catalog.statuses(store.availability());
    println!(
        "{:<16} {:<8} {:<10} {:<20} {:<12} REASON",
        "ID", "RANK", "BACKEND", "BUDGET", "STATUS"
    );
    for status in statuses {
        let rank = status.rank.to_string();
        let budget = format!("{}ms/{}visits", status.budget.time_ms, status.budget.visits);
        println!(
            "{:<16} {:<8} {:<10} {:<20} {:<12} {}",
            status.id,
            rank,
            backend_label(&status.backend),
            budget,
            if status.available {
                "available"
            } else {
                "needs engine"
            },
            status.degradation_reason.as_deref().unwrap_or("-"),
        );
    }
    Ok(())
}

/// `weiqi engine setup`：校验/导入本地 full 包；`--url` 走显式、可校验的下载。
#[allow(clippy::too_many_arguments)]
pub(crate) fn engine_setup(
    from_dir: Option<PathBuf>,
    url: Option<String>,
    sha256: Option<String>,
    name: Option<String>,
    dest: Option<PathBuf>,
    verify: Option<PathBuf>,
    size: u8,
    komi: f32,
) -> Result<()> {
    if let Some(path) = verify {
        return engine_verify(&path);
    }
    if let Some(dir) = from_dir {
        return engine_import_dir(&dir, size, komi);
    }
    if let Some(url) = url {
        let (Some(expected), Some(name)) = (sha256, name) else {
            bail!("--url requires --sha256 <hex> and --name <name>");
        };
        return engine_download(&url, &expected, &name, dest.as_deref(), size, komi);
    }
    print_download_instructions();
    println!();
    println!(
        "usage: weiqi engine setup --from-dir <dir> | --verify <dir-or-manifest> | --url <https-url> --sha256 <hex> --name <name>"
    );
    Ok(())
}

/// 显式下载 full 包归档：仅本次命令联网，校验 SHA-256 后解包并走导入流程。
fn engine_download(
    url: &str,
    expected_sha256: &str,
    name: &str,
    dest: Option<&Path>,
    size: u8,
    komi: f32,
) -> Result<()> {
    validate_https_url(url)?;
    let expected = validate_sha256_hex(expected_sha256)?;
    validate_download_name(name)?;
    let root = match dest {
        Some(dir) => dir.join(name),
        None => default_download_root(name)?,
    };
    std::fs::create_dir_all(&root)
        .map_err(|err| anyhow::anyhow!("cannot create {}: {err}", root.display()))?;
    let archive = root.join(archive_file_name(url));
    println!("explicit download requested: this command is the only one that uses the network");
    println!("  url:     {}", redacted_url(url));
    println!("  sha256:  {expected}");
    println!("  save to: {}", archive.display());
    println!(
        "  license: verify the upstream license before use; bundled notices: `weiqi engine licenses`"
    );
    download_with_curl(url, &archive)?;
    let actual = engine_discovery::sha256_file(&archive)
        .map_err(|err| anyhow::anyhow!("failed to hash {}: {err}", archive.display()))?;
    if !actual.eq_ignore_ascii_case(expected) {
        let removed = std::fs::remove_file(&archive).is_ok();
        bail!(
            "sha256 mismatch for {}: expected {expected}, got {actual}{}; check the source and hash",
            redacted_url(url),
            if removed {
                "; removed the download"
            } else {
                ""
            }
        );
    }
    println!("sha256 OK: {actual}");
    let extract_root = root.join("package");
    extract_archive(&archive, &extract_root)?;
    println!("extracted to {}", extract_root.display());
    engine_import_dir(&extract_root, size, komi)
}

/// 下载根目录：`<配置目录>/downloads/<name>`。
fn default_download_root(name: &str) -> Result<PathBuf> {
    local_data::data_dir()
        .map(|dir| dir.join("downloads").join(name))
        .map_err(|err| anyhow::anyhow!("cannot locate the download directory: {err}"))
}

/// 只接受显式 HTTPS 地址，避免明文下载或其它协议。
fn validate_https_url(url: &str) -> Result<()> {
    if url.chars().any(char::is_whitespace) {
        bail!("invalid download url: contains whitespace");
    }
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("https://") {
        bail!(
            "--url must be an https:// address (got '{}'); download with other tools and use `--from-dir`",
            redacted_url(url)
        );
    }
    if lower.trim_start_matches("https://").is_empty() {
        bail!("invalid download url: missing host");
    }
    Ok(())
}

/// 校验并返回归一化的 64 位十六进制 SHA-256。
fn validate_sha256_hex(value: &str) -> Result<&str> {
    let trimmed = value.trim();
    if trimmed.len() != 64 || !trimmed.chars().all(|ch| ch.is_ascii_hexdigit()) {
        bail!("--sha256 must be 64 hexadecimal characters (got '{trimmed}')");
    }
    Ok(trimmed)
}

/// `--name` 同时作为下载子目录名，必须保持单层目录。
fn validate_download_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("--name must not be empty");
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        bail!("--name must be a simple folder name without path separators (got '{name}')");
    }
    Ok(())
}

/// 从 URL 取归档文件名，忽略查询串与片段。
fn archive_file_name(url: &str) -> String {
    let path = url.split('#').next().unwrap_or(url);
    let path = path.split('?').next().unwrap_or(path);
    let name = path.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." {
        String::from("download.bin")
    } else {
        name.to_owned()
    }
}

/// 支持的归档类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    Tar,
}

/// 按扩展名识别归档；未知类型交给用户手动解包。
fn archive_kind(path: &Path) -> Option<ArchiveKind> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else if name.ends_with(".tar")
        || name.ends_with(".tar.gz")
        || name.ends_with(".tgz")
        || name.ends_with(".tar.xz")
        || name.ends_with(".txz")
    {
        Some(ArchiveKind::Tar)
    } else {
        None
    }
}

/// 去掉 URL 中的 query 与 fragment，避免日志/错误文本泄露令牌。
fn redacted_url(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    url[..end].to_owned()
}

/// 调用系统 curl 下载；找不到 curl 时给出离线导入指引。
fn download_with_curl(url: &str, dest: &Path) -> Result<()> {
    let status = Command::new("curl")
        .args([
            "-fL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--retry",
            "2",
            "--max-filesize",
            "536870912",
            "--progress-bar",
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .status();
    match status {
        Ok(status) if status.success() => {
            let size = std::fs::metadata(dest).map_or(0, |meta| meta.len());
            if size > MAX_DOWNLOAD_BYTES {
                let removed = std::fs::remove_file(dest).is_ok();
                bail!(
                    "download from {} is {size} bytes, exceeding the {MAX_DOWNLOAD_BYTES} byte limit{}; download it manually and use `--from-dir`",
                    redacted_url(url),
                    if removed {
                        "; removed the download"
                    } else {
                        ""
                    }
                );
            }
            Ok(())
        }
        Ok(status) => bail!(
            "curl exited with {status} while downloading {}; check the URL and network, or download manually and use `--from-dir`",
            redacted_url(url)
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => bail!(
            "system curl not found; download {} manually, verify its SHA-256, then run `weiqi engine setup --verify <dir>` and `weiqi engine setup --from-dir <dir>`",
            redacted_url(url)
        ),
        Err(err) => bail!("failed to run curl for {}: {err}", redacted_url(url)),
    }
}

/// 解包到 `dest`；优先 `tar`（Windows 10+/macOS 的 bsdtar 支持 zip），zip 再回退 `unzip`。
fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    let Some(kind) = archive_kind(archive) else {
        bail!(
            "downloaded '{}' is not a supported archive (.zip/.tar/.tar.gz/.tgz/.tar.xz); extract it manually and run `weiqi engine setup --from-dir <dir>`",
            archive.display()
        );
    };
    std::fs::create_dir_all(dest)
        .map_err(|err| anyhow::anyhow!("cannot create {}: {err}", dest.display()))?;
    let tar_error = extract_with_tar(archive, dest).err();
    if tar_error.is_none() {
        return Ok(());
    }
    if kind == ArchiveKind::Zip {
        if let Err(unzip_error) = extract_with_unzip(archive, dest) {
            let tar_error = tar_error.unwrap_or_else(|| String::from("tar unavailable"));
            bail!(
                "cannot extract {}: tar: {tar_error}; unzip: {unzip_error}. Extract it manually and run `weiqi engine setup --from-dir <dir>`",
                archive.display()
            );
        }
        return Ok(());
    }
    let tar_error = tar_error.unwrap_or_else(|| String::from("tar unavailable"));
    bail!(
        "cannot extract {}: {tar_error}. Extract it manually and run `weiqi engine setup --from-dir <dir>`",
        archive.display()
    )
}

fn extract_with_tar(archive: &Path, dest: &Path) -> std::result::Result<(), String> {
    run_extract("tar", &["-xf"], archive, "-C", dest)
}

fn extract_with_unzip(archive: &Path, dest: &Path) -> std::result::Result<(), String> {
    run_extract("unzip", &["-o", "-q"], archive, "-d", dest)
}

fn run_extract(
    program: &str,
    flags: &[&str],
    archive: &Path,
    dest_flag: &str,
    dest: &Path,
) -> std::result::Result<(), String> {
    let output = Command::new(program)
        .args(flags)
        .arg(archive)
        .arg(dest_flag)
        .arg(dest)
        .output()
        .map_err(|err| format!("cannot run {program}: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        Err(format!("{program} exited with {}", output.status))
    } else {
        Err(format!("{program} exited with {}: {stderr}", output.status))
    }
}

/// 只校验清单与哈希，不执行任何文件。
pub(crate) fn engine_verify(path: &std::path::Path) -> Result<()> {
    let manifest_path = engine_sidecar::locate_manifest(path).map_err(anyhow::Error::msg)?;
    let sidecar = engine_sidecar::load_manifest(&manifest_path).map_err(anyhow::Error::msg)?;
    println!("manifest: {}", manifest_path.display());
    println!("name:     {}", sidecar.manifest.name);
    println!(
        "license:  {}",
        sidecar.manifest.license.as_deref().unwrap_or("-")
    );
    println!(
        "source:   {}",
        sidecar.manifest.source.as_deref().unwrap_or("-")
    );
    println!("files:");
    for (relative, file) in sidecar.files() {
        let size = std::fs::metadata(file).map_or(0, |meta| meta.len());
        let digest = engine_discovery::sha256_file(file)
            .map_err(|err| anyhow::anyhow!("failed to hash {}: {err}", file.display()))?;
        println!("  {relative:<48} {size:>12} bytes  {digest}");
    }
    if let Some(dir) = sidecar.licenses_dir() {
        println!("notices:  {}", dir.display());
    }
    println!(
        "OK: {} file(s) verified ({} bytes); nothing was executed",
        sidecar.files().len(),
        sidecar.total_bytes()
    );
    Ok(())
}

/// 校验本地 full 包、握手试走，再写入显式引擎记录。
pub(crate) fn engine_import_dir(dir: &std::path::Path, size: u8, komi: f32) -> Result<()> {
    let manifest_path = engine_sidecar::locate_manifest(dir).map_err(anyhow::Error::msg)?;
    let sidecar = engine_sidecar::load_manifest(&manifest_path).map_err(anyhow::Error::msg)?;
    println!(
        "verified '{}': {} file(s), {} bytes",
        sidecar.manifest.name,
        sidecar.files().len(),
        sidecar.total_bytes()
    );
    println!(
        "license: {}",
        sidecar.manifest.license.as_deref().unwrap_or("-")
    );
    println!(
        "source:  {}",
        sidecar.manifest.source.as_deref().unwrap_or("-")
    );

    let record = sidecar.to_record();
    record.validate().map_err(anyhow::Error::msg)?;
    let profile = engine_config::profile_for_record(&record);
    let mut engine = engine_config::spawn_record(&record, &profile, size, komi)
        .map_err(|err| anyhow::anyhow!(err))?;
    let state = GameState::new(GameConfig::with_komi(size, komi)?);
    let budget = Budget {
        visits: record.visits.unwrap_or(0),
        time_ms: record.time_ms.unwrap_or(2_000),
        threads: record.threads.unwrap_or(1),
    };
    let mv = engine.genmove(&state, budget).map_err(|err| {
        anyhow::anyhow!("engine '{}' failed the handshake test: {err}", record.name)
    })?;
    println!(
        "handshake OK: genmove on {size}x{size} (komi {komi}) -> {}",
        describe_move(mv)
    );

    let mut store = load_explicit_store();
    if store.find(&record.name).is_some() {
        bail!(
            "engine '{}' already exists; remove it first (`weiqi engine remove --name {}`)",
            record.name,
            record.name
        );
    }
    store.engines.push(record.clone());
    store.save().map_err(anyhow::Error::msg)?;
    println!(
        "added engine '{}' to {}",
        record.name,
        config_path_display()
    );
    println!("  package: {}", sidecar.package_root.display());
    println!(
        "package files were verified but left in place; re-run `weiqi engine setup --from-dir` if you move them."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_file_name_strips_query_and_fragment() {
        assert_eq!(
            archive_file_name("https://example.com/a/b/weiqi-full.zip?token=1#frag"),
            "weiqi-full.zip"
        );
        assert_eq!(archive_file_name("https://example.com/"), "download.bin");
        assert_eq!(
            archive_file_name("https://example.com/dir/"),
            "download.bin"
        );
    }

    #[test]
    fn https_url_requires_https_and_host() {
        assert!(validate_https_url("https://example.com/weiqi.zip").is_ok());
        assert!(validate_https_url("http://example.com/weiqi.zip").is_err());
        assert!(validate_https_url("https://").is_err());
        assert!(validate_https_url("https://example.com/a b.zip").is_err());
        assert!(validate_https_url("file:///tmp/weiqi.zip").is_err());
    }

    #[test]
    fn https_url_error_does_not_leak_query_token() {
        let error = validate_https_url("http://example.com/weiqi.zip?token=secret")
            .expect_err("http must be rejected")
            .to_string();
        assert!(!error.contains("secret"), "{error}");
        assert!(error.contains("http://example.com/weiqi.zip"), "{error}");
    }

    #[test]
    fn redacted_url_strips_query_and_fragment() {
        assert_eq!(
            redacted_url("https://host/path?token=secret"),
            "https://host/path"
        );
        assert_eq!(
            redacted_url("https://host/path#fragment"),
            "https://host/path"
        );
        assert_eq!(
            redacted_url("https://host/path?token=secret#fragment"),
            "https://host/path"
        );
        assert_eq!(redacted_url("https://host/path"), "https://host/path");
        assert_eq!(redacted_url("https://host"), "https://host");
    }

    #[test]
    fn max_download_bytes_is_512_mib() {
        assert_eq!(MAX_DOWNLOAD_BYTES, 512 * 1024 * 1024);
        assert_eq!(MAX_DOWNLOAD_BYTES, 536_870_912);
    }

    #[test]
    fn sha256_hex_requires_64_hex_chars() {
        assert!(validate_sha256_hex(&"a".repeat(64)).is_ok());
        assert!(validate_sha256_hex(&"A".repeat(64)).is_ok());
        assert!(validate_sha256_hex("abc").is_err());
        assert!(validate_sha256_hex(&"g".repeat(64)).is_err());
    }

    #[test]
    fn download_name_rejects_path_segments() {
        assert!(validate_download_name("katago").is_ok());
        assert!(validate_download_name("weiqi-full-cpu").is_ok());
        assert!(validate_download_name("..").is_err());
        assert!(validate_download_name("a/b").is_err());
        assert!(validate_download_name("a\\b").is_err());
        assert!(validate_download_name(" ").is_err());
    }

    #[test]
    fn archive_kind_detects_supported_formats() {
        assert_eq!(archive_kind(Path::new("x.zip")), Some(ArchiveKind::Zip));
        assert_eq!(archive_kind(Path::new("x.tar")), Some(ArchiveKind::Tar));
        assert_eq!(archive_kind(Path::new("x.tar.gz")), Some(ArchiveKind::Tar));
        assert_eq!(archive_kind(Path::new("x.tgz")), Some(ArchiveKind::Tar));
        assert_eq!(archive_kind(Path::new("x.tar.xz")), Some(ArchiveKind::Tar));
        assert_eq!(archive_kind(Path::new("x.bin")), None);
    }
}
