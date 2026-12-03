//! 引擎管理：查看随包/自定义引擎、校验并导入本地引擎包、启用/停用/移除。
//!
//! 读写复用 `weiqi-client` 的 [`EngineStore`] 与 [`engine_sidecar`]，与
//! `weiqi engine setup --verify/--from-dir` 保持同一套清单、哈希与握手语义。
//! 耗时的哈希、清单校验与握手试走放到后台线程，界面只消费结果并持续重绘。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use weiqi_bot::Backend;
use weiqi_client::engine_config::{self, EngineRecord, EngineStore};
use weiqi_client::engine_discovery;
use weiqi_client::engine_sidecar::{self, Sidecar};
use weiqi_core::{GameConfig, GameState};
use weiqi_engine::Budget;

use crate::app::Language;
use crate::style;
use crate::theme::WARNING;

/// KataGo 官方发布页；只打开浏览器，不在应用内联网。
const KATAGO_RELEASES: &str = "https://github.com/lightvector/KataGo/releases";
/// KataGo 官方神经网络列表。
const KATAGO_NETWORKS: &str = "https://katagotraining.org/networks/";

/// 引擎管理弹窗状态。
#[derive(Default)]
pub struct EngineManager {
    open: bool,
    /// 握手试走使用的棋盘与贴目，取打开时的当前设置。
    size: u8,
    komi: f32,
    snapshot: Option<Snapshot>,
    task: Option<Task>,
    /// 已通过清单校验、等待用户确认导入的包。
    preview: Option<Sidecar>,
    message: Option<Message>,
    /// 等待用户确认移除的显式引擎名称。
    confirm_remove: Option<String>,
}

impl EngineManager {
    /// 弹窗是否正在显示；设置页据此停用全局键盘快捷键，避免在弹窗上误触。
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// 打开弹窗并开始读取引擎配置。
    pub fn open(&mut self, size: u8, komi: f32) {
        self.open = true;
        self.size = size;
        self.komi = komi;
        self.preview = None;
        self.confirm_remove = None;
        self.message = None;
        self.start_scan();
    }

    /// 绘制弹窗；返回 `true` 表示引擎可用性可能已变化，调用方应刷新档位。
    pub fn show(&mut self, ctx: &egui::Context, lang: Language) -> bool {
        if !self.open {
            return false;
        }
        let mut changed = self.poll(lang);
        if !self.open {
            return changed;
        }
        let max_width = (ctx.content_rect().width() - 80.0).clamp(320.0, 640.0);
        let max_height = (ctx.content_rect().height() - 120.0).clamp(280.0, 680.0);
        let response = {
            let manager = &*self;
            crate::app::instant_modal("engine_manager").show(ctx, |ui| {
                ui.set_max_width(max_width);
                ui.set_max_height(max_height);
                manager.draw_body(ui, lang)
            })
        };
        if response.should_close() {
            self.handle_close();
        } else if let Some(action) = response.inner {
            changed |= self.apply(action, lang, ctx);
        }
        // 后台任务可能在两次输入之间结束；主动续帧，避免结果要等到下一次鼠标移动才出现。
        if self.task.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        changed
    }

    /// 关闭一层：先退出预览/确认，再关闭弹窗。
    fn handle_close(&mut self) {
        if self.preview.is_some() {
            self.preview = None;
        } else if self.confirm_remove.is_some() {
            self.confirm_remove = None;
        } else {
            self.open = false;
            self.task = None;
        }
    }

