//! 本机档案与统计：`profile.json`。
//!
//! 只记录本机对局结果（按对手档位聚合），无账号、无遥测。写入采用临时文件
//! + 重命名；非法 JSON 会备份为 `.bak` 并以空档案继续，避免阻止启动。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::coach::CoachReport;
use crate::local_data;

/// 档案文件格式版本。
///
/// v2 增加复盘统计字段；v1 档案按默认值读取后自动升级。
pub const PROFILE_VERSION: u32 = 2;
/// 档案文件名。
pub const PROFILE_FILE: &str = "profile.json";

/// 单局结果（从人类视角）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Loss,
    Draw,
}

/// 某一对手档位的累计战绩。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpponentStats {
    #[serde(default)]
    pub games: u64,
    #[serde(default)]
    pub wins: u64,
    #[serde(default)]
    pub losses: u64,
    #[serde(default)]
    pub draws: u64,
}

/// 本机档案。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub games: u64,
    #[serde(default)]
    pub wins: u64,
    #[serde(default)]
    pub losses: u64,
    #[serde(default)]
    pub draws: u64,
    /// 按对手档位 id 聚合；热座对局不记录。
    #[serde(default)]
    pub opponents: BTreeMap<String, OpponentStats>,
    /// 最近一次对局的 Unix 秒数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played: Option<u64>,
    /// 复盘累计分析手数。
    #[serde(default)]
    pub review_moves: u64,
    /// 复盘准确率之和（每手 0–100 的准确率累加，除以 `review_moves` 得平均）。
    #[serde(default)]
    pub accuracy_sum: f64,
    /// 各错误类型累计次数，键为 [`crate::coach::ErrorKind::key`]。
    #[serde(default)]
    pub error_counts: BTreeMap<String, u64>,
    /// 错题重练尝试次数。
    #[serde(default)]
    pub practice_attempts: u64,
    /// 错题重练改对次数。
    #[serde(default)]
    pub practice_corrections: u64,
    /// 未知字段（可能来自更高版本），原样保留以避免跨版本丢数据。
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            version: PROFILE_VERSION,
            games: 0,
            wins: 0,
            losses: 0,
            draws: 0,
            opponents: BTreeMap::new(),
            last_played: None,
            review_moves: 0,
            accuracy_sum: 0.0,
            error_counts: BTreeMap::new(),
            practice_attempts: 0,
            practice_corrections: 0,
            extra: BTreeMap::new(),
        }
    }
}

/// 读取结果：档案与可选的恢复警告。
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileLoad {
    pub profile: Profile,
    pub warning: Option<String>,
}

impl Profile {
    /// 默认档案路径：`$WEIQI_CONFIG_DIR/profile.json`，否则平台配置目录。
    ///
    /// # Errors
    ///
    /// 平台没有约定配置目录时返回可读错误。
    pub fn default_path() -> Result<PathBuf, String> {
        local_data::data_dir().map(|dir| dir.join(PROFILE_FILE))
    }

    /// 从默认路径读取；缺失返回空档案。
    #[must_use]
    pub fn load() -> ProfileLoad {
        match Self::default_path() {
            Ok(path) => Self::load_from(&path),
            Err(err) => ProfileLoad {
                profile: Self::default(),
                warning: Some(format!("cannot resolve profile directory: {err}")),
            },
        }
    }

