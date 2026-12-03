//! 对局前的引擎准备：档位解析、外部引擎包装与纯 Rust 兜底。
//!
//! 这是 TUI `prepare_local_setup` 的公开 API 薄复刻：任何引擎问题都只降级并
//! 记录提示，不返回错误，保证纯 Rust 后端永远可以下完一局。

use std::sync::mpsc::{self, Receiver, Sender};

use weiqi_bot::{
    Backend, BotCatalog, BotEngine, BotPlan, BotProfile, EngineAvailability, plan_for,
};
use weiqi_client::engine_config::{self, EngineStore};
use weiqi_client::fallback_engine::FallbackEngine;
use weiqi_client::local::StrongestBackend;
use weiqi_engine::{Budget, Engine};

/// 纯 Rust 提示档位；热座与无分析引擎时兜底。
pub const HINT_PROFILE_ID: &str = "kyu_10k";

/// 启动阶段解析好的走子/提示引擎与对手展示信息。
pub struct PreparedEngines {
    /// 走子引擎；热座或未解析成功时为 `None`。
    pub move_engine: Option<Box<dyn Engine + Send>>,
    /// 提示/分析引擎；纯 Rust 提示永远可用。
    pub hint_engine: Option<Box<dyn Engine + Send>>,
    /// 提示引擎是否由外部分析引擎提供；纯 Rust 无法给出真实胜率。
    pub analysis_external: bool,
    /// 启动阶段需要进入状态栏的降级/回退说明。
    pub notices: Vec<String>,
    /// 包装引擎首次回退时的通知；主循环每帧非阻塞排空。
    pub fallback_notices: Receiver<String>,
    /// 状态栏对手标签，例如 `kyu_10k (10k, heuristic)`。
    pub opponent_label: Option<String>,
    /// 对手展示名。
    pub opponent_name: Option<String>,
    /// 对手估算等级。
    pub opponent_rank: Option<String>,
    /// 实际使用的对手档位 id；热座为 `None`。
    pub opponent_id: Option<String>,
    /// 走子请求预算；热座使用默认值。
    pub move_budget: Budget,
    /// 状态栏常驻的当前最强后端。
    pub strongest: StrongestBackend,
}

/// 按棋盘、贴目、种子与对手档位准备引擎；从不失败。
///
/// `english` 决定可恢复提示的语言：英文界面不得混入中文错误文本。
#[must_use]
pub fn prepare(
    size: u8,
    komi: f32,
    seed: u64,
    opponent: Option<&str>,
    english: bool,
) -> PreparedEngines {
    let loaded = EngineStore::load_with_sidecar();
    let store = loaded.store;
    let catalog = BotCatalog::builtin();
    let availability = store.availability();
    let strongest = strongest_backend(availability);
    let hint_profile = catalog.get(HINT_PROFILE_ID).cloned();

    let (notice_tx, notice_rx) = mpsc::channel();
    let mut notices = Vec::new();
    if let Some(warning) = loaded.warning {
        notices.push(warning);
    }

    let Some(requested) = opponent else {
        return hotseat(hint_profile, seed, notice_rx, notices, strongest);
    };

    let Some(initial) = plan_for(&catalog, requested, availability) else {
        notices.push(if english {
            format!("unknown opponent '{requested}'; using pure-Rust {HINT_PROFILE_ID}")
        } else {
            format!("未知对手「{requested}」；改用纯 Rust {HINT_PROFILE_ID}")
        });
        return match hint_profile {
            Some(profile) => PreparedEngines {
                move_engine: Some(Box::new(BotEngine::new(profile.clone(), seed))),
                hint_engine: Some(Box::new(BotEngine::new(profile.clone(), seed))),
                analysis_external: false,
                notices,
                fallback_notices: notice_rx,
                opponent_label: Some(opponent_label(&profile, None)),
                opponent_name: Some(profile.name.clone()),
                opponent_rank: Some(profile.rank.to_string()),
                opponent_id: Some(profile.id.clone()),
                move_budget: profile.budget,
                strongest,
            },
            None => hotseat(None, seed, notice_rx, notices, strongest),
        };
    };

    let mut plan = initial;
    if plan.degraded_from.is_some() {
        if let Some(reason) = degradation_notice(&plan, &catalog, english) {
            notices.push(reason);
        }
    }

    let mut move_engine =
        match engine_config::prepare_engine(&plan.profile, &store, size, komi, seed) {
            Ok(engine) => engine,
            Err(err) => {
                notices.push(err);
                let fallback = plan_for(
                    &catalog,
                    requested,
                    EngineAvailability {
                        katago: false,
                        human_sl: false,
                    },
                );
                match fallback {
                    Some(next) => {
                        if let Some(reason) = degradation_notice(&next, &catalog, english) {
                            notices.push(reason);
                        }
                        plan = next;
                        match engine_config::prepare_engine(&plan.profile, &store, size, komi, seed)
                        {
                            Ok(engine) => engine,
                            Err(err) => {
                                notices.push(err);
                                Box::new(BotEngine::new(plan.profile.clone(), seed))
                            }
                        }
                    }
                    None => {
                        notices.push(if english {
                            format!(
                                "no pure-Rust fallback for '{requested}'; using {HINT_PROFILE_ID}"
                            )
                        } else {
                            format!("「{requested}」没有纯 Rust 降级档位；改用 {HINT_PROFILE_ID}")
                        });
                        let profile = hint_profile.clone().unwrap_or_else(|| plan.profile.clone());
                        plan = BotPlan {
                            profile: profile.clone(),
                            degraded_from: Some(requested.to_owned()),
                            reason: None,
                            reason_en: None,
                        };
                        Box::new(BotEngine::new(profile, seed))
                    }
                }
            }
        };

    let label = opponent_label(&plan.profile, None);
    if plan.profile.requires_engine() {
        if let Some(fallback) = pure_rust_profile(&catalog, &plan.profile) {
            move_engine = Box::new(FallbackEngine::new_with_notice(
                move_engine,
                BotEngine::new(fallback, seed),
                label.clone(),
                notice_tx.clone(),
            ));
        }
    }

    let (hint_engine, analysis_external) = hint_engine(
        &plan.profile,
        &store,
        &catalog,
        size,
        komi,
        seed,
        hint_profile,
        &label,
        &notice_tx,
        &mut notices,
        english,
    );

    PreparedEngines {
        move_engine: Some(move_engine),
        hint_engine,
        analysis_external,
        notices,
        fallback_notices: notice_rx,
        opponent_label: Some(label),
        opponent_name: Some(plan.profile.name.clone()),
        opponent_rank: Some(plan.profile.rank.to_string()),
        opponent_id: Some(plan.profile.id.clone()),
        move_budget: plan.profile.budget,
        strongest,
    }
}

