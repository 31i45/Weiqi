//! 本地数据目录与文件工具：零账号、无遥测、原子写入。
//!
//! 所有本地数据（设置、引擎配置、档案、棋谱、自动存档）共用
//! `$WEIQI_CONFIG_DIR` 或平台配置目录；本模块只提供路径解析、原子写入
//! 与 UTC 时间格式化，不包含任何业务语义。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 覆盖配置目录的环境变量（与 `settings.json` / `engines.json` 一致）。
pub const CONFIG_DIR_ENV: &str = "WEIQI_CONFIG_DIR";
/// 棋谱库子目录名。
pub const GAMES_DIR: &str = "games";

/// 本地数据根目录：`$WEIQI_CONFIG_DIR`，否则平台配置目录。
///
/// # Errors
///
/// 环境变量为空且平台没有约定配置目录时返回可读错误。
pub fn data_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV) {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    weiqi_identity::config_dir().map_err(|err| err.to_string())
}

/// 棋谱库目录（`<data_dir>/games`）；不保证已创建。
///
/// # Errors
///
/// 无法解析数据目录时返回可读错误。
pub fn games_dir() -> Result<PathBuf, String> {
    data_dir().map(|dir| dir.join(GAMES_DIR))
}

/// 当前 Unix 秒数；仅由入口层与存档模块读取墙上时钟。
#[must_use]
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// 用同目录临时文件 + 重命名原子写入；失败时清理临时文件。
///
/// # Errors
///
/// 路径没有父目录、目录不可创建或写入/重命名失败时返回可读错误。
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("invalid data path '{}'", path.display()))?;
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("failed to create {}: {err}", dir.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid data file name '{}'", path.display()))?;
    remove_stale_temp_files(dir, file_name);
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, data)
        .map_err(|err| format!("failed to write {}: {err}", tmp.display()))?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {err}", path.display()));
    }
    Ok(())
}

/// 清理同目录下属于同一目标文件的陈旧临时文件（`.<file_name>.*.tmp`）。
///
/// 崩溃残留的临时文件只与目标文件名相关，删除失败直接忽略。
fn remove_stale_temp_files(dir: &Path, file_name: &str) {
    let prefix = format!(".{file_name}.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 损坏文件备份路径（追加 `.bak`）。
#[must_use]
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

/// 把 Unix 秒数格式化为 UTC 日期与时间。
///
/// 本地数据不依赖时区库；UTC 是确定性的，显示时明确标注 `UTC`。
#[must_use]
pub fn format_utc(secs: u64) -> String {
    let (year, month, day, hour, minute) = utc_parts(secs);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

/// UTC 日期（`YYYY-MM-DD`），用于 SGF `DT`。
#[must_use]
pub fn date_utc(secs: u64) -> String {
    let (year, month, day, _, _) = utc_parts(secs);
    format!("{year:04}-{month:02}-{day:02}")
}

/// 文件名安全的时间戳（`YYYY-MM-DDTHH-MM-SSZ`），按字典序即按时间排序。
#[must_use]
pub fn file_stamp(secs: u64) -> String {
    let (year, month, day, hour, minute) = utc_parts(secs);
    let second = secs % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}-{minute:02}-{second:02}Z")
}

fn utc_parts(secs: u64) -> (i64, u32, u32, u32, u32) {
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX);
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = u32::try_from(rem / 3_600).unwrap_or(0);
    let minute = u32::try_from(rem % 3_600 / 60).unwrap_or(0);
    (year, month, day, hour, minute)
}

/// 公历年月日 ↔ 自 1970-01-01 起的天数（Howard Hinnant 算法）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u32::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-local-data-test-{}-{}",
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
    fn formats_known_utc_timestamps() {
        assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_utc(946_684_800), "2000-01-01 00:00 UTC");
        assert_eq!(format_utc(1_795_824_000), "2026-11-28 00:00 UTC");
        assert_eq!(date_utc(1_795_824_000), "2026-11-28");
        assert_eq!(file_stamp(1_795_824_000), "2026-11-28T00-00-00Z");
        assert_eq!(file_stamp(1_795_857_467), "2026-11-28T09-17-47Z");
    }

    #[test]
    fn file_stamps_sort_chronologically() {
        let earlier = file_stamp(1_795_824_000);
        let later = file_stamp(1_795_857_467);
        assert!(earlier < later);
    }

    #[test]
    fn atomic_write_replaces_content() {
        let dir = TestDir::new();
        let path = dir.path().join("nested").join("file.json");
        write_atomic(&path, b"one").expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), b"one");
        write_atomic(&path, b"two").expect("rewrite");
        assert_eq!(std::fs::read(&path).expect("read"), b"two");
        let leftovers: Vec<PathBuf> = std::fs::read_dir(path.parent().expect("parent"))
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn atomic_write_removes_stale_temp_files() {
        let dir = TestDir::new();
        let path = dir.path().join("target.sgf");
        let stale = dir.path().join(".target.sgf.999.tmp");
        let unrelated = dir.path().join("other.tmp");
        std::fs::write(&stale, b"stale").expect("write stale");
        std::fs::write(&unrelated, b"keep").expect("write unrelated");

        write_atomic(&path, b"fresh").expect("write");

        assert_eq!(std::fs::read(&path).expect("read"), b"fresh");
        assert!(!stale.exists(), "stale temp file should be removed");
        assert_eq!(std::fs::read(&unrelated).expect("read"), b"keep");
    }

    #[test]
    fn backup_path_appends_suffix() {
        assert_eq!(
            backup_path(Path::new("profile.json")),
            PathBuf::from("profile.json.bak")
        );
    }
}
