//! 本地棋谱库：把完成的对局归档为 SGF 文件（`<data_dir>/games/`）。
//!
//! 归档文件是标准 FF[4] SGF，可用 `weiqi review` 或其他工具打开；`DT`、
//! `RE`、`PB`、`PW` 记录日期、结果与双方名称。目录本身即索引：列表通过
//! 扫描并解析文件获得，不维护可能漂移的索引文件。

use std::path::{Path, PathBuf};

use weiqi_core::sgf::{self, GameMetadata, GameRecord};
use weiqi_core::{Color, Score};

use crate::app_core::FinishReason;
use crate::local_data;

/// 本机人类玩家在 SGF 中的名字；对手档位写在另一方。
pub const HUMAN_PLAYER_NAME: &str = "Human";

/// 归档一局棋所需的上下文。
#[derive(Debug, Clone)]
pub struct ArchiveMeta<'a> {
    /// 人类执子颜色。
    pub human: Color,
    /// 对手档位 id；热座为 `None`。
    pub opponent: Option<&'a str>,
    /// SGF `RE` 结果串（如 `B+3.5`）。
    pub result: Option<&'a str>,
    /// 对局时间（Unix 秒）。
    pub played_at: u64,
}

/// 棋谱库条目（来自一次目录扫描）。
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryEntry {
    /// 文件名去掉 `.sgf` 后的 id。
    pub id: String,
    pub path: PathBuf,
    pub size: u8,
    pub komi: f32,
    pub moves: usize,
    pub result: Option<String>,
    pub opponent: Option<String>,
    /// 文件名中的 UTC 时间戳（`YYYY-MM-DDTHH-MM-SSZ`）。
    pub played_at: String,
}

/// 一局读取出的棋谱。
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryGame {
    pub id: String,
    pub path: PathBuf,
    /// 原始 SGF 文本。
    pub text: String,
    pub record: GameRecord,
    pub meta: GameMetadata,
}

impl LibraryGame {
    /// 与 [`LibraryEntry`] 一致的对手名。
    #[must_use]
    pub fn opponent(&self) -> Option<String> {
        opponent_from_meta(&self.meta)
    }
}

/// 默认棋谱库目录（`<data_dir>/games`）。
///
/// # Errors
///
/// 无法解析数据目录时返回可读错误。
pub fn default_dir() -> Result<PathBuf, String> {
    local_data::games_dir()
}

/// 归档一局棋，返回写入的条目。
///
/// # Errors
///
/// 目录不可创建、同名文件无法避让或写入失败时返回可读错误。
pub fn archive(
    dir: &Path,
    record: &GameRecord,
    meta: &ArchiveMeta<'_>,
) -> Result<LibraryEntry, String> {
    let (black_name, white_name) = player_names(meta);
    let metadata = GameMetadata {
        date: Some(local_data::date_utc(meta.played_at)),
        result: meta.result.map(str::to_owned),
        black_name: Some(black_name),
        white_name: Some(white_name),
    };
    let text = sgf::write_with_metadata(record, &metadata);
    let path = free_path(dir, &local_data::file_stamp(meta.played_at))?;
    local_data::write_atomic(&path, text.as_bytes())?;
    let id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| format!("invalid archive path '{}'", path.display()))?
        .to_owned();
    Ok(LibraryEntry {
        id,
        path,
        size: record.config.size,
        komi: record.config.komi,
        moves: record.moves.len(),
        result: metadata.result.clone(),
        opponent: opponent_from_meta(&metadata),
        played_at: local_data::date_utc(meta.played_at),
    })
}

/// 扫描棋谱库，按时间从新到旧返回条目；无法解析的文件跳过并给出警告。
#[must_use]
pub fn list(dir: &Path) -> (Vec<LibraryEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    let read_dir = match std::fs::read_dir(dir) {
        Ok(read_dir) => read_dir,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return (entries, warnings),
        Err(err) => {
            warnings.push(format!("failed to read {}: {err}", dir.display()));
            return (entries, warnings);
        }
    };
    for item in read_dir.filter_map(Result::ok) {
        let path = item.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("sgf") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned)
        else {
            warnings.push(format!("skipping {}: invalid file name", path.display()));
            continue;
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                warnings.push(format!("skipping {}: {err}", path.display()));
                continue;
            }
        };
        match weiqi_sgf::parse_with_metadata(&text) {
            Ok((record, meta)) => entries.push(LibraryEntry {
                id,
                path,
                size: record.config.size,
                komi: record.config.komi,
                moves: record.moves.len(),
                result: meta.result.clone(),
                opponent: opponent_from_meta(&meta),
                played_at: meta.date.clone().unwrap_or_default(),
            }),
            Err(err) => warnings.push(format!("skipping {}: {err}", path.display())),
        }
    }
    entries.sort_by(|left, right| right.id.cmp(&left.id));
    (entries, warnings)
}