/// 复盘分析引擎的解析结果；永不返回“没有引擎”。
pub struct ReviewAnalysis {
    /// 实际可用的分析引擎；纯 Rust 保底始终存在。
    pub engine: Option<Box<dyn Engine + Send>>,
    /// 是否使用了外部引擎（KataGo / Human SL）。
    pub external: bool,
    /// 外部引擎不可用的原因；由界面按语言展示。
    pub error: Option<String>,
    /// 读取引擎配置时的警告。
    pub notices: Vec<String>,
}

/// 为复盘选择分析引擎：优先最强外部引擎，失败时回退纯 Rust。
#[must_use]
pub fn prepare_review_analysis(size: u8, komi: f32) -> ReviewAnalysis {
    let loaded = EngineStore::load_with_sidecar();
    let notices: Vec<String> = loaded.warning.into_iter().collect();
    let store = loaded.store;
    let catalog = BotCatalog::builtin();
    let availability = store.availability();
    if let Some(plan) = plan_for(&catalog, "max", availability) {
        if plan.profile.requires_engine() {
            match engine_config::prepare_analysis_engine(&plan.profile, &store, size, komi) {
                Ok(engine) => {
                    return ReviewAnalysis {
                        engine: Some(engine),
                        external: true,
                        error: None,
                        notices,
                    };
                }
                Err(err) => {
                    let engine = catalog.get(HINT_PROFILE_ID).cloned().map(|profile| {
                        Box::new(BotEngine::new(profile, 1)) as Box<dyn Engine + Send>
                    });
                    return ReviewAnalysis {
                        engine,
                        external: false,
                        error: Some(err),
                        notices,
                    };
                }
            }
        }
    }
    let engine = catalog
        .get(HINT_PROFILE_ID)
        .cloned()
        .map(|profile| Box::new(BotEngine::new(profile, 1)) as Box<dyn Engine + Send>);
    ReviewAnalysis {
        engine,
        external: false,
        error: None,
        notices,
    }
}

/// 热座：没有走子引擎，提示仍用纯 Rust。
fn hotseat(
    hint_profile: Option<BotProfile>,
    seed: u64,
    fallback_notices: Receiver<String>,
    notices: Vec<String>,
    strongest: StrongestBackend,
) -> PreparedEngines {
    PreparedEngines {
        move_engine: None,
        hint_engine: hint_profile.map(|profile| Box::new(BotEngine::new(profile, seed)) as _),
        analysis_external: false,
        notices,
        fallback_notices,
        opponent_label: None,
        opponent_name: None,
        opponent_rank: None,
        opponent_id: None,
        move_budget: Budget::default(),
        strongest,
    }
}

