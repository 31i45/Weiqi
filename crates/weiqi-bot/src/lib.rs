//! 本地对手档位、走子策略与降级。
//!
//! 档位用 [`Rank`] 表示估算棋力，用 [`Backend`] 表示走子后端；内置目录
//! [`BotCatalog::builtin`] 覆盖 30k 到 `max`，其中 30k–10k 为纯 Rust、
//! 零外部依赖且固定种子可复现。引擎不可用时 [`plan_for`] 自动降级到
//! 最近的纯 Rust 档位并给出原因。
//!
//! 纯 Rust 走子由 [`BotEngine`] 实现：用 [`weiqi_ai::rank_moves`] 得到候选，
//! 对靠前的候选做 1–2 层战术安全检查（提子、打吃、自打吃、连接/分断），
//! 再按失误率与温度采样；终局阶段用近似目差估计决定 Pass / Resign。
//!
//! 它是零安装、离线、确定性可复现的保底后端，不承诺专业棋力。

use std::cmp::Ordering;
use std::fmt;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use weiqi_ai::{AiLevel, RankedMove, rank_moves};
use weiqi_core::{Board, Color, GameState, Move, Point};
use weiqi_engine::{Analysis, Budget, Candidate, Engine, EngineError};

/// 估算棋力档位：30k 记为 `-30`、1k 为 `-1`、1d 为 `1`、9d 为 `9`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rank {
    /// 具体等级，负数表示级位、正数表示段位。
    Value(i16),
    /// 本地设备允许的最强档位，不代表字面无限的棋力。
    Max,
}

impl Rank {
    /// 从档位 id（如 `beginner_30k`、`dan_1d`、`human_20k`、`max`）解析等级。
    ///
    /// 只解析 id 的最后一段（下划线之后），非法格式返回 `None`。
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        if id.eq_ignore_ascii_case("max") {
            return Some(Self::Max);
        }
        let token = id.rsplit('_').next()?;
        Self::from_token(token)
    }

    /// 从等级标记（如 `30k`、`1d`、`max`）解析等级。
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        if token.eq_ignore_ascii_case("max") {
            return Some(Self::Max);
        }
        let suffix = *token.as_bytes().last()?;
        let digits = token.get(..token.len().checked_sub(1)?)?;
        let number: i16 = digits.parse().ok()?;
        match suffix {
            b'k' if (1..=30).contains(&number) => Some(Self::Value(-number)),
            b'd' if (1..=9).contains(&number) => Some(Self::Value(number)),
            _ => None,
        }
    }

    /// 排序用的数值；[`Rank::Max`] 大于任何具体等级。
    const fn sort_value(self) -> i32 {
        match self {
            Self::Value(value) => value as i32,
            Self::Max => i32::MAX / 2,
        }
    }
}

impl fmt::Display for Rank {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Max => f.write_str("max"),
            Self::Value(0) => f.write_str("0"),
            Self::Value(value) if *value < 0 => write!(f, "{}k", value.unsigned_abs()),
            Self::Value(value) => write!(f, "{value}d"),
        }
    }
}

impl Ord for Rank {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sort_value().cmp(&other.sort_value())
    }
}

impl PartialOrd for Rank {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 档位使用的走子后端。
#[derive(Debug, Clone, PartialEq)]
pub enum Backend {
    /// 纯 Rust 启发式引擎，永远可用。
    Heuristic {
        /// 启发式难度。
        level: AiLevel,
    },
    /// 本地 KataGo 引擎。
    KataGo {
        /// 访问次数上限。
        visits: Option<u32>,
        /// 时间上限（毫秒）。
        time_ms: Option<u32>,
        /// KataGo 的 `playoutDoublingAdvantage` 强度参数。
        playout_doubling: Option<f32>,
    },
    /// 本地 KataGo Human SL 模型。
    HumanSl {
        /// KataGo 的 `humanSLProfile`，如 `rank_20k`、`rank_9d`。
        profile: String,
        /// 访问次数上限。
        visits: Option<u32>,
        /// 时间上限（毫秒）。
        time_ms: Option<u32>,
    },
}

impl Backend {
    /// 当前后端是否可用；纯 Rust 后端始终可用。
    #[must_use]
    pub const fn is_available(&self, availability: EngineAvailability) -> bool {
        match self {
            Self::Heuristic { .. } => true,
            Self::KataGo { .. } => availability.katago,
            Self::HumanSl { .. } => availability.human_sl,
        }
    }
}

/// 纯 Rust 档位的弱化策略。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePolicy {
    /// 走出随机（较弱）一手的概率，范围 `0.0..=1.0`。
    pub blunder_rate: f32,
    /// 候选池 softmax 温度；越小越接近最优手。
    pub temperature: f32,
    /// 参与加权的候选数量。
    pub candidate_pool: usize,
}

/// 一个可选择的对手档位。
#[derive(Debug, Clone, PartialEq)]
pub struct BotProfile {
    /// 稳定 id，如 `novice_20k`。
    pub id: String,
    /// 中文展示名称。
    pub name: String,
    /// 英文展示名称。
    pub name_en: String,
    /// 估算等级。
    pub rank: Rank,
    /// 走子后端。
    pub backend: Backend,
    /// 纯 Rust 弱化策略（外部引擎档位不使用）。
    pub policy: MovePolicy,
    /// 单次走子的预算。
    pub budget: Budget,
}

impl BotProfile {
    /// 是否需要外部引擎（KataGo / Human SL）。
    #[must_use]
    pub const fn requires_engine(&self) -> bool {
        !matches!(self.backend, Backend::Heuristic { .. })
    }

    /// 按界面语言返回展示名称。
    #[must_use]
    pub fn display_name(&self, english: bool) -> &str {
        if english { &self.name_en } else { &self.name }
    }
}

/// 内置档位目录。
#[derive(Debug, Clone, PartialEq)]
pub struct BotCatalog {
    profiles: Vec<BotProfile>,
}

impl BotCatalog {
    /// 内置档位：30k–10k 纯 Rust、5k–max 为 KataGo、Human SL 20k–9d。
    #[must_use]
    pub fn builtin() -> Self {
        let mut profiles = vec![
            heuristic_profile(
                "beginner_30k",
                "入门 30 级",
                "Beginner 30 kyu",
                Rank::Value(-30),
                AiLevel::Easy,
                MovePolicy {
                    blunder_rate: 0.85,
                    temperature: 4.0,
                    candidate_pool: 6,
                },
            ),
            heuristic_profile(
                "beginner_25k",
                "入门 25 级",
                "Beginner 25 kyu",
                Rank::Value(-25),
                AiLevel::Easy,
                MovePolicy {
                    blunder_rate: 0.75,
                    temperature: 3.0,
                    candidate_pool: 8,
                },
            ),
            heuristic_profile(
                "novice_20k",
                "新手 20 级",
                "Novice 20 kyu",
                Rank::Value(-20),
                AiLevel::Easy,
                MovePolicy {
                    blunder_rate: 0.65,
                    temperature: 2.4,
                    candidate_pool: 7,
                },
            ),
            heuristic_profile(
                "kyu_15k",
                "15 级",
                "15 kyu",
                Rank::Value(-15),
                AiLevel::Normal,
                MovePolicy {
                    blunder_rate: 0.38,
                    temperature: 1.6,
                    candidate_pool: 6,
                },
            ),
            heuristic_profile(
                "kyu_10k",
                "10 级",
                "10 kyu",
                Rank::Value(-10),
                AiLevel::Hard,
                MovePolicy {
                    blunder_rate: 0.12,
                    temperature: 0.8,
                    candidate_pool: 5,
                },
            ),
            katago_profile("kyu_5k", "5 级", "5 kyu", Rank::Value(-5), 50, 1_000, 1),
            katago_profile("kyu_1k", "1 级", "1 kyu", Rank::Value(-1), 200, 1_500, 1),
            katago_profile("dan_1d", "初段", "1 dan", Rank::Value(1), 800, 2_000, 1),
            katago_profile("dan_3d", "三段", "3 dan", Rank::Value(3), 2_000, 3_000, 1),
            katago_profile("dan_5d", "五段", "5 dan", Rank::Value(5), 5_000, 4_000, 1),
            katago_profile(
                "max",
                "最强（Max）",
                "Maximum (Max)",
                Rank::Max,
                32_000,
                10_000,
                4,
            ),
        ];

        for number in (1..=20).rev() {
            profiles.push(human_sl_profile_number(number, false));
        }
        for number in 1..=9 {
            profiles.push(human_sl_profile_number(number, true));
        }

        Self { profiles }
    }