/// 读取一局棋谱；`id` 可带或不带 `.sgf` 后缀。
///
/// # Errors
///
/// id 含非法字符、文件不存在、读取失败或 SGF 无法解析时返回可读错误。
pub fn read(dir: &Path, id: &str) -> Result<LibraryGame, String> {
    let stem = id.trim_end_matches(".sgf");
    let path = entry_path(dir, id)?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "no archived game '{stem}' in {}; run `weiqi library list` to see available ids",
                dir.display()
            ));
        }
        Err(err) => return Err(format!("failed to read {}: {err}", path.display())),
    };
    let (record, meta) = weiqi_sgf::parse_with_metadata(&text).map_err(|err| {
        format!(
            "invalid SGF in {}: {err}; the archive may be corrupt (run `weiqi library delete {stem}` to remove it)",
            path.display()
        )
    })?;
    Ok(LibraryGame {
        id: stem.to_owned(),
        path,
        text,
        record,
        meta,
    })
}

/// 删除一局棋谱。
///
/// # Errors
///
/// id 非法、文件不存在或删除失败时返回可读错误。
pub fn remove(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let path = entry_path(dir, id)?;
    std::fs::remove_file(&path)
        .map_err(|err| format!("failed to delete {}: {err}", path.display()))?;
    Ok(path)
}

/// SGF `RE` 结果串：`B+3.5`、`W+R`、`W+T`、`0`。
#[must_use]
pub fn result_string(winner: Option<Color>, reason: FinishReason, score: &Score) -> String {
    let Some(winner) = winner else {
        return String::from("0");
    };
    let marker = if winner == Color::Black { 'B' } else { 'W' };
    match reason {
        FinishReason::Resign => format!("{marker}+R"),
        FinishReason::Timeout => format!("{marker}+T"),
        FinishReason::Scored => {
            let diff = if winner == Color::Black {
                score.black - score.white
            } else {
                score.white - score.black
            };
            format!("{marker}+{diff:.1}")
        }
    }
}

fn player_names(meta: &ArchiveMeta<'_>) -> (String, String) {
    match (meta.opponent, meta.human) {
        (Some(opponent), Color::Black) => (HUMAN_PLAYER_NAME.to_owned(), opponent.to_owned()),
        (Some(opponent), Color::White) => (opponent.to_owned(), HUMAN_PLAYER_NAME.to_owned()),
        (None, _) => (String::from("Black"), String::from("White")),
    }
}

fn opponent_from_meta(meta: &GameMetadata) -> Option<String> {
    match (meta.black_name.as_deref(), meta.white_name.as_deref()) {
        (Some(black), Some(white)) if black == HUMAN_PLAYER_NAME => Some(white.to_owned()),
        (Some(black), Some(white)) if white == HUMAN_PLAYER_NAME => Some(black.to_owned()),
        _ => None,
    }
}

