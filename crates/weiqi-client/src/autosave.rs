//! 本地自动存档：`autosave.json`，用于 `weiqi local --continue` 续局。
//!
//! 每次棋盘或时钟状态变化后写入（原子替换），终局归档后删除。文件包含
//! 棋盘尺寸/贴目、时间制、双方剩余时间、行棋方、执子颜色、对手档位与
//! 完整走子序列；恢复时重放并校验，损坏或过期版本会被忽略并提示。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use weiqi_core::{
    ClockSnapshot, Color, EndMode, GameClock, GameConfig, GameState, Move, PlayerClockView, Point,
    Ruleset, TimeControl, TimeSystem,
};

use crate::app_core::LocalSnapshot;
use crate::local_data;

/// 自动存档格式版本。
pub const AUTOSAVE_VERSION: u32 = 2;
/// 自动存档文件名。
pub const AUTOSAVE_FILE: &str = "autosave.json";

/// 恢复后可直接用于创建本地对局的完整状态。
#[derive(Debug, Clone)]
pub struct LoadedAutosave {
    pub config: GameConfig,
    pub control: TimeControl,
    pub game: GameState,
    pub clock: ClockSnapshot,
    /// 开局摆子（含让子）；`game` 已按此重建，此处保留供调用方校验/展示。
    pub setup: Vec<(Point, Color)>,
    pub human: Color,
    pub opponent: Option<String>,
    pub saved_at: u64,
}

/// 读取结果：存档与可选的恢复警告。
#[derive(Debug, Clone, PartialEq)]
pub struct AutosaveLoad {
    pub saved: Option<AutosaveFile>,
    pub warning: Option<String>,
}

