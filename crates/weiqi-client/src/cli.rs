//! 命令行参数、子命令与解析辅助函数。

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use weiqi_ai::AiLevel;
use weiqi_client::app_core::{Language, Theme};
use weiqi_client::engine_config::EngineBackend;
use weiqi_core::{Color, Ruleset, TimeControl, TimeSystem};
use weiqi_protocol::TimeControlDto;

#[derive(Debug, Parser)]
#[command(name = "weiqi", version, about = "无注册的纯 Rust 围棋 CLI/TUI 客户端")]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

/// 命令行 AI 难度，映射到 [`AiLevel`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum AiLevelArg {
    Easy,
    Normal,
    Hard,
}

impl AiLevelArg {
    pub(crate) fn level(self) -> AiLevel {
        match self {
            Self::Easy => AiLevel::Easy,
            Self::Normal => AiLevel::Normal,
            Self::Hard => AiLevel::Hard,
        }
    }
}

/// 人类执子颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum HumanColorArg {
    Black,
    White,
}

impl HumanColorArg {
    pub(crate) fn color(self) -> Color {
        match self {
            Self::Black => Color::Black,
            Self::White => Color::White,
        }
    }
}

/// 界面语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub(crate) enum LangArg {
    /// 中文（默认）。
    #[default]
    Zh,
    /// English.
    En,
}

impl LangArg {
    pub(crate) fn language(self) -> Language {
        match self {
            Self::Zh => Language::Zh,
            Self::En => Language::En,
        }
    }
}

/// 本地时间制。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum TimeSystemArg {
    /// 不限时。
    Unlimited,
    /// 绝对限时。
    Absolute,
    /// 主时限 + 读秒。
    Byoyomi,
    /// Fischer：每手加秒。
    Fischer,
    /// 加拿大制：每 N 手共享一段时限。
    Canadian,
}

impl TimeSystemArg {
    pub(crate) fn system(self) -> TimeSystem {
        match self {
            Self::Unlimited => TimeSystem::None,
            Self::Absolute => TimeSystem::Absolute,
            Self::Byoyomi => TimeSystem::Byoyomi,
            Self::Fischer => TimeSystem::Fischer,
            Self::Canadian => TimeSystem::Canadian,
        }
    }
}

/// 本地计分规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum RulesetArg {
    /// 中国规则（区域法）。
    Chinese,
    /// 日本规则（数目法）。
    Japanese,
}

impl RulesetArg {
    pub(crate) fn ruleset(self) -> Ruleset {
        match self {
            Self::Chinese => Ruleset::Chinese,
            Self::Japanese => Ruleset::Japanese,
        }
    }
}

/// 配色主题。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ThemeArg {
    /// 默认 256 色。
    Default,
    /// 高对比。
    HighContrast,
    /// 无色。
    NoColor,
}

impl ThemeArg {
    pub(crate) fn theme(self) -> Theme {
        match self {
            Self::Default => Theme::Default,
            Self::HighContrast => Theme::HighContrast,
            Self::NoColor => Theme::NoColor,
        }
    }
}

/// 引擎后端预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum EngineBackendArg {
    Cpu,
    Gpu,
}