    /// 从指定路径读取；非法 JSON 备份为 `.bak` 后返回空档案。
    #[must_use]
    pub fn load_from(path: &Path) -> ProfileLoad {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return ProfileLoad {
                    profile: Self::default(),
                    warning: None,
                };
            }
            Err(err) => {
                return ProfileLoad {
                    profile: Self::default(),
                    warning: Some(format!("failed to read {}: {err}", path.display())),
                };
            }
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(mut profile) => {
                profile.normalize();
                ProfileLoad {
                    profile,
                    warning: None,
                }
            }
            Err(err) => {
                let backup = local_data::backup_path(path);
                let warning = match std::fs::rename(path, &backup) {
                    Ok(()) => format!(
                        "invalid profile {}, backed up to {}: {err}",
                        path.display(),
                        backup.display()
                    ),
                    Err(rename_err) => format!(
                        "invalid profile {}: {err}; failed to back up: {rename_err}",
                        path.display()
                    ),
                };
                ProfileLoad {
                    profile: Self::default(),
                    warning: Some(warning),
                }
            }
        }
    }

    /// 校验后写入默认路径。
    ///
    /// # Errors
    ///
    /// 写入失败时返回可读错误。
    pub fn save(&self) -> Result<(), String> {
        let path = Self::default_path()?;
        self.save_to(&path)
    }

    /// 用临时文件 + 重命名原子写入指定路径。
    ///
    /// # Errors
    ///
    /// 目录不可创建或写入失败时返回可读错误。
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|err| err.to_string())?;
        local_data::write_atomic(path, &data)
    }

    /// 记录一局结果；`opponent` 为 `None` 时只累加总数（热座）。
    pub fn record(&mut self, opponent: Option<&str>, outcome: Outcome, at: u64) {
        self.games += 1;
        match outcome {
            Outcome::Win => self.wins += 1,
            Outcome::Loss => self.losses += 1,
            Outcome::Draw => self.draws += 1,
        }
        if let Some(opponent) = opponent {
            let stats = self.opponents.entry(opponent.to_owned()).or_default();
            stats.games += 1;
            match outcome {
                Outcome::Win => stats.wins += 1,
                Outcome::Loss => stats.losses += 1,
                Outcome::Draw => stats.draws += 1,
            }
        }
        self.last_played = Some(at);
    }

    /// 胜率（不含平局）；没有对局时为 `None`。
    #[must_use]
    pub fn win_rate(&self) -> Option<f64> {
        let decided = self.wins + self.losses;
        if decided == 0 {
            None
        } else {
            Some(self.wins as f64 / decided as f64)
        }
    }

    /// 累计复盘分析手数后的平均准确率；没有复盘数据时为 `None`。
    #[must_use]
    pub fn average_accuracy(&self) -> Option<f64> {
        if self.review_moves == 0 {
            None
        } else {
            Some(self.accuracy_sum / self.review_moves as f64)
        }
    }

    /// 记录一份复盘教练报告；`analyzed_moves == 0` 时忽略。
    pub fn record_review(&mut self, report: &CoachReport) {
        if report.analyzed_moves == 0 {
            return;
        }
        let moves = report.analyzed_moves as u64;
        self.review_moves += moves;
        self.accuracy_sum += f64::from(report.accuracy) * report.analyzed_moves as f64;
        for (kind, count) in &report.counts {
            *self.error_counts.entry(kind.key().to_owned()).or_insert(0) += u64::from(*count);
        }
    }

    /// 记录一次错题重练尝试及其是否改对。
    pub fn record_practice(&mut self, corrected: bool) {
        self.practice_attempts += 1;
        if corrected {
            self.practice_corrections += 1;
        }
    }

    /// 人类可读的统计行：首行为总计，其后按对手档位排列。
    #[must_use]
    pub fn summary_lines(&self) -> Vec<String> {
        let has_games = self.games > 0;
        let has_review = self.review_moves > 0 || self.practice_attempts > 0;
        if !has_games && !has_review {
            return vec![String::from("no local games recorded yet")];
        }
        let mut lines = Vec::new();
        if has_games {
            let rate = self.win_rate().map_or_else(
                || String::from("n/a"),
                |rate| format!("{:.1}%", rate * 100.0),
            );
            lines.push(format!(
                "games {} | wins {} | losses {} | draws {} | win rate {rate}",
                self.games, self.wins, self.losses, self.draws
            ));
        }
        if let Some(last) = self.last_played {
            lines.push(format!("last played {}", local_data::format_utc(last)));
        }
        for (opponent, stats) in &self.opponents {
            lines.push(format!(
                "vs {opponent}: {} games, {}W {}L {}D",
                stats.games, stats.wins, stats.losses, stats.draws
            ));
        }
        if let Some(accuracy) = self.average_accuracy() {
            lines.push(format!(
                "review: {} moves analyzed | accuracy {:.1}%",
                self.review_moves, accuracy
            ));
        }
        if self.practice_attempts > 0 {
            lines.push(format!(
                "practice: {}/{} corrected",
                self.practice_corrections, self.practice_attempts
            ));
        }
        let mut errors: Vec<(&String, &u64)> = self
            .error_counts
            .iter()
            .filter(|(_, count)| **count > 0)
            .collect();
        errors.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
        if !errors.is_empty() {
            let top = errors
                .iter()
                .take(3)
                .map(|(kind, count)| format!("{kind} {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("common errors: {top}"));
        }
        lines
    }

    /// 修复自相矛盾的计数：`games` 以胜负平之和为准，并升级到当前版本。
    ///
    /// 更高版本的文件保留其 `version`，避免回写时降级丢失数据。
    fn normalize(&mut self) {
        self.games = self.wins + self.losses + self.draws;
        for stats in self.opponents.values_mut() {
            stats.games = stats.wins + stats.losses + stats.draws;
        }
        self.practice_corrections = self.practice_corrections.min(self.practice_attempts);
        self.version = self.version.max(PROFILE_VERSION);
    }
}

const fn default_version() -> u32 {
    PROFILE_VERSION
}

/// 复盘会话结束时归档教练报告与错题重练结果；无统计时不动磁盘。
///
/// 返回读取/保存过程中的警告，由调用方决定打印或显示。
#[must_use]
pub fn persist_review_session(
    report: Option<&CoachReport>,
    attempts: u64,
    corrections: u64,
) -> Vec<String> {
    if report.is_none() && attempts == 0 {
        return Vec::new();
    }
    let loaded = Profile::load();
    let mut warnings = Vec::new();
    if let Some(warning) = loaded.warning {
        warnings.push(warning);
    }
    let mut profile = loaded.profile;
    if let Some(report) = report {
        profile.record_review(report);
    }
    for index in 0..attempts {
        profile.record_practice(index < corrections);
    }
    if let Err(err) = profile.save() {
        warnings.push(format!("failed to save profile: {err}"));
    }
    warnings
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::coach::ErrorKind;

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "weiqi-profile-test-{}-{}",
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
    fn empty_profile_reports_no_games() {
        let profile = Profile::default();
        assert_eq!(profile.win_rate(), None);
        assert_eq!(profile.summary_lines(), vec!["no local games recorded yet"]);
    }

    #[test]
    fn records_totals_and_per_opponent_stats() {
        let mut profile = Profile::default();
        profile.record(Some("novice_20k"), Outcome::Win, 10);
        profile.record(Some("novice_20k"), Outcome::Loss, 20);
        profile.record(Some("dan_1d"), Outcome::Draw, 30);
        profile.record(None, Outcome::Win, 40);

        assert_eq!(profile.games, 4);
        assert_eq!((profile.wins, profile.losses, profile.draws), (2, 1, 1));
        assert_eq!(profile.last_played, Some(40));
        let novice = profile.opponents.get("novice_20k").expect("stats");
        assert_eq!(
            (novice.games, novice.wins, novice.losses, novice.draws),
            (2, 1, 1, 0)
        );
        assert!((profile.win_rate().expect("rate") - 2.0 / 3.0).abs() < 1e-9);
        assert!(profile.summary_lines()[0].contains("games 4"));
    }

    #[test]
    fn save_roundtrips_and_normalizes() {
        let dir = TestDir::new();
        let path = dir.path().join(PROFILE_FILE);
        let mut profile = Profile::default();
        profile.record(Some("kyu_10k"), Outcome::Win, 100);
        profile.save_to(&path).expect("save");

        let loaded = Profile::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.profile, profile);

        std::fs::write(&path, br#"{"games":99,"wins":2,"losses":1,"draws":0}"#).expect("write");
        let loaded = Profile::load_from(&path);
        assert_eq!(loaded.profile.games, 3);
    }

    #[test]
    fn invalid_json_is_backed_up() {
        let dir = TestDir::new();
        let path = dir.path().join(PROFILE_FILE);
        std::fs::write(&path, b"{ not json").expect("write");

        let loaded = Profile::load_from(&path);
        assert_eq!(loaded.profile, Profile::default());
        assert!(loaded.warning.expect("warning").contains("backed up"));
        assert!(!path.exists());
        assert!(dir.path().join(format!("{PROFILE_FILE}.bak")).exists());
    }

    #[test]
    fn v1_profile_upgrades_to_v2_defaults() {
        let dir = TestDir::new();
        let path = dir.path().join(PROFILE_FILE);
        std::fs::write(
            &path,
            br#"{"version":1,"games":2,"wins":1,"losses":1,"draws":0}"#,
        )
        .expect("write");

        let loaded = Profile::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.profile.version, PROFILE_VERSION);
        assert_eq!(PROFILE_VERSION, 2);
        assert_eq!(loaded.profile.games, 2);
        assert_eq!(loaded.profile.review_moves, 0);
        assert_eq!(loaded.profile.accuracy_sum, 0.0);
        assert!(loaded.profile.error_counts.is_empty());
        assert_eq!(loaded.profile.practice_attempts, 0);
        assert_eq!(loaded.profile.practice_corrections, 0);
    }

    #[test]
    fn preserves_unknown_fields_and_higher_version() {
        let dir = TestDir::new();
        let path = dir.path().join(PROFILE_FILE);
        std::fs::write(
            &path,
            br#"{"version":99,"games":2,"wins":1,"losses":1,"draws":0,"future_field":{"a":1}}"#,
        )
        .expect("write");

        let loaded = Profile::load_from(&path);
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.profile.version, 99);
        assert_eq!(
            loaded.profile.extra.get("future_field"),
            Some(&serde_json::json!({ "a": 1 }))
        );

        let serialized = serde_json::to_vec(&loaded.profile).expect("serialize");
        let reparsed: Profile = serde_json::from_slice(&serialized).expect("deserialize");
        assert_eq!(reparsed.version, 99);
        assert_eq!(
            reparsed.extra.get("future_field"),
            Some(&serde_json::json!({ "a": 1 }))
        );

        let mut profile = loaded.profile;
        profile.record(Some("kyu_10k"), Outcome::Win, 100);
        profile.save_to(&path).expect("save");

        let reloaded = Profile::load_from(&path);
        assert_eq!(reloaded.profile.version, 99);
        assert_eq!(reloaded.profile.games, 3);
        assert_eq!(
            reloaded.profile.extra.get("future_field"),
            Some(&serde_json::json!({ "a": 1 }))
        );
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("future_field"), "{text}");
    }

    #[test]
    fn persist_review_session_without_stats_is_a_noop() {
        assert!(persist_review_session(None, 0, 0).is_empty());
    }

    #[test]
    fn record_review_updates_accuracy_and_error_counts() {
        let mut profile = Profile::default();
        let report = CoachReport {
            accuracy: 80.0,
            analyzed_moves: 10,
            issues: Vec::new(),
            counts: BTreeMap::from([
                (ErrorKind::MissedCapture, 2u32),
                (ErrorKind::GeneralLoss, 1u32),
            ]),
        };
        profile.record_review(&report);
        assert_eq!(profile.review_moves, 10);
        assert!((profile.average_accuracy().expect("accuracy") - 80.0).abs() < 1e-9);
        assert_eq!(profile.error_counts.get("missed_capture"), Some(&2));
        assert_eq!(profile.error_counts.get("general_loss"), Some(&1));

        profile.record_practice(true);
        profile.record_practice(false);
        let lines = profile.summary_lines();
        assert!(
            lines.iter().any(|line| line.contains("accuracy 80.0%")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("missed_capture 2")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("practice: 1/2 corrected")),
            "{lines:?}"
        );
    }

    #[test]
    fn empty_review_report_does_not_change_profile() {
        let mut profile = Profile::default();
        profile.record_review(&CoachReport {
            accuracy: 100.0,
            analyzed_moves: 0,
            issues: Vec::new(),
            counts: BTreeMap::new(),
        });
        assert_eq!(profile, Profile::default());
    }
}