/// `autosave.json` 顶层结构。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutosaveFile {
    #[serde(default = "default_version")]
    version: u32,
    saved_at: u64,
    size: u8,
    komi: f32,
    /// v1 存档没有该字段，缺省按中国规则迁移。
    #[serde(default)]
    ruleset: RulesetDto,
    /// v1 存档没有该字段，缺省立即结算迁移。
    #[serde(default)]
    end_mode: EndModeDto,
    #[serde(default)]
    handicap: u8,
    #[serde(default)]
    setup: Vec<SetupStoneDto>,
    /// v1 存档没有该字段，恢复时按 byoyomi 推断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_system: Option<TimeSystemDto>,
    #[serde(default)]
    main_ms: u64,
    #[serde(default)]
    byoyomi_ms: u64,
    #[serde(default)]
    periods: u32,
    black: ClockState,
    white: ClockState,
    to_move: ColorDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timed_out: Option<ColorDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opponent: Option<String>,
    human: ColorDto,
    moves: Vec<MoveDto>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum RulesetDto {
    #[default]
    Chinese,
    Japanese,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum EndModeDto {
    #[default]
    Immediate,
    AgreeDeadStones,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TimeSystemDto {
    None,
    Absolute,
    Byoyomi,
    Fischer,
    Canadian,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct SetupStoneDto {
    x: u8,
    y: u8,
    color: ColorDto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct ClockState {
    main_ms: u64,
    byoyomi_ms: u64,
    periods_left: u32,
    in_byoyomi: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ColorDto {
    Black,
    White,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "move", rename_all = "snake_case")]
enum MoveDto {
    Play { x: u8, y: u8 },
    Pass,
    Resign,
}

impl AutosaveFile {
    /// 从运行期快照构造存档。
    #[must_use]
    pub fn from_snapshot(snapshot: &LocalSnapshot, saved_at: u64) -> Self {
        Self {
            version: AUTOSAVE_VERSION,
            saved_at,
            size: snapshot.config.size,
            komi: snapshot.config.komi,
            ruleset: RulesetDto::from(snapshot.config.ruleset),
            end_mode: EndModeDto::from(snapshot.config.end_mode),
            handicap: snapshot.config.handicap,
            setup: snapshot
                .setup
                .iter()
                .map(|&(point, color)| SetupStoneDto {
                    x: point.x,
                    y: point.y,
                    color: ColorDto::from(color),
                })
                .collect(),
            time_system: Some(TimeSystemDto::from(snapshot.time_control.system)),
            main_ms: millis(snapshot.time_control.main),
            byoyomi_ms: millis(snapshot.time_control.byoyomi),
            periods: snapshot.time_control.periods,
            black: ClockState::from_view(snapshot.clock.black),
            white: ClockState::from_view(snapshot.clock.white),
            to_move: ColorDto::from(snapshot.clock.to_move),
            timed_out: snapshot.clock.timed_out.map(ColorDto::from),
            opponent: snapshot.opponent.clone(),
            human: ColorDto::from(snapshot.human),
            moves: snapshot.moves.iter().copied().map(MoveDto::from).collect(),
        }
    }

    /// 校验并恢复为可继续的对局；损坏、终局或版本不符时返回可读原因。
    ///
    /// # Errors
    ///
    /// 版本不支持、贴目非法、摆子或走子无法重放、对局已终局或时钟与棋盘
    /// 不一致时返回可读错误。
    pub fn restore(&self) -> Result<LoadedAutosave, String> {
        if self.version == 0 || self.version > AUTOSAVE_VERSION {
            return Err(format!(
                "unsupported autosave version {} (expected 1..={AUTOSAVE_VERSION})",
                self.version
            ));
        }
        if !self.komi.is_finite() || !(-100.0..=100.0).contains(&self.komi) {
            return Err(format!("invalid komi {} in autosave", self.komi));
        }
        if self.timed_out.is_some() {
            return Err(String::from("saved game ended by timeout"));
        }
        let config = GameConfig::with_komi(self.size, self.komi)
            .map_err(|err| err.to_string())?
            .with_ruleset(self.ruleset.into_ruleset())
            .with_end_mode(self.end_mode.into_end_mode())
            .with_handicap(self.handicap);
        let setup: Vec<(Point, Color)> = self
            .setup
            .iter()
            .map(|stone| (Point::new(stone.x, stone.y), stone.color.into_color()))
            .collect();
        let moves: Vec<Move> = self.moves.iter().copied().map(Move::from).collect();
        let game = replay_with_setup(config.clone(), &setup, &moves)?;
        if game.result().is_some() {
            return Err(String::from("saved game is already finished"));
        }
        let system = self
            .time_system
            .map(TimeSystemDto::into_time_system)
            .unwrap_or_else(|| {
                // v1 迁移：无主时限为不限时；有读秒周期为读秒制；否则为绝对限时。
                if self.main_ms == 0 {
                    TimeSystem::None
                } else if self.byoyomi_ms > 0 && self.periods > 0 {
                    TimeSystem::Byoyomi
                } else {
                    TimeSystem::Absolute
                }
            });
        let control = TimeControl {
            main: Duration::from_millis(self.main_ms),
            byoyomi: Duration::from_millis(self.byoyomi_ms),
            periods: self.periods,
            system,
        }
        .normalized();
        let clock = ClockSnapshot {
            to_move: self.to_move.into_color(),
            black: self.black.to_view(),
            white: self.white.to_view(),
            timed_out: None,
        };
        let restored = GameClock::restore(control, clock);
        if restored.to_move() != game.to_move() {
            return Err(String::from("saved clock does not match the board"));
        }
        Ok(LoadedAutosave {
            config,
            control,
            game,
            clock,
            setup,
            human: self.human.into_color(),
            opponent: self.opponent.clone(),
            saved_at: self.saved_at,
        })
    }

    /// 默认存档路径：`$WEIQI_CONFIG_DIR/autosave.json`，否则平台配置目录。
    ///
    /// # Errors
    ///
    /// 平台没有约定配置目录时返回可读错误。
    pub fn default_path() -> Result<PathBuf, String> {
        local_data::data_dir().map(|dir| dir.join(AUTOSAVE_FILE))
    }

    /// 从默认路径读取；缺失返回无存档。
    #[must_use]
    pub fn load() -> AutosaveLoad {
        match Self::default_path() {
            Ok(path) => Self::load_from(&path),
            Err(err) => AutosaveLoad {
                saved: None,
                warning: Some(format!("cannot resolve autosave directory: {err}")),
            },
        }
    }

    /// 从指定路径读取；非法 JSON 备份为 `.bak`，版本不符则忽略但保留文件。
    #[must_use]
    pub fn load_from(path: &Path) -> AutosaveLoad {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return AutosaveLoad {
                    saved: None,
                    warning: None,
                };
            }
            Err(err) => {
                return AutosaveLoad {
                    saved: None,
                    warning: Some(format!("failed to read {}: {err}", path.display())),
                };
            }
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(file) if (1..=AUTOSAVE_VERSION).contains(&file.version) => AutosaveLoad {
                saved: Some(file),
                warning: None,
            },
            Ok(file) => AutosaveLoad {
                saved: None,
                warning: Some(format!(
                    "autosave {} uses version {}; expected 1..={AUTOSAVE_VERSION}",
                    path.display(),
                    file.version
                )),
            },
            Err(err) => {
                let backup = local_data::backup_path(path);
                let warning = match std::fs::rename(path, &backup) {
                    Ok(()) => format!(
                        "invalid autosave {}, backed up to {}: {err}",
                        path.display(),
                        backup.display()
                    ),
                    Err(rename_err) => format!(
                        "invalid autosave {}: {err}; failed to back up: {rename_err}",
                        path.display()
                    ),
                };
                AutosaveLoad {
                    saved: None,
                    warning: Some(warning),
                }
            }
        }
    }

    /// 原子写入指定路径。
    ///
    /// # Errors
    ///
    /// 快照参数非法或写入失败时返回可读错误。
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if !self.komi.is_finite() || !(-100.0..=100.0).contains(&self.komi) {
            return Err(format!("invalid komi {} in autosave", self.komi));
        }
        let data = serde_json::to_vec_pretty(self).map_err(|err| err.to_string())?;
        local_data::write_atomic(path, &data)
    }

    /// 删除存档；文件不存在时返回 `Ok(false)`。
    ///
    /// # Errors
    ///
    /// 删除失败（非“不存在”）时返回可读错误。
    pub fn delete(path: &Path) -> Result<bool, String> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(format!("failed to delete {}: {err}", path.display())),
        }
    }
}

