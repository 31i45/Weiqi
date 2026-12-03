//! GUI 复盘会话：包装 [`ReviewApp`]、分析引擎与副作用。
//!
//! 与本地对局一样，规则、复盘与教练逻辑全部由 `weiqi-client` 提供；这里只做
//! 界面线程需要的最小胶水：后台准备分析引擎、排空引擎事件、写回 SGF。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use weiqi_client::app_core::{App, Effect, EngineEvent, Event, Key, Language, Theme, ViewModel};
use weiqi_client::app_review::{CoachIssueRow, MarkTool, ReviewApp};
use weiqi_client::coach::ErrorKind;
use weiqi_client::engine_service::EngineService;
use weiqi_client::local_data;
use weiqi_client::profile;
use weiqi_engine::{Budget, EngineError};

use crate::engine_setup;

/// 一次复盘会话：只读复盘视图、可做变化与错题重练。
pub struct ReviewSession {
    app: ReviewApp,
    service: Option<EngineService>,
    pending: Option<Receiver<engine_setup::ReviewAnalysis>>,
    notices: Vec<String>,
    quit: bool,
    lang: Language,
}

impl ReviewSession {
    /// 载入 SGF 文本；`service` 可复用对局期间的提示/分析引擎。
    ///
    /// # Errors
    ///
    /// SGF 无法解析时返回可读原因。
    pub fn load(
        text: &str,
        lang: Language,
        theme: Theme,
        coordinates: bool,
        service: Option<EngineService>,
    ) -> Result<Self, String> {
        let mut app = ReviewApp::load(text).map_err(|err| err.to_string())?;
        app.set_language(lang);
        app.set_theme(theme);
        app.set_coordinates(coordinates);
        let size = app.config().size;
        let komi = app.config().komi;
        let mut session = Self {
            app,
            service,
            pending: None,
            notices: Vec::new(),
            quit: false,
            lang,
        };
        if session.service.is_some() {
            session.app.enable_analysis();
        } else {
            session.start_analysis(size, komi);
        }
        Ok(session)
    }