    /// 非阻塞排空后台结果；返回引擎可用性可能已变化。
    fn poll(&mut self, lang: Language) -> bool {
        let Some(task) = self.task.take() else {
            return false;
        };
        let outcome = match task.rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => {
                self.task = Some(task);
                return false;
            }
            Err(TryRecvError::Disconnected) => {
                self.message = Some(Message::error(lang.text(
                    "后台任务意外结束，请重试。",
                    "The background task ended unexpectedly; please retry.",
                )));
                return false;
            }
        };
        match outcome {
            TaskResult::Scanned(snapshot) => {
                self.snapshot = Some(snapshot);
                // 扫描完成即代表磁盘上的配置可能被外部修改，刷新档位可用性。
                true
            }
            TaskResult::Verified(result) => {
                match *result {
                    Ok(sidecar) => {
                        self.message = None;
                        self.preview = Some(sidecar);
                    }
                    Err(err) => self.message = Some(Message::error(err)),
                }
                false
            }
            TaskResult::Imported(result) => match result {
                Ok(name) => {
                    self.message = Some(Message::success(format!(
                        "{}: {name}",
                        lang.text("已导入并完成握手测试", "Imported and handshake verified")
                    )));
                    self.preview = None;
                    self.start_scan();
                    true
                }
                Err(err) => {
                    self.message = Some(Message::error(err));
                    false
                }
            },
        }
    }

    fn apply(&mut self, action: Action, lang: Language, ctx: &egui::Context) -> bool {
        match action {
            Action::Close => {
                self.handle_close();
                false
            }
            Action::Refresh => {
                self.message = None;
                self.start_scan();
                false
            }
            Action::PickPackage => {
                if self.task.is_none() {
                    let picked = rfd::FileDialog::new()
                        .set_title(lang.text(
                            "选择包含 engines/manifest.json 的引擎包目录",
                            "Choose an engine package folder containing engines/manifest.json",
                        ))
                        .pick_folder();
                    if let Some(dir) = picked {
                        self.start_verify(dir);
                    }
                }
                false
            }
            Action::Import => {
                if let Some(sidecar) = self.preview.take() {
                    self.start_import(sidecar);
                }
                false
            }
            Action::CancelPreview => {
                self.preview = None;
                false
            }
            Action::Toggle { name, enabled } => match set_enabled(&name, enabled) {
                Ok(()) => {
                    self.message = Some(Message::success(format!(
                        "{}: {name}",
                        if enabled {
                            lang.text("已启用", "Enabled")
                        } else {
                            lang.text("已停用", "Disabled")
                        }
                    )));
                    self.start_scan();
                    true
                }
                Err(err) => {
                    self.message = Some(Message::error(err));
                    false
                }
            },
            Action::AskRemove(name) => {
                self.confirm_remove = Some(name);
                false
            }
            Action::ConfirmRemove => {
                let Some(name) = self.confirm_remove.take() else {
                    return false;
                };
                match remove_engine(&name) {
                    Ok(()) => {
                        self.message = Some(Message::success(format!(
                            "{}: {name}",
                            lang.text("已移除", "Removed")
                        )));
                        self.start_scan();
                        true
                    }
                    Err(err) => {
                        self.message = Some(Message::error(err));
                        false
                    }
                }
            }
            Action::CancelRemove => {
                self.confirm_remove = None;
                false
            }
            Action::OpenUrl(url) => {
                ctx.open_url(egui::OpenUrl::new_tab(url));
                false
            }
        }
    }

    fn start_scan(&mut self) {
        if self.task.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(TaskResult::Scanned(scan_engines()));
        });
        self.task = Some(Task {
            kind: TaskKind::Scan,
            rx,
            started: Instant::now(),
        });
    }

    fn start_verify(&mut self, path: PathBuf) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(TaskResult::Verified(Box::new(verify_package(&path))));
        });
        self.task = Some(Task {
            kind: TaskKind::Verify,
            rx,
            started: Instant::now(),
        });
    }

    fn start_import(&mut self, sidecar: Sidecar) {
        let size = self.size;
        let komi = self.komi;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(TaskResult::Imported(import_package(&sidecar, size, komi)));
        });
        self.task = Some(Task {
            kind: TaskKind::Import,
            rx,
            started: Instant::now(),
        });
    }

    fn is_duplicate(&self, name: &str) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.explicit_names.contains(name))
    }

    fn draw_body(&self, ui: &mut egui::Ui, lang: Language) -> Option<Action> {
        if let Some(name) = &self.confirm_remove {
            return draw_remove_confirm(ui, name, lang);
        }
        if let Some(sidecar) = &self.preview {
            return draw_preview(ui, sidecar, lang, self.is_duplicate(&sidecar.manifest.name));
        }
        self.draw_list(ui, lang)
    }

    fn draw_list(&self, ui: &mut egui::Ui, lang: Language) -> Option<Action> {
        let l = lang.labels();
        let mut action = None;
        ui.horizontal(|ui| {
            ui.heading(l.engine_setup_title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(l.engine_close).clicked() {
                    action = Some(Action::Close);
                }
            });
        });
        ui.add(egui::Label::new(RichText::new(l.engine_manager_intro).size(12.5)).wrap());
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if style::primary_button_enabled(ui, l.engine_import, self.task.is_none()).clicked() {
                action = Some(Action::PickPackage);
            }
            if ui
                .add_enabled(self.task.is_none(), egui::Button::new(l.recheck_engines))
                .clicked()
            {
                action = Some(Action::Refresh);
            }
            if ui.button(l.engine_official).clicked() {
                action = Some(Action::OpenUrl(KATAGO_RELEASES));
            }
            if ui.button(l.engine_networks).clicked() {
                action = Some(Action::OpenUrl(KATAGO_NETWORKS));
            }
        });
        ui.add(
            egui::Label::new(
                RichText::new(l.engine_no_autodownload)
                    .size(11.5)
                    .color(style::MUTED),
            )
            .wrap(),
        );

        if let Some(message) = &self.message {
            let color = if message.success {
                style::ACCENT
            } else {
                WARNING
            };
            ui.colored_label(color, &message.text);
        }
        if let Some(snapshot) = &self.snapshot {
            for warning in &snapshot.warnings {
                ui.colored_label(WARNING, warning);
            }
        }
        if let Some(task) = &self.task {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(task_label(task.kind, lang));
                ui.label(
                    RichText::new(format!("{:.1}s", task.started.elapsed().as_secs_f32()))
                        .size(12.0)
                        .color(style::MUTED),
                );
            });
        }

        ui.add_space(2.0);
        let height = (ui.available_height() - 8.0).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("engine_rows")
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let Some(snapshot) = &self.snapshot else {
                    ui.label(RichText::new(l.engine_scan_placeholder).color(style::MUTED));
                    return;
                };
                if snapshot.rows.is_empty() {
                    ui.add(egui::Label::new(RichText::new(l.engine_no_engines)).wrap());
                    return;
                }
                for row in &snapshot.rows {
                    draw_row(ui, row, lang, &mut action, self.task.is_none());
                    ui.add_space(6.0);
                }
            });
        action
    }
}

