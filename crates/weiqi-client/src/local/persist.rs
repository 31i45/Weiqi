//! 本地对局的持久化副作用：SGF 保存、终局归档与自动存档快照。

use weiqi_core::{Color, sgf::GameMetadata};

use crate::app_core::{Effect, FinishedGame, LocalSnapshot};

use super::LocalApp;

impl LocalApp {
    pub(super) fn save_effect(&mut self) -> Vec<Effect> {
        let Some(path) = self.save_path.clone() else {
            self.message = String::from(crate::i18n::t(
                self.lang,
                "未配置保存路径",
                "no save path configured",
            ));
            return Vec::new();
        };
        vec![Effect::SaveSgf {
            path,
            record: weiqi_core::sgf::from_state(&self.game),
            metadata: self.save_metadata(),
        }]
    }

    /// 手写保存的元数据：结果、双方名称；日期由 `main` 在写盘时补齐。
    pub(super) fn save_metadata(&self) -> GameMetadata {
        let (black_name, white_name) = self.player_names();
        let result = self
            .end_summary()
            .map(|(winner, reason, score)| crate::library::result_string(winner, reason, &score));
        GameMetadata {
            date: None,
            result,
            black_name: Some(black_name),
            white_name: Some(white_name),
        }
    }

    /// 黑/白方展示名：人机对局中一方为人类，热座用 Black/White。
    fn player_names(&self) -> (String, String) {
        match (&self.opponent_id, self.human) {
            (Some(opponent), Color::Black) => (String::from("Human"), opponent.clone()),
            (Some(opponent), Color::White) => (opponent.clone(), String::from("Human")),
            (None, _) => (String::from("Black"), String::from("White")),
        }
    }
    /// 终局后请求复盘：带上完整棋谱与元数据，由 `main` 就地打开复盘界面。
    ///
    /// 只读取内存状态，不重复归档、不更新档案。
    pub(super) fn review_effect(&self) -> Vec<Effect> {
        vec![Effect::ReviewRequest {
            record: weiqi_core::sgf::from_state(&self.game),
            metadata: self.save_metadata(),
        }]
    }

    /// 终局后产生一次归档数据；已终局或已归档时返回 `None`。
    pub(super) fn take_finished(&mut self) -> Option<FinishedGame> {
        if self.finish_reported || !self.is_over() {
            return None;
        }
        self.finish_reported = true;
        let (winner, reason, score) = self.end_summary()?;
        Some(FinishedGame {
            session: self.session,
            record: weiqi_core::sgf::from_state(&self.game),
            winner,
            reason,
            score,
        })
    }

    /// 当前状态快照，供自动存档写入。
    pub(super) fn snapshot(&self) -> LocalSnapshot {
        LocalSnapshot {
            config: self.game.config().clone(),
            time_control: self.clock.control(),
            clock: self.clock.snapshot(),
            moves: self.game.history().to_vec(),
            setup: self.game.setup().to_vec(),
            human: self.human,
            opponent: self.opponent_id.clone(),
        }
    }
}