/// 从快照写入默认路径，时间戳取当前墙上时钟。
///
/// # Errors
///
/// 无法解析数据目录或写入失败时返回可读错误。
pub fn save(snapshot: &LocalSnapshot) -> Result<(), String> {
    let path = AutosaveFile::default_path()?;
    save_to(&path, snapshot, local_data::now_unix())
}

/// 从快照写入指定路径；`saved_at` 便于测试与展示。
///
/// # Errors
///
/// 快照参数非法或写入失败时返回可读错误。
pub fn save_to(path: &Path, snapshot: &LocalSnapshot, saved_at: u64) -> Result<(), String> {
    AutosaveFile::from_snapshot(snapshot, saved_at).save_to(path)
}

impl ClockState {
    fn from_view(view: PlayerClockView) -> Self {
        Self {
            main_ms: millis(view.main_left),
            byoyomi_ms: millis(view.byoyomi_left),
            periods_left: view.periods_left,
            in_byoyomi: view.in_byoyomi,
        }
    }

    fn to_view(self) -> PlayerClockView {
        PlayerClockView {
            main_left: Duration::from_millis(self.main_ms),
            byoyomi_left: Duration::from_millis(self.byoyomi_ms),
            periods_left: self.periods_left,
            in_byoyomi: self.in_byoyomi,
            unlimited: false,
        }
    }
}

impl ColorDto {
    fn from(color: Color) -> Self {
        match color {
            Color::Black => Self::Black,
            Color::White => Self::White,
        }
    }

    fn into_color(self) -> Color {
        match self {
            Self::Black => Color::Black,
            Self::White => Color::White,
        }
    }
}

impl From<Ruleset> for RulesetDto {
    fn from(ruleset: Ruleset) -> Self {
        match ruleset {
            Ruleset::Chinese => Self::Chinese,
            Ruleset::Japanese => Self::Japanese,
        }
    }
}

impl RulesetDto {
    fn into_ruleset(self) -> Ruleset {
        match self {
            Self::Chinese => Ruleset::Chinese,
            Self::Japanese => Ruleset::Japanese,
        }
    }
}

impl From<EndMode> for EndModeDto {
    fn from(end_mode: EndMode) -> Self {
        match end_mode {
            EndMode::Immediate => Self::Immediate,
            EndMode::AgreeDeadStones => Self::AgreeDeadStones,
        }
    }
}