/// 后台任务种类，只用于展示文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskKind {
    Scan,
    Verify,
    Import,
}

struct Task {
    kind: TaskKind,
    rx: Receiver<TaskResult>,
    started: Instant,
}

enum TaskResult {
    Scanned(Snapshot),
    Verified(Box<Result<Sidecar, String>>),
    Imported(Result<String, String>),
}

/// 一次扫描得到的引擎列表与配置警告。
struct Snapshot {
    rows: Vec<EngineRow>,
    /// `engines.json` 中已有的名称；用于判断导入是否重名。
    explicit_names: BTreeSet<String>,
    warnings: Vec<String>,
}

/// 一条用于展示的引擎记录。
struct EngineRow {
    name: String,
    backend: Backend,
    human_sl: Option<String>,
    bundled: bool,
    enabled: bool,
    threads: Option<u16>,
    visits: Option<u32>,
    time_ms: Option<u32>,
    program: String,
    resolved: Option<PathBuf>,
    sha256: Option<String>,
    license: Option<String>,
    source: Option<String>,
    problem: Option<String>,
}

struct Message {
    success: bool,
    text: String,
}

impl Message {
    fn success(text: String) -> Self {
        Self {
            success: true,
            text,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            success: false,
            text: text.into(),
        }
    }
}