    /// 全部档位；顺序为纯 Rust 与 KataGo 阶梯，其后是 Human SL 占位。
    #[must_use]
    pub fn all(&self) -> &[BotProfile] {
        &self.profiles
    }

    /// 按 id 查找档位。
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&BotProfile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    /// 全部档位 id。
    #[must_use]
    pub fn ids(&self) -> Vec<&str> {
        self.profiles
            .iter()
            .map(|profile| profile.id.as_str())
            .collect()
    }

    /// 档位数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    /// 目录是否为空；内置目录永不为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// 全部档位的展示快照；顺序与 [`BotCatalog::all`] 一致。
    #[must_use]
    pub fn statuses(&self, availability: EngineAvailability) -> Vec<ProfileStatus> {
        self.profiles
            .iter()
            .map(|profile| profile_status(profile, availability))
            .collect()
    }

    /// 找到离 `target` 最近的纯 Rust 档位：优先更低档，其次更高档。
    fn nearest_heuristic(&self, target: Rank) -> Option<&BotProfile> {
        let target_value = target.sort_value();
        self.profiles
            .iter()
            .filter(|profile| matches!(profile.backend, Backend::Heuristic { .. }))
            .min_by_key(|profile| {
                let value = profile.rank.sort_value();
                let (side, distance) = if value <= target_value {
                    (0, target_value - value)
                } else {
                    (1, value - target_value)
                };
                (side, distance, profile.rank)
            })
    }
}

impl Default for BotCatalog {
    fn default() -> Self {
        Self::builtin()
    }
}

/// 当前可用的外部引擎；纯 Rust 后端不受此结构限制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineAvailability {
    /// KataGo 是否可用。
    pub katago: bool,
    /// KataGo Human SL 模型是否可用。
    pub human_sl: bool,
}

/// 一个档位的展示快照：估算等级、后端、预算、可用性与降级原因。
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileStatus {
    /// 档位 id。
    pub id: String,
    /// 中文展示名称。
    pub name: String,
    /// 英文展示名称。
    pub name_en: String,
    /// 估算等级。
    pub rank: Rank,
    /// 走子后端。
    pub backend: Backend,
    /// 单次走子的预算。
    pub budget: Budget,
    /// 当前是否有可用后端。
    pub available: bool,
    /// 不可用时的可行动原因（中文）；可用时为 `None`。
    pub degradation_reason: Option<String>,
    /// 不可用时的可行动原因（英文）；供英文界面使用，避免中英混排。
    pub degradation_reason_en: Option<String>,
}

impl ProfileStatus {
    /// 按界面语言返回展示名称。
    #[must_use]
    pub fn display_name(&self, english: bool) -> &str {
        if english { &self.name_en } else { &self.name }
    }

    /// 按界面语言返回不可用原因；可用时为 `None`。
    #[must_use]
    pub fn unavailable_reason(&self, english: bool) -> Option<&str> {
        if english {
            self.degradation_reason_en.as_deref()
        } else {
            self.degradation_reason.as_deref()
        }
    }
}

/// 计算单个档位的展示快照。
#[must_use]
pub fn profile_status(profile: &BotProfile, availability: EngineAvailability) -> ProfileStatus {
    let available = profile.backend.is_available(availability);
    ProfileStatus {
        id: profile.id.clone(),
        name: profile.name.clone(),
        name_en: profile.name_en.clone(),
        rank: profile.rank,
        backend: profile.backend.clone(),
        budget: profile.budget,
        available,
        degradation_reason: if available {
            None
        } else {
            Some(backend_unavailable_reason(&profile.backend))
        },
        degradation_reason_en: if available {
            None
        } else {
            Some(backend_unavailable_reason_en(&profile.backend))
        },
    }
}

/// 后端不可用时的可行动说明（中文）；供 CLI 与中文界面共用。
#[must_use]
pub fn backend_unavailable_reason(backend: &Backend) -> String {
    match backend {
        Backend::Heuristic { .. } => String::from("纯 Rust 后端不可用（内部错误）"),
        Backend::KataGo { .. } => String::from(
            "KataGo 引擎不可用；运行 `weiqi engine setup --from-dir <full 包>` 或 \
             `weiqi engine add --name katago --cmd katago --cmd gtp ...` 后重试",
        ),
        Backend::HumanSl { .. } => String::from(
            "Human SL 模型不可用；运行 `weiqi engine setup --from-dir <human-sl 包>` 或 \
             `weiqi engine add --human-sl-profile rank_5k ...` 后重试",
        ),
    }
}

/// 后端不可用时的可行动说明（英文）；英文界面不得混入中文。
#[must_use]
pub fn backend_unavailable_reason_en(backend: &Backend) -> String {
    match backend {
        Backend::Heuristic { .. } => String::from("pure-Rust backend unavailable (internal error)"),
        Backend::KataGo { .. } => String::from(
            "KataGo engine unavailable; run `weiqi engine setup --from-dir <full package>` or \
             `weiqi engine add --name katago --cmd katago --cmd gtp ...` and retry",
        ),
        Backend::HumanSl { .. } => String::from(
            "Human SL model unavailable; run `weiqi engine setup --from-dir <human-sl package>` or \
             `weiqi engine add --human-sl-profile rank_5k ...` and retry",
        ),
    }
}

/// 实际使用的档位与降级说明。
#[derive(Debug, Clone, PartialEq)]
pub struct BotPlan {
    /// 实际使用的档位（可能与请求档位不同）。
    pub profile: BotProfile,
    /// 原请求档位 id；未降级时为 `None`。
    pub degraded_from: Option<String>,
    /// 降级原因（中文）。
    pub reason: Option<String>,
    /// 降级原因（英文）；英文界面据此避免中文混排。
    pub reason_en: Option<String>,
}

/// 按引擎可用性解析档位；请求档位的后端不可用时降级到最近的纯 Rust 档位。
///
/// 只允许纯 Rust 档位作为降级目标。`id` 不存在时返回 `None`。
#[must_use]
pub fn plan_for(
    catalog: &BotCatalog,
    id: &str,
    availability: EngineAvailability,
) -> Option<BotPlan> {
    let profile = catalog.get(id)?.clone();
    if profile.backend.is_available(availability) {
        return Some(BotPlan {
            profile,
            degraded_from: None,
            reason: None,
            reason_en: None,
        });
    }

    let fallback = catalog.nearest_heuristic(profile.rank)?.clone();
    let reason = Some(degradation_text(
        &profile.backend,
        &profile.id,
        &fallback,
        false,
    ));
    let reason_en = Some(degradation_text(
        &profile.backend,
        &profile.id,
        &fallback,
        true,
    ));
    Some(BotPlan {
        profile: fallback,
        degraded_from: Some(profile.id),
        reason,
        reason_en,
    })
}

