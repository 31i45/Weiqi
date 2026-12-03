//! 界面文案的唯一来源：中文默认，`--lang en` 切换。
//!
//! 这里只放展示文本与句子拼装，不放业务逻辑；专有名词（KataGo、SGF、
//! visits 等）保持原样。面板、状态栏与提示都从这里取词，避免中英漂移。

use weiqi_core::{Color, EndReason, GameResult, Move, RuleViolation, Ruleset, Score};

use crate::app_core::{FinishReason, Language};
use crate::convert;

/// 二选一文案。
#[must_use]
pub const fn t(lang: Language, zh: &'static str, en: &'static str) -> &'static str {
    match lang {
        Language::Zh => zh,
        Language::En => en,
    }
}

/// 正文里的颜色名。
#[must_use]
pub const fn color(lang: Language, color: Color) -> &'static str {
    match (lang, color) {
        (Language::Zh, Color::Black) => "黑方",
        (Language::Zh, Color::White) => "白方",
        (Language::En, Color::Black) => "Black",
        (Language::En, Color::White) => "White",
    }
}

/// 人类玩家显示名。
#[must_use]
pub const fn human(lang: Language) -> &'static str {
    t(lang, "人类", "Human")
}

/// 电脑玩家显示名。
#[must_use]
pub const fn ai(_lang: Language) -> &'static str {
    "AI"
}

/// 规则名。
#[must_use]
pub const fn ruleset(lang: Language, ruleset: Ruleset) -> &'static str {
    match (lang, ruleset) {
        (Language::Zh, Ruleset::Chinese) => "中国规则（数子）",
        (Language::Zh, Ruleset::Japanese) => "日本规则（数目）",
        (Language::En, Ruleset::Chinese) => "Chinese area",
        (Language::En, Ruleset::Japanese) => "Japanese territory",
    }
}

/// 规则内核的终局原因名。
#[must_use]
pub const fn end_reason(lang: Language, reason: EndReason) -> &'static str {
    match (lang, reason) {
        (Language::Zh, EndReason::DoublePass) => "双方停一手",
        (Language::Zh, EndReason::ScoreAgreed) => "确认数子",
        (Language::Zh, EndReason::Resign) => "认输",
        (Language::En, EndReason::DoublePass) => "double pass",
        (Language::En, EndReason::ScoreAgreed) => "score agreed",
        (Language::En, EndReason::Resign) => "resignation",
    }
}

/// 本地终局原因名（含超时）。
#[must_use]
pub const fn finish_reason(lang: Language, reason: FinishReason) -> &'static str {
    match (lang, reason) {
        (Language::Zh, FinishReason::Scored) => "双方确认数子",
        (Language::Zh, FinishReason::Resign) => "认输",
        (Language::Zh, FinishReason::Timeout) => "超时",
        (Language::En, FinishReason::Scored) => "score agreed",
        (Language::En, FinishReason::Resign) => "resignation",
        (Language::En, FinishReason::Timeout) => "timeout",
    }
}

/// 停一手。
#[must_use]
pub const fn pass(lang: Language) -> &'static str {
    t(lang, "停一手", "pass")
}

/// 认输。
#[must_use]
pub const fn resign(lang: Language) -> &'static str {
    t(lang, "认输", "resign")
}

/// 走子文本：落子用坐标，停一手/认输用本地化词。
#[must_use]
pub fn move_label(lang: Language, mv: Move, size: u8) -> String {
    match mv {
        Move::Play(point) => convert::point_label(point, size),
        Move::Pass => pass(lang).to_owned(),
        Move::Resign => resign(lang).to_owned(),
    }
}

/// 规则违规的可行动提示。
#[must_use]
pub fn rule_violation(lang: Language, err: &RuleViolation) -> String {
    match lang {
        Language::Zh => match err {
            RuleViolation::OutOfBounds => String::from("这手棋超出棋盘"),
            RuleViolation::Occupied => String::from("该点已有棋子"),
            RuleViolation::NotYourTurn => String::from("还没轮到这一方落子"),
            RuleViolation::Suicide => String::from("不能自杀"),
            RuleViolation::Ko => String::from("劫争：不能立即提回"),
            RuleViolation::Superko => String::from("全局同形：这手会重复之前的局面"),
            RuleViolation::GameOver => String::from("对局已经结束"),
        },
        Language::En => err.to_string(),
    }
}

/// 分数明细后缀：双方棋子与地域数。
#[must_use]
pub fn score_breakdown(lang: Language, score: &Score) -> String {
    match lang {
        Language::Zh => format!(
            " | 黑 {} 子 + {} 目，白 {} 子 + {} 目",
            score.black_stones, score.black_territory, score.white_stones, score.white_territory
        ),
        Language::En => format!(
            " | B {} stones + {} terr, W {} stones + {} terr",
            score.black_stones, score.black_territory, score.white_stones, score.white_territory
        ),
    }
}

/// 规则内核终局文案（不含明细后缀）。
#[must_use]
pub fn result_text(lang: Language, result: &GameResult) -> String {
    let (black, white) = (result.score.black, result.score.white);
    match (lang, result.winner) {
        (Language::Zh, Some(winner)) => format!(
            "{}获胜 · {}（黑 {black:.1} : 白 {white:.1}）",
            color(lang, winner),
            end_reason(lang, result.reason)
        ),
        (Language::Zh, None) => format!(
            "平局 · {}（黑 {black:.1} : 白 {white:.1}）",
            end_reason(lang, result.reason)
        ),
        (Language::En, Some(winner)) => format!(
            "{} wins by {} (B {black:.1} : W {white:.1})",
            color(lang, winner),
            end_reason(lang, result.reason)
        ),
        (Language::En, None) => format!(
            "Draw by {} (B {black:.1} : W {white:.1})",
            end_reason(lang, result.reason)
        ),
    }
}

/// 超时终局文案。
#[must_use]
pub fn timeout_text(lang: Language, winner: Color, score: &Score) -> String {
    match lang {
        Language::Zh => format!(
            "{}超时胜（黑 {:.1} : 白 {:.1}）",
            color(lang, winner),
            score.black,
            score.white
        ),
        Language::En => format!(
            "{} wins by timeout (B {:.1} : W {:.1})",
            color(lang, winner),
            score.black,
            score.white
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_and_english_terms_are_distinct() {
        assert_eq!(color(Language::Zh, Color::Black), "黑方");
        assert_eq!(color(Language::En, Color::Black), "Black");
        assert_eq!(ruleset(Language::Zh, Ruleset::Japanese), "日本规则（数目）");
        assert_eq!(move_label(Language::Zh, Move::Pass, 9), "停一手");
        assert_eq!(move_label(Language::En, Move::Pass, 9), "pass");
    }

    #[test]
    fn rule_violations_are_actionable_in_both_languages() {
        assert_eq!(
            rule_violation(Language::Zh, &RuleViolation::Ko),
            "劫争：不能立即提回"
        );
        assert!(rule_violation(Language::En, &RuleViolation::Ko).contains("ko"));
    }
}