/// 弹窗内的一次用户动作；在绘制结束后统一执行，避免重入借用。
enum Action {
    Close,
    Refresh,
    PickPackage,
    Import,
    CancelPreview,
    Toggle { name: String, enabled: bool },
    AskRemove(String),
    ConfirmRemove,
    CancelRemove,
    OpenUrl(&'static str),
}

fn scan_engines() -> Snapshot {
    let explicit = EngineStore::load();
    let sidecars = engine_sidecar::discover();
    let mut warnings: Vec<String> = explicit.warning.into_iter().collect();
    warnings.extend(sidecars.warnings);
    let bundled_usable: HashMap<String, bool> = sidecars
        .sidecars
        .iter()
        .map(|sidecar| {
            (
                sidecar.manifest.name.clone(),
                sidecar.to_record().is_usable(),
            )
        })
        .collect();

    let mut cache = HashMap::new();
    let mut explicit_names = BTreeSet::new();
    let mut rows = Vec::with_capacity(explicit.store.engines.len() + sidecars.sidecars.len());
    for record in &explicit.store.engines {
        // 失效的显式记录不应遮住可用的随包引擎；与 sidecar 合并规则一致。
        if !record.is_usable() && bundled_usable.get(&record.name).copied().unwrap_or(false) {
            warnings.push(format!(
                "engine '{}' from engines.json is unavailable; using bundled engine",
                record.name
            ));
            continue;
        }
        explicit_names.insert(record.name.clone());
        rows.push(explicit_row(record, &mut cache));
    }
    for sidecar in &sidecars.sidecars {
        // 可用的显式配置同名时以显式配置为准。
        if explicit_names.contains(&sidecar.manifest.name) {
            continue;
        }
        rows.push(bundled_row(sidecar, &mut cache));
    }
    Snapshot {
        rows,
        explicit_names,
        warnings,
    }
}

fn explicit_row(record: &EngineRecord, cache: &mut HashMap<PathBuf, Option<String>>) -> EngineRow {
    let problem = record.validate().err();
    let program = record.command.first().cloned().unwrap_or_default();
    let resolved = if program.is_empty() {
        None
    } else {
        engine_discovery::resolve_program(&program).ok()
    };
    let sha256 = resolved
        .as_ref()
        .and_then(|path| sha256_cached(path, cache));
    EngineRow {
        name: record.name.clone(),
        backend: record_backend(record),
        human_sl: record.human_sl_profile.clone(),
        bundled: false,
        enabled: record.enabled,
        threads: record.threads,
        visits: record.visits,
        time_ms: record.time_ms,
        program,
        resolved,
        sha256,
        license: None,
        source: None,
        problem,
    }
}

fn bundled_row(sidecar: &Sidecar, cache: &mut HashMap<PathBuf, Option<String>>) -> EngineRow {
    let manifest = &sidecar.manifest;
    let program = sidecar.command.first().cloned().unwrap_or_default();
    let resolved = PathBuf::from(&program);
    let exists = resolved.is_file();
    let sha256 = if exists {
        sha256_cached(&resolved, cache)
    } else {
        None
    };
    EngineRow {
        name: manifest.name.clone(),
        backend: record_backend(&sidecar.to_record()),
        human_sl: manifest.human_sl_profile.clone(),
        bundled: true,
        enabled: true,
        threads: None,
        visits: None,
        time_ms: None,
        program: program.clone(),
        resolved: Some(resolved),
        sha256,
        license: manifest.license.clone(),
        source: manifest.source.clone(),
        problem: (!exists).then(|| format!("missing bundled binary: {program}")),
    }
}

fn record_backend(record: &EngineRecord) -> Backend {
    match &record.human_sl_profile {
        Some(profile) => Backend::HumanSl {
            profile: profile.clone(),
            visits: record.visits,
            time_ms: record.time_ms,
        },
        None => Backend::KataGo {
            visits: record.visits,
            time_ms: record.time_ms,
            playout_doubling: record.playout_doubling,
        },
    }
}

fn sha256_cached(path: &Path, cache: &mut HashMap<PathBuf, Option<String>>) -> Option<String> {
    if let Some(value) = cache.get(path) {
        return value.clone();
    }
    let value = engine_discovery::sha256_file(path).ok();
    cache.insert(path.to_path_buf(), value.clone());
    value
}

fn verify_package(path: &Path) -> Result<Sidecar, String> {
    let manifest = engine_sidecar::locate_manifest(path)?;
    engine_sidecar::load_manifest(&manifest)
}

/// 校验后握手试走，再写入显式 `engines.json`；返回引擎名称。
fn import_package(sidecar: &Sidecar, size: u8, komi: f32) -> Result<String, String> {
    let mut store = EngineStore::load().store;
    let name = import_into(sidecar, size, komi, &mut store)?;
    store.save()?;
    Ok(name)
}

/// 握手试走并把记录加入内存中的 store；落盘由调用方负责。
fn import_into(
    sidecar: &Sidecar,
    size: u8,
    komi: f32,
    store: &mut EngineStore,
) -> Result<String, String> {
    let record = sidecar.to_record();
    record.validate()?;
    if store.find(&record.name).is_some() {
        return Err(format!(
            "engine '{}' already exists; remove it first",
            record.name
        ));
    }
    let profile = engine_config::profile_for_record(&record);
    let mut engine = engine_config::spawn_record(&record, &profile, size, komi)?;
    let config = GameConfig::with_komi(size, komi).map_err(|err| err.to_string())?;
    let state = GameState::new(config);
    let budget = Budget {
        visits: record.visits.unwrap_or(0),
        time_ms: record.time_ms.unwrap_or(2_000),
        threads: record.threads.unwrap_or(1),
    };
    engine
        .genmove(&state, budget)
        .map_err(|err| format!("engine '{}' failed the handshake test: {err}", record.name))?;
    store.engines.push(record.clone());
    Ok(record.name)
}

fn set_enabled(name: &str, enabled: bool) -> Result<(), String> {
    let mut store = EngineStore::load().store;
    apply_enabled(&mut store, name, enabled)?;
    store.save()
}

fn remove_engine(name: &str) -> Result<(), String> {
    let mut store = EngineStore::load().store;
    apply_remove(&mut store, name)?;
    store.save()
}

fn apply_enabled(store: &mut EngineStore, name: &str, enabled: bool) -> Result<(), String> {
    let Some(record) = store.engines.iter_mut().find(|record| record.name == name) else {
        return Err(format!("engine '{name}' not found in engines.json"));
    };
    record.enabled = enabled;
    Ok(())
}

fn apply_remove(store: &mut EngineStore, name: &str) -> Result<(), String> {
    let Some(index) = store.engines.iter().position(|record| record.name == name) else {
        return Err(format!("engine '{name}' not found in engines.json"));
    };
    store.engines.remove(index);
    Ok(())
}

fn task_label(kind: TaskKind, lang: Language) -> &'static str {
    let l = lang.labels();
    match kind {
        TaskKind::Scan => l.engine_scanning,
        TaskKind::Verify => l.engine_verifying,
        TaskKind::Import => l.engine_import_running,
    }
}

