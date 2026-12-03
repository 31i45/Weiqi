//! 本地对局的引擎交互：走子请求、提示、失败回退与提示面板。

use weiqi_ai::HeuristicEngine;
use weiqi_core::Move;
use weiqi_engine::{Analysis, Budget, Engine};

use crate::app_core::{
    AnalysisPanel, CandidateView, Effect, EngineEvent, EngineKind, EnginePurpose, EngineRequest,
    EngineResponse, Language,
};
use crate::convert;
use crate::i18n;

use super::LocalApp;

/// 提示请求的固定预算：独立于走子预算，尽量不阻塞主循环。
const HINT_BUDGET: Budget = Budget {
    visits: 0,
    time_ms: 1_000,
    threads: 1,
};

impl LocalApp {
    /// 轮到 AI 时产生一条引擎请求；已有待处理请求或轮不到 AI 时返回空。
    pub(super) fn ai_effects(&mut self) -> Vec<Effect> {
        if self.ai.is_none() || self.pending_engine.is_some() || self.scoring {
            return Vec::new();
        }
        if self.timeout_winner.is_some() || self.game.result().is_some() {
            return Vec::new();
        }
        if self.game.to_move() == self.human {
            return Vec::new();
        }
        self.request_genmove()
    }

    /// 创建一次走子请求并记录思考开始时刻；预算来自当前档位。
    fn request_genmove(&mut self) -> Vec<Effect> {
        let id = self.next_engine_id;
        self.next_engine_id += 1;
        self.pending_engine = Some(id);
        self.thinking_since = self.last_tick;
        vec![Effect::Engine(EngineRequest {
            id,
            kind: EngineKind::Genmove,
            purpose: EnginePurpose::Genmove,
            profile: self.opponent_id.clone(),
            states: vec![self.game.clone()],
            budget: self.move_budget,
        })]
    }
    /// 用纯 Rust 启发式选一手合法棋，作为引擎异常时的兜底。
    fn pure_rust_move(&self) -> Move {
        let mut engine = HeuristicEngine::new(self.ai.unwrap_or_default());
        let candidate = engine.genmove(&self.game, self.move_budget).ok();
        candidate
            .filter(|mv| self.game.is_legal(*mv))
            .unwrap_or_else(|| {
                self.game
                    .legal_moves()
                    .first()
                    .copied()
                    .map_or(Move::Pass, Move::Play)
            })
    }