impl EndModeDto {
    fn into_end_mode(self) -> EndMode {
        match self {
            Self::Immediate => EndMode::Immediate,
            Self::AgreeDeadStones => EndMode::AgreeDeadStones,
        }
    }
}

impl From<TimeSystem> for TimeSystemDto {
    fn from(system: TimeSystem) -> Self {
        match system {
            TimeSystem::None => Self::None,
            TimeSystem::Absolute => Self::Absolute,
            TimeSystem::Byoyomi => Self::Byoyomi,
            TimeSystem::Fischer => Self::Fischer,
            TimeSystem::Canadian => Self::Canadian,
        }
    }
}

impl TimeSystemDto {
    fn into_time_system(self) -> TimeSystem {
        match self {
            Self::None => TimeSystem::None,
            Self::Absolute => TimeSystem::Absolute,
            Self::Byoyomi => TimeSystem::Byoyomi,
            Self::Fischer => TimeSystem::Fischer,
            Self::Canadian => TimeSystem::Canadian,
        }
    }
}

/// 用开局摆子重建棋盘后重放走子；无摆子时退回普通重放。
fn replay_with_setup(
    config: GameConfig,
    setup: &[(Point, Color)],
    moves: &[Move],
) -> Result<GameState, String> {
    if setup.is_empty() {
        return GameState::replay(config, moves)
            .map_err(|err| format!("cannot replay saved moves: {err}"));
    }
    let black: Vec<Point> = setup
        .iter()
        .filter(|(_, color)| *color == Color::Black)
        .map(|(point, _)| *point)
        .collect();
    let white: Vec<Point> = setup
        .iter()
        .filter(|(_, color)| *color == Color::White)
        .map(|(point, _)| *point)
        .collect();
    // 让子局由黑方摆子、白方先走；无黑方摆子时按黑先处理。
    let to_move = if black.is_empty() {
        Color::Black
    } else {
        Color::White
    };
    let mut game = GameState::new_with_setup(config, &black, &white, to_move)
        .map_err(|err| format!("cannot restore saved setup: {err}"))?;
    for &mv in moves {
        game.play(mv)
            .map_err(|err| format!("cannot replay saved moves: {err}"))?;
    }
    Ok(game)
}

impl From<Move> for MoveDto {
    fn from(mv: Move) -> Self {
        match mv {
            Move::Play(point) => Self::Play {
                x: point.x,
                y: point.y,
            },
            Move::Pass => Self::Pass,
            Move::Resign => Self::Resign,
        }
    }
}