fn backend_label(backend: &Backend, lang: Language) -> &'static str {
    match backend {
        Backend::Heuristic { .. } => lang.text("纯 Rust", "Pure Rust"),
        Backend::KataGo { .. } => "KataGo",
        Backend::HumanSl { .. } => "Human SL",
    }
}

fn budget_text(row: &EngineRow) -> String {
    let mut parts = Vec::new();
    if let Some(visits) = row.visits {
        parts.push(format!("{visits} visits"));
    }
    if let Some(time_ms) = row.time_ms {
        parts.push(format!("{time_ms} ms"));
    }
    if let Some(threads) = row.threads {
        parts.push(format!("{threads} threads"));
    }
    parts.join(" · ")
}

fn draw_row(
    ui: &mut egui::Ui,
    row: &EngineRow,
    lang: Language,
    action: &mut Option<Action>,
    idle: bool,
) {
    let l = lang.labels();
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&row.name).strong());
            ui.label(
                RichText::new(if row.bundled {
                    l.engine_bundled
                } else {
                    l.engine_custom
                })
                .size(11.5)
                .color(style::MUTED),
            );
            let (status, color) = if !row.enabled {
                (l.engine_disabled, style::MUTED)
            } else if row.problem.is_some() {
                (l.unavailable, WARNING)
            } else {
                (l.available, style::ACCENT)
            };
            ui.label(RichText::new(status).size(12.0).color(color));
            if !row.bundled && idle {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(l.engine_remove).clicked() {
                        *action = Some(Action::AskRemove(row.name.clone()));
                    }
                    let toggle = if row.enabled {
                        l.engine_disable
                    } else {
                        l.engine_enable
                    };
                    if ui.button(toggle).clicked() {
                        *action = Some(Action::Toggle {
                            name: row.name.clone(),
                            enabled: !row.enabled,
                        });
                    }
                });
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(backend_label(&row.backend, lang)).size(12.0));
            if let Some(profile) = &row.human_sl {
                ui.label(RichText::new(profile).monospace().size(12.0));
            }
            let budget = budget_text(row);
            if !budget.is_empty() {
                ui.label(RichText::new(budget).size(12.0).color(style::MUTED));
            }
        });
        if let Some(problem) = &row.problem {
            ui.colored_label(WARNING, problem);
        }
        let program = row
            .resolved
            .as_ref()
            .map_or_else(|| row.program.clone(), |path| display_path(path));
        ui.add(
            egui::Label::new(
                RichText::new(program)
                    .monospace()
                    .size(11.0)
                    .color(style::MUTED),
            )
            .wrap(),
        );
        if let Some(sha) = &row.sha256 {
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}  {sha}", l.engine_sha256))
                        .monospace()
                        .size(10.5)
                        .color(style::MUTED),
                )
                .wrap(),
            );
        }
        if row.license.is_some() || row.source.is_some() {
            ui.horizontal_wrapped(|ui| {
                if let Some(license) = &row.license {
                    ui.label(
                        RichText::new(format!("{}: {license}", l.engine_license))
                            .size(11.5)
                            .color(style::MUTED),
                    );
                }
                if let Some(source) = &row.source {
                    ui.hyperlink_to(l.engine_source, source)
                        .on_hover_text(source);
                }
            });
        }
        if row.bundled {
            ui.label(
                RichText::new(l.engine_bundled_note)
                    .size(11.5)
                    .color(style::MUTED),
            );
        }
    });
}

