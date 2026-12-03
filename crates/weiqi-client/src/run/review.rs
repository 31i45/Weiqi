//! `weiqi review`：复盘会话与教练/错题统计落盘。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use weiqi_client::app_core::{App, Effect, EngineEvent, Event, Language, Theme};
use weiqi_client::app_review::ReviewApp;
use weiqi_client::engine_service::EngineService;
use weiqi_client::local_data;
use weiqi_client::local_settings::LocalSettings;
use weiqi_client::ui;
use weiqi_engine::EngineError;

use crate::run::local::bounded_notice;
use crate::run::{
    TerminalGuard, analysis_engine, default_save_path, new_terminal, read_review_key,
};

/// 执行复盘的副作用；返回是否退出。
pub(crate) fn drain_review(
    app: &mut ReviewApp,
    effects: Vec<Effect>,
    service: Option<&EngineService>,
) -> bool {
    let mut quit = false;
    let mut queue: VecDeque<Effect> = effects.into();
    while let Some(effect) = queue.pop_front() {
        match effect {
            Effect::Quit => quit = true,
            Effect::Engine(request) => {
                if let Some(service) = service {
                    service.submit(request);
                } else {
                    queue.extend(app.update(Event::Engine(EngineEvent {
                        id: request.id,
                        result: Err(EngineError::Unavailable),
                    })));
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
                queue.extend(app.update(Event::SaveCompleted { path, error }));
            }
            Effect::Send(_)
            | Effect::SaveSgf { .. }
            | Effect::Autosave(_)
            | Effect::LocalFinished(_)
            | Effect::ReviewRequest { .. } => {}
        }
    }
    quit
}

pub(crate) fn run_review(file: PathBuf, analysis_cmd: Vec<String>, lang: Language) -> Result<()> {
    // 在进入备用屏幕前完成读取与解析，失败时由 `main` 打印错误并以非零退出。
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("failed to read {}", file.display()))?;
    let theme = LocalSettings::load().settings.theme();
    run_review_text(&text, analysis_cmd, lang, theme, Vec::new())
}

/// 用内存中的 SGF 文本启动复盘；分析引擎由命令行显式提供。
pub(crate) fn run_review_text(
    text: &str,
    analysis_cmd: Vec<String>,
    lang: Language,
    theme: Theme,
    mut startup_notices: Vec<String>,
) -> Result<()> {
    let mut service = None;
    if !analysis_cmd.is_empty() {
        let (record, _) = weiqi_sgf::parse_with_metadata(text)
            .map_err(|err| anyhow::anyhow!("failed to load review: {err}"))?;
        match analysis_engine(&analysis_cmd, record.config.size, record.config.komi) {
            Ok(engine) => service = Some(EngineService::spawn(engine)),
            Err(err) => {
                // 引擎不可用时仍可复盘，只是进入导航模式。
                eprintln!("warning: analysis engine unavailable: {err}");
                startup_notices.push(format!("analysis engine unavailable: {err}"));
            }
        }
    }
    run_review_with_service(text, service, lang, theme, startup_notices)
}

/// 用已有的分析引擎（或 `None`）启动复盘；本地结果页的 `r` 直接复用此入口。
pub(crate) fn run_review_with_service(
    text: &str,
    service: Option<EngineService>,
    lang: Language,
    theme: Theme,
    mut startup_notices: Vec<String>,
) -> Result<()> {
    let mut app = ReviewApp::load(text).context("failed to load review")?;
    let loaded = LocalSettings::load();
    if let Some(warning) = &loaded.warning {
        eprintln!("warning: {warning}");
        startup_notices.push(warning.clone());
    }
    app.set_coordinates(loaded.settings.show_coordinates);
    app.set_language(lang);
    app.set_theme(theme);
    app.set_save_path(Some(default_save_path()));
    if service.is_some() {
        app.enable_analysis();
    }

    let _guard = TerminalGuard::enter()?;
    let mut terminal = new_terminal()?;
    if let Some(notice) = bounded_notice(&startup_notices) {
        app.update(Event::Notice(notice));
    }

    loop {
        let effects = app.update(Event::Tick(Instant::now()));
        if drain_review(&mut app, effects, service.as_ref()) {
            break;
        }
        let mut quit = false;
        if let Some(service) = service.as_ref() {
            while let Some(event) = service.try_recv() {
                let effects = app.update(Event::Engine(event));
                quit |= drain_review(&mut app, effects, Some(service));
            }
        }
        if quit {
            break;
        }
        terminal.draw(|frame| ui::render(frame, &app.view()))?;

        let Some(key) = read_review_key()? else {
            continue;
        };
        let effects = app.update(Event::Key(key));
        if drain_review(&mut app, effects, service.as_ref()) {
            break;
        }
    }
    drop(_guard);
    persist_review_stats(&mut app);
    Ok(())
}

/// 复盘结束时把教练报告与错题重练结果写入本机档案；每局只统计一次。
pub(crate) fn persist_review_stats(app: &mut ReviewApp) {
    let report = app.take_report();
    let (attempts, corrections) = app.take_practice_counts();
    for warning in
        weiqi_client::profile::persist_review_session(report.as_ref(), attempts, corrections)
    {
        eprintln!("warning: {warning}");
    }
}