    /// 请求当前局面的分析提示；不改变棋盘，也不自动落子。
    pub(super) fn hint_effect(&mut self) -> Vec<Effect> {
        if self.is_over() {
            self.message = String::from(i18n::t(
                self.lang,
                "无法提示 - 对局已结束",
                "cannot hint - game is over",
            ));
            return Vec::new();
        }
        if self.pending_hint.is_some() {
            self.message = String::from(i18n::t(
                self.lang,
                "提示正在计算中",
                "hint already in progress",
            ));
            return Vec::new();
        }
        let id = self.next_engine_id;
        self.next_engine_id += 1;
        self.pending_hint = Some(id);
        vec![Effect::Engine(EngineRequest {
            id,
            kind: EngineKind::Analyze,
            purpose: EnginePurpose::Hint,
            profile: None,
            states: vec![self.game.clone()],
            budget: HINT_BUDGET,
        })]
    }
    pub(super) fn on_engine(&mut self, event: EngineEvent) -> Vec<Effect> {
        if self.pending_engine == Some(event.id) {
            self.pending_engine = None;
            self.thinking_since = None;
            if self.is_over() {
                return Vec::new();
            }
            let failure = match event.result {
                Ok(EngineResponse::Move(mv)) if self.game.is_legal(mv) => {
                    self.genmove_retries = 0;
                    self.apply(mv);
                    return self.ai_effects();
                }
                Ok(EngineResponse::Move(_)) => String::from(i18n::t(
                    self.lang,
                    "引擎返回了非法走子",
                    "engine returned an illegal move",
                )),
                Ok(EngineResponse::Analysis(_) | EngineResponse::Analyses(_)) => {
                    return Vec::new();
                }
                Err(err) => match self.lang {
                    Language::Zh => format!("引擎错误：{err}"),
                    Language::En => format!("engine error: {err}"),
                },
            };
            // 首次失败：同局面、同预算重试一次；仍失败则回退纯 Rust。
            if self.genmove_retries == 0 {
                self.genmove_retries = 1;
                self.message = match self.lang {
                    Language::Zh => format!("{failure}；重试一次"),
                    Language::En => format!("{failure}; retrying once"),
                };
                return self.ai_effects();
            }
            self.genmove_retries = 0;
            let fallback = self.pure_rust_move();
            self.apply(fallback);
            self.message = match self.lang {
                Language::Zh => format!("{failure}；改用纯 Rust 兜底"),
                Language::En => format!("{failure}; using pure-Rust fallback"),
            };
            return self.ai_effects();
        }
        if self.pending_hint == Some(event.id) {
            self.pending_hint = None;
            return match event.result {
                Ok(EngineResponse::Analysis(analysis)) => {
                    self.hint_candidates = analysis
                        .candidates
                        .iter()
                        .take(3)
                        .enumerate()
                        .map(|(index, candidate)| CandidateView {
                            point: candidate.point,
                            rank: u8::try_from(index + 1).unwrap_or(u8::MAX),
                            winrate: Some(candidate.winrate),
                            score_lead: Some(candidate.score_lead),
                            pv_points: candidate.pv.iter().take(6).copied().collect(),
                        })
                        .collect();
                    self.hint = Some(hint_panel(&analysis, self.board_size(), self.lang));
                    Vec::new()
                }
                Ok(_) => Vec::new(),
                Err(err) => {
                    self.message = match self.lang {
                        Language::Zh => format!("提示失败：{err}"),
                        Language::En => format!("hint: {err}"),
                    };
                    Vec::new()
                }
            };
        }
        Vec::new()
    }
}

/// 把引擎分析结果格式化为提示面板：胜率/目差 + 前 3 候选。
///
/// 纯 Rust 候选（`visits == 0`）展示启发式分数，KataGo 候选展示胜率与目差。
fn hint_panel(analysis: &Analysis, size: u8, lang: Language) -> AnalysisPanel {
    let heuristic = !analysis.candidates.is_empty()
        && analysis
            .candidates
            .iter()
            .all(|candidate| candidate.visits == 0);
    let mut lines = vec![if heuristic {
        String::from(i18n::t(
            lang,
            "纯 Rust 启发分析（未启用外部分析引擎）",
            "pure-Rust heuristic analysis (no external engine)",
        ))
    } else {
        match lang {
            Language::Zh => format!(
                "胜率 {:.1}% | 目差 {:+.1}",
                analysis.winrate * 100.0,
                analysis.score_lead
            ),
            Language::En => format!(
                "winrate {:.1}% | lead {:+.1}",
                analysis.winrate * 100.0,
                analysis.score_lead
            ),
        }
    }];
    if analysis.candidates.is_empty() {
        lines.push(String::from(i18n::t(lang, "没有候选点", "no candidates")));
    }
    for candidate in analysis.candidates.iter().take(3) {
        let label = convert::point_label(candidate.point, size);
        lines.push(if candidate.visits == 0 {
            match lang {
                Language::Zh => format!("{label} 启发分 {:+.1}", candidate.score_lead),
                Language::En => format!("{label} heur {:+.1}", candidate.score_lead),
            }
        } else {
            match lang {
                Language::Zh => format!(
                    "{label} 胜率 {:.1}% 目差 {:+.1}",
                    candidate.winrate * 100.0,
                    candidate.score_lead
                ),
                Language::En => format!(
                    "{label} win {:.1}% lead {:+.1}",
                    candidate.winrate * 100.0,
                    candidate.score_lead
                ),
            }
        });
    }
    AnalysisPanel {
        title: String::from(i18n::t(lang, " 提示 ", " Hint ")),
        lines,
        candidates: Vec::new(),
        candidate_line: None,
        curve: Vec::new(),
        score_curve: Vec::new(),
        curve_nodes: Vec::new(),
        heuristic,
    }
}