fn draw_preview(
    ui: &mut egui::Ui,
    sidecar: &Sidecar,
    lang: Language,
    duplicate: bool,
) -> Option<Action> {
    let l = lang.labels();
    let mut action = None;
    ui.heading(l.engine_verify_title);
    ui.add(egui::Label::new(RichText::new(&sidecar.manifest.name).strong().size(16.0)).wrap());
    ui.separator();
    egui::Grid::new("engine_preview_meta")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            ui.label(l.engine_license);
            ui.label(sidecar.manifest.license.as_deref().unwrap_or("-"));
            ui.end_row();

            ui.label(l.engine_source);
            match sidecar.manifest.source.as_deref() {
                Some(source) => {
                    ui.hyperlink_to(source, source).on_hover_text(source);
                }
                None => {
                    ui.label("-");
                }
            }
            ui.end_row();

            ui.label(l.engine_package_size);
            ui.label(format!(
                "{} · {}",
                sidecar.files().len(),
                format_bytes(sidecar.total_bytes())
            ));
            ui.end_row();

            ui.label(l.engine_notices);
            ui.label(
                sidecar
                    .licenses_dir()
                    .map_or_else(|| String::from("-"), |path| display_path(&path)),
            );
            ui.end_row();
        });
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(l.engine_files).strong());
        ui.label(
            RichText::new(l.engine_verified)
                .size(11.5)
                .color(style::ACCENT),
        );
    });
    let height = (ui.available_height() - 80.0).clamp(100.0, 260.0);
    egui::ScrollArea::vertical()
        .id_salt("engine_preview_files")
        .max_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for (relative, path) in sidecar.files() {
                let size = std::fs::metadata(path).map_or(0, |meta| meta.len());
                let sha = sidecar
                    .manifest
                    .sha256
                    .get(relative)
                    .map_or("-", String::as_str);
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(relative).monospace().size(11.0)).wrap());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format_bytes(size))
                                .size(11.0)
                                .color(style::MUTED),
                        );
                    });
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(sha)
                            .monospace()
                            .size(10.0)
                            .color(style::MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(2.0);
                ui.separator();
            }
        });
    ui.add_space(6.0);
    if duplicate {
        ui.colored_label(WARNING, l.engine_import_duplicate);
    }
    ui.add(
        egui::Label::new(
            RichText::new(l.engine_import_note)
                .size(11.5)
                .color(style::MUTED),
        )
        .wrap(),
    );
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if style::primary_button_enabled(ui, l.engine_import_confirm, !duplicate).clicked() {
            action = Some(Action::Import);
        }
        if ui.button(l.cancel).clicked() {
            action = Some(Action::CancelPreview);
        }
    });
    action
}