/// GUI 的降级提示：用档位展示名而非内部 id，并指向设置页的引擎管理。
///
/// `BotPlan::reason` 面向 CLI，包含 `weiqi engine setup --from-dir …` 这类
/// 命令行片段；直接放进对局侧栏会在 300 pt 宽度里折成三行。这里改用
/// “初段 (1d) → 10 级 (10k)” 的展示名，并把处理入口指向界面内的引擎管理。
fn degradation_notice(plan: &BotPlan, catalog: &BotCatalog, english: bool) -> Option<String> {
    let requested_id = plan.degraded_from.as_deref()?;
    let requested = catalog.get(requested_id)?;
    let from = requested.display_name(english);
    let to = plan.profile.display_name(english);
    let backend = match &requested.backend {
        Backend::KataGo { .. } => "KataGo",
        Backend::HumanSl { .. } => "Human SL",
        Backend::Heuristic { .. } => {
            if english {
                "pure-Rust"
            } else {
                "纯 Rust"
            }
        }
    };
    Some(if english {
        format!(
            "{backend} unavailable; switched from {from} to {to}. \
             Check or import engine packages under Settings > Engines."
        )
    } else {
        format!(
            "{backend} 不可用，已从「{from}」降到「{to}」。\
             可在设置页的「引擎…」中检查或导入引擎包。"
        )
    })
}

/// 按档位准备提示引擎；外部分析引擎不可用或启动失败时回退纯 Rust。
#[allow(clippy::too_many_arguments)]
fn hint_engine(
    profile: &BotProfile,
    store: &EngineStore,
    catalog: &BotCatalog,
    size: u8,
    komi: f32,
    seed: u64,
    hint_profile: Option<BotProfile>,
    label: &str,
    notice_tx: &Sender<String>,
    notices: &mut Vec<String>,
    english: bool,
) -> (Option<Box<dyn Engine + Send>>, bool) {
    if !profile.requires_engine() {
        return (
            hint_profile.map(|profile| Box::new(BotEngine::new(profile, seed)) as _),
            false,
        );
    }
    match engine_config::prepare_analysis_engine(profile, store, size, komi) {
        Ok(engine) => match pure_rust_profile(catalog, profile) {
            Some(fallback) => (
                Some(Box::new(FallbackEngine::new_with_notice(
                    engine,
                    BotEngine::new(fallback, seed),
                    label.to_owned(),
                    notice_tx.clone(),
                ))),
                true,
            ),
            None => (Some(engine), true),
        },
        Err(err) => {
            notices.push(if english {
                format!("hint engine unavailable ({err}); using pure-Rust hints")
            } else {
                format!("提示引擎不可用（{err}）；改用纯 Rust 提示")
            });
            (
                hint_profile.map(|profile| Box::new(BotEngine::new(profile, seed)) as _),
                false,
            )
        }
    }
}

/// 请求档位对应的最近纯 Rust 档位；找不到时退回内置提示档位。
fn pure_rust_profile(catalog: &BotCatalog, requested: &BotProfile) -> Option<BotProfile> {
    plan_for(
        catalog,
        &requested.id,
        EngineAvailability {
            katago: false,
            human_sl: false,
        },
    )
    .map(|plan| plan.profile)
    .or_else(|| catalog.get(HINT_PROFILE_ID).cloned())
}

fn opponent_label(profile: &BotProfile, degraded_reason: Option<&str>) -> String {
    let mut label = format!(
        "{} ({}, {})",
        profile.id,
        profile.rank,
        backend_label(&profile.backend)
    );
    if let Some(reason) = degraded_reason {
        label.push_str(&format!(" | degraded: {reason}"));
    }
    label
}

fn backend_label(backend: &Backend) -> &'static str {
    match backend {
        Backend::Heuristic { .. } => "heuristic",
        Backend::KataGo { .. } => "katago",
        Backend::HumanSl { .. } => "human-sl",
    }
}

fn strongest_backend(availability: EngineAvailability) -> StrongestBackend {
    if availability.katago {
        StrongestBackend::KataGo
    } else if availability.human_sl {
        StrongestBackend::HumanSl
    } else {
        StrongestBackend::PureRust
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_engines() -> EngineAvailability {
        EngineAvailability {
            katago: false,
            human_sl: false,
        }
    }

    #[test]
    fn degradation_notice_uses_display_names_and_points_to_settings() {
        let catalog = BotCatalog::builtin();
        let plan = plan_for(&catalog, "dan_1d", no_engines()).expect("dan_1d 应存在");
        let zh = degradation_notice(&plan, &catalog, false).expect("应生成中文提示");
        assert!(zh.contains("KataGo 不可用"), "{zh}");
        assert!(zh.contains("初段") && zh.contains("10 级"), "{zh}");
        assert!(zh.contains("设置页"), "{zh}");
        assert!(!zh.contains("weiqi engine"), "GUI 提示不应包含命令行: {zh}");

        let en = degradation_notice(&plan, &catalog, true).expect("应生成英文提示");
        assert!(en.contains("KataGo unavailable"), "{en}");
        assert!(en.contains("1 dan") && en.contains("10 kyu"), "{en}");
        assert!(en.contains("Settings > Engines"), "{en}");
        assert!(
            !en.contains("weiqi engine"),
            "GUI hint must not embed CLI: {en}"
        );
    }

    #[test]
    fn degradation_notice_is_none_for_available_profile() {
        let catalog = BotCatalog::builtin();
        let plan = plan_for(&catalog, "beginner_30k", no_engines()).expect("beginner_30k 应存在");
        assert!(degradation_notice(&plan, &catalog, false).is_none());
    }
}