/// 生成降级说明；中英文各一份，供不同界面语言直接取用。
fn degradation_text(backend: &Backend, from: &str, fallback: &BotProfile, english: bool) -> String {
    let (missing, hint) = match backend {
        Backend::Heuristic { .. } => {
            if english {
                ("pure-Rust backend unavailable", "")
            } else {
                ("纯 Rust 后端不可用", "")
            }
        }
        Backend::KataGo { .. } => {
            if english {
                (
                    "KataGo engine unavailable",
                    "; run `weiqi engine setup --from-dir <full package>` or `weiqi engine add ...`",
                )
            } else {
                (
                    "KataGo 引擎不可用",
                    "；运行 `weiqi engine setup --from-dir <full 包>` 或 `weiqi engine add ...`",
                )
            }
        }
        Backend::HumanSl { .. } => {
            if english {
                (
                    "Human SL model unavailable",
                    "; run `weiqi engine setup --from-dir <human-sl package>` or `weiqi engine add --human-sl-profile ...`",
                )
            } else {
                (
                    "Human SL 模型不可用",
                    "；运行 `weiqi engine setup --from-dir <human-sl 包>` 或 `weiqi engine add --human-sl-profile ...`",
                )
            }
        }
    };
    if english {
        format!(
            "{missing}; degraded from {from} to {} (estimated {}){hint}",
            fallback.id, fallback.rank
        )
    } else {
        format!(
            "{missing}，已从 {from} 降级到 {}（估算 {}）{hint}",
            fallback.id, fallback.rank
        )
    }
}

/// 纯 Rust 对手引擎，实现 [`weiqi_engine::Engine`]。
pub struct BotEngine {
    profile: BotProfile,
    rng: StdRng,
}

impl BotEngine {
    /// 用档位与随机种子创建引擎；相同档位 + 种子 + 局面输出可复现。
    #[must_use]
    pub fn new(profile: BotProfile, seed: u64) -> Self {
        Self {
            profile,
            rng: StdRng::seed_from_u64(seed),
        }
    }

    /// 创建时使用的档位。
    #[must_use]
    pub fn profile(&self) -> &BotProfile {
        &self.profile
    }

    /// 选择一手合法棋；没有合法点时返回 [`Move::Pass`]。
    ///
    /// 对手停一手后先重新评估：不落后、或无增值点（≤ 2 目）时停一手；
    /// 终局且目差不可追时保守认输；其余情况照常落子。
    fn choose(&mut self, state: &GameState) -> Move {
        if state.legal_moves().is_empty() {
            return Move::Pass;
        }
        let candidates = refine_candidates(state, &safe_candidates(state));
        if state.last_move() == Some(Move::Pass) {
            let margin = estimate_score(state, state.to_move());
            if margin >= 0.0 {
                return Move::Pass;
            }
            if should_resign(state, margin) {
                return Move::Resign;
            }
            if best_gain(state, &candidates) <= PASS_GAIN_THRESHOLD {
                return Move::Pass;
            }
        }
        let Some(first) = candidates.first() else {
            return Move::Pass;
        };

        let policy = self.profile.policy;
        if policy.blunder_rate > 0.0 && self.rng.random::<f32>() < policy.blunder_rate {
            // 失误也只在靠前的合理候选里随机：从全部合法点抽取会让 30k
            // 直接下在一路线甚至棋盘边角，看起来不像弱手而是乱下。
            let pool_len = candidates.len().min(BLUNDER_POOL);
            let index = self.rng.random_range(0..pool_len);
            return Move::Play(candidates[index].point);
        }

        let pool_len = policy.candidate_pool.clamp(1, candidates.len());
        let pool = &candidates[..pool_len];
        if pool.len() == 1 {
            return Move::Play(first.point);
        }
        Move::Play(softmax_pick(pool, policy.temperature, &mut self.rng))
    }
}

/// 对手停一手后，只有候选手最多增值该目数时才停一手。
const PASS_GAIN_THRESHOLD: f32 = 2.0;

/// 参与浅层战术检查的候选数量；控制 19 路决策时间。
const SHALLOW_CANDIDATES: usize = 8;
/// 低档位失误时参与随机采样的候选上限。
///
/// 只在前若干个启发候选里抽，失误依然明显（漏看提子、方向偏差），但不会
/// 像从全部合法点等概率抽取那样直接下到一路线上。
const BLUNDER_POOL: usize = 24;
/// 落子后己方棋块仅剩 1 气（自打吃）的重罚。
const SELF_ATARI_PENALTY: f64 = 60.0;
/// 邻近己方棋块被叫吃（对手下一步可提）的惩罚。
const ATARI_PENALTY: f64 = 35.0;
/// 对手最佳应手每提一子的惩罚。
const CAPTURE_PENALTY: f64 = 28.0;

/// 近似目差估计（`color` 视角，正数表示领先）。
///
/// 按当前规则计分：中国规则为棋子 + 地域 + 贴目，日本规则为地域 + 提子
/// + 贴目；日本规则下未标记死子，因此对含死子的局面只是近似值。
///
/// 该估计确定性、无搜索，用于 Pass/Resign 判断与候选排序。
#[must_use]
pub fn estimate_score(state: &GameState, color: Color) -> f32 {
    let score = state.score();
    match color {
        Color::Black => score.black - score.white,
        Color::White => score.white - score.black,
    }
}

/// 保守认输：仅终局、棋盘接近填满且目差远超可追范围时成立。
fn should_resign(state: &GameState, margin: f32) -> bool {
    let size = state.board().size();
    let area = u32::from(size) * u32::from(size);
    let stones = (0..size)
        .flat_map(|y| (0..size).map(move |x| Point::new(x, y)))
        .filter(|point| state.board().get(*point).is_some())
        .count();
    let empty = area as usize - stones;
    let threshold = if size <= 9 { 25.0 } else { 60.0 };
    let late_enough = state.move_number() >= area / 2;
    late_enough && -margin > threshold && empty * 10 <= area as usize
}

/// 前三个安全候选的最大近似目差增值；无候选时视为无限大（不暂停）。
///
/// 落子后行棋方翻转，因此两侧目差都按 AI 颜色计算，避免把对手视角
/// 当成己方增值（白方落后时会误判为无增值而停一手）。
fn best_gain(state: &GameState, candidates: &[RankedMove]) -> f32 {
    let color = state.to_move();
    let base = estimate_score(state, color);
    let gain = candidates
        .iter()
        .take(3)
        .filter_map(|candidate| {
            let mut next = state.clone();
            next.play(Move::Play(candidate.point)).ok()?;
            Some(estimate_score(&next, color) - base)
        })
        .fold(f32::NEG_INFINITY, f32::max);
    if gain.is_finite() {
        gain
    } else {
        f32::INFINITY
    }
}

impl Engine for BotEngine {
    fn genmove(&mut self, state: &GameState, _budget: Budget) -> Result<Move, EngineError> {
        if state.result().is_some() {
            return Err(EngineError::Unavailable);
        }
        Ok(self.choose(state))
    }