fn draw_remove_confirm(ui: &mut egui::Ui, name: &str, lang: Language) -> Option<Action> {
    let l = lang.labels();
    let mut action = None;
    ui.heading(l.engine_remove_title);
    ui.add(egui::Label::new(RichText::new(l.engine_remove_body).size(13.0)).wrap());
    ui.add_space(4.0);
    ui.label(RichText::new(name).monospace().strong());
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        let remove = egui::Button::new(
            RichText::new(l.engine_remove_confirm)
                .color(egui::Color32::WHITE)
                .strong()
                .size(14.0),
        )
        .fill(WARNING)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(8))
        .min_size(egui::vec2(112.0, 34.0));
        if ui.add(remove).clicked() {
            action = Some(Action::ConfirmRemove);
        }
        if ui.button(l.cancel).clicked() {
            action = Some(Action::CancelRemove);
        }
    });
    action
}

/// 去掉 Windows verbatim 前缀（`\\?\` / `\\?\UNC\`），用于展示可读路径。
fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use weiqi_client::engine_config::EngineBackend;

    use super::*;

    fn sample_record(name: &str) -> EngineRecord {
        EngineRecord {
            name: name.to_owned(),
            command: vec![String::from("katago"), String::from("gtp")],
            model: None,
            backend: EngineBackend::Cpu,
            threads: None,
            visits: None,
            time_ms: None,
            playout_doubling: None,
            human_sl_profile: None,
            enabled: true,
        }
    }

    #[test]
    fn enabling_and_removing_only_touches_named_record() {
        let mut store = EngineStore::default();
        store.engines.push(sample_record("a"));
        store.engines.push(sample_record("b"));

        apply_enabled(&mut store, "a", false).expect("disable");
        assert!(!store.engines[0].enabled);
        assert!(store.engines[1].enabled);

        apply_remove(&mut store, "a").expect("remove");
        assert_eq!(store.engines.len(), 1);
        assert_eq!(store.engines[0].name, "b");

        assert!(apply_remove(&mut store, "missing").is_err());
        assert!(apply_enabled(&mut store, "missing", true).is_err());
    }

    #[test]
    fn backend_reflects_human_sl_profile() {
        let mut record = sample_record("kata");
        assert!(matches!(record_backend(&record), Backend::KataGo { .. }));
        record.human_sl_profile = Some(String::from("rank_5k"));
        assert!(matches!(record_backend(&record), Backend::HumanSl { .. }));
    }

    #[test]
    fn budget_text_lists_configured_limits() {
        let mut record = sample_record("kata");
        record.visits = Some(800);
        record.time_ms = Some(2_000);
        record.threads = Some(4);
        let row = explicit_row(&record, &mut HashMap::new());
        let budget = budget_text(&row);
        assert!(budget.contains("800 visits"), "{budget}");
        assert!(budget.contains("2000 ms"), "{budget}");
        assert!(budget.contains("4 threads"), "{budget}");

        let empty = explicit_row(&sample_record("plain"), &mut HashMap::new());
        assert!(budget_text(&empty).is_empty());
    }

    #[test]
    #[ignore = "needs a real KataGo package via WEIQI_TEST_PACKAGE"]
    fn imports_a_real_package_and_plays_one_move() {
        let package = std::env::var("WEIQI_TEST_PACKAGE")
            .expect("set WEIQI_TEST_PACKAGE to a verified engine package");
        let manifest = engine_sidecar::locate_manifest(Path::new(&package)).expect("manifest");
        let sidecar = engine_sidecar::load_manifest(&manifest).expect("verify");
        let mut store = EngineStore::default();
        let name = import_into(&sidecar, 19, 7.5, &mut store).expect("import");
        assert_eq!(store.engines.len(), 1);
        assert_eq!(store.engines[0].name, name);
        assert!(
            import_into(&sidecar, 19, 7.5, &mut store).is_err(),
            "duplicate import must be rejected"
        );
    }

    #[test]
    fn display_path_strips_windows_verbatim_prefix() {
        assert_eq!(
            display_path(Path::new(r"\\?\C:\weiqi\katago.exe")),
            r"C:\weiqi\katago.exe"
        );
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\server\share\katago.exe")),
            r"\\server\share\katago.exe"
        );
        assert_eq!(display_path(Path::new("/opt/katago")), "/opt/katago");
    }

    #[test]
    fn file_sizes_use_readable_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
    }
}
