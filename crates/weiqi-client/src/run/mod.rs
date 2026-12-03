//! 运行时入口：本地/联网/复盘会话、终端辅助与命令实现。

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::cursor::{Hide, Show};
use ratatui::crossterm::event::{
    self as term_event, DisableMouseCapture, EnableMouseCapture, KeyCode, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use weiqi_client::app_core::Key;
use weiqi_engine::Engine;

pub(crate) mod engine;
pub(crate) mod library;
pub(crate) mod local;
pub(crate) mod online;
pub(crate) mod profile;
pub(crate) mod review;
pub(crate) mod settings;
pub(crate) mod setup_wizard;

/// 首次运行欢迎（中文）；只打印，不写入任何文件。
pub(crate) const WELCOME_TEXT_ZH: &str = concat!(
    "欢迎使用 weiqi（首次运行）\n",
    "1) 选择棋盘与对手：weiqi local --size 9 --opponent novice_20k（直接回车即热座对局）\n",
    "2) 按键：方向键移动 · Enter 落子 · p 停一手 · 空格 暂停 · u 悔棋 · ? 帮助 · q 退出\n",
    "3) 强引擎：full 包内直接运行会自动发现；源码运行用 weiqi engine setup --from-dir <dir>；以 --opponent kyu_5k…max 选择\n",
    "设置会在开始对局或修改设置时写入 settings.json；此提示只显示一次。\n",
);

/// 首次运行欢迎（英文）。
pub(crate) const WELCOME_TEXT_EN: &str = concat!(
    "Welcome to weiqi (first run)\n",
    "1) Pick board and opponent: weiqi local --size 9 --opponent novice_20k (press enter for hot-seat)\n",
    "2) Keys: arrows move · enter play · p pass · u undo · ? help · q quit\n",
    "3) Strong engine: the full package is discovered automatically; from source use weiqi engine setup --from-dir <dir>; choose with --opponent kyu_5k…max\n",
    "Settings are written to settings.json when a game starts or settings change; this notice is shown once.\n",
);

/// 是否需要打印欢迎信息。
pub(crate) fn welcome_message(
    settings_exists: bool,
    no_welcome: bool,
    lang: weiqi_client::app_core::Language,
) -> Option<&'static str> {
    (!settings_exists && !no_welcome).then_some(match lang {
        weiqi_client::app_core::Language::Zh => WELCOME_TEXT_ZH,
        weiqi_client::app_core::Language::En => WELCOME_TEXT_EN,
    })
}

/// 终端原始模式 + 备用屏幕的 RAII 守卫，任何退出路径都会恢复终端。
pub(crate) struct TerminalGuard {
    /// 是否启用了鼠标捕获；只有需要点击的会话才开启。
    mouse: bool,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        Self::enter_inner(false)
    }

    /// 进入全屏会话并捕获鼠标（左键点击棋盘）。
    pub(crate) fn enter_with_mouse() -> Result<Self> {
        Self::enter_inner(true)
    }

    fn enter_inner(mouse: bool) -> Result<Self> {
        enable_raw_mode().context("failed to enable raw mode")?;
        let mut stdout = std::io::stdout();
        let entered = if mouse {
            execute!(stdout, EnterAlternateScreen, EnableMouseCapture, Hide)
        } else {
            execute!(stdout, EnterAlternateScreen, Hide)
        };
        if let Err(err) = entered {
            let _ = disable_raw_mode();
            return Err(err).context("failed to enter alternate screen");
        }
        Ok(Self { mouse })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = std::io::stdout();
        if self.mouse {
            let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture, Show);
        } else {
            let _ = execute!(stdout, LeaveAlternateScreen, Show);
        }
    }
}

pub(crate) fn new_terminal() -> Result<Terminal<CrosstermBackend<std::io::Stdout>>> {
    Terminal::new(CrosstermBackend::new(std::io::stdout())).context("failed to create terminal")
}