    fn analyze(&mut self, state: &GameState, _budget: Budget) -> Result<Analysis, EngineError> {
        if state.result().is_some() {
            return Err(EngineError::Unavailable);
        }
        let candidates: Vec<Candidate> = refine_candidates(state, &safe_candidates(state))
            .iter()
            .take(3)
            .map(|candidate| Candidate {
                point: candidate.point,
                visits: 0,
                winrate: 0.5,
                score_lead: candidate.score as f32,
                pv: Vec::new(),
            })
            .collect();
        let score_lead = candidates.first().map_or(0.0, |best| best.score_lead);
        Ok(Analysis {
            winrate: 0.5,
            score_lead,
            candidates,
            ownership: Vec::new(),
        })
    }
}

/// 返回候选落点；存在替代点时过滤单点真眼与自打吃点。
fn safe_candidates(state: &GameState) -> Vec<RankedMove> {
    let ranked = rank_moves(state, usize::MAX);
    let safe: Vec<RankedMove> = ranked
        .iter()
        .copied()
        .filter(|candidate| !fills_own_eye(state, candidate.point))
        .filter(|candidate| !is_self_atari(state, candidate.point))
        .collect();
    if safe.is_empty() { ranked } else { safe }
}

/// 落点四邻是否全为己方（即自填单点真眼）。
fn fills_own_eye(state: &GameState, point: Point) -> bool {
    let me = state.to_move();
    neighbors(point, state.board().size())
        .into_iter()
        .all(|neighbor| state.board().get(neighbor) == Some(me))
}

/// 落子后己方棋块只剩 1 气（自打吃）。
fn is_self_atari(state: &GameState, point: Point) -> bool {
    state
        .simulate(point)
        .is_ok_and(|simulation| simulation.liberties_at(point) <= 1)
}

/// 对靠前的安全候选做浅层战术修正，并按修正后的分数重新排序。
///
/// 只检查前 [`SHALLOW_CANDIDATES`] 个候选，避免全局递归；排序使用坐标
/// 作为第二关键字，保证固定种子下完全可复现。
fn refine_candidates(state: &GameState, candidates: &[RankedMove]) -> Vec<RankedMove> {
    let mut refined = candidates.to_vec();
    if refined.is_empty() {
        return refined;
    }
    let me = state.to_move();
    let base = estimate_score(state, me);
    let inspected = refined.len().min(SHALLOW_CANDIDATES);
    for candidate in &mut refined[..inspected] {
        candidate.score += shallow_adjustment(state, candidate.point, me, base);
    }
    refined.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| (a.point.y, a.point.x).cmp(&(b.point.y, b.point.x)))
    });
    refined
}

/// 1–2 层战术安全修正：自打吃、己方被叫吃、对手最佳应手提子、
/// 连接/分断、一二线与单官。
fn shallow_adjustment(state: &GameState, point: Point, me: Color, base_margin: f32) -> f64 {
    let Ok(simulation) = state.simulate(point) else {
        return -SELF_ATARI_PENALTY;
    };
    let size = state.board().size();
    let board = simulation.board();
    let mut adjustment = 0.0;
    if simulation.liberties_at(point) <= 1 {
        adjustment -= SELF_ATARI_PENALTY;
    }
    if min_liberties_near(board, size, point, me) == 1 {
        adjustment -= ATARI_PENALTY;
    }

    let mut next = state.clone();
    if next.play(Move::Play(point)).is_err() {
        return adjustment;
    }
    // 近似目差变化参与排序；限幅避免空盘地域估计放大。
    let gain = estimate_score(&next, me) - base_margin;
    adjustment += f64::from(gain).clamp(-10.0, 10.0) * 0.5;
    // 对手最佳启发式应手：直接提子或继续紧气都要惩罚。
    if let Some(reply) = rank_moves(&next, 1).first() {
        if let Ok(reply_simulation) = next.simulate(reply.point) {
            let captured = reply_simulation.captured();
            if captured > 0 {
                adjustment -= CAPTURE_PENALTY * captured as f64;
            }
            if min_liberties_near(reply_simulation.board(), size, point, me) == 1 {
                adjustment -= ATARI_PENALTY;
            }
        }
    }

    adjustment += connection_bonus(state.board(), board, point, me);

    let line = line_of(point, size);
    let endgame = is_endgame(state);
    if line <= 2 {
        if endgame {
            // 官子阶段一二线只有在确实得目时才值得下。
            adjustment += if gain > 0.5 { 4.0 } else { -4.0 };
        } else {
            adjustment -= if line == 1 { 15.0 } else { 5.0 };
        }
    }
    if !endgame && is_dame(state.board(), point) {
        adjustment -= 6.0;
    }
    adjustment
}

/// 是否进入官子阶段：手数达到棋盘面积的一半。
fn is_endgame(state: &GameState) -> bool {
    let size = state.board().size();
    let area = u32::from(size) * u32::from(size);
    state.move_number() >= area / 2
}

/// 落点是否紧邻双方棋子（单官/无意义填子）。
fn is_dame(board: &Board, point: Point) -> bool {
    let mut black = false;
    let mut white = false;
    for neighbor in neighbors(point, board.size()) {
        match board.get(neighbor) {
            Some(Color::Black) => black = true,
            Some(Color::White) => white = true,
            None => {}
        }
    }
    black && white
}

/// 连接/分断加分：落子同时接触两块己方棋块（且连接后气数足够）或
/// 同时接触两块对方棋块时给予奖励。
fn connection_bonus(before: &Board, after: &Board, point: Point, me: Color) -> f64 {
    let size = before.size();
    let opponent = me.opposite();
    let mut own_groups = 0usize;
    let mut seen_own: Vec<Point> = Vec::new();
    let mut cut_groups = 0usize;
    let mut seen_opponent: Vec<Point> = Vec::new();
    for neighbor in neighbors(point, size) {
        match before.get(neighbor) {
            Some(color) if color == me => {
                let (group, _) = group_at(before, size, neighbor);
                if !group.is_empty() && !group.iter().any(|stone| seen_own.contains(stone)) {
                    seen_own.extend(group);
                    own_groups += 1;
                }
            }
            Some(color) if color == opponent => {
                let (group, _) = group_at(before, size, neighbor);
                if !group.is_empty() && !group.iter().any(|stone| seen_opponent.contains(stone)) {
                    seen_opponent.extend(group);
                    cut_groups += 1;
                }
            }
            _ => {}
        }
    }
    let mut bonus = 0.0;
    if own_groups >= 2 {
        let (_, liberties) = group_at(after, size, point);
        if liberties >= 2 {
            bonus += 5.0 * (own_groups as f64 - 1.0);
        } else {
            bonus -= 8.0;
        }
    }
    if cut_groups >= 2 {
        bonus += 4.0 * (cut_groups as f64 - 1.0);
    }
    bonus
}