    /// 在后台准备分析引擎；KataGo 握手不能占用界面线程。
    fn start_analysis(&mut self, size: u8, komi: f32) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(engine_setup::prepare_review_analysis(size, komi));
        });
        self.pending = Some(rx);
    }

    /// 非阻塞排空后台引擎准备与已完成的分析事件；有变化返回 `true`。
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = self.pending.take() {
            match rx.try_recv() {
                Ok(result) => {
                    self.notices.extend(result.notices);
                    if let Some(err) = result.error {
                        self.notices.push(format!(
                            "{} {err}",
                            self.text("外部分析引擎不可用；", "external analysis unavailable; ")
                        ));
                    }
                    match result.engine {
                        Some(engine) => {
                            if !result.external {
                                self.notices.push(self.text(
                                    "未找到外部分析引擎，使用纯 Rust 浅层分析",
                                    "no external engine; using pure-Rust shallow analysis",
                                ));
                            }
                            self.service = Some(EngineService::spawn(engine));
                            self.app.enable_analysis();
                            changed = true;
                        }
                        None => self
                            .notices
                            .push(self.text("没有可用的分析引擎", "no analysis engine available")),
                    }
                }
                Err(TryRecvError::Empty) => self.pending = Some(rx),
                Err(TryRecvError::Disconnected) => {
                    self.notices.push(self.text(
                        "分析引擎准备线程已退出",
                        "analysis engine preparation thread exited",
                    ));
                }
            }
        }

        let mut events = Vec::new();
        if let Some(service) = self.service.as_ref() {
            while let Some(event) = service.try_recv() {
                events.push(event);
            }
        }
        for event in events {
            let effects = self.app.update(Event::Engine(event));
            self.drain(effects);
            changed = true;
        }
        changed
    }

    /// 处理一次按键并排空副作用。
    pub fn handle(&mut self, key: Key) {
        let effects = self.app.update(Event::Key(key));
        self.drain(effects);
    }

    /// 推进待分析节点；由界面按固定间隔调用。
    pub fn tick(&mut self) {
        let effects = self.app.update(Event::Tick(Instant::now()));
        self.drain(effects);
    }

    /// 执行复盘产生的副作用。
    fn drain(&mut self, effects: Vec<Effect>) {
        let mut queue: VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Quit => self.quit = true,
                Effect::Engine(request) => {
                    if let Some(service) = self.service.as_ref() {
                        service.submit(request);
                    } else {
                        let id = request.id;
                        let effects = self.app.update(Event::Engine(EngineEvent {
                            id,
                            result: Err(EngineError::Unavailable),
                        }));
                        queue.extend(effects);
                    }
                }
                Effect::SaveSgfTree {
                    path,
                    tree,
                    metadata,
                } => {
                    let mut metadata = metadata;
                    if metadata.date.is_none() {
                        metadata.date = Some(local_data::date_utc(local_data::now_unix()));
                    }
                    let text = weiqi_sgf::write_tree_with_metadata(&tree, &metadata);
                    let error = local_data::write_atomic(&path, text.as_bytes()).err();
                    queue.extend(self.app.update(Event::SaveCompleted { path, error }));
                }
                Effect::Send(_)
                | Effect::SaveSgf { .. }
                | Effect::Autosave(_)
                | Effect::LocalFinished(_)
                | Effect::ReviewRequest { .. } => {}
            }
        }
    }

    /// 只读视图。
    #[must_use]
    pub fn view(&self) -> ViewModel {
        self.app.view()
    }

    /// 底层复盘应用；界面读取总手数、开关状态与光标。
    #[must_use]
    pub fn app(&self) -> &ReviewApp {
        &self.app
    }

    /// 当前手数。
    #[must_use]
    pub fn index(&self) -> usize {
        self.app.index()
    }

    /// 总手数。
    #[must_use]
    pub fn total(&self) -> usize {
        self.app.total()
    }

    /// 是否已请求退出复盘。
    #[must_use]
    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// 最近提示（引擎准备结果、保存结果等）。
    #[must_use]
    pub fn last_notice(&self) -> Option<&str> {
        self.app
            .notice()
            .or_else(|| self.notices.last().map(String::as_str))
    }

    /// 设置手动保存路径；由界面在系统保存对话框确认后调用。
    pub fn set_save_path(&mut self, path: Option<PathBuf>) {
        self.app.set_save_path(path);
    }

    /// 切换界面语言。
    pub fn set_language(&mut self, lang: Language) {
        self.lang = lang;
        self.app.set_language(lang);
    }

    /// 切换配色主题。
    pub fn set_theme(&mut self, theme: Theme) {
        self.app.set_theme(theme);
    }

    /// 跳转到指定手数；越界钳制。
    pub fn goto(&mut self, index: usize) {
        if self.app.goto(index) {
            self.tick();
        }
    }

    /// 在当前节点试下变化；非法时返回原因，并由界面显示在侧栏。
    pub fn play_variation(&mut self, point: weiqi_core::Point) -> Result<(), String> {
        self.app.play_variation(point)
    }

    /// 设置棋盘光标。
    pub fn set_cursor(&mut self, point: weiqi_core::Point) {
        self.app.set_cursor(point);
    }

    /// 当前节点在多分支中的位置（如 `branch 2/3`）。
    #[must_use]
    pub fn branch_indicator(&self) -> Option<String> {
        self.app.branch_indicator()
    }

    /// 当前手位置上的全部变化；只有存在多条分支时非空。
    #[must_use]
    pub fn siblings(&self) -> Vec<weiqi_client::app_review::SiblingBranch> {
        self.app.sibling_branches()
    }

    /// SGF 元数据（日期、结果、双方名称）。
    #[must_use]
    pub fn metadata(&self) -> &weiqi_core::GameMetadata {
        self.app.metadata()
    }

    /// 替换对局元数据；保存时写出。
    pub fn set_metadata(&mut self, metadata: weiqi_core::GameMetadata) {
        self.app.set_metadata(metadata);
    }

    /// 当前贴目。
    #[must_use]
    pub fn komi(&self) -> f32 {
        self.app.komi()
    }

    /// 修改贴目；同步状态栏与保存结果。
    pub fn set_komi(&mut self, komi: f32) {
        self.app.set_komi(komi);
    }

    /// 当前计分规则。
    #[must_use]
    pub fn ruleset(&self) -> weiqi_core::Ruleset {
        self.app.ruleset()
    }

    /// 修改计分规则；保存写出 `RU`。
    pub fn set_ruleset(&mut self, ruleset: weiqi_core::Ruleset) {
        self.app.set_ruleset(ruleset);
    }

    /// 对局双方名称（来自 SGF `PB` / `PW`）。
    #[must_use]
    pub fn players_line(&self) -> Option<String> {
        self.app.players_line()
    }

    /// 整条线路上出现同位置变化的手数。
    #[must_use]
    pub fn branch_points(&self) -> Vec<usize> {
        self.app.branch_points()
    }

    /// 亏损最大的前 `limit` 手（至少 2% 胜率）。
    #[must_use]
    pub fn key_moves(&self, limit: usize) -> Vec<(usize, f32)> {
        self.app.key_moves(limit)
    }

    /// 跳到指定序号的同位置变化。
    pub fn goto_sibling(&mut self, index: usize) -> bool {
        self.app.goto_sibling(index)
    }

    /// 当前线路是否已是棋谱主线。
    #[must_use]
    pub fn is_main_line(&self) -> bool {
        self.app.is_main_line()
    }

    /// 把当前变化提升为棋谱主线；当前局面与分析不变。
    pub fn promote_current_line(&mut self) -> bool {
        self.app.promote_current_line()
    }

    /// 当前标记工具；`None` 表示正常导航。
    #[must_use]
    pub fn mark_tool(&self) -> Option<MarkTool> {
        self.app.mark_tool()
    }

    /// 切换标记工具；传 `None` 退出标记模式。
    pub fn set_mark_tool(&mut self, tool: Option<MarkTool>) {
        self.app.set_mark_tool(tool);
    }

    /// 文字标签内容。
    #[must_use]
    pub fn label_text(&self) -> &str {
        self.app.label_text()
    }

    /// 更新文字标签，最多 4 个字符。
    pub fn set_label_text(&mut self, text: &str) {
        self.app.set_label_text(text);
    }

    /// 在当前节点切换标记。
    pub fn toggle_mark(&mut self, point: weiqi_core::Point) -> bool {
        self.app.toggle_mark(point)
    }

    /// 清除当前节点在某点的标记。
    pub fn clear_mark(&mut self, point: weiqi_core::Point) -> bool {
        self.app.clear_mark(point)
    }

    /// 当前手若是问题手，返回其手数与损失。
    #[must_use]
    pub fn current_issue(&self) -> Option<(usize, f32)> {
        self.app.current_issue()
    }

    /// 教练报告的前三问题手；GUI 渲染为可点击行。
    #[must_use]
    pub fn coach_issues(&self) -> Vec<CoachIssueRow> {
        self.app.coach_issues()
    }

    /// 切换教练面板。
    pub fn toggle_coach(&mut self) {
        self.app.toggle_coach();
    }

    /// 错误类型分布，数量从多到少。
    #[must_use]
    pub fn coach_counts(&self) -> Vec<(ErrorKind, u32)> {
        self.app.coach_counts()
    }

    /// 当前节点的注释。
    #[must_use]
    pub fn current_comment(&self) -> Option<&str> {
        self.app.current_comment()
    }

    /// 更新当前节点的注释；空白注释清空节点。
    pub fn set_current_comment(&mut self, text: &str) {
        self.app.set_current_comment(text);
    }

    /// 当前手是否可以删除。
    #[must_use]
    pub fn can_delete(&self) -> bool {
        self.app.can_delete()
    }

    /// 是否有可撤销的删除。
    #[must_use]
    pub fn can_undo_delete(&self) -> bool {
        self.app.can_undo_delete()
    }

    /// 是否显示归属热图。
    #[must_use]
    pub fn show_ownership(&self) -> bool {
        self.app.show_ownership()
    }

    /// 当前分析视角（黑方或白方）。
    #[must_use]
    pub fn perspective(&self) -> weiqi_core::Color {
        self.app.perspective()
    }

    /// 切换分析视角：黑 ↔ 白。
    pub fn toggle_perspective(&mut self) {
        self.app.toggle_perspective();
    }

    /// 是否显示坐标。
    #[must_use]
    pub fn coordinates(&self) -> bool {
        self.app.coordinates()
    }

    /// 是否在棋子上显示手数。
    #[must_use]
    pub fn show_move_numbers(&self) -> bool {
        self.app.show_move_numbers()
    }

    /// 分析是否已启用。
    #[must_use]
    pub fn analysis_enabled(&self) -> bool {
        self.app.analysis_enabled()
    }

    /// 教练面板是否打开。
    #[must_use]
    pub fn coach_visible(&self) -> bool {
        self.app.coach_visible()
    }

    /// 引擎是否仍在后台准备。
    #[must_use]
    pub fn analysis_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// 当前复盘分析强度（毫秒）。
    #[must_use]
    pub fn analysis_ms(&self) -> u32 {
        self.app.analysis_budget().time_ms
    }

    /// 设置复盘分析强度（毫秒）；当前节点会按新强度重新分析。
    pub fn set_analysis_ms(&mut self, ms: u32) {
        self.app.set_analysis_budget(Budget {
            visits: 0,
            time_ms: ms.max(1),
            threads: 1,
        });
    }

    /// 是否可开始整局深度分析（仍有节点只有浅层结果）。
    #[must_use]
    pub fn can_deep_scan(&self) -> bool {
        self.app.can_deep_scan()
    }

    /// 整局深度分析进度 `(已完成, 总数)`。
    #[must_use]
    pub fn deep_scan_progress(&self) -> Option<(usize, usize)> {
        self.app.deep_scan_progress()
    }

    /// 按当前分析强度重扫整局。
    pub fn start_deep_scan(&mut self) {
        self.app.start_deep_scan();
    }

    /// 停止整局深度分析；已完成的结果保留。
    pub fn cancel_deep_scan(&mut self) {
        self.app.cancel_deep_scan();
    }

    /// 复盘退出（或窗口关闭）时把教练报告与错题重练结果写入本机档案。
    ///
    /// `take_*` 只返回一次，重复调用不会重复计数。
    fn persist_stats(&mut self) {
        let report = self.app.take_report();
        let (attempts, corrections) = self.app.take_practice_counts();
        for warning in profile::persist_review_session(report.as_ref(), attempts, corrections) {
            eprintln!("warning: {warning}");
            self.notices.push(warning);
        }
    }

    fn text(&self, zh: &str, en: &str) -> String {
        match self.lang {
            Language::Zh => String::from(zh),
            Language::En => String::from(en),
        }
    }
}

