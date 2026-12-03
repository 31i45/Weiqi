//! 本地对局的只读视图构建：状态栏、球员栏、分数/计分/结果面板与棋子收集。

use std::time::Duration;

use weiqi_core::{
    Color, GameState, Move, PlayerClockView, Point, Ruleset, TimeControl, TimeSystem,
};

use crate::app_core::{GaugeView, Language, PanelView, PlayerView, fill_ratio};
use crate::convert;
use crate::i18n;

use super::{LocalApp, StrongestBackend};

/// 单方计时的可视化数据：有效剩余秒数、百分比、是否紧张、是否在读秒。
///
/// 主时限与读秒/加拿大周期分别按各自的总额计算比例；不限时返回全空。
fn clock_pressure(
    control: TimeControl,
    view: PlayerClockView,
) -> (Option<u64>, Option<u8>, bool, bool) {
    if control.system == TimeSystem::None || view.unlimited {
        return (None, None, false, false);
    }
    let (left, total) = if view.in_byoyomi {
        (view.byoyomi_left, control.byoyomi)
    } else {
        (view.main_left, control.main)
    };
    let seconds = left.as_secs();
    let percent = if total.is_zero() {
        0
    } else {
        ((left.as_secs_f64() / total.as_secs_f64()) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8
    };
    let low = if view.in_byoyomi {
        left <= Duration::from_secs(10)
    } else {
        left <= Duration::from_secs(30)
    };
    (Some(seconds), Some(percent), low, view.in_byoyomi)
}

impl LocalApp {
    /// 状态栏：行棋方、双方剩余时间、双方提子数、手数、贴目。
    #[must_use]
    pub fn status_line(&self) -> String {
        let (black_captures, white_captures) = self.game.captures();
        let (black_clock, white_clock) = self.clock_views();
        let control = self.clock.control();
        let mut line = match self.lang {
            Language::Zh => format!(
                "{}行棋 | 黑 {} 白 {} | 提子 黑 {} 白 {} | 第 {} 手 | 贴目 {:.1}",
                i18n::color(self.lang, self.game.to_move()),
                convert::player_clock_text(control, black_clock),
                convert::player_clock_text(control, white_clock),
                black_captures,
                white_captures,
                self.game.move_number(),
                self.game.config().komi
            ),
            Language::En => format!(
                "{} to move | B {} W {} | captures B {} W {} | move {} | komi {:.1}",
                convert::color_name(self.game.to_move()),
                convert::player_clock_text(control, black_clock),
                convert::player_clock_text(control, white_clock),
                black_captures,
                white_captures,
                self.game.move_number(),
                self.game.config().komi
            ),
        };
        if let Some(label) = &self.opponent_label {
            line.push_str(&match self.lang {
                Language::Zh => format!(" | 对手 {label}"),
                Language::En => format!(" | vs {label}"),
            });
        }
        if let Some(strongest) = self.strongest_backend {
            let backend = match strongest {
                StrongestBackend::KataGo => "KataGo",
                StrongestBackend::HumanSl => "Human SL",
                StrongestBackend::PureRust => match self.lang {
                    Language::Zh => "纯 Rust",
                    Language::En => "pure Rust",
                },
            };
            line.push_str(&match self.lang {
                Language::Zh => format!(" | 最强 {backend}"),
                Language::En => format!(" | strongest {backend}"),
            });
        }
        if self.scoring {
            line.push_str(i18n::t(
                self.lang,
                " | 计分：标记死子",
                " | scoring: mark dead stones",
            ));
        }
        if self.pending_engine.is_some() && !self.is_over() {
            match (self.thinking_since, self.last_tick) {
                (Some(since), Some(now)) => {
                    let secs = now.saturating_duration_since(since).as_secs_f64();
                    line.push_str(&match self.lang {
                        Language::Zh => format!(" | AI 思考中 {secs:.1}s"),
                        Language::En => format!(" | AI thinking {secs:.1}s"),
                    });
                }
                _ => line.push_str(i18n::t(self.lang, " | AI 思考中", " | AI thinking")),
            }
        }
        line
    }

    /// AI 已思考的秒数；没有进行中的引擎请求或对局已结束时为 `None`。
    #[must_use]
    pub fn thinking_elapsed_secs(&self) -> Option<f64> {
        if self.pending_engine.is_none() || self.is_over() {
            return None;
        }
        let since = self.thinking_since?;
        let now = self.last_tick?;
        Some(now.saturating_duration_since(since).as_secs_f64())
    }

    /// 终局结果文案；对局未结束时为 `None`。超时优先于棋盘终局。
    #[must_use]
    pub fn result_text(&self) -> Option<String> {
        if let Some(winner) = self.timeout_winner {
            let score = self.game.score();
            return Some(format!(
                "{}{}",
                i18n::timeout_text(self.lang, winner, &score),
                i18n::score_breakdown(self.lang, &score)
            ));
        }
        self.game.result().map(|result| {
            let mut text = i18n::result_text(self.lang, result);
            text.push_str(&i18n::score_breakdown(self.lang, &result.score));
            text
        })
    }
    /// 棋盘上所有棋子，供渲染使用。
    #[must_use]
    pub fn stones(&self) -> Vec<(Point, Color)> {
        collect_stones(&self.game)
    }
    /// 当前计时条；不限时返回 `None`。
    pub(super) fn gauge(&self) -> Option<GaugeView> {
        let control = self.clock.control();
        if control.main.is_zero() {
            return None;
        }
        let (black, white) = self.clock_views();
        let view = if self.game.to_move() == Color::Black {
            black
        } else {
            white
        };
        let (left, total) = if view.in_byoyomi {
            (view.byoyomi_left, control.byoyomi)
        } else {
            (view.main_left, control.main)
        };
        Some(GaugeView {
            ratio: fill_ratio(left.as_secs_f64(), total.as_secs_f64()),
            label: convert::player_clock_text(self.clock.control(), view),
        })
    }
    /// 双方球员栏：热座为 Black/White；人机对局显示人类与对手档位。
    pub(super) fn player_views(&self) -> (PlayerView, PlayerView) {
        let (black_captures, white_captures) = self.game.captures();
        let (black_clock, white_clock) = self.clock_views();
        let control = self.clock.control();
        let (black_name, black_rank, white_name, white_rank) = match (&self.opponent_id, self.human)
        {
            (Some(_), Color::Black) => (
                String::from(i18n::human(self.lang)),
                None,
                self.opponent_name
                    .clone()
                    .or_else(|| self.opponent_id.clone())
                    .unwrap_or_else(|| String::from(i18n::ai(self.lang))),
                self.opponent_rank.clone(),
            ),
            (Some(_), Color::White) => (
                self.opponent_name
                    .clone()
                    .or_else(|| self.opponent_id.clone())
                    .unwrap_or_else(|| String::from(i18n::ai(self.lang))),
                self.opponent_rank.clone(),
                String::from(i18n::human(self.lang)),
                None,
            ),
            (None, _) => (
                String::from(i18n::color(self.lang, Color::Black)),
                None,
                String::from(i18n::color(self.lang, Color::White)),
                None,
            ),
        };
        let active = !self.scoring && !self.is_over();
        let (black_seconds, black_percent, black_low, black_byoyomi) =
            clock_pressure(control, black_clock);
        let (white_seconds, white_percent, white_low, white_byoyomi) =
            clock_pressure(control, white_clock);
        (
            PlayerView {
                name: black_name,
                color: Color::Black,
                rank: black_rank,
                clock: convert::player_clock_text(control, black_clock),
                clock_seconds: black_seconds,
                clock_percent: black_percent,
                clock_low: black_low,
                in_byoyomi: black_byoyomi,
                captures: black_captures,
                active: active && self.game.to_move() == Color::Black,
            },
            PlayerView {
                name: white_name,
                color: Color::White,
                rank: white_rank,
                clock: convert::player_clock_text(control, white_clock),
                clock_seconds: white_seconds,
                clock_percent: white_percent,
                clock_low: white_low,
                in_byoyomi: white_byoyomi,
                captures: white_captures,
                active: active && self.game.to_move() == Color::White,
            },
        )
    }

    /// 手数标记：历史中的落子点与对应手数。
    pub(super) fn move_numbers(&self) -> Vec<(Point, usize)> {
        self.game
            .history()
            .iter()
            .enumerate()
            .filter_map(|(index, mv)| match mv {
                Move::Play(point) => Some((*point, index + 1)),
                Move::Pass | Move::Resign => None,
            })
            .collect()
    }

    fn ruleset_name(&self) -> &'static str {
        i18n::ruleset(self.lang, self.game.config().ruleset)
    }

    /// 实时分数面板：规则、贴目、双方得分与提子；计分阶段使用已标记死子。
    pub(super) fn score_panel(&self) -> PanelView {
        let score = if self.scoring {
            self.game.score_with(&self.dead)
        } else {
            self.game.score()
        };
        let (black_captures, white_captures) = self.game.captures();
        let japanese = self.game.config().ruleset == Ruleset::Japanese;
        let lines = match self.lang {
            Language::Zh => {
                let mut lines = vec![format!(
                    "{} · 贴目 {:.1}",
                    self.ruleset_name(),
                    self.game.config().komi
                )];
                if japanese {
                    // 日本规则：分数 = 地域 + 提子（白方再加贴目），不用「子 + 目」。
                    lines.push(format!(
                        "黑 {:.1} = 地域 {} + 提子 {}",
                        score.black, score.black_territory, score.black_prisoners
                    ));
                    lines.push(format!(
                        "白 {:.1} = 地域 {} + 提子 {} + 贴目 {:.1}",
                        score.white,
                        score.white_territory,
                        score.white_prisoners,
                        self.game.config().komi
                    ));
                } else {
                    lines.push(format!(
                        "黑 {:.1} = {} 子 + {} 目",
                        score.black, score.black_stones, score.black_territory
                    ));
                    lines.push(format!(
                        "白 {:.1} = {} 子 + {} 目 + 贴目 {:.1}",
                        score.white,
                        score.white_stones,
                        score.white_territory,
                        self.game.config().komi
                    ));
                }
                lines.push(format!("提子 黑 {black_captures} · 白 {white_captures}"));
                lines
            }
            Language::En => {
                let mut lines = vec![format!(
                    "{} · komi {:.1}",
                    self.ruleset_name(),
                    self.game.config().komi
                )];
                if japanese {
                    // Japanese scoring: score = territory + prisoners (white adds komi).
                    lines.push(format!(
                        "B {:.1} = territory {} + prisoners {}",
                        score.black, score.black_territory, score.black_prisoners
                    ));
                    lines.push(format!(
                        "W {:.1} = territory {} + prisoners {} + komi {:.1}",
                        score.white,
                        score.white_territory,
                        score.white_prisoners,
                        self.game.config().komi
                    ));
                } else {
                    lines.push(format!(
                        "B {:.1} = {} {} + {} territory",
                        score.black,
                        score.black_stones,
                        stones_unit(score.black_stones),
                        score.black_territory
                    ));
                    lines.push(format!(
                        "W {:.1} = {} {} + {} territory + komi {:.1}",
                        score.white,
                        score.white_stones,
                        stones_unit(score.white_stones),
                        score.white_territory,
                        self.game.config().komi
                    ));
                }
                lines.push(format!("captures B {black_captures} · W {white_captures}"));
                lines
            }
        };
        PanelView {
            title: String::from(i18n::t(self.lang, " 分数 ", " Score ")),
            lines,
        }
    }

    /// 计分阶段面板：规则、提子、死子计数、分数预览与按键提示。
    pub(super) fn scoring_panel(&self) -> PanelView {
        let mut black_dead = 0;
        let mut white_dead = 0;
        for point in &self.dead {
            match self.game.board().get(*point) {
                Some(Color::Black) => black_dead += 1,
                Some(Color::White) => white_dead += 1,
                None => {}
            }
        }
        let (black_captures, white_captures) = self.game.captures();
        let score = self.game.score_with(&self.dead);
        let winner = match (self.lang, score.winner) {
            (Language::Zh, Some(Color::Black)) => "黑胜",
            (Language::Zh, Some(Color::White)) => "白胜",
            (Language::Zh, None) => "平局",
            (Language::En, Some(Color::Black)) => "B+",
            (Language::En, Some(Color::White)) => "W+",
            (Language::En, None) => "even",
        };
        let lines = match self.lang {
            Language::Zh => vec![
                format!(
                    "{} · 贴目 {:.1} · 提子 黑 {} 白 {}",
                    self.ruleset_name(),
                    self.game.config().komi,
                    black_captures,
                    white_captures
                ),
                format!("死子 黑 {black_dead} · 白 {white_dead}"),
                format!(
                    "预览 黑 {:.1} : 白 {:.1}（{winner}）",
                    score.black, score.white
                ),
                String::from("方向键移动 · d 标记死子"),
                String::from("Enter：同意"),
                String::from("Esc：继续对局"),
            ],
            Language::En => vec![
                format!(
                    "{} · komi {:.1} · captures B {} W {}",
                    self.ruleset_name(),
                    self.game.config().komi,
                    black_captures,
                    white_captures
                ),
                format!("dead stones B {black_dead} · W {white_dead}"),
                format!(
                    "preview B {:.1} : W {:.1} ({winner})",
                    score.black, score.white
                ),
                String::from("arrows move · d dead"),
                String::from("enter: agree"),
                String::from("esc: resume"),
            ],
        };
        PanelView {
            title: String::from(i18n::t(self.lang, " 计分 ", " Scoring ")),
            lines,
        }
    }

    /// 终局结果面板；对局未结束时为 `None`。
    ///
    /// 卡片只保留一行业已定局的结论、每方一行分数明细和一行操作提示；
    /// 胜方、原因与分数不再在相邻行里重复出现。
    pub(super) fn result_panel(&self) -> Option<PanelView> {
        let (winner, reason, score) = self.end_summary()?;
        let reason_text = i18n::finish_reason(self.lang, reason);
        let mut lines = vec![match (self.lang, winner) {
            (Language::Zh, Some(color)) => {
                format!("{}获胜 · {reason_text}", i18n::color(self.lang, color))
            }
            (Language::Zh, None) => format!("平局 · {reason_text}"),
            (Language::En, Some(color)) => {
                format!("{} wins · {reason_text}", i18n::color(self.lang, color))
            }
            (Language::En, None) => format!("Draw · {reason_text}"),
        }];
        if self.game.config().ruleset == Ruleset::Japanese {
            // 数目法下分数 = 地域 + 提子（含死子），白方再加贴目。
            match self.lang {
                Language::Zh => {
                    lines.push(format!(
                        "黑 {:.1} = 地域 {} + 提子 {}",
                        score.black, score.black_territory, score.black_prisoners
                    ));
                    lines.push(format!(
                        "白 {:.1} = 地域 {} + 提子 {} + 贴目 {:.1}",
                        score.white,
                        score.white_territory,
                        score.white_prisoners,
                        self.game.config().komi
                    ));
                }
                Language::En => {
                    lines.push(format!(
                        "B {:.1} = territory {} + prisoners {}",
                        score.black, score.black_territory, score.black_prisoners
                    ));
                    lines.push(format!(
                        "W {:.1} = territory {} + prisoners {} + komi {:.1}",
                        score.white,
                        score.white_territory,
                        score.white_prisoners,
                        self.game.config().komi
                    ));
                }
            }
        } else {
            match self.lang {
                Language::Zh => {
                    lines.push(format!(
                        "黑 {:.1}（{} 子 + {} 目）",
                        score.black, score.black_stones, score.black_territory
                    ));
                    lines.push(format!(
                        "白 {:.1}（{} 子 + {} 目 + 贴目 {:.1}）",
                        score.white,
                        score.white_stones,
                        score.white_territory,
                        self.game.config().komi
                    ));
                }
                Language::En => {
                    lines.push(format!(
                        "B {:.1} ({} {} + {} territory)",
                        score.black,
                        score.black_stones,
                        stones_unit(score.black_stones),
                        score.black_territory
                    ));
                    lines.push(format!(
                        "W {:.1} ({} {} + {} territory + komi {:.1})",
                        score.white,
                        score.white_stones,
                        stones_unit(score.white_stones),
                        score.white_territory,
                        self.game.config().komi
                    ));
                }
            }
        }
        lines.push(String::from(i18n::t(
            self.lang,
            "r 复盘 · n 新局 · s 保存 SGF · q 退出",
            "r: review · n: new game · s: save SGF · q: quit",
        )));
        Some(PanelView {
            title: String::from(i18n::t(self.lang, " 结果 ", " Result ")),
            lines,
        })
    }
}

/// 从对局棋盘收集所有棋子。
/// 英文棋子单位：1 用单数，其余用复数。
pub(super) fn stones_unit(count: u32) -> &'static str {
    if count == 1 { "stone" } else { "stones" }
}

fn collect_stones(game: &GameState) -> Vec<(Point, Color)> {
    let size = game.config().size;
    let board = game.board();
    let mut stones = Vec::new();
    for y in 0..size {
        for x in 0..size {
            let point = Point::new(x, y);
            if let Some(color) = board.get(point) {
                stones.push((point, color));
            }
        }
    }
    stones
}
