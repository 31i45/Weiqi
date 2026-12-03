//! 本地引擎发现与导入校验：只在磁盘上查找，不联网、不执行、不下载。
//!
//! 搜索顺序为 `WEIQI_ENGINE_PATH`（用户显式覆盖）→ 配置目录下的
//! `engines/`（离线放置引擎）→ `PATH`。发现结果只用于展示与 `engine add`
//! 的导入校验；`engines.json` 仍保存用户原始 argv。
//! 指纹为文件内容的 SHA-256，供用户与官方发布值比对，不代表可信签名。

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::engine_config::CONFIG_DIR_ENV;

/// 覆盖引擎搜索目录的环境变量；多个目录按平台路径分隔符分隔。
pub const ENGINE_PATH_ENV: &str = "WEIQI_ENGINE_PATH";

/// 内置档位会用到、且允许被发现的程序名（不含 GPL 引擎的默认安装）。
pub const KNOWN_PROGRAMS: &[&str] = &["katago", "gnugo"];

/// 一条发现结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// 通用程序名（不含 `.exe`）。
    pub name: String,
    /// 解析到的绝对或用户给出路径。
    pub path: PathBuf,
}

/// 配置目录下用于离线放置引擎的子目录（`<config>/engines`）。
#[must_use]
pub fn local_bin_dir() -> Option<PathBuf> {
    let base = if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV) {
        if dir.is_empty() {
            return None;
        }
        PathBuf::from(dir)
    } else {
        weiqi_identity::config_dir().ok()?
    };
    Some(base.join("engines"))
}

/// 按环境变量与配置目录发现已知引擎。
#[must_use]
pub fn discover() -> Vec<Discovered> {
    let engine_path = std::env::var_os(ENGINE_PATH_ENV);
    let local_bin = local_bin_dir();
    let path_var = std::env::var_os("PATH");
    discover_in(
        KNOWN_PROGRAMS,
        engine_path.as_deref(),
        local_bin.as_deref(),
        path_var.as_deref(),
    )
}

/// 解析 `program` 到实际可执行文件。
///
/// 含路径分隔符或为绝对路径时直接检查文件；否则依次在
/// `WEIQI_ENGINE_PATH` 与 `PATH` 中查找，Windows 下同时尝试 `.exe`。
///
/// # Errors
///
/// 找不到文件或给出的路径不是文件时返回可读原因。
pub fn resolve_program(program: &str) -> Result<PathBuf, String> {
    let engine_path = std::env::var_os(ENGINE_PATH_ENV);
    let local_bin = local_bin_dir();
    let path_var = std::env::var_os("PATH");
    resolve_program_in(
        program,
        engine_path.as_deref(),
        local_bin.as_deref(),
        path_var.as_deref(),
    )
}

/// 计算文件内容的 SHA-256（小写十六进制）。
///
/// # Errors
///
/// 文件无法打开或读取失败时返回 IO 错误。
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};

    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 导入时展示的许可提示；不解析模型文件，避免误判。
#[must_use]
pub fn license_notice(program: &str) -> &'static str {
    if program.to_ascii_lowercase().contains("katago") {
        "license: KataGo code is MIT; neural-network weights have their own licenses \
         — verify before use. This app never downloads or bundles engines or models."
    } else {
        "license: third-party GTP engines (GNU Go / Pachi / Leela Zero ...) may be GPL; \
         this app does not bundle or link them. Verify the license yourself."
    }
}

fn resolve_program_in(
    program: &str,
    engine_path: Option<&OsStr>,
    local_bin: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Result<PathBuf, String> {
    if program.trim().is_empty() {
        return Err(String::from("program must not be empty"));
    }
    let direct = Path::new(program);
    if direct.is_absolute() || program.contains('/') || program.contains('\\') {
        return if direct.is_file() {
            Ok(direct.to_path_buf())
        } else {
            Err(format!("program path '{}' is not a file", direct.display()))
        };
    }

    let mut names = vec![program.to_owned()];
    if !std::env::consts::EXE_SUFFIX.is_empty() {
        names.push(format!("{program}{}", std::env::consts::EXE_SUFFIX));
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(var) = engine_path {
        dirs.extend(std::env::split_paths(var));
    }
    if let Some(dir) = local_bin {
        dirs.push(dir.to_path_buf());
    }
    if let Some(var) = path_var {
        dirs.extend(std::env::split_paths(var));
    }
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in &names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(format!(
        "program '{program}' not found; pass an absolute path, put it in the config `engines/` directory, or set {ENGINE_PATH_ENV}"
    ))
}

fn discover_in(
    names: &[&str],
    engine_path: Option<&OsStr>,
    local_bin: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Vec<Discovered> {
    names
        .iter()
        .filter_map(|name| {
            resolve_program_in(name, engine_path, local_bin, path_var)
                .ok()
                .map(|path| Discovered {
                    name: (*name).to_owned(),
                    path,
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("weiqi-discovery-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn binary_name(program: &str) -> String {
        format!("{program}{}", std::env::consts::EXE_SUFFIX)
    }

    #[test]
    fn sha256_matches_known_vector() {
        let dir = temp_dir("sha");
        let file = dir.join("abc.txt");
        std::fs::write(&file, b"abc").expect("write");
        assert_eq!(
            sha256_file(&file).expect("hash"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_binary_from_engine_path_before_path() {
        let preferred = temp_dir("preferred");
        let other = temp_dir("other");
        let preferred_bin = preferred.join(binary_name("katago"));
        let other_bin = other.join(binary_name("katago"));
        std::fs::write(&preferred_bin, b"preferred").expect("write preferred");
        std::fs::write(&other_bin, b"other").expect("write other");

        let engine_path = std::env::join_paths([&preferred]).expect("join");
        let path_var = std::env::join_paths([&other]).expect("join");
        let resolved = resolve_program_in("katago", Some(&engine_path), None, Some(&path_var))
            .expect("resolve");
        assert_eq!(resolved, preferred_bin);

        let _ = std::fs::remove_dir_all(&preferred);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn resolves_binary_from_config_engines_dir() {
        let local_bin = temp_dir("local-bin");
        let local_bin_file = local_bin.join(binary_name("katago"));
        std::fs::write(&local_bin_file, b"local").expect("write local");

        let resolved = resolve_program_in("katago", None, Some(&local_bin), None).expect("resolve");
        assert_eq!(resolved, local_bin_file);

        let _ = std::fs::remove_dir_all(&local_bin);
    }

    #[test]
    fn missing_program_reports_guidance() {
        let err =
            resolve_program_in("definitely-missing-engine", None, None, None).expect_err("missing");
        assert!(err.contains("not found"), "{err}");
    }

    #[test]
    fn discover_lists_known_programs_only() {
        let dir = temp_dir("discover");
        std::fs::write(dir.join(binary_name("katago")), b"x").expect("write katago");
        std::fs::write(dir.join(binary_name("other")), b"x").expect("write other");
        let engine_path = std::env::join_paths([&dir]).expect("join");

        let found = discover_in(KNOWN_PROGRAMS, Some(&engine_path), None, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "katago");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