impl Drop for ReviewSession {
    fn drop(&mut self) {
        // 用户直接关窗或切换到其他界面时也要归档；已归档时为空操作。
        self.persist_stats();
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use weiqi_client::app_core::{Key, Language, Theme};
    use weiqi_engine::MockEngine;

    use super::*;

    const SAMPLE: &str = "(;FF[4]GM[1]SZ[9]KM[7.5];B[ee];W[ef];B[de])";

    fn service() -> EngineService {
        EngineService::spawn(Box::new(MockEngine::new()))
    }

    fn session() -> ReviewSession {
        ReviewSession::load(SAMPLE, Language::Zh, Theme::Default, true, Some(service()))
            .expect("sample review")
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!("weiqi-gui-review-{label}-{nanos}"));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn persisting_without_stats_is_a_noop() {
        let mut session = session();
        session.persist_stats();
        assert!(session.notices.is_empty());
    }

    #[test]
    fn loads_moves_and_analysis_is_enabled() {
        let session = session();
        assert_eq!(session.total(), 3);
        assert_eq!(session.index(), 0);
        assert!(session.analysis_enabled());
        assert!(!session.analysis_pending());
        assert_eq!(session.view().board.size, 9);
    }

    #[test]
    fn navigation_updates_position() {
        let mut session = session();
        session.handle(Key::Right);
        session.handle(Key::Right);
        assert_eq!(session.index(), 2);
        session.handle(Key::Left);
        assert_eq!(session.index(), 1);
        session.handle(Key::Last);
        assert_eq!(session.index(), 3);
        session.handle(Key::First);
        assert_eq!(session.index(), 0);
        session.goto(99);
        assert_eq!(session.index(), 3);
    }

    #[test]
    fn play_variation_adds_a_new_branch() {
        let mut session = session();
        session.goto(0);
        session
            .play_variation(weiqi_core::Point::new(0, 0))
            .expect("legal variation");
        assert_eq!(session.index(), 1);
        assert_eq!(session.total(), 1);
        assert_eq!(
            session.app().current_move(),
            Some(weiqi_core::Move::Play(weiqi_core::Point::new(0, 0)))
        );
        assert!(
            session
                .play_variation(weiqi_core::Point::new(9, 0))
                .is_err()
        );
    }

    #[test]
    fn quit_effect_is_observed() {
        let mut session = session();
        assert!(!session.should_quit());
        session.handle(Key::Quit);
        assert!(session.should_quit());
    }

    #[test]
    fn save_writes_sgf_tree_to_disk() {
        let dir = TempDir::new("save");
        let path = dir.path().join("review.sgf");
        let mut session = session();
        session.set_save_path(Some(path.clone()));
        session.handle(Key::Save);
        let text = std::fs::read_to_string(&path).expect("saved sgf");
        assert!(text.starts_with("(;"), "应写出 SGF 树: {text}");
        assert!(text.contains("B[ee]"));
        assert!(session.last_notice().is_some());
    }

    #[test]
    fn save_before_quit_writes_tree() {
        // 「保存并退出」按此顺序执行：先同步落盘，再设置退出标志，
        // 保证窗口/会话销毁前 SGF 已经写完。
        let dir = TempDir::new("save-quit");
        let path = dir.path().join("save-quit.sgf");
        let mut session = session();
        session.set_save_path(Some(path.clone()));
        session.handle(Key::Save);
        assert!(
            session
                .last_notice()
                .unwrap_or_default()
                .contains("已保存到"),
            "{:?}",
            session.last_notice()
        );
        session.handle(Key::Quit);
        assert!(session.should_quit());
        let text = std::fs::read_to_string(&path).expect("saved before quit");
        assert!(text.starts_with("(;"));
        assert!(text.contains("B[ee]"));
    }

    #[test]
    fn branches_survive_save_and_reload_and_can_be_switched() {
        let dir = TempDir::new("branches");
        let path = dir.path().join("branches.sgf");
        let mut session = session();
        session.goto(1);
        session
            .play_variation(weiqi_core::Point::new(0, 0))
            .expect("legal variation");
        assert_eq!(session.branch_indicator().as_deref(), Some("分支 2/2"));
        assert_eq!(session.siblings().len(), 2, "两条变化都应在列表中");

        session.set_save_path(Some(path.clone()));
        session.handle(Key::Save);
        let text = std::fs::read_to_string(&path).expect("saved sgf");
        assert!(text.contains("W[ef]"), "主线应写出: {text}");
        assert!(text.contains("W[aa]"), "变化应写出: {text}");

        let mut reloaded =
            ReviewSession::load(&text, Language::Zh, Theme::Default, true, Some(service()))
                .expect("reload saved tree");
        reloaded.goto(2);
        assert_eq!(
            reloaded.branch_indicator().as_deref(),
            Some("分支 1/2"),
            "重载后默认走主线"
        );
        assert_eq!(reloaded.siblings().len(), 2);
        assert!(reloaded.goto_sibling(1));
        assert_eq!(reloaded.branch_indicator().as_deref(), Some("分支 2/2"));
        assert_eq!(
            reloaded.app().current_move(),
            Some(weiqi_core::Move::Play(weiqi_core::Point::new(0, 0)))
        );
    }

    #[test]
    fn engine_events_are_drained_without_ui_input() {
        let mut session = session();
        session.tick();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut received = false;
        while std::time::Instant::now() < deadline {
            if session.poll() {
                received = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(received, "后台引擎返回后应被 poll 排空");
    }

    #[test]
    fn analysis_ms_tracks_setting() {
        let mut session = session();
        assert_eq!(session.analysis_ms(), 3_000);
        session.set_analysis_ms(8_000);
        assert_eq!(session.analysis_ms(), 8_000);
    }

    #[test]
    fn ownership_toggle_flips_each_time() {
        let mut session = session();
        assert!(!session.show_ownership());
        session.handle(Key::ToggleOwnership);
        assert!(session.show_ownership());
        session.handle(Key::ToggleOwnership);
        assert!(!session.show_ownership());
    }

    #[test]
    fn perspective_toggle_starts_black_and_flips() {
        let mut session = session();
        assert_eq!(session.perspective(), weiqi_core::Color::Black);
        session.handle(Key::TogglePerspective);
        assert_eq!(session.perspective(), weiqi_core::Color::White);
        session.handle(Key::TogglePerspective);
        assert_eq!(session.perspective(), weiqi_core::Color::Black);
    }

    #[test]
    fn cursor_is_clamped_to_board() {
        let mut session = session();
        session.set_cursor(weiqi_core::Point::new(2, 3));
        assert_eq!(
            session.view().board.cursor,
            Some(weiqi_core::Point::new(2, 3))
        );
        session.set_cursor(weiqi_core::Point::new(42, 42));
        assert_eq!(
            session.view().board.cursor,
            Some(weiqi_core::Point::new(8, 8))
        );
    }
}
