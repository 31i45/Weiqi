use std::fmt;

/// 允许的棋盘尺寸范围：SGF 上限为 52；本地 CLI 会进一步限制到 5–19。
const MIN_SIZE: u8 = 2;
const MAX_SIZE: u8 = 52;

/// 默认贴目（中国规则，白方加此值）。
const DEFAULT_KOMI: f32 = 7.5;

/// 劫规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KoRule {
    /// 简单劫：只禁止立即回提。
    Simple,
    /// 位置超级劫（默认）：禁止复现任何历史局面。
    #[default]
    PositionalSuperko,
}

/// 计分规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ruleset {
    /// 中国规则：区域法（棋子 + 地域），不数提子。
    #[default]
    Chinese,
    /// 日本规则：数目法（地域 + 提子含死子）。
    Japanese,
}

impl Ruleset {
    /// SGF `RU` 属性使用的名称。
    #[must_use]
    pub const fn sgf_name(self) -> &'static str {
        match self {
            Self::Chinese => "Chinese",
            Self::Japanese => "Japanese",
        }
    }

    /// 外部引擎（KataGo 等）分析请求使用的规则名。
    #[must_use]
    pub const fn engine_name(self) -> &'static str {
        match self {
            Self::Chinese => "chinese",
            Self::Japanese => "japanese",
        }
    }
}

/// 终局方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndMode {
    /// 立即结算（默认）：连续两次 `Pass` 立即按区域法终局。
    #[default]
    Immediate,
    /// 双方确认死子后再结算：双 `Pass` 进入计分阶段。
    AgreeDeadStones,
}

/// 对局配置：棋盘尺寸、贴目、劫规则、计分规则、终局方式与让子数。
#[derive(Debug, Clone, PartialEq)]
pub struct GameConfig {
    pub size: u8,
    pub komi: f32,
    pub ko_rule: KoRule,
    pub ruleset: Ruleset,
    pub end_mode: EndMode,
    /// 让子数（0 表示分先）。
    pub handicap: u8,
}

impl GameConfig {
    /// 以默认贴目 7.5 创建配置。
    ///
    /// # Errors
    ///
    /// 棋盘尺寸不在 2–52 时返回 [`InvalidBoardSize`]。
    pub fn new(size: u8) -> Result<Self, InvalidBoardSize> {
        Self::with_komi(size, DEFAULT_KOMI)
    }

    /// 以指定贴目创建配置。
    ///
    /// # Errors
    ///
    /// 棋盘尺寸不在 2–52 时返回 [`InvalidBoardSize`]。
    pub fn with_komi(size: u8, komi: f32) -> Result<Self, InvalidBoardSize> {
        if (MIN_SIZE..=MAX_SIZE).contains(&size) {
            Ok(Self {
                size,
                komi,
                ko_rule: KoRule::default(),
                ruleset: Ruleset::default(),
                end_mode: EndMode::default(),
                handicap: 0,
            })
        } else {
            Err(InvalidBoardSize(size))
        }
    }

    /// 设置劫规则并返回自身。
    #[must_use]
    pub fn with_ko_rule(mut self, ko_rule: KoRule) -> Self {
        self.ko_rule = ko_rule;
        self
    }

    /// 设置计分规则并返回自身。
    #[must_use]
    pub fn with_ruleset(mut self, ruleset: Ruleset) -> Self {
        self.ruleset = ruleset;
        self
    }

    /// 设置终局方式并返回自身。
    #[must_use]
    pub fn with_end_mode(mut self, end_mode: EndMode) -> Self {
        self.end_mode = end_mode;
        self
    }

    /// 设置让子数并返回自身。
    #[must_use]
    pub fn with_handicap(mut self, handicap: u8) -> Self {
        self.handicap = handicap;
        self
    }
}

impl Default for GameConfig {
    fn default() -> Self {
        Self {
            size: 19,
            komi: DEFAULT_KOMI,
            ko_rule: KoRule::default(),
            ruleset: Ruleset::default(),
            end_mode: EndMode::default(),
            handicap: 0,
        }
    }
}

/// 非法的棋盘尺寸（只允许 2–52）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidBoardSize(pub u8);

impl fmt::Display for InvalidBoardSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid board size {}: expected 2..=52", self.0)
    }
}

impl std::error::Error for InvalidBoardSize {}