impl From<MoveDto> for Move {
    fn from(dto: MoveDto) -> Self {
        match dto {
            MoveDto::Play { x, y } => Self::Play(Point::new(x, y)),
            MoveDto::Pass => Self::Pass,
            MoveDto::Resign => Self::Resign,
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

const fn default_version() -> u32 {
    AUTOSAVE_VERSION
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
                "weiqi-autosave-test-{}-{}",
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

    fn snapshot(moves: Vec<Move>) -> LocalSnapshot {
        let control = TimeControl::byoyomi(Duration::from_secs(600), Duration::from_secs(30), 3);
        let mut clock = GameClock::new(control);
        clock.tick(Duration::from_secs(12));
        clock.apply_move();
        clock.tick(Duration::from_secs(5));
        clock.apply_move();
        LocalSnapshot {
            config: GameConfig::with_komi(9, 6.5).expect("config"),
            time_control: control,
            clock: clock.snapshot(),
            moves,
            setup: Vec::new(),
            human: Color::White,
            opponent: Some(String::from("novice_20k")),
        }
    }

    fn sample_snapshot() -> LocalSnapshot {
        snapshot(vec![Move::Play(Point::new(4, 4)), Move::Pass])
    }

    #[test]
    fn save_restore_round_trips() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        let snapshot = sample_snapshot();
        save_to(&path, &snapshot, 1_795_824_000).expect("save");

        let loaded = AutosaveFile::load_from(&path);
        assert_eq!(loaded.warning, None);
        let restored = loaded.saved.expect("saved").restore().expect("restore");
        assert_eq!(restored.config, snapshot.config);
        assert_eq!(restored.control, snapshot.time_control);
        assert_eq!(restored.game.history(), snapshot.moves.as_slice());
        assert_eq!(restored.clock, snapshot.clock);
        assert_eq!(restored.human, Color::White);
        assert_eq!(restored.opponent.as_deref(), Some("novice_20k"));
        assert_eq!(restored.saved_at, 1_795_824_000);
        assert_eq!(restored.game.move_number(), 2);
        assert!(restored.setup.is_empty());
    }

    fn handicap_fischer_snapshot() -> LocalSnapshot {
        let config = GameConfig::with_komi(9, 6.5)
            .expect("config")
            .with_ruleset(Ruleset::Japanese)
            .with_end_mode(EndMode::AgreeDeadStones)
            .with_handicap(2);
        let black_setup = [Point::new(2, 2), Point::new(6, 6)];
        let moves = vec![Move::Play(Point::new(3, 3)), Move::Play(Point::new(3, 4))];
        let mut game = GameState::new_with_setup(config.clone(), &black_setup, &[], Color::White)
            .expect("setup");
        for &mv in &moves {
            game.play(mv).expect("play");
        }
        let control = TimeControl::fischer(Duration::from_secs(300), Duration::from_secs(5));
        let mut clock = GameClock::new(control);
        clock.sync_to_move(Color::White);
        clock.tick(Duration::from_secs(10));
        clock.apply_move();
        clock.tick(Duration::from_secs(2));
        clock.sync_to_move(game.to_move());
        LocalSnapshot {
            config,
            time_control: control,
            clock: clock.snapshot(),
            moves,
            setup: game.setup().to_vec(),
            human: Color::White,
            opponent: None,
        }
    }

    #[test]
    fn v2_round_trips_ruleset_handicap_setup_and_fischer() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        let snapshot = handicap_fischer_snapshot();
        save_to(&path, &snapshot, 42).expect("save");

        let restored = AutosaveFile::load_from(&path)
            .saved
            .expect("saved")
            .restore()
            .expect("restore");
        assert_eq!(restored.config, snapshot.config);
        assert_eq!(restored.config.ruleset, Ruleset::Japanese);
        assert_eq!(restored.config.end_mode, EndMode::AgreeDeadStones);
        assert_eq!(restored.config.handicap, 2);
        assert_eq!(restored.control, snapshot.time_control);
        assert_eq!(restored.control.system, TimeSystem::Fischer);
        assert_eq!(restored.game.setup(), snapshot.setup.as_slice());
        assert_eq!(restored.game.history(), snapshot.moves.as_slice());
        assert_eq!(restored.clock, snapshot.clock);
        assert_eq!(restored.setup, snapshot.setup);
    }

    #[test]
    fn v1_autosave_is_migrated() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        let json = r#"{
            "version": 1,
            "saved_at": 7,
            "size": 9,
            "komi": 6.5,
            "main_ms": 600000,
            "byoyomi_ms": 30000,
            "periods": 3,
            "black": {"main_ms": 600000, "byoyomi_ms": 0, "periods_left": 3, "in_byoyomi": false},
            "white": {"main_ms": 600000, "byoyomi_ms": 0, "periods_left": 3, "in_byoyomi": false},
            "to_move": "black",
            "human": "black",
            "moves": []
        }"#;
        std::fs::write(&path, json).expect("write");