/// 返回 `start` 所在同色棋块与其气数；空点返回空块与 0 气。
fn group_at(board: &Board, size: u8, start: Point) -> (Vec<Point>, usize) {
    let Some(color) = board.get(start) else {
        return (Vec::new(), 0);
    };
    let size_usize = usize::from(size);
    let area = size_usize * size_usize;
    let index = |point: Point| usize::from(point.y) * size_usize + usize::from(point.x);
    let mut visited = vec![false; area];
    let mut counted = vec![false; area];
    visited[index(start)] = true;
    let mut stack = vec![start];
    let mut group = Vec::new();
    let mut liberties = 0usize;
    while let Some(point) = stack.pop() {
        group.push(point);
        for neighbor in neighbors(point, size) {
            match board.get(neighbor) {
                None => {
                    let slot = &mut counted[index(neighbor)];
                    if !*slot {
                        *slot = true;
                        liberties += 1;
                    }
                }
                Some(stone) if stone == color => {
                    let slot = &mut visited[index(neighbor)];
                    if !*slot {
                        *slot = true;
                        stack.push(neighbor);
                    }
                }
                Some(_) => {}
            }
        }
    }
    (group, liberties)
}

/// `point` 附近（自身及四邻）同色棋块的最小气数；附近没有同色棋块时返回 `usize::MAX`。
fn min_liberties_near(board: &Board, size: u8, point: Point, color: Color) -> usize {
    let mut starts = Vec::with_capacity(5);
    if board.get(point) == Some(color) {
        starts.push(point);
    }
    for neighbor in neighbors(point, size) {
        if board.get(neighbor) == Some(color) {
            starts.push(neighbor);
        }
    }
    let mut seen: Vec<Point> = Vec::new();
    let mut best = usize::MAX;
    for start in starts {
        let (group, liberties) = group_at(board, size, start);
        if group.is_empty() || group.iter().any(|stone| seen.contains(stone)) {
            continue;
        }
        seen.extend(group);
        best = best.min(liberties);
    }
    best
}

/// 到最近边界的距离（1 表示一线）。
fn line_of(point: Point, size: u8) -> u8 {
    let last = size.saturating_sub(1);
    let distance = point
        .x
        .min(last.saturating_sub(point.x))
        .min(point.y)
        .min(last.saturating_sub(point.y));
    distance.saturating_add(1)
}

/// 返回棋盘内的四个正交相邻点。
fn neighbors(point: Point, size: u8) -> Vec<Point> {
    let mut result = Vec::with_capacity(4);
    if point.x > 0 {
        result.push(Point::new(point.x - 1, point.y));
    }
    if point.x + 1 < size {
        result.push(Point::new(point.x + 1, point.y));
    }
    if point.y > 0 {
        result.push(Point::new(point.x, point.y - 1));
    }
    if point.y + 1 < size {
        result.push(Point::new(point.x, point.y + 1));
    }
    result
}

/// 在候选池内按 `exp(score / temperature)` 加权随机。
fn softmax_pick(pool: &[RankedMove], temperature: f32, rng: &mut StdRng) -> Point {
    if pool.len() == 1 || temperature.is_nan() || temperature <= 0.0 {
        return pool[0].point;
    }
    let temperature = f64::from(temperature);
    let max = pool
        .iter()
        .map(|candidate| candidate.score)
        .fold(f64::NEG_INFINITY, f64::max);
    let weights: Vec<f64> = pool
        .iter()
        .map(|candidate| ((candidate.score - max) / temperature).exp())
        .collect();
    let total: f64 = weights.iter().sum();
    let mut roll = rng.random::<f64>() * total;
    for (weight, candidate) in weights.iter().zip(pool) {
        if roll < *weight {
            return candidate.point;
        }
        roll -= *weight;
    }
    pool[pool.len() - 1].point
}

/// 纯 Rust 档位的单次预算：1 秒、单线程。
const HEURISTIC_BUDGET: Budget = Budget {
    visits: 0,
    time_ms: 1_000,
    threads: 1,
};

/// 构造纯 Rust 档位。
fn heuristic_profile(
    id: &str,
    name: &str,
    name_en: &str,
    rank: Rank,
    level: AiLevel,
    policy: MovePolicy,
) -> BotProfile {
    BotProfile {
        id: id.to_owned(),
        name: name.to_owned(),
        name_en: name_en.to_owned(),
        rank,
        backend: Backend::Heuristic { level },
        policy,
        budget: HEURISTIC_BUDGET,
    }
}

/// 构造 KataGo 档位；`visits` 同时写入后端参数与预算。
fn katago_profile(
    id: &str,
    name: &str,
    name_en: &str,
    rank: Rank,
    visits: u32,
    time_ms: u32,
    threads: u16,
) -> BotProfile {
    BotProfile {
        id: id.to_owned(),
        name: name.to_owned(),
        name_en: name_en.to_owned(),
        rank,
        backend: Backend::KataGo {
            visits: Some(visits),
            time_ms: Some(time_ms),
            playout_doubling: None,
        },
        policy: MovePolicy {
            blunder_rate: 0.0,
            temperature: 0.0,
            candidate_pool: 1,
        },
        budget: Budget {
            visits,
            time_ms,
            threads,
        },
    }
}