pub(crate) fn key_from_code(code: KeyCode) -> Option<Key> {
    match code {
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Left => Some(Key::Left),
        KeyCode::Right => Some(Key::Right),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Char('p') => Some(Key::Pass),
        KeyCode::Char('r') => Some(Key::Resign),
        KeyCode::Char('s') => Some(Key::Save),
        KeyCode::Char('n') => Some(Key::Requeue),
        KeyCode::Char('q') => Some(Key::Quit),
        KeyCode::Char('?') => Some(Key::Help),
        KeyCode::Char('g') => Some(Key::First),
        KeyCode::Char('G') => Some(Key::Last),
        KeyCode::Char('b') => Some(Key::Blunder),
        KeyCode::Char('h') => Some(Key::Hint),
        KeyCode::Char(c @ '1'..='3') => Some(Key::Candidate(c as u8 - b'0')),
        KeyCode::Char('u') => Some(Key::Undo),
        KeyCode::Char('c') => Some(Key::ToggleCoordinates),
        KeyCode::Char('m' | '#') => Some(Key::ToggleMoveNumbers),
        KeyCode::Char(' ') => Some(Key::Pause),
        KeyCode::Char('d') => Some(Key::DeadStone),
        KeyCode::Char('[') => Some(Key::BranchPrev),
        KeyCode::Char(']') => Some(Key::BranchNext),
        KeyCode::Delete | KeyCode::Backspace => Some(Key::DeleteNode),
        KeyCode::Char('o') => Some(Key::ToggleOwnership),
        KeyCode::Char('v') => Some(Key::TogglePerspective),
        KeyCode::Char('e') => Some(Key::Coach),
        KeyCode::Esc => Some(Key::Cancel),
        _ => None,
    }
}

/// 读取一次按键事件（过滤非 Press），最多等待 `timeout`。
pub(crate) fn read_key_code(timeout: Duration) -> Result<Option<(KeyCode, KeyModifiers)>> {
    if !term_event::poll(timeout)? {
        return Ok(None);
    }
    let term_event::Event::Key(key) = term_event::read()? else {
        return Ok(None);
    };
    if key.kind != KeyEventKind::Press {
        return Ok(None);
    }
    Ok(Some((key.code, key.modifiers)))
}

/// 把终端按键映射为应用按键；Ctrl-C 显式映射为退出。
pub(crate) fn map_key(code: KeyCode, modifiers: KeyModifiers) -> Option<Key> {
    // 原始模式下 Ctrl-C 不会产生 SIGINT，显式映射为退出。
    if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
        return Some(Key::Quit);
    }
    // 复盘用 Shift+方向键移动光标，避免与 ←/→ 翻手冲突。
    if modifiers.contains(KeyModifiers::SHIFT) {
        match code {
            KeyCode::Up => return Some(Key::CursorUp),
            KeyCode::Down => return Some(Key::CursorDown),
            KeyCode::Left => return Some(Key::CursorLeft),
            KeyCode::Right => return Some(Key::CursorRight),
            _ => {}
        }
    }
    key_from_code(code)
}

/// 终端里按下的键；非按键事件或未映射的按键返回 `None`。
pub(crate) fn read_key() -> Result<Option<Key>> {
    let Some((code, modifiers)) = read_key_code(Duration::from_millis(50))? else {
        return Ok(None);
    };
    Ok(map_key(code, modifiers))
}

/// 本地会话输入：按键，或棋盘左键点击（终端列/行）。
pub(crate) enum SessionEvent {
    Key(Key),
    Click { column: u16, row: u16 },
}