        let loaded = AutosaveFile::load_from(&path);
        assert_eq!(loaded.warning, None);
        let restored = loaded.saved.expect("saved").restore().expect("migrate");
        assert_eq!(restored.config.ruleset, Ruleset::Chinese);
        assert_eq!(restored.config.end_mode, EndMode::Immediate);
        assert_eq!(restored.config.handicap, 0);
        assert_eq!(restored.control.system, TimeSystem::Byoyomi);
        assert_eq!(restored.control.main, Duration::from_secs(600));
        assert!(restored.setup.is_empty());
        assert_eq!(restored.saved_at, 7);
    }

    #[test]
    fn v1_autosave_without_byoyomi_migrates_to_absolute() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        let json = r#"{
            "version": 1,
            "saved_at": 8,
            "size": 9,
            "komi": 6.5,
            "main_ms": 600000,
            "byoyomi_ms": 0,
            "periods": 0,
            "black": {"main_ms": 600000, "byoyomi_ms": 0, "periods_left": 0, "in_byoyomi": false},
            "white": {"main_ms": 600000, "byoyomi_ms": 0, "periods_left": 0, "in_byoyomi": false},
            "to_move": "black",
            "human": "black",
            "moves": []
        }"#;
        std::fs::write(&path, json).expect("write");

        let restored = AutosaveFile::load_from(&path)
            .saved
            .expect("saved")
            .restore()
            .expect("migrate");
        assert_eq!(restored.control.system, TimeSystem::Absolute);
        assert_eq!(restored.control.main, Duration::from_secs(600));

        let mut clock = GameClock::restore(restored.control, restored.clock);
        assert_eq!(
            clock.tick(Duration::from_secs(599)),
            weiqi_core::ClockEvent::Running
        );
        assert_eq!(
            clock.tick(Duration::from_secs(1)),
            weiqi_core::ClockEvent::Timeout {
                color: Color::Black
            }
        );
    }

    #[test]
    fn corrupt_setup_is_rejected() {
        let mut file = AutosaveFile::from_snapshot(&snapshot(Vec::new()), 1);
        file.setup = vec![
            SetupStoneDto {
                x: 0,
                y: 0,
                color: ColorDto::Black,
            },
            SetupStoneDto {
                x: 0,
                y: 0,
                color: ColorDto::White,
            },
        ];
        let error = file.restore().expect_err("duplicate setup");
        assert!(error.contains("setup"), "{error}");
    }

    #[test]
    fn delete_reports_missing_file() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        assert!(!AutosaveFile::delete(&path).expect("delete missing"));
        std::fs::write(&path, b"{}").expect("write");
        assert!(AutosaveFile::delete(&path).expect("delete"));
    }

    #[test]
    fn corrupt_file_is_backed_up() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        std::fs::write(&path, b"{ not json").expect("write");

        let loaded = AutosaveFile::load_from(&path);
        assert!(loaded.saved.is_none());
        assert!(loaded.warning.expect("warning").contains("backed up"));
        assert!(dir.path().join(format!("{AUTOSAVE_FILE}.bak")).exists());
    }

    #[test]
    fn unsupported_version_is_ignored_but_kept() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        let mut file = AutosaveFile::from_snapshot(&sample_snapshot(), 1);
        file.version = 99;
        file.save_to(&path).expect("save");

        let loaded = AutosaveFile::load_from(&path);
        assert!(loaded.saved.is_none());
        assert!(loaded.warning.expect("warning").contains("version 99"));
        assert!(path.exists());
    }

    #[test]
    fn finished_game_is_rejected() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        save_to(&path, &snapshot(vec![Move::Pass, Move::Pass]), 1).expect("save");
        let error = AutosaveFile::load_from(&path)
            .saved
            .expect("saved")
            .restore()
            .expect_err("finished game");
        assert!(error.contains("finished"), "{error}");
    }

    #[test]
    fn timed_out_game_is_rejected() {
        let mut snapshot = sample_snapshot();
        snapshot.clock.timed_out = Some(Color::Black);
        let file = AutosaveFile::from_snapshot(&snapshot, 1);
        let error = file.restore().expect_err("timed out");
        assert!(error.contains("timeout"), "{error}");
    }

    #[test]
    fn clock_board_mismatch_is_rejected() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        let mut file = AutosaveFile::from_snapshot(&sample_snapshot(), 1);
        file.to_move = ColorDto::from(Color::White);
        file.save_to(&path).expect("save");
        let error = AutosaveFile::load_from(&path)
            .saved
            .expect("saved")
            .restore()
            .expect_err("mismatch");
        assert!(error.contains("clock"), "{error}");
    }

    #[test]
    fn illegal_move_sequence_is_rejected() {
        let dir = TestDir::new();
        let path = dir.path().join(AUTOSAVE_FILE);
        save_to(
            &path,
            &snapshot(vec![
                Move::Play(Point::new(0, 0)),
                Move::Play(Point::new(0, 0)),
            ]),
            1,
        )
        .expect("save");
        let error = AutosaveFile::load_from(&path)
            .saved
            .expect("saved")
            .restore()
            .expect_err("illegal");
        assert!(error.contains("replay"), "{error}");
    }
}