impl EngineBackendArg {
    pub(crate) fn backend(self) -> EngineBackend {
        match self {
            Self::Cpu => EngineBackend::Cpu,
            Self::Gpu => EngineBackend::Gpu,
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Commands {
    /// 打印客户端版本与协议版本
    Version,
    /// 本机对局（可人机对弈）
    Local {
        /// 棋盘尺寸（5–19，常用 9/13/19）；未给时使用最近一次本地设置
        #[arg(long, value_parser = parse_local_board_size)]
        size: Option<u8>,
        /// 贴目；未给时使用最近一次本地设置
        #[arg(long)]
        komi: Option<f32>,
        /// 主时限（秒），0 表示不限时；未给时使用最近一次本地设置
        #[arg(long)]
        main_time: Option<u32>,
        /// 每次读秒时长（秒），0 表示无读秒；加拿大制下为每周期时长
        #[arg(long)]
        byoyomi: Option<u32>,
        /// 读秒次数（仅读秒制）
        #[arg(long)]
        periods: Option<u32>,
        /// 时间制；未指定时按设置或 --main-time/--byoyomi/--periods 推导
        #[arg(long, value_enum)]
        time_system: Option<TimeSystemArg>,
        /// Fischer 每手加秒（秒）
        #[arg(long)]
        increment: Option<u32>,
        /// 加拿大制每个周期的手数（子）
        #[arg(long)]
        stones_per_period: Option<u32>,
        /// 计分规则；未给时使用最近一次本地设置
        #[arg(long, value_enum)]
        ruleset: Option<RulesetArg>,
        /// 让子数（0–9）；未给时使用最近一次本地设置
        #[arg(long, value_parser = parse_handicap)]
        handicap: Option<u8>,
        /// 配色主题；未给时使用最近一次本地设置
        #[arg(long, value_enum)]
        theme: Option<ThemeArg>,
        /// 启用本地 AI 对手
        #[arg(long)]
        ai: bool,
        /// AI 难度（兼容旧参数，映射到内置档位）
        #[arg(long, value_enum, default_value_t = AiLevelArg::Normal)]
        ai_level: AiLevelArg,
        /// AI 随机种子
        #[arg(long, default_value_t = 0)]
        ai_seed: u64,
        /// 内置对手档位 id（例如 `novice_20k`、`dan_1d`）
        #[arg(long, value_name = "ID")]
        opponent: Option<String>,
        /// 列出内置对手档位后退出
        #[arg(long)]
        list_opponents: bool,
        /// 进入界面前用纯文本交互选择对手档位（需交互式终端）
        #[arg(long)]
        select_opponent: bool,
        /// 预筛选档位（仅配合 --select-opponent）：15k、5d、k（全部级位）、d（全部段位）、max
        #[arg(long, value_name = "FILTER")]
        rank: Option<String>,
        /// 人类执子颜色
        #[arg(long, value_enum, default_value_t = HumanColorArg::Black)]
        human_color: HumanColorArg,
        /// 默认 SGF 存档路径
        #[arg(long)]
        save: Option<PathBuf>,
        /// 外部 GTP 引擎命令；每个 argv 参数重复传一次，例如
        /// `--engine-cmd katago --engine-cmd gtp --engine-cmd -model --engine-cmd net.gz`
        #[arg(long, value_name = "ARG", action = clap::ArgAction::Append, allow_hyphen_values = true)]
        engine_cmd: Vec<String>,
        /// 继续上次未完成的本地对局（忽略棋盘、对手、时间与颜色参数）
        #[arg(long = "continue")]
        continue_game: bool,
        /// 界面语言；未给时使用最近一次本地设置
        #[arg(long, value_enum)]
        lang: Option<LangArg>,
        /// 跳过首次运行欢迎信息
        #[arg(long)]
        no_welcome: bool,
        /// 删除 settings.json 并重新进入首启向导
        #[arg(long)]
        reset_settings: bool,
    },
    /// 连接服务端进行联网对局
    Connect {
        /// 服务端地址；可写 `host:port`（默认 `ws://`）、`ws://host:port` 或完整路径
        #[arg(long)]
        server: String,
        /// 显示名（默认使用身份文件中的名字）
        #[arg(long)]
        name: Option<String>,
        /// 棋盘尺寸（9/13/19）
        #[arg(long, default_value_t = 19, value_parser = parse_board_size)]
        size: u8,
        /// 贴目
        #[arg(long, default_value_t = 7.5)]
        komi: f32,
        /// 主时限（秒），0 表示不限时
        #[arg(long, default_value_t = 0)]
        main_time: u32,
        /// 每次读秒时长（秒），0 表示无读秒
        #[arg(long, default_value_t = 0)]
        byoyomi: u32,
        /// 读秒次数
        #[arg(long, default_value_t = 0)]
        periods: u32,
    },
    /// 在进程内启动局域网房主：后台运行权威会话，本机作为玩家进入对局
    Host {
        /// 监听地址（默认 `0.0.0.0:8080`；`127.0.0.1:0` 表示由系统分配端口）
        #[arg(long, default_value = "0.0.0.0:8080")]
        bind: String,
        /// 显示名（默认使用身份文件中的名字）
        #[arg(long)]
        name: Option<String>,
        /// 棋盘尺寸（9/13/19）
        #[arg(long, default_value_t = 19, value_parser = parse_board_size)]
        size: u8,
        /// 贴目
        #[arg(long, default_value_t = 7.5)]
        komi: f32,
        /// 主时限（秒），0 表示不限时
        #[arg(long, default_value_t = 0)]
        main_time: u32,
        /// 每次读秒时长（秒），0 表示无读秒
        #[arg(long, default_value_t = 0)]
        byoyomi: u32,
        /// 读秒次数
        #[arg(long, default_value_t = 0)]
        periods: u32,
    },
    /// 复盘 / 打谱
    Review {
        /// 要复盘的 SGF 文件路径
        #[arg(long)]
        file: PathBuf,
        /// KataGo Analysis 引擎命令；每个 argv 参数重复传一次
        #[arg(long, value_name = "ARG", action = clap::ArgAction::Append, allow_hyphen_values = true)]
        analysis_cmd: Vec<String>,
        /// 界面语言
        #[arg(long, value_enum, default_value_t = LangArg::Zh)]
        lang: LangArg,
    },
    /// 管理本地 GTP 引擎配置（engines.json）
    Engine {
        #[command(subcommand)]
        command: EngineCommands,
    },
    /// 浏览本机棋谱库（完成的对局自动归档为 SGF）
    Library {
        #[command(subcommand)]
        command: LibraryCommands,
    },
    /// 显示本机档案与统计
    Profile,
    /// 查看或修改本地设置（settings.json）
    Settings {
        #[command(subcommand)]
        command: SettingsCommands,
    },
}

/// `weiqi settings` 的子命令。
#[derive(Debug, Subcommand)]
pub(crate) enum SettingsCommands {
    /// 显示当前设置与本机数据位置
    Show {
        /// 跳过首次运行欢迎信息
        #[arg(long)]
        no_welcome: bool,
    },
    /// 删除设置并重新运行首启向导
    Reset {
        /// 跳过向导，只删除设置
        #[arg(long)]
        no_wizard: bool,
        /// 向导语言
        #[arg(long, value_enum)]
        lang: Option<LangArg>,
    },
    /// 修改设置并原子保存
    Set {
        /// 棋盘尺寸（5–19）
        #[arg(long, value_parser = parse_local_board_size)]
        size: Option<u8>,
        /// 贴目
        #[arg(long)]
        komi: Option<f32>,
        /// 最近对手档位 id
        #[arg(long, value_name = "ID")]
        opponent: Option<String>,
        /// 棋盘坐标显示
        #[arg(long, value_enum)]
        coordinates: Option<ToggleArg>,
        /// 计分规则
        #[arg(long, value_enum)]
        ruleset: Option<RulesetArg>,
        /// 让子数（0–9）
        #[arg(long, value_parser = parse_handicap)]
        handicap: Option<u8>,
        /// 时间制
        #[arg(long, value_enum)]
        time_system: Option<TimeSystemArg>,
        /// 主时限（秒），0 表示不限时
        #[arg(long)]
        main_time: Option<u32>,
        /// 读秒/加拿大制周期时长（秒）
        #[arg(long)]
        byoyomi: Option<u32>,
        /// 读秒次数
        #[arg(long)]
        periods: Option<u32>,
        /// Fischer 每手加秒（秒）
        #[arg(long)]
        increment: Option<u32>,
        /// 加拿大制每周期手数
        #[arg(long)]
        stones_per_period: Option<u32>,
        /// 界面语言
        #[arg(long, value_enum)]
        language: Option<LangArg>,
        /// 配色主题
        #[arg(long, value_enum)]
        theme: Option<ThemeArg>,
        /// 最近使用的引擎记录名
        #[arg(long)]
        engine: Option<String>,
    },
}

/// 布尔开关的 CLI 取值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ToggleArg {
    On,
    Off,
}

impl ToggleArg {
    pub(crate) fn enabled(self) -> bool {
        matches!(self, Self::On)
    }
}

/// `weiqi library` 的子命令。
#[derive(Debug, Subcommand)]
pub(crate) enum LibraryCommands {
    /// 列出已归档棋谱（从新到旧）
    List,
    /// 显示一局棋谱的摘要与 SGF 文本
    Show {
        /// 棋谱 id（文件名去掉 `.sgf`）
        id: String,
    },
    /// 删除一局棋谱
    Delete {
        /// 棋谱 id（文件名去掉 `.sgf`）
        id: String,
    },
    /// 直接打开棋谱库中的一局进行复盘
    Review {
        /// 棋谱 id（文件名去掉 `.sgf`）
        id: String,
        /// KataGo Analysis 引擎命令；每个 argv 参数重复传一次
        #[arg(long, value_name = "ARG", action = clap::ArgAction::Append, allow_hyphen_values = true)]
        analysis_cmd: Vec<String>,
        /// 界面语言
        #[arg(long, value_enum, default_value_t = LangArg::Zh)]
        lang: LangArg,
    },
    /// 从某一手之前重下（错题重试；人类执该手颜色，不计档案、不写自动存档）
    Retry {
        /// 棋谱 id（文件名去掉 `.sgf`）
        id: String,
        /// 重下第 N 手（1 起）；棋盘回到第 N-1 手之后
        #[arg(long)]
        at: usize,
        /// 对手档位 id；默认沿用最近使用的 AI 对手
        #[arg(long)]
        opponent: Option<String>,
        /// AI 随机种子
        #[arg(long, default_value_t = 0)]
        seed: u64,
    },
}

/// `weiqi engine` 的子命令。
#[derive(Debug, Subcommand)]
pub(crate) enum EngineCommands {
    /// 列出已配置的本地引擎
    List,
    /// 在 WEIQI_ENGINE_PATH 与 PATH 中查找可用的引擎程序（不执行、不下载）
    Discover {
        /// 只显示该程序名（如 `katago`）
        #[arg(long)]
        name: Option<String>,
    },
    /// 添加一个本地 GTP 引擎（名称必须唯一）
    Add {
        /// 引擎名称，如 `katago`
        #[arg(long)]
        name: String,
        /// 引擎 argv；每个参数重复传一次，例如
        /// `--cmd katago --cmd gtp --cmd -model --cmd net.gz`
        #[arg(long = "cmd", value_name = "ARG", action = clap::ArgAction::Append, allow_hyphen_values = true)]
        cmd: Vec<String>,
        /// 模型文件路径；只用于校验与展示，不会自动加入 argv
        #[arg(long)]
        model: Option<PathBuf>,
        /// 后端预设
        #[arg(long, value_enum, default_value_t = EngineBackendArg::Cpu)]
        backend: EngineBackendArg,
        /// 搜索线程数默认值（1..=256）
        #[arg(long)]
        threads: Option<u16>,
        /// 访问次数默认值（1..=10000000）
        #[arg(long)]
        visits: Option<u32>,
        /// 单步时间上限毫秒（1..=600000）
        #[arg(long)]
        time_ms: Option<u32>,
        /// `playoutDoublingAdvantage`
        #[arg(long)]
        playout_doubling: Option<f32>,
        /// Human SL 档位（`rank_20k`…`rank_1k` 或 `rank_1d`…`rank_9d`）
        #[arg(long)]
        human_sl_profile: Option<String>,
        /// 添加后保持禁用
        #[arg(long)]
        disable: bool,
    },
    /// 删除一个本地引擎
    Remove {
        /// 要删除的引擎名称
        #[arg(long)]
        name: String,
    },
    /// 握手并试走一手，验证引擎可用
    Test {
        /// 要测试的引擎名称
        #[arg(long)]
        name: String,
        /// 棋盘尺寸（9/13/19）
        #[arg(long, default_value_t = 9, value_parser = parse_board_size)]
        size: u8,
        /// 贴目
        #[arg(long, default_value_t = 7.5)]
        komi: f32,
    },
    /// 列出随包 full 引擎包的许可、来源与第三方声明路径
    Licenses,
    /// 列出档位的估算等级、后端、预算与可用性
    Profiles,
    /// 校验/导入本地 full 引擎包，或显式 HTTPS 下载归档
    Setup {
        /// 导入本地 full 包目录（包含 engines/manifest.json）
        #[arg(long, conflicts_with_all = ["url", "verify"])]
        from_dir: Option<PathBuf>,
        /// 显式 HTTPS 下载 full 包归档；仅本次命令联网，需配合 --sha256 与 --name
        #[arg(long, requires_all = ["sha256", "name"], conflicts_with_all = ["from_dir", "verify"])]
        url: Option<String>,
        /// 期望的 SHA-256（64 位十六进制）
        #[arg(long, value_name = "HEX")]
        sha256: Option<String>,
        /// 引擎名称；也是下载子目录名
        #[arg(long)]
        name: Option<String>,
        /// 显式下载的根目录（默认 <配置目录>/downloads/<name>）
        #[arg(long, value_name = "DIR", conflicts_with_all = ["from_dir", "verify"])]
        dest: Option<PathBuf>,
        /// 只校验清单与所有文件哈希，不执行、不写入配置
        #[arg(long, conflicts_with_all = ["from_dir", "url"])]
        verify: Option<PathBuf>,
        /// 握手试走用的棋盘尺寸（9/13/19）
        #[arg(long, default_value_t = 9, value_parser = parse_board_size)]
        size: u8,
        /// 握手试走用的贴目
        #[arg(long, default_value_t = 7.5)]
        komi: f32,
    },
}

/// 校验命令行时间参数并转换为协议时间制。
///
/// `main_secs == 0` 表示不限时并忽略读秒参数；读秒必须与主时限搭配，
/// 且与服务器一致地限制读秒时长不超过 3600 秒、次数不超过 10。
pub(crate) fn resolve_time_control(
    main_secs: u32,
    byoyomi_secs: u32,
    periods: u32,
) -> Result<TimeControlDto> {
    if main_secs == 0 {
        return Ok(TimeControlDto::unlimited());
    }
    if byoyomi_secs == 0 && periods != 0 {
        bail!("--periods requires --byoyomi");
    }
    if byoyomi_secs > 3600 {
        bail!("--byoyomi must be at most 3600 seconds");
    }
    if periods > 10 {
        bail!("--periods must be at most 10");
    }
    Ok(TimeControlDto {
        main_secs,
        byoyomi_secs,
        periods,
    })
}

/// 校验本地时间参数并构造本地时间制。
///
/// 未显式指定时间制时沿用旧行为：无主时限为不限时、有读秒为读秒制、
/// 否则为绝对限时。
pub(crate) fn resolve_local_time_control(
    main_secs: u32,
    byoyomi_secs: u32,
    periods: u32,
    system: Option<TimeSystemArg>,
    increment_secs: u32,
    stones_per_period: u32,
) -> Result<TimeControl> {
    let system = system.unwrap_or(if main_secs == 0 {
        TimeSystemArg::Unlimited
    } else if byoyomi_secs > 0 {
        TimeSystemArg::Byoyomi
    } else {
        TimeSystemArg::Absolute
    });
    match system {
        TimeSystemArg::Unlimited => Ok(TimeControl::unlimited()),
        TimeSystemArg::Absolute => {
            if main_secs == 0 {
                bail!("--time-system absolute requires --main-time > 0");
            }
            if byoyomi_secs != 0 || periods != 0 {
                bail!("--time-system absolute does not take --byoyomi/--periods");
            }
            if increment_secs != 0 {
                bail!("--increment is only valid with --time-system fischer");
            }
            if stones_per_period != 0 {
                bail!("--stones-per-period is only valid with --time-system canadian");
            }
            Ok(TimeControl::absolute(Duration::from_secs(u64::from(
                main_secs,
            ))))
        }
        TimeSystemArg::Byoyomi => {
            if main_secs == 0 {
                bail!("--time-system byoyomi requires --main-time > 0");
            }
            if byoyomi_secs == 0 {
                bail!("--time-system byoyomi requires --byoyomi > 0");
            }
            if periods == 0 {
                bail!("--time-system byoyomi requires --periods > 0");
            }
            if increment_secs != 0 {
                bail!("--increment is only valid with --time-system fischer");
            }
            if stones_per_period != 0 {
                bail!("--stones-per-period is only valid with --time-system canadian");
            }
            Ok(TimeControl::byoyomi(
                Duration::from_secs(u64::from(main_secs)),
                Duration::from_secs(u64::from(byoyomi_secs)),
                periods,
            ))
        }
        TimeSystemArg::Fischer => {
            if main_secs == 0 {
                bail!("--time-system fischer requires --main-time > 0");
            }
            if increment_secs == 0 {
                bail!("--time-system fischer requires --increment > 0");
            }
            if byoyomi_secs != 0 || periods != 0 {
                bail!("--time-system fischer uses --increment, not --byoyomi/--periods");
            }
            if stones_per_period != 0 {
                bail!("--stones-per-period is only valid with --time-system canadian");
            }
            Ok(TimeControl::fischer(
                Duration::from_secs(u64::from(main_secs)),
                Duration::from_secs(u64::from(increment_secs)),
            ))
        }
        TimeSystemArg::Canadian => {
            if main_secs == 0 {
                bail!("--time-system canadian requires --main-time > 0");
            }
            if byoyomi_secs == 0 {
                bail!("--time-system canadian requires --byoyomi as the period time");
            }
            if stones_per_period == 0 {
                bail!("--time-system canadian requires --stones-per-period > 0");
            }
            if periods != 0 {
                bail!("--time-system canadian uses --stones-per-period, not --periods");
            }
            if increment_secs != 0 {
                bail!("--increment is only valid with --time-system fischer");
            }
            Ok(TimeControl::canadian(
                Duration::from_secs(u64::from(main_secs)),
                Duration::from_secs(u64::from(byoyomi_secs)),
                stones_per_period,
            ))
        }
    }
}

pub(crate) fn parse_board_size(value: &str) -> Result<u8, String> {
    let size: u8 = value
        .parse()
        .map_err(|_| format!("invalid board size '{value}': expected 9, 13 or 19"))?;
    match size {
        9 | 13 | 19 => Ok(size),
        _ => Err(format!("invalid board size {size}: expected 9, 13 or 19")),
    }
}

/// 本地棋盘尺寸：接受 5–19，常用 9/13/19。
pub(crate) fn parse_local_board_size(value: &str) -> Result<u8, String> {
    let size: u8 = value
        .parse()
        .map_err(|_| format!("invalid board size '{value}': expected 5..=19"))?;
    if (5..=19).contains(&size) {
        Ok(size)
    } else {
        Err(format!(
            "invalid board size {size}: expected 5..=19 (presets 9, 13, 19)"
        ))
    }
}

/// 让子数：0–9。
pub(crate) fn parse_handicap(value: &str) -> Result<u8, String> {
    let handicap: u8 = value
        .parse()
        .map_err(|_| format!("invalid handicap '{value}': expected 0..=9"))?;
    if handicap <= 9 {
        Ok(handicap)
    } else {
        Err(format!("invalid handicap {handicap}: expected 0..=9"))
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    #[test]
    fn parses_version_command() {
        let cli = Cli::try_parse_from(["weiqi", "version"]).expect("parse version");
        assert!(matches!(cli.command, Commands::Version));
    }

    #[test]
    fn parses_settings_show_and_set() {
        let cli = Cli::try_parse_from(["weiqi", "settings", "show"]).expect("parse settings show");
        assert!(matches!(
            cli.command,
            Commands::Settings {
                command: SettingsCommands::Show { .. }
            }
        ));

        let cli = Cli::try_parse_from([
            "weiqi",
            "settings",
            "set",
            "--size",
            "13",
            "--komi",
            "5.5",
            "--opponent",
            "novice_20k",
            "--coordinates",
            "off",
            "--ruleset",
            "japanese",
            "--handicap",
            "2",
            "--time-system",
            "fischer",
            "--main-time",
            "300",
            "--increment",
            "5",
            "--language",
            "en",
            "--theme",
            "no-color",
            "--engine",
            "katago",
        ])
        .expect("parse settings set");
        match cli.command {
            Commands::Settings {
                command:
                    SettingsCommands::Set {
                        size,
                        komi,
                        opponent,
                        coordinates,
                        ruleset,
                        handicap,
                        time_system,
                        main_time,
                        increment,
                        language,
                        theme,
                        engine,
                        ..
                    },
            } => {
                assert_eq!(size, Some(13));
                assert!((komi.expect("komi") - 5.5).abs() < f32::EPSILON);
                assert_eq!(opponent.as_deref(), Some("novice_20k"));
                assert_eq!(coordinates, Some(ToggleArg::Off));
                assert_eq!(ruleset, Some(RulesetArg::Japanese));
                assert_eq!(handicap, Some(2));
                assert_eq!(time_system, Some(TimeSystemArg::Fischer));
                assert_eq!(main_time, Some(300));
                assert_eq!(increment, Some(5));
                assert_eq!(language, Some(LangArg::En));
                assert_eq!(theme, Some(ThemeArg::NoColor));
                assert_eq!(engine.as_deref(), Some("katago"));
            }
            other => panic!("expected settings set, got {other:?}"),
        }

        assert!(Cli::try_parse_from(["weiqi", "settings", "set", "--size", "10"]).is_ok());
        assert!(Cli::try_parse_from(["weiqi", "settings", "set", "--size", "4"]).is_err());
        assert!(
            Cli::try_parse_from(["weiqi", "settings", "set", "--coordinates", "maybe"]).is_err()
        );
    }

    #[test]
    fn local_size_and_komi_are_optional() {
        let cli = Cli::try_parse_from(["weiqi", "local"]).expect("parse local");
        match cli.command {
            Commands::Local { size, komi, .. } => {
                assert_eq!(size, None);
                assert_eq!(komi, None);
            }
            other => panic!("expected Local, got {other:?}"),
        }

        let cli = Cli::try_parse_from(["weiqi", "local", "--size", "9", "--komi", "6.5"])
            .expect("parse local with size and komi");
        match cli.command {
            Commands::Local { size, komi, .. } => {
                assert_eq!(size, Some(9));
                assert!((komi.expect("komi") - 6.5).abs() < f32::EPSILON);
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn parses_local_select_opponent_with_rank_filter() {
        let cli = Cli::try_parse_from(["weiqi", "local", "--select-opponent", "--rank", "15k"])
            .expect("parse local selector");
        match cli.command {
            Commands::Local {
                select_opponent,
                rank,
                ..
            } => {
                assert!(select_opponent);
                assert_eq!(rank.as_deref(), Some("15k"));
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn parses_local_time_control_flags() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "local",
            "--size",
            "9",
            "--main-time",
            "600",
            "--byoyomi",
            "30",
            "--periods",
            "3",
        ])
        .expect("parse local with clocks");
        match cli.command {
            Commands::Local {
                main_time,
                byoyomi,
                periods,
                ..
            } => {
                assert_eq!(main_time, Some(600));
                assert_eq!(byoyomi, Some(30));
                assert_eq!(periods, Some(3));
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn parses_connect_time_control_flags() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "connect",
            "--server",
            "ws://127.0.0.1:8080",
            "--main-time",
            "300",
            "--byoyomi",
            "20",
            "--periods",
            "5",
        ])
        .expect("parse connect with clocks");
        match cli.command {
            Commands::Connect {
                main_time,
                byoyomi,
                periods,
                ..
            } => {
                assert_eq!(main_time, 300);
                assert_eq!(byoyomi, 20);
                assert_eq!(periods, 5);
            }
            other => panic!("expected Connect, got {other:?}"),
        }
    }

    #[test]
    fn resolve_time_control_ignores_byoyomi_without_main_time() {
        let dto = resolve_time_control(0, 30, 3).expect("unlimited");
        assert_eq!(dto, TimeControlDto::unlimited());
    }

    #[test]
    fn resolve_time_control_rejects_periods_without_byoyomi() {
        assert!(resolve_time_control(600, 0, 3).is_err());
    }

    #[test]
    fn resolve_time_control_accepts_valid_setup() {
        let dto = resolve_time_control(600, 30, 3).expect("valid");
        assert_eq!(
            dto,
            TimeControlDto {
                main_secs: 600,
                byoyomi_secs: 30,
                periods: 3,
            }
        );
    }

    #[test]
    fn resolve_time_control_enforces_server_limits() {
        assert!(resolve_time_control(600, 3601, 3).is_err());
        assert!(resolve_time_control(600, 30, 11).is_err());
    }

    #[test]
    fn parses_local_extended_time_flags() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "local",
            "--time-system",
            "fischer",
            "--main-time",
            "300",
            "--increment",
            "5",
        ])
        .expect("parse extended clocks");
        match cli.command {
            Commands::Local {
                time_system,
                increment,
                ..
            } => {
                assert_eq!(time_system, Some(TimeSystemArg::Fischer));
                assert_eq!(increment, Some(5));
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn resolve_local_time_control_supports_all_systems() {
        assert_eq!(
            resolve_local_time_control(0, 0, 0, None, 0, 0).expect("unlimited"),
            TimeControl::unlimited()
        );
        assert_eq!(
            resolve_local_time_control(600, 0, 0, None, 0, 0).expect("absolute"),
            TimeControl::absolute(Duration::from_secs(600))
        );
        assert_eq!(
            resolve_local_time_control(600, 30, 3, None, 0, 0).expect("byoyomi"),
            TimeControl::byoyomi(Duration::from_secs(600), Duration::from_secs(30), 3)
        );
        assert_eq!(
            resolve_local_time_control(300, 0, 0, Some(TimeSystemArg::Fischer), 5, 0)
                .expect("fischer"),
            TimeControl::fischer(Duration::from_secs(300), Duration::from_secs(5))
        );
        assert_eq!(
            resolve_local_time_control(600, 30, 0, Some(TimeSystemArg::Canadian), 0, 20)
                .expect("canadian"),
            TimeControl::canadian(Duration::from_secs(600), Duration::from_secs(30), 20)
        );
    }

    #[test]
    fn resolve_local_time_control_rejects_invalid_combinations() {
        assert!(resolve_local_time_control(300, 0, 0, Some(TimeSystemArg::Fischer), 0, 0).is_err());
        assert!(
            resolve_local_time_control(600, 30, 0, Some(TimeSystemArg::Canadian), 0, 0).is_err()
        );
        assert!(
            resolve_local_time_control(600, 30, 0, Some(TimeSystemArg::Byoyomi), 0, 0).is_err()
        );
        assert!(
            resolve_local_time_control(600, 0, 0, Some(TimeSystemArg::Absolute), 5, 0).is_err()
        );
        assert_eq!(
            resolve_local_time_control(0, 30, 3, Some(TimeSystemArg::Unlimited), 5, 20)
                .expect("unlimited ignores others"),
            TimeControl::unlimited()
        );
    }

    #[test]
    fn parses_local_reset_settings_flag() {
        let cli = Cli::try_parse_from(["weiqi", "local", "--reset-settings"])
            .expect("parse reset settings");
        match cli.command {
            Commands::Local { reset_settings, .. } => assert!(reset_settings),
            other => panic!("expected Local, got {other:?}"),
        }
        let cli = Cli::try_parse_from(["weiqi", "local"]).expect("parse local");
        match cli.command {
            Commands::Local { reset_settings, .. } => assert!(!reset_settings),
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn parses_settings_reset() {
        let cli = Cli::try_parse_from(["weiqi", "settings", "reset"]).expect("parse reset");
        match cli.command {
            Commands::Settings {
                command: SettingsCommands::Reset { no_wizard, lang },
            } => {
                assert!(!no_wizard);
                assert_eq!(lang, None);
            }
            other => panic!("expected settings reset, got {other:?}"),
        }
        let cli =
            Cli::try_parse_from(["weiqi", "settings", "reset", "--no-wizard", "--lang", "en"])
                .expect("parse reset options");
        match cli.command {
            Commands::Settings {
                command: SettingsCommands::Reset { no_wizard, lang },
            } => {
                assert!(no_wizard);
                assert_eq!(lang, Some(LangArg::En));
            }
            other => panic!("expected settings reset, got {other:?}"),
        }
    }

    #[test]
    fn parses_connect_with_server() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "connect",
            "--server",
            "ws://127.0.0.1:8080",
            "--name",
            "alice",
        ])
        .expect("parse connect");
        match cli.command {
            Commands::Connect { server, name, .. } => {
                assert_eq!(server, "ws://127.0.0.1:8080");
                assert_eq!(name.as_deref(), Some("alice"));
            }
            other => panic!("expected Connect, got {other:?}"),
        }
    }

    #[test]
    fn parses_host_with_defaults_and_overrides() {
        let cli = Cli::try_parse_from(["weiqi", "host"]).expect("parse host");
        match cli.command {
            Commands::Host {
                bind,
                name,
                size,
                komi,
                main_time,
                byoyomi,
                periods,
            } => {
                assert_eq!(bind, "0.0.0.0:8080");
                assert!(name.is_none());
                assert_eq!(size, 19);
                assert!((komi - 7.5).abs() < f32::EPSILON);
                assert_eq!((main_time, byoyomi, periods), (0, 0, 0));
            }
            other => panic!("expected Host, got {other:?}"),
        }

        let cli = Cli::try_parse_from([
            "weiqi",
            "host",
            "--bind",
            "127.0.0.1:0",
            "--name",
            "owner",
            "--size",
            "9",
            "--komi",
            "5.5",
            "--main-time",
            "60",
        ])
        .expect("parse host overrides");
        match cli.command {
            Commands::Host {
                bind,
                name,
                size,
                komi,
                main_time,
                ..
            } => {
                assert_eq!(bind, "127.0.0.1:0");
                assert_eq!(name.as_deref(), Some("owner"));
                assert_eq!(size, 9);
                assert!((komi - 5.5).abs() < f32::EPSILON);
                assert_eq!(main_time, 60);
            }
            other => panic!("expected Host, got {other:?}"),
        }

        assert!(Cli::try_parse_from(["weiqi", "host", "--bind"]).is_err());
        assert!(Cli::try_parse_from(["weiqi", "host", "--size", "18"]).is_err());
    }

    #[test]
    fn rejects_invalid_board_size() {
        assert!(Cli::try_parse_from(["weiqi", "local", "--size", "10"]).is_ok());
        assert!(Cli::try_parse_from(["weiqi", "local", "--size", "4"]).is_err());
        assert!(Cli::try_parse_from(["weiqi", "local", "--size", "20"]).is_err());
        assert!(
            Cli::try_parse_from(["weiqi", "connect", "--server", "ws://x", "--size", "18"])
                .is_err()
        );
    }

    #[test]
    fn parses_local_ai_flags() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "local",
            "--ai",
            "--ai-level",
            "hard",
            "--ai-seed",
            "7",
            "--human-color",
            "white",
            "--save",
            "out.sgf",
        ])
        .expect("parse local ai flags");
        match cli.command {
            Commands::Local {
                ai,
                ai_level,
                ai_seed,
                human_color,
                save,
                ..
            } => {
                assert!(ai);
                assert_eq!(ai_level, AiLevelArg::Hard);
                assert_eq!(ai_seed, 7);
                assert_eq!(human_color, HumanColorArg::White);
                assert_eq!(save, Some(PathBuf::from("out.sgf")));
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn local_ai_flags_have_defaults() {
        let cli = Cli::try_parse_from(["weiqi", "local"]).expect("parse local defaults");
        match cli.command {
            Commands::Local {
                ai,
                ai_level,
                ai_seed,
                opponent,
                list_opponents,
                human_color,
                save,
                engine_cmd,
                ..
            } => {
                assert!(!ai);
                assert_eq!(ai_level, AiLevelArg::Normal);
                assert_eq!(ai_seed, 0);
                assert_eq!(opponent, None);
                assert!(!list_opponents);
                assert_eq!(human_color, HumanColorArg::Black);
                assert_eq!(save, None);
                assert!(engine_cmd.is_empty());
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_ai_level() {
        assert!(Cli::try_parse_from(["weiqi", "local", "--ai-level", "impossible"]).is_err());
    }

    #[test]
    fn parses_local_continue_flag() {
        let cli = Cli::try_parse_from(["weiqi", "local", "--continue"]).expect("parse continue");
        match cli.command {
            Commands::Local { continue_game, .. } => assert!(continue_game),
            other => panic!("expected Local, got {other:?}"),
        }
        let cli = Cli::try_parse_from(["weiqi", "local"]).expect("parse local");
        match cli.command {
            Commands::Local { continue_game, .. } => assert!(!continue_game),
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn parses_library_commands() {
        let cli = Cli::try_parse_from(["weiqi", "library", "list"]).expect("parse list");
        assert!(matches!(
            cli.command,
            Commands::Library {
                command: LibraryCommands::List
            }
        ));

        let cli = Cli::try_parse_from(["weiqi", "library", "show", "2026-11-28T00-00-00Z"])
            .expect("parse show");
        match cli.command {
            Commands::Library {
                command: LibraryCommands::Show { id },
            } => assert_eq!(id, "2026-11-28T00-00-00Z"),
            other => panic!("expected library show, got {other:?}"),
        }

        let cli = Cli::try_parse_from(["weiqi", "library", "delete", "abc"]).expect("parse delete");
        assert!(matches!(
            cli.command,
            Commands::Library {
                command: LibraryCommands::Delete { .. }
            }
        ));

        let cli = Cli::try_parse_from([
            "weiqi",
            "library",
            "review",
            "abc",
            "--analysis-cmd",
            "katago",
            "--analysis-cmd",
            "analysis",
            "--lang",
            "en",
        ])
        .expect("parse review");
        match cli.command {
            Commands::Library {
                command:
                    LibraryCommands::Review {
                        id,
                        analysis_cmd,
                        lang,
                    },
            } => {
                assert_eq!(id, "abc");
                assert_eq!(analysis_cmd, ["katago", "analysis"]);
                assert_eq!(lang.language(), Language::En);
            }
            other => panic!("expected library review, got {other:?}"),
        }
        let cli = Cli::try_parse_from(["weiqi", "library", "review", "abc"]).expect("parse review");
        match cli.command {
            Commands::Library {
                command: LibraryCommands::Review { lang, .. },
            } => assert_eq!(lang.language(), Language::Zh),
            other => panic!("expected library review, got {other:?}"),
        }
        assert!(Cli::try_parse_from(["weiqi", "library", "review"]).is_err());

        let cli = Cli::try_parse_from([
            "weiqi",
            "library",
            "retry",
            "abc",
            "--at",
            "12",
            "--opponent",
            "kyu_10k",
        ])
        .expect("parse retry");
        match cli.command {
            Commands::Library {
                command:
                    LibraryCommands::Retry {
                        id,
                        at,
                        opponent,
                        seed,
                    },
            } => {
                assert_eq!(id, "abc");
                assert_eq!(at, 12);
                assert_eq!(opponent.as_deref(), Some("kyu_10k"));
                assert_eq!(seed, 0);
            }
            other => panic!("expected library retry, got {other:?}"),
        }
        assert!(Cli::try_parse_from(["weiqi", "library", "retry", "abc"]).is_err());

        assert!(Cli::try_parse_from(["weiqi", "library", "show"]).is_err());
    }

    #[test]
    fn parses_profile_command() {
        let cli = Cli::try_parse_from(["weiqi", "profile"]).expect("parse profile");
        assert!(matches!(cli.command, Commands::Profile));
    }

    #[test]
    fn parses_local_opponent_and_list_opponents() {
        let cli =
            Cli::try_parse_from(["weiqi", "local", "--opponent", "dan_1d", "--list-opponents"])
                .expect("parse opponent");
        match cli.command {
            Commands::Local {
                opponent,
                list_opponents,
                ..
            } => {
                assert_eq!(opponent.as_deref(), Some("dan_1d"));
                assert!(list_opponents);
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn parses_review_file() {
        let cli =
            Cli::try_parse_from(["weiqi", "review", "--file", "game.sgf"]).expect("parse review");
        match cli.command {
            Commands::Review {
                file, analysis_cmd, ..
            } => {
                assert_eq!(file, PathBuf::from("game.sgf"));
                assert!(analysis_cmd.is_empty());
            }
            other => panic!("expected Review, got {other:?}"),
        }
    }

    #[test]
    fn parses_engine_command_as_repeated_argv() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "local",
            "--ai",
            "--engine-cmd",
            "katago",
            "--engine-cmd",
            "gtp",
            "--engine-cmd",
            "-model",
            "--engine-cmd",
            "net.gz",
            "--save",
            "out.sgf",
        ])
        .expect("parse engine command");
        match cli.command {
            Commands::Local {
                engine_cmd, save, ..
            } => {
                assert_eq!(engine_cmd, ["katago", "gtp", "-model", "net.gz"]);
                assert_eq!(save, Some(PathBuf::from("out.sgf")));
            }
            other => panic!("expected Local, got {other:?}"),
        }
    }

    #[test]
    fn parses_language_flag_for_local_and_review() {
        let local = Cli::try_parse_from(["weiqi", "local", "--lang", "en"]).expect("parse local");
        match local.command {
            Commands::Local { lang, .. } => {
                assert_eq!(lang.map(LangArg::language), Some(Language::En));
            }
            other => panic!("expected Local, got {other:?}"),
        }
        let default_local = Cli::try_parse_from(["weiqi", "local"]).expect("parse local");
        match default_local.command {
            Commands::Local { lang, .. } => assert_eq!(lang, None),
            other => panic!("expected Local, got {other:?}"),
        }
        let review = Cli::try_parse_from(["weiqi", "review", "--file", "g.sgf", "--lang", "en"])
            .expect("parse review");
        match review.command {
            Commands::Review { lang, .. } => assert_eq!(lang.language(), Language::En),
            other => panic!("expected Review, got {other:?}"),
        }
    }

    #[test]
    fn parses_analysis_command_as_repeated_argv() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "review",
            "--file",
            "game.sgf",
            "--analysis-cmd",
            "katago",
            "--analysis-cmd",
            "analysis",
            "--analysis-cmd",
            "-config",
            "--analysis-cmd",
            "gtp.cfg",
        ])
        .expect("parse analysis command");
        match cli.command {
            Commands::Review { analysis_cmd, .. } => {
                assert_eq!(analysis_cmd, ["katago", "analysis", "-config", "gtp.cfg"]);
            }
            other => panic!("expected Review, got {other:?}"),
        }
    }

    #[test]
    fn parses_engine_list() {
        let cli = Cli::try_parse_from(["weiqi", "engine", "list"]).expect("parse engine list");
        assert!(matches!(
            cli.command,
            Commands::Engine {
                command: EngineCommands::List
            }
        ));
    }

    #[test]
    fn parses_engine_discover() {
        let cli = Cli::try_parse_from(["weiqi", "engine", "discover", "--name", "katago"])
            .expect("parse engine discover");
        let Commands::Engine {
            command: EngineCommands::Discover { name },
        } = cli.command
        else {
            panic!("expected engine discover");
        };
        assert_eq!(name.as_deref(), Some("katago"));

        let cli = Cli::try_parse_from(["weiqi", "engine", "discover"]).expect("parse discover");
        assert!(matches!(
            cli.command,
            Commands::Engine {
                command: EngineCommands::Discover { name: None }
            }
        ));
    }

    #[test]
    fn parses_engine_add_flags() {
        let cli = Cli::try_parse_from([
            "weiqi",
            "engine",
            "add",
            "--name",
            "katago",
            "--cmd",
            "katago",
            "--cmd",
            "gtp",
            "--cmd",
            "-model",
            "--cmd",
            "net.gz",
            "--model",
            "net.gz",
            "--backend",
            "gpu",
            "--threads",
            "4",
            "--visits",
            "800",
            "--time-ms",
            "2000",
            "--playout-doubling",
            "1.5",
            "--human-sl-profile",
            "rank_5k",
            "--disable",
        ])
        .expect("parse engine add");
        let Commands::Engine {
            command:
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
                },
        } = cli.command
        else {
            panic!("expected engine add");
        };
        assert_eq!(name, "katago");
        assert_eq!(cmd, ["katago", "gtp", "-model", "net.gz"]);
        assert_eq!(model, Some(PathBuf::from("net.gz")));
        assert_eq!(backend, EngineBackendArg::Gpu);
        assert_eq!(threads, Some(4));
        assert_eq!(visits, Some(800));
        assert_eq!(time_ms, Some(2000));
        assert_eq!(playout_doubling, Some(1.5));
        assert_eq!(human_sl_profile.as_deref(), Some("rank_5k"));
        assert!(disable);
    }

    #[test]
    fn parses_engine_add_defaults() {
        let cli = Cli::try_parse_from([
            "weiqi", "engine", "add", "--name", "katago", "--cmd", "katago",
        ])
        .expect("parse engine add defaults");
        let Commands::Engine {
            command:
                EngineCommands::Add {
                    backend,
                    threads,
                    visits,
                    time_ms,
                    disable,
                    ..
                },
        } = cli.command
        else {
            panic!("expected engine add");
        };
        assert_eq!(backend, EngineBackendArg::Cpu);
        assert_eq!(threads, None);
        assert_eq!(visits, None);
        assert_eq!(time_ms, None);
        assert!(!disable);
    }

    #[test]
    fn parses_engine_remove() {
        let cli = Cli::try_parse_from(["weiqi", "engine", "remove", "--name", "katago"])
            .expect("parse engine remove");
        let Commands::Engine {
            command: EngineCommands::Remove { name },
        } = cli.command
        else {
            panic!("expected engine remove");
        };
        assert_eq!(name, "katago");
    }

    #[test]
    fn parses_engine_test() {
        let cli = Cli::try_parse_from([
            "weiqi", "engine", "test", "--name", "katago", "--size", "13", "--komi", "6.5",
        ])
        .expect("parse engine test");
        let Commands::Engine {
            command: EngineCommands::Test { name, size, komi },
        } = cli.command
        else {
            panic!("expected engine test");
        };
        assert_eq!(name, "katago");
        assert_eq!(size, 13);
        assert!((komi - 6.5).abs() < f32::EPSILON);
    }

    #[test]
    fn parses_engine_licenses_and_profiles() {
        let cli = Cli::try_parse_from(["weiqi", "engine", "licenses"]).expect("licenses");
        assert!(matches!(
            cli.command,
            Commands::Engine {
                command: EngineCommands::Licenses
            }
        ));
        let cli = Cli::try_parse_from(["weiqi", "engine", "profiles"]).expect("profiles");
        assert!(matches!(
            cli.command,
            Commands::Engine {
                command: EngineCommands::Profiles
            }
        ));
    }

    #[test]
    fn parses_engine_setup_modes() {
        let cli = Cli::try_parse_from(["weiqi", "engine", "setup", "--from-dir", "pkg"])
            .expect("from dir");
        let Commands::Engine {
            command:
                EngineCommands::Setup {
                    from_dir,
                    url,
                    verify,
                    size,
                    ..
                },
        } = cli.command
        else {
            panic!("expected engine setup");
        };
        assert_eq!(from_dir, Some(PathBuf::from("pkg")));
        assert!(url.is_none() && verify.is_none());
        assert_eq!(size, 9);

        let cli =
            Cli::try_parse_from(["weiqi", "engine", "setup", "--verify", "pkg/manifest.json"])
                .expect("verify");
        let Commands::Engine {
            command: EngineCommands::Setup { verify, .. },
        } = cli.command
        else {
            panic!("expected engine setup");
        };
        assert_eq!(verify, Some(PathBuf::from("pkg/manifest.json")));

        let cli = Cli::try_parse_from([
            "weiqi",
            "engine",
            "setup",
            "--url",
            "http://127.0.0.1/katago.zip",
            "--sha256",
            "00",
            "--name",
            "katago-cpu",
        ])
        .expect("url");
        let Commands::Engine {
            command: EngineCommands::Setup {
                url, sha256, name, ..
            },
        } = cli.command
        else {
            panic!("expected engine setup");
        };
        assert_eq!(url.as_deref(), Some("http://127.0.0.1/katago.zip"));
        assert_eq!(sha256.as_deref(), Some("00"));
        assert_eq!(name.as_deref(), Some("katago-cpu"));

        assert!(
            Cli::try_parse_from([
                "weiqi",
                "engine",
                "setup",
                "--from-dir",
                "pkg",
                "--verify",
                "pkg/manifest.json"
            ])
            .is_err(),
            "conflicting setup modes must be rejected"
        );
        assert!(
            Cli::try_parse_from(["weiqi", "engine", "setup", "--url", "http://x"]).is_err(),
            "--url requires --sha256 and --name"
        );
    }
}