/// 读取本地会话的一次输入；鼠标仅接受左键按下，其余事件忽略。
pub(crate) fn read_session_event() -> Result<Option<SessionEvent>> {
    if !term_event::poll(Duration::from_millis(50))? {
        return Ok(None);
    }
    Ok(match term_event::read()? {
        term_event::Event::Key(key) if key.kind == KeyEventKind::Press => {
            map_key(key.code, key.modifiers).map(SessionEvent::Key)
        }
        term_event::Event::Mouse(mouse)
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) =>
        {
            Some(SessionEvent::Click {
                column: mouse.column,
                row: mouse.row,
            })
        }
        _ => None,
    })
}

/// 复盘专用按键映射：`p` 表示错题重练（本地对局里 `p` 仍是停一手）。
pub(crate) fn map_review_key(code: KeyCode, modifiers: KeyModifiers) -> Option<Key> {
    if !modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('p') {
        return Some(Key::Practice);
    }
    map_key(code, modifiers)
}

/// 读取复盘模式的一次按键。
pub(crate) fn read_review_key() -> Result<Option<Key>> {
    let Some((code, modifiers)) = read_key_code(Duration::from_millis(50))? else {
        return Ok(None);
    };
    Ok(map_review_key(code, modifiers))
}

/// 默认 SGF 文件名；只有 `main` 读取墙上时钟。
pub(crate) fn default_save_path() -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    PathBuf::from(format!("weiqi-{secs}.sgf"))
}

/// 构建外部 GTP 引擎；未编译 `external-engine` 时返回清晰错误。
#[cfg(feature = "external-engine")]
pub(crate) fn gtp_engine(
    command: &[String],
    size: u8,
    komi: f32,
) -> Result<Box<dyn Engine + Send>, String> {
    weiqi_engine_remote::GtpEngine::spawn(command, size, komi)
        .map(|engine| Box::new(engine) as Box<dyn Engine + Send>)
        .map_err(|err| err.to_string())
}

#[cfg(not(feature = "external-engine"))]
pub(crate) fn gtp_engine(
    _command: &[String],
    _size: u8,
    _komi: f32,
) -> Result<Box<dyn Engine + Send>, String> {
    Err(String::from("external-engine feature is not compiled in"))
}

/// 构建 KataGo Analysis 引擎；未编译 `external-engine` 时返回清晰错误。
#[cfg(feature = "external-engine")]
pub(crate) fn analysis_engine(
    command: &[String],
    size: u8,
    komi: f32,
) -> Result<Box<dyn Engine + Send>, String> {
    weiqi_engine_remote::KataGoAnalysis::spawn(command, size, komi)
        .map(|engine| Box::new(engine) as Box<dyn Engine + Send>)
        .map_err(|err| err.to_string())
}

#[cfg(not(feature = "external-engine"))]
pub(crate) fn analysis_engine(
    _command: &[String],
    _size: u8,
    _komi: f32,
) -> Result<Box<dyn Engine + Send>, String> {
    Err(String::from("external-engine feature is not compiled in"))
}