/// 构造 Human SL 档位；`number` 为级位/段位数字，`dan` 表示段位。
fn human_sl_profile_number(number: i16, dan: bool) -> BotProfile {
    let handicap = if dan { number } else { -number };
    let suffix = if dan { 'd' } else { 'k' };
    let rank = Rank::Value(handicap);
    BotProfile {
        id: format!("human_{number}{suffix}"),
        name: format!("Human SL {number} {}", if dan { "段" } else { "级" }),
        name_en: format!("Human SL {number} {}", if dan { "dan" } else { "kyu" }),
        rank,
        backend: Backend::HumanSl {
            profile: format!("rank_{number}{suffix}"),
            visits: None,
            time_ms: Some(2_000),
        },
        policy: MovePolicy {
            blunder_rate: 0.0,
            temperature: 0.0,
            candidate_pool: 1,
        },
        budget: Budget {
            visits: 0,
            time_ms: 2_000,
            threads: 1,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use weiqi_core::{Color, GameConfig, Ruleset};

    fn play(x: u8, y: u8) -> Move {
        Move::Play(Point::new(x, y))
    }

    fn state_with(size: u8, moves: &[Move]) -> GameState {
        GameState::replay(GameConfig::with_komi(size, 7.5).expect("合法尺寸"), moves)
            .expect("测试局面应当合法")
    }

    fn builtin(id: &str) -> BotProfile {
        BotCatalog::builtin()
            .get(id)
            .cloned()
            .unwrap_or_else(|| panic!("内置档位 {id} 应存在"))
    }

    #[test]
    fn rank_orders_and_displays() {
        assert!(Rank::Value(-30) < Rank::Value(-25));
        assert!(Rank::Value(-1) < Rank::Value(1));
        assert!(Rank::Value(9) < Rank::Max);
        assert_eq!(Rank::Value(-30).to_string(), "30k");
        assert_eq!(Rank::Value(-1).to_string(), "1k");
        assert_eq!(Rank::Value(1).to_string(), "1d");
        assert_eq!(Rank::Value(9).to_string(), "9d");
        assert_eq!(Rank::Max.to_string(), "max");

        assert_eq!(Rank::from_id("beginner_30k"), Some(Rank::Value(-30)));
        assert_eq!(Rank::from_id("dan_1d"), Some(Rank::Value(1)));
        assert_eq!(Rank::from_id("human_20k"), Some(Rank::Value(-20)));
        assert_eq!(Rank::from_id("max"), Some(Rank::Max));
        assert_eq!(Rank::from_id("not_a_rank"), None);
        assert_eq!(Rank::from_id("rank_0k"), None);
    }

    #[test]
    fn builtin_names_are_bilingual_and_unique() {
        let catalog = BotCatalog::builtin();
        let mut names_en = Vec::new();
        for profile in catalog.all() {
            assert!(!profile.name.trim().is_empty(), "{} 缺少中文名", profile.id);
            assert!(
                !profile.name_en.trim().is_empty(),
                "{} 缺少英文名",
                profile.id
            );
            assert!(
                !profile
                    .name_en
                    .chars()
                    .any(|ch| matches!(ch, '\u{3000}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}')),
                "{} 的英文名含中文：{}",
                profile.id,
                profile.name_en
            );
            names_en.push(profile.name_en.clone());
        }
        names_en.sort_unstable();
        names_en.dedup();
        assert_eq!(names_en.len(), catalog.len(), "英文展示名必须唯一");

        assert_eq!(builtin("kyu_10k").display_name(false), "10 级");
        assert_eq!(builtin("kyu_10k").display_name(true), "10 kyu");
        assert_eq!(builtin("human_20k").display_name(true), "Human SL 20 kyu");
        assert_eq!(builtin("human_9d").display_name(true), "Human SL 9 dan");
        assert_eq!(builtin("max").display_name(true), "Maximum (Max)");

        let status = profile_status(
            &builtin("kyu_5k"),
            EngineAvailability {
                katago: false,
                human_sl: false,
            },
        );
        assert_eq!(status.display_name(false), "5 级");
        assert_eq!(status.display_name(true), "5 kyu");
    }

    #[test]
    fn catalog_has_unique_builtin_ids() {
        let catalog = BotCatalog::builtin();
        assert!(catalog.len() >= 10, "内置档位应至少 10 个");
        let ids = catalog.ids();
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "档位 id 必须唯一");

        for required in [
            "beginner_30k",
            "beginner_25k",
            "novice_20k",
            "kyu_15k",
            "kyu_10k",
            "kyu_5k",
            "kyu_1k",
            "dan_1d",
            "dan_3d",
            "dan_5d",
            "max",
        ] {
            assert!(catalog.get(required).is_some(), "缺少档位 {required}");
        }
        assert_eq!(
            catalog.get("human_20k").map(|p| p.rank),
            Some(Rank::Value(-20))
        );
        assert_eq!(
            catalog.get("human_9d").map(|p| p.rank),
            Some(Rank::Value(9))
        );

        assert!(!builtin("kyu_10k").requires_engine());
        assert!(builtin("dan_3d").requires_engine());
        assert!(builtin("human_1d").requires_engine());
        assert_eq!(
            builtin("human_1d").backend,
            Backend::HumanSl {
                profile: "rank_1d".to_owned(),
                visits: None,
                time_ms: Some(2_000),
            }
        );
    }

    #[test]
    fn plan_uses_direct_profile_when_available() {
        let catalog = BotCatalog::builtin();
        let availability = EngineAvailability {
            katago: true,
            human_sl: true,
        };
        let plan = plan_for(&catalog, "dan_3d", availability).expect("档位应存在");
        assert_eq!(plan.profile.id, "dan_3d");
        assert_eq!(plan.degraded_from, None);
        assert_eq!(plan.reason, None);

        let plan = plan_for(&catalog, "novice_20k", availability).expect("档位应存在");
        assert_eq!(plan.profile.id, "novice_20k");
        assert!(!plan.profile.requires_engine());
    }

    #[test]
    fn plan_degrades_to_nearest_rust_profile() {
        let catalog = BotCatalog::builtin();
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };

        let plan = plan_for(&catalog, "dan_3d", none).expect("档位应存在");
        assert_eq!(plan.profile.id, "kyu_10k");
        assert_eq!(plan.degraded_from.as_deref(), Some("dan_3d"));
        assert!(plan.reason.is_some());
        assert!(matches!(plan.profile.backend, Backend::Heuristic { .. }));

        let plan = plan_for(&catalog, "max", none).expect("档位应存在");
        assert_eq!(plan.profile.id, "kyu_10k");

        let plan = plan_for(&catalog, "kyu_5k", none).expect("档位应存在");
        assert_eq!(plan.profile.id, "kyu_10k");
        assert_eq!(plan.profile.rank, Rank::Value(-10));

        // Human SL 不可用时即使 KataGo 可用也降级到纯 Rust。
        let katago_only = EngineAvailability {
            katago: true,
            human_sl: false,
        };
        let plan = plan_for(&catalog, "human_1d", katago_only).expect("档位应存在");
        assert_eq!(plan.profile.id, "kyu_10k");
        assert_eq!(plan.degraded_from.as_deref(), Some("human_1d"));

        assert!(plan_for(&catalog, "missing", none).is_none());
    }

    #[test]
    fn profile_statuses_report_budget_and_actionable_reasons() {
        let catalog = BotCatalog::builtin();
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let statuses = catalog.statuses(none);
        assert_eq!(statuses.len(), catalog.len());

        let heuristic = statuses
            .iter()
            .find(|status| status.id == "kyu_10k")
            .expect("heuristic status");
        assert!(heuristic.available);
        assert_eq!(heuristic.degradation_reason, None);
        assert_eq!(
            heuristic.budget,
            catalog.get("kyu_10k").expect("profile").budget
        );

        let human = statuses
            .iter()
            .find(|status| status.id == "human_1d")
            .expect("human status");
        assert!(!human.available);
        let reason = human.degradation_reason.as_deref().expect("reason");
        assert!(reason.contains("Human SL"), "{reason}");
        assert!(reason.contains("engine setup"), "{reason}");

        let all = catalog.statuses(EngineAvailability {
            katago: true,
            human_sl: true,
        });
        assert!(
            all.iter()
                .all(|status| status.available && status.degradation_reason.is_none())
        );
    }

    #[test]
    fn human_sl_degradation_reason_is_actionable() {
        let catalog = BotCatalog::builtin();
        let plan = plan_for(
            &catalog,
            "human_1d",
            EngineAvailability {
                katago: true,
                human_sl: false,
            },
        )
        .expect("plan");
        let reason = plan.reason.as_deref().expect("degradation reason");
        assert!(reason.contains("Human SL"), "{reason}");
        assert!(reason.contains("engine setup"), "{reason}");
        assert_eq!(plan.profile.id, "kyu_10k");
    }

    #[test]
    fn degradation_reasons_are_bilingual() {
        let catalog = BotCatalog::builtin();
        let none = EngineAvailability {
            katago: false,
            human_sl: false,
        };
        let plan = plan_for(&catalog, "dan_1d", none).expect("plan");
        let zh = plan.reason.as_deref().expect("中文原因");
        let en = plan.reason_en.as_deref().expect("英文原因");
        assert!(zh.contains("已从 dan_1d 降级到 kyu_10k"), "{zh}");
        assert!(en.contains("degraded from dan_1d to kyu_10k"), "{en}");
        assert!(en.is_ascii(), "英文降级说明不得混入中文：{en}");

        let status = catalog
            .statuses(none)
            .into_iter()
            .find(|status| status.id == "human_1d")
            .expect("human status");
        assert!(
            status
                .unavailable_reason(false)
                .expect("中文")
                .contains("Human SL")
        );
        let english = status.unavailable_reason(true).expect("英文");
        assert!(english.contains("Human SL"), "{english}");
        assert!(english.is_ascii(), "英文提示不得混入中文：{english}");
    }

    #[test]
    fn engine_is_reproducible_for_fixed_seed() {
        let state = state_with(9, &[play(0, 4), play(1, 4), play(1, 3), play(8, 8)]);
        for id in [
            "beginner_30k",
            "beginner_25k",
            "novice_20k",
            "kyu_15k",
            "kyu_10k",
        ] {
            let mut first = BotEngine::new(builtin(id), 7);
            let mut second = BotEngine::new(builtin(id), 7);
            let a = first.genmove(&state, Budget::default());
            let b = second.genmove(&state, Budget::default());
            assert_eq!(a, b, "{id} 固定种子应可复现");
        }
    }

    #[test]
    fn different_seeds_can_differ() {
        let state = state_with(9, &[play(0, 4), play(1, 4), play(1, 3), play(8, 8)]);
        let mut moves = Vec::new();
        for seed in 0..8 {
            let mut engine = BotEngine::new(builtin("beginner_25k"), seed);
            moves.push(engine.genmove(&state, Budget::default()));
        }
        assert!(
            moves.windows(2).any(|pair| pair[0] != pair[1]),
            "不同种子应可能返回不同走子"
        );
    }

    #[test]
    fn engine_only_returns_legal_points() {
        let config = GameConfig::with_komi(9, 7.5).expect("合法尺寸");
        let mut state = GameState::new(config);
        let profiles: Vec<BotProfile> = [
            "beginner_30k",
            "beginner_25k",
            "novice_20k",
            "kyu_15k",
            "kyu_10k",
        ]
        .into_iter()
        .map(builtin)
        .collect();
        let mut rng = StdRng::seed_from_u64(2026);
        for step in 0..40u32 {
            let legal = state.legal_moves();
            for profile in &profiles {
                let mut engine = BotEngine::new(profile.clone(), u64::from(step));
                match engine.genmove(&state, Budget::default()) {
                    Ok(Move::Play(point)) => {
                        assert!(legal.contains(&point), "step {step}: {point:?} 非法")
                    }
                    Ok(Move::Pass) => assert!(legal.is_empty(), "step {step}: 有合法点却 Pass"),
                    Ok(other) => panic!("不应返回 {other:?}"),
                    Err(error) => panic!("step {step}: 意外错误 {error}"),
                }
            }
            if legal.is_empty() {
                break;
            }
            let next = legal[rng.random_range(0..legal.len())];
            state.play(Move::Play(next)).expect("随机合法点应当可落子");
        }
    }

    #[test]
    fn beginner_blunders_stay_on_sensible_points() {
        // 30k 的失误率高达 85%，但失误只应表现为“弱”，不能从全部合法点里
        // 随机抽到一路线；空盘上所有应手都应位于三线及以内。
        let state = GameState::new(GameConfig::with_komi(19, 7.5).expect("合法尺寸"));
        for seed in 0..200 {
            let mut engine = BotEngine::new(builtin("beginner_30k"), seed);
            match engine.genmove(&state, Budget::default()) {
                Ok(Move::Play(point)) => {
                    assert!(line_of(point, 19) >= 3, "seed={seed}: 一路线随手 {point:?}")
                }
                other => panic!("seed={seed}: 意外走子 {other:?}"),
            }
        }
    }

    #[test]
    fn engine_avoids_filling_single_point_eye() {
        // 黑 (0,1),(2,1),(1,0),(1,2) 围出单点眼 (1,1)，黑先。
        let state = state_with(
            9,
            &[
                play(0, 1),
                play(8, 8),
                play(2, 1),
                play(8, 0),
                play(1, 0),
                play(0, 8),
                play(1, 2),
                play(7, 7),
            ],
        );
        assert_eq!(state.to_move(), Color::Black);
        assert_eq!(state.board().get(Point::new(1, 1)), None);
        for id in ["beginner_30k", "novice_20k", "kyu_10k"] {
            for seed in 0..8 {
                let mut engine = BotEngine::new(builtin(id), seed);
                let chosen = engine.genmove(&state, Budget::default());
                assert_ne!(chosen, Ok(play(1, 1)), "{id} seed={seed} 不应自填单点真眼");
            }
        }
    }

    /// 填满接近终局的 9 路局面：白方只剩一子，轮白且对手刚停一手。
    fn hopeless_for_white() -> GameState {
        let config = GameConfig::with_komi(9, 7.5).expect("合法尺寸");
        let mut state = GameState::new(config);
        while black_stones(&state) < 74 {
            let Some(&point) = state.legal_moves().first() else {
                break;
            };
            state.play(Move::Play(point)).expect("黑方填充");
            if black_stones(&state) >= 74 {
                break;
            }
            state.play(Move::Pass).expect("白方停一手");
        }
        if state.to_move() == Color::White {
            if let Some(&point) = state.legal_moves().first() {
                state.play(Move::Play(point)).expect("白方落一子");
            }
            state.play(Move::Pass).expect("黑方停一手");
        }
        state
    }

    fn black_stones(state: &GameState) -> usize {
        let size = state.board().size();
        (0..size)
            .flat_map(|y| (0..size).map(move |x| Point::new(x, y)))
            .filter(|point| state.board().get(*point) == Some(Color::Black))
            .count()
    }

    #[test]
    fn opponent_pass_then_bot_pass_finishes_the_game() {
        let mut state = state_with(9, &[Move::Pass]);
        assert_eq!(state.to_move(), Color::White);
        let mut engine = BotEngine::new(builtin("kyu_10k"), 7);
        assert_eq!(
            engine.genmove(&state, Budget::default()),
            Ok(Move::Pass),
            "不落后时应停一手"
        );
        state.play(Move::Pass).expect("白方停一手");
        assert!(state.result().is_some(), "双 Pass 应终局");
    }

    #[test]
    fn resigns_only_when_hopeless() {
        let state = hopeless_for_white();
        assert_eq!(state.to_move(), Color::White);
        assert_eq!(state.last_move(), Some(Move::Pass));
        assert!(black_stones(&state) >= 74, "局面应接近填满");
        let mut engine = BotEngine::new(builtin("kyu_10k"), 7);
        assert_eq!(engine.genmove(&state, Budget::default()), Ok(Move::Resign));
    }

    #[test]
    fn does_not_resign_in_the_opening() {
        let state = state_with(9, &[Move::Pass]);
        let mut engine = BotEngine::new(builtin("kyu_10k"), 7);
        assert_ne!(engine.genmove(&state, Budget::default()), Ok(Move::Resign));
    }

    #[test]
    fn white_uses_own_perspective_when_deciding_to_pass() {
        // 白方落后（负贴目模拟黑领先）、对手刚停一手，但白方能提 3 子：
        // 增值按白方视角应 > 2，不能因换手后的黑方视角而误判为停一手。
        let config = GameConfig::with_komi(9, -3.0).expect("合法尺寸");
        let moves = [
            play(1, 1),
            play(0, 1),
            play(2, 1),
            play(1, 0),
            play(1, 2),
            play(2, 0),
            play(7, 7),
            play(3, 1),
            play(8, 8),
            play(0, 2),
            play(8, 7),
            play(1, 3),
            play(6, 6),
            play(7, 0),
            play(7, 6),
            play(8, 0),
            play(6, 7),
            play(8, 1),
            Move::Pass,
        ];
        let state = GameState::replay(config, &moves).expect("回归局面应合法");
        assert_eq!(state.to_move(), Color::White);
        assert_eq!(state.last_move(), Some(Move::Pass));
        assert_eq!(state.board().get(Point::new(2, 2)), None);

        let candidates = safe_candidates(&state);
        let gain = best_gain(&state, &candidates);
        assert!(
            gain > PASS_GAIN_THRESHOLD,
            "白方提 3 子增值应大于 2，实际 {gain}"
        );

        let mut engine = BotEngine::new(builtin("kyu_10k"), 7);
        assert_ne!(
            engine.genmove(&state, Budget::default()),
            Ok(Move::Pass),
            "白方有 >2 目增值时不应停一手"
        );
    }

    #[test]
    fn analyze_returns_top_three_hints() {
        let state = state_with(9, &[play(0, 4), play(1, 4), play(1, 3), play(8, 8)]);
        let mut engine = BotEngine::new(builtin("kyu_10k"), 3);
        let analysis = engine.analyze(&state, Budget::default()).expect("应有候选");
        assert!(!analysis.candidates.is_empty());
        assert!(analysis.candidates.len() <= 3);
        let legal = state.legal_moves();
        for candidate in &analysis.candidates {
            assert!(legal.contains(&candidate.point));
            assert_eq!(candidate.visits, 0);
            assert!((candidate.winrate - 0.5).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn finished_game_is_unavailable() {
        let state = state_with(9, &[Move::Pass, Move::Pass]);
        assert!(state.result().is_some());
        let mut engine = BotEngine::new(builtin("kyu_10k"), 1);
        assert_eq!(
            engine.genmove(&state, Budget::default()),
            Err(EngineError::Unavailable)
        );
    }

    #[test]
    fn estimate_score_includes_komi_from_both_sides() {
        let state = state_with(9, &[]);
        assert!((estimate_score(&state, Color::Black) + 7.5).abs() < f32::EPSILON);
        assert!((estimate_score(&state, Color::White) - 7.5).abs() < f32::EPSILON);
    }

    #[test]
    fn estimate_score_counts_japanese_prisoners() {
        // 黑提 1 颗白子后，黑地域 1 + 提子 1，白为 5.5 贴目。
        let config = GameConfig::with_komi(9, 5.5)
            .expect("合法尺寸")
            .with_ruleset(Ruleset::Japanese);
        let state = GameState::replay(
            config,
            &[
                play(1, 0),
                play(0, 0),
                play(0, 1),
                play(8, 8),
                play(6, 6),
                play(8, 7),
            ],
        )
        .expect("回归局面应合法");
        let score = state.score();
        assert_eq!(score.black_prisoners, 1);
        assert!(
            (score.black - 2.0).abs() < f32::EPSILON,
            "黑 = 地域 1 + 提子 1"
        );
        assert!((score.white - 5.5).abs() < f32::EPSILON);
        assert!((estimate_score(&state, Color::Black) + 3.5).abs() < f32::EPSILON);
        assert!((estimate_score(&state, Color::White) - 3.5).abs() < f32::EPSILON);
    }

    #[test]
    fn safe_candidates_exclude_self_atari_points() {
        // 白 (0,1) 后，黑在 (0,0) 落子只剩 (1,0) 一气，属自打吃。
        let state = state_with(9, &[play(8, 8), play(0, 1)]);
        assert_eq!(state.to_move(), Color::Black);
        assert!(is_self_atari(&state, Point::new(0, 0)));
        let candidates = safe_candidates(&state);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.point != Point::new(0, 0)),
            "自打吃点不应进入安全候选"
        );
    }

    #[test]
    fn shallow_search_prefers_saving_group_in_atari() {
        // 黑 {(1,1),(2,1)} 仅剩 (3,1) 一气；黑若不救，白下一手提 2 子。
        let state = state_with(
            9,
            &[
                play(1, 1),
                play(0, 1),
                play(2, 1),
                play(1, 0),
                play(8, 8),
                play(2, 0),
                play(8, 7),
                play(1, 2),
                play(7, 8),
                play(2, 2),
            ],
        );
        assert_eq!(state.to_move(), Color::Black);
        let (group, liberties) = group_at(state.board(), 9, Point::new(1, 1));
        assert_eq!(group.len(), 2);
        assert_eq!(liberties, 1, "黑棋应处于打吃");
        let base = estimate_score(&state, Color::Black);
        let rescue = shallow_adjustment(&state, Point::new(3, 1), Color::Black, base);
        let ignore = shallow_adjustment(&state, Point::new(6, 6), Color::Black, base);
        assert!(rescue > ignore, "救棋修正 {rescue} 应优于放任 {ignore}");
        assert!(
            ignore < -ATARI_PENALTY,
            "放任应被对手提子重罚，实际 {ignore}"
        );
        assert!(!is_dame(state.board(), Point::new(3, 1)));
    }

    #[test]
    fn dame_and_first_line_are_penalized_in_the_opening() {
        // 黑 (4,4)、白 (6,4)，(5,4) 同时接触双方，属单官。
        let state = state_with(9, &[play(4, 4), play(6, 4)]);
        assert!(!is_endgame(&state));
        assert!(is_dame(state.board(), Point::new(5, 4)));
        let base = estimate_score(&state, Color::Black);
        let dame = shallow_adjustment(&state, Point::new(5, 4), Color::Black, base);
        let first_line = shallow_adjustment(&state, Point::new(8, 4), Color::Black, base);
        assert!(dame < 0.0, "开局单官应有惩罚，实际 {dame}");
        assert!(first_line < 0.0, "开局一线应有惩罚，实际 {first_line}");
    }

    #[test]
    fn endgame_detection_tracks_move_number() {
        let opening = state_with(9, &[play(4, 4), play(4, 5)]);
        assert!(!is_endgame(&opening));
        // 黑每手落子、白每手停一手，避免双 Pass 终局，凑满 50 手。
        let moves: Vec<Move> = (0..9u8)
            .step_by(2)
            .flat_map(|y| (0..9u8).step_by(2).map(move |x| play(x, y)))
            .flat_map(|mv| [mv, Move::Pass])
            .collect();
        let late = GameState::replay(GameConfig::with_komi(9, 7.5).expect("合法尺寸"), &moves)
            .expect("填充局面应合法");
        assert!(is_endgame(&late), "手数达到面积一半后应视为官子");
    }

    fn sparse_19(count: usize) -> Vec<Move> {
        (0..19u8)
            .step_by(2)
            .flat_map(|y| (0..19u8).step_by(2).map(move |x| play(x, y)))
            .take(count)
            .collect()
    }

    #[test]
    fn fixed_seed_is_deterministic_on_19x19() {
        let state = state_with(19, &sparse_19(40));
        let mut first = BotEngine::new(builtin("kyu_10k"), 99);
        let mut second = BotEngine::new(builtin("kyu_10k"), 99);
        let a = first.genmove(&state, Budget::default());
        let b = second.genmove(&state, Budget::default());
        assert_eq!(a, b, "19 路固定种子应可复现");
    }

    #[test]
    fn genmove_19x19_stays_within_budget() {
        let state = state_with(19, &sparse_19(40));
        let mut engine = BotEngine::new(builtin("kyu_10k"), 11);
        let started = Instant::now();
        let chosen = engine.genmove(&state, Budget::default()).expect("应有走子");
        let elapsed = started.elapsed();
        // debug 构建允许更宽松的阈值；release 下必须低于 500ms。
        let limit = if cfg!(debug_assertions) {
            Duration::from_secs(3)
        } else {
            Duration::from_millis(500)
        };
        assert!(
            elapsed < limit,
            "19 路单次决策耗时 {elapsed:?} 超过 {limit:?}（走子 {chosen:?}）"
        );
    }
}