/// 解析条目路径，拒绝路径分隔符、`..` 与 Windows 保留设备名，避免越界访问。
fn entry_path(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let stem = id.trim_end_matches(".sgf");
    if stem.is_empty()
        || !stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || stem.contains("..")
    {
        return Err(format!("invalid game id '{id}'"));
    }
    let device = stem.split('.').next().unwrap_or(stem).to_ascii_uppercase();
    let reserved = matches!(
        device.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if reserved || stem.ends_with(['.', ' ']) {
        return Err(format!("invalid game id '{id}'"));
    }
    Ok(dir.join(format!("{stem}.sgf")))
}

/// 找到第一个不存在的归档路径；同一秒内多局时追加 `-2`、`-3`。
fn free_path(dir: &Path, stamp: &str) -> Result<PathBuf, String> {
    let base = dir.join(format!("{stamp}.sgf"));
    if !base.exists() {
        return Ok(base);
    }
    for suffix in 2..=u32::MAX {
        let candidate = dir.join(format!("{stamp}-{suffix}.sgf"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "cannot find a free file name for {stamp} in {}",
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use weiqi_core::{Color, GameConfig, Move, Point, Ruleset, handicap_points};

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-library-test-{}-{}",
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

    fn record() -> GameRecord {
        GameRecord::new(
            GameConfig::with_komi(9, 6.5).expect("config"),
            vec![
                Move::Play(Point::new(4, 4)),
                Move::Play(Point::new(4, 5)),
                Move::Pass,
            ],
        )
    }

    fn meta(human: Color, opponent: Option<&str>, at: u64) -> ArchiveMeta<'_> {
        ArchiveMeta {
            human,
            opponent,
            result: Some("B+3.5"),
            played_at: at,
        }
    }

    #[test]
    fn archive_list_read_and_remove_round_trip() {
        let dir = TestDir::new();
        let entry = archive(
            dir.path(),
            &record(),
            &meta(Color::Black, Some("novice_20k"), 1_795_824_000),
        )
        .expect("archive");
        assert_eq!(entry.id, "2026-11-28T00-00-00Z");
        assert_eq!(entry.moves, 3);
        assert_eq!(entry.result.as_deref(), Some("B+3.5"));
        assert_eq!(entry.opponent.as_deref(), Some("novice_20k"));

        let (entries, warnings) = list(dir.path());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(entries, vec![entry.clone()]);

        let game = read(dir.path(), &entry.id).expect("read");
        assert_eq!(game.record, record());
        assert_eq!(game.meta.result.as_deref(), Some("B+3.5"));
        assert_eq!(game.meta.date.as_deref(), Some("2026-11-28"));
        assert_eq!(game.meta.black_name.as_deref(), Some(HUMAN_PLAYER_NAME));
        assert_eq!(game.meta.white_name.as_deref(), Some("novice_20k"));
        assert_eq!(game.opponent().as_deref(), Some("novice_20k"));

        remove(dir.path(), &entry.id).expect("remove");
        assert!(!game.path.exists());
    }

    #[test]
    fn lists_japanese_handicap_archive() {
        let dir = TestDir::new();
        let record = GameRecord {
            config: GameConfig::with_komi(19, 6.5)
                .expect("config")
                .with_ruleset(Ruleset::Japanese)
                .with_handicap(3),
            moves: vec![Move::Play(Point::new(15, 15))],
            setup: handicap_points(19, 3)
                .into_iter()
                .map(|point| (point, Color::Black))
                .collect(),
            to_move: Color::White,
        };
        let entry = archive(
            dir.path(),
            &record,
            &meta(Color::White, Some("novice_20k"), 1_795_824_000),
        )
        .expect("archive");

        let (entries, warnings) = list(dir.path());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].moves, 1);

        let game = read(dir.path(), &entry.id).expect("read japanese handicap");
        assert_eq!(game.record, record);
        assert_eq!(game.record.config.ruleset, Ruleset::Japanese);
        assert_eq!(game.record.setup, record.setup);
        assert_eq!(game.record.to_move, Color::White);
    }

    #[test]
    fn same_second_games_do_not_overwrite() {
        let dir = TestDir::new();
        let first = archive(
            dir.path(),
            &record(),
            &meta(Color::Black, None, 1_795_824_000),
        )
        .expect("first");
        let second = archive(
            dir.path(),
            &record(),
            &meta(Color::White, None, 1_795_824_000),
        )
        .expect("second");
        assert_ne!(first.id, second.id);
        assert_eq!(second.id, "2026-11-28T00-00-00Z-2");
        let (entries, _) = list(dir.path());
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn list_skips_corrupt_files_with_warning() {
        let dir = TestDir::new();
        archive(
            dir.path(),
            &record(),
            &meta(Color::Black, None, 1_795_824_000),
        )
        .expect("archive");
        std::fs::write(dir.path().join("broken.sgf"), b"not sgf").expect("write");
        let (entries, warnings) = list(dir.path());
        assert_eq!(entries.len(), 1);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("broken.sgf"), "{}", warnings[0]);
    }

    #[test]
    fn read_rejects_path_traversal() {
        let dir = TestDir::new();
        assert!(read(dir.path(), "../secret").is_err());
        assert!(read(dir.path(), "a/b").is_err());
        assert!(read(dir.path(), "").is_err());
    }

    #[test]
    fn entry_path_rejects_windows_reserved_names() {
        let dir = Path::new("games");
        for id in [
            "CON", "con", "NUL", "aux", "COM1", "lpt9", "CON.sgf", "CON.",
        ] {
            assert!(entry_path(dir, id).is_err(), "{id} should be rejected");
        }
    }

    #[test]
    fn entry_path_accepts_names_resembling_reserved_devices() {
        let dir = Path::new("games");
        for id in ["console", "COM10", "game.1"] {
            let path = entry_path(dir, id).unwrap_or_else(|err| panic!("{id}: {err}"));
            assert_eq!(path, dir.join(format!("{id}.sgf")));
        }
    }

    #[test]
    fn read_errors_are_actionable() {
        let dir = TestDir::new();
        let missing = read(dir.path(), "2026-11-28T00-00-00Z").expect_err("missing id");
        assert!(missing.contains("no archived game"), "{missing}");
        assert!(missing.contains("library list"), "{missing}");

        std::fs::write(dir.path().join("broken.sgf"), b"not sgf").expect("write");
        let corrupt = read(dir.path(), "broken").expect_err("corrupt id");
        assert!(corrupt.contains("invalid SGF"), "{corrupt}");
        assert!(corrupt.contains("library delete broken"), "{corrupt}");
    }

    #[test]
    fn result_string_covers_reasons() {
        let score = Score {
            black: 90.5,
            white: 87.0,
            winner: Some(Color::Black),
            black_stones: 40,
            white_stones: 41,
            black_territory: 50,
            white_territory: 46,
            black_prisoners: 0,
            white_prisoners: 0,
        };
        assert_eq!(
            result_string(Some(Color::Black), FinishReason::Scored, &score),
            "B+3.5"
        );
        assert_eq!(
            result_string(Some(Color::White), FinishReason::Resign, &score),
            "W+R"
        );
        assert_eq!(
            result_string(Some(Color::Black), FinishReason::Timeout, &score),
            "B+T"
        );
        assert_eq!(result_string(None, FinishReason::Scored, &score), "0");
    }
}