/// 未编译外部引擎 feature 时，在进入终端前给出可操作的错误。
pub(crate) fn ensure_external_support(command: &[String], flag: &str) -> Result<()> {
    if !command.is_empty() && !cfg!(feature = "external-engine") {
        bail!(
            "{flag} requires the external-engine feature; rebuild with `cargo build --features external-engine`"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maps_review_blunder_key() {
        assert_eq!(key_from_code(KeyCode::Char('b')), Some(Key::Blunder));
    }

    #[test]
    fn maps_coach_and_review_practice_keys() {
        assert_eq!(key_from_code(KeyCode::Char('e')), Some(Key::Coach));
        // 本地/联网对局里 `p` 仍然是停一手，只有复盘映射为重练。
        assert_eq!(key_from_code(KeyCode::Char('p')), Some(Key::Pass));
        assert_eq!(
            map_review_key(KeyCode::Char('p'), KeyModifiers::NONE),
            Some(Key::Practice)
        );
        assert_eq!(
            map_review_key(KeyCode::Char('e'), KeyModifiers::NONE),
            Some(Key::Coach)
        );
        assert_eq!(
            map_review_key(KeyCode::Right, KeyModifiers::SHIFT),
            Some(Key::CursorRight)
        );
    }

    #[test]
    fn maps_hint_and_undo_keys() {
        assert_eq!(key_from_code(KeyCode::Char('h')), Some(Key::Hint));
        assert_eq!(key_from_code(KeyCode::Char('u')), Some(Key::Undo));
    }

    #[test]
    fn maps_candidate_digits() {
        assert_eq!(key_from_code(KeyCode::Char('1')), Some(Key::Candidate(1)));
        assert_eq!(key_from_code(KeyCode::Char('2')), Some(Key::Candidate(2)));
        assert_eq!(key_from_code(KeyCode::Char('3')), Some(Key::Candidate(3)));
        assert_eq!(key_from_code(KeyCode::Char('4')), None);
    }

    #[test]
    fn maps_terminal_keys_to_core_keys() {
        assert_eq!(key_from_code(KeyCode::Up), Some(Key::Up));
        assert_eq!(key_from_code(KeyCode::Enter), Some(Key::Enter));
        assert_eq!(key_from_code(KeyCode::Char('p')), Some(Key::Pass));
        assert_eq!(key_from_code(KeyCode::Char('r')), Some(Key::Resign));
        assert_eq!(key_from_code(KeyCode::Char('s')), Some(Key::Save));
        assert_eq!(key_from_code(KeyCode::Char('n')), Some(Key::Requeue));
        assert_eq!(key_from_code(KeyCode::Char('?')), Some(Key::Help));
        assert_eq!(key_from_code(KeyCode::Char('g')), Some(Key::First));
        assert_eq!(key_from_code(KeyCode::Char('G')), Some(Key::Last));
        assert_eq!(key_from_code(KeyCode::Char('q')), Some(Key::Quit));
        assert_eq!(
            key_from_code(KeyCode::Char('m')),
            Some(Key::ToggleMoveNumbers)
        );
        assert_eq!(
            key_from_code(KeyCode::Char('#')),
            Some(Key::ToggleMoveNumbers)
        );
        assert_eq!(key_from_code(KeyCode::Char('d')), Some(Key::DeadStone));
        assert_eq!(key_from_code(KeyCode::Char('[')), Some(Key::BranchPrev));
        assert_eq!(key_from_code(KeyCode::Char(']')), Some(Key::BranchNext));
        assert_eq!(key_from_code(KeyCode::Delete), Some(Key::DeleteNode));
        assert_eq!(key_from_code(KeyCode::Backspace), Some(Key::DeleteNode));
        assert_eq!(
            key_from_code(KeyCode::Char('o')),
            Some(Key::ToggleOwnership)
        );
        assert_eq!(key_from_code(KeyCode::Esc), Some(Key::Cancel));
        assert_eq!(key_from_code(KeyCode::Char('x')), None);
    }

    #[test]
    fn shift_arrows_move_review_cursor() {
        assert_eq!(
            map_key(KeyCode::Up, KeyModifiers::SHIFT),
            Some(Key::CursorUp)
        );
        assert_eq!(
            map_key(KeyCode::Down, KeyModifiers::SHIFT),
            Some(Key::CursorDown)
        );
        assert_eq!(
            map_key(KeyCode::Left, KeyModifiers::SHIFT),
            Some(Key::CursorLeft)
        );
        assert_eq!(
            map_key(KeyCode::Right, KeyModifiers::SHIFT),
            Some(Key::CursorRight)
        );
        assert_eq!(map_key(KeyCode::Left, KeyModifiers::NONE), Some(Key::Left));
    }

    #[test]
    fn default_save_path_is_timestamped_sgf() {
        let path = default_save_path();
        let name = path.to_string_lossy();
        assert!(name.starts_with("weiqi-"), "{name}");
        assert!(name.ends_with(".sgf"), "{name}");
    }
}
