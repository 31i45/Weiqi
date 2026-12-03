//! `weiqi-gui` 入口：参数解析、版本输出与原生窗口启动。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::ExitCode;

use eframe::egui;
use weiqi_client::local_settings::{DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, LocalSettings};
use weiqi_gui::app::{GuiApp, Language};

#[cfg(windows)]
mod win_console;
#[cfg(windows)]
use win_console::{write_stderr, write_stdout};

#[cfg(not(windows))]
fn write_stdout(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

#[cfg(not(windows))]
fn write_stderr(text: &str) {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = err.write_all(text.as_bytes());
    let _ = err.flush();
}

const USAGE: &str = "用法:
  weiqi-gui [--lang zh|en] [棋谱.sgf]
  weiqi-gui --version
  weiqi-gui --help";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Run {
        lang: Language,
        /// 命令行给出的棋谱；启动后直接进入复盘。
        review: Option<PathBuf>,
    },
    Version,
    Help,
}

fn main() -> ExitCode {
    match parse_args(std::env::args_os()) {
        Ok(Command::Version) => {
            write_stdout(&format!(
                "weiqi-gui {} (protocol {})\n",
                env!("CARGO_PKG_VERSION"),
                weiqi_protocol::PROTOCOL_VERSION
            ));
            ExitCode::SUCCESS
        }
        Ok(Command::Help) => {
            write_stdout(&format!("{USAGE}\n"));
            ExitCode::SUCCESS
        }
        Ok(Command::Run { lang, review }) => match run_gui(lang, review) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                write_stderr(&format!("启动窗口失败：{error}\n"));
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            write_stderr(&format!("{error}\n\n{USAGE}\n"));
            ExitCode::from(2)
        }
    }
}

fn run_gui(lang: Language, review: Option<PathBuf>) -> eframe::Result {
    // 256×256 原始 RGBA（无依赖解码），同时用于标题栏与任务栏图标。
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/weiqi-256.rgba").to_vec(),
        width: 256,
        height: 256,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(lang.window_title())
            .with_inner_size(stored_window_size(&LocalSettings::load().settings))
            .with_min_inner_size([800.0, 600.0])
            .with_icon(icon),
        renderer: eframe::Renderer::Glow,
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        "weiqi-gui",
        options,
        Box::new(move |cc| {
            let mut app = GuiApp::new(cc, lang);
            if let Some(path) = review {
                app = app.with_review_file(path);
            }
            Ok(Box::new(app))
        }),
    )
}

/// 启动窗口尺寸：沿用上次关闭时记录的尺寸，缺失时用默认值。
///
/// 记录值可能来自更大的显示器；首帧的 `window_size_fit` 会再按当前
/// 显示器缩小，超小屏不会出现点不到的按钮。
fn stored_window_size(settings: &LocalSettings) -> [f32; 2] {
    let (width, height) = settings
        .window_size()
        .unwrap_or((DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT));
    [width, height]
}

fn parse_args<I, S>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut args = args.into_iter().skip(1);
    let mut lang = Language::Zh;
    let mut version = false;
    let mut help = false;
    let mut review = None;

    while let Some(arg) = args.next() {
        let arg: OsString = arg.into();
        let Some(text) = arg.to_str() else {
            return Err(String::from("参数不是有效的 UTF-8"));
        };
        match text {
            "--version" | "-V" => version = true,
            "--help" | "-h" => help = true,
            "--lang" => {
                let value = args
                    .next()
                    .ok_or_else(|| String::from("参数 --lang 需要一个值（zh 或 en）"))?;
                lang = parse_lang(&value.into())?;
            }
            _ if text.starts_with("--lang=") => {
                let value = text.strip_prefix("--lang=").unwrap_or_default();
                lang = parse_lang(OsStr::new(value))?;
            }
            _ if !text.starts_with('-') => {
                if review.is_some() {
                    return Err(String::from("一次只能打开一个棋谱文件"));
                }
                review = Some(PathBuf::from(text));
            }
            _ => return Err(format!("未知参数：{text}")),
        }
    }

    if help {
        Ok(Command::Help)
    } else if version {
        Ok(Command::Version)
    } else {
        Ok(Command::Run { lang, review })
    }
}

fn parse_lang(value: &OsStr) -> Result<Language, String> {
    match value.to_str() {
        Some("zh") => Ok(Language::Zh),
        Some("en") => Ok(Language::En),
        Some(other) => Err(format!("无效的语言：{other}（可选 zh 或 en）")),
        None => Err(String::from("语言参数不是有效的 UTF-8")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_window_size_falls_back_to_default() {
        assert_eq!(
            stored_window_size(&LocalSettings::default()),
            [DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT]
        );
    }

    #[test]
    fn stored_window_size_uses_last_closed_size() {
        let mut settings = LocalSettings::default();
        settings.set_window_size(1234.0, 900.0);
        assert_eq!(stored_window_size(&settings), [1234.0, 900.0]);
        settings.set_window_size(100.0, 100.0);
        assert_eq!(stored_window_size(&settings), [800.0, 600.0], "越界应钳制");
    }

    #[test]
    fn parses_version_flag() {
        assert_eq!(parse_args(["weiqi-gui", "--version"]), Ok(Command::Version));
        assert_eq!(parse_args(["weiqi-gui", "-V"]), Ok(Command::Version));
    }

    #[test]
    fn parses_lang_en_separately() {
        assert_eq!(
            parse_args(["weiqi-gui", "--lang", "en"]),
            Ok(Command::Run {
                lang: Language::En,
                review: None
            })
        );
    }

    #[test]
    fn parses_lang_equals() {
        assert_eq!(
            parse_args(["weiqi-gui", "--lang=zh"]),
            Ok(Command::Run {
                lang: Language::Zh,
                review: None
            })
        );
    }

    #[test]
    fn defaults_to_chinese_without_arguments() {
        assert_eq!(
            parse_args(["weiqi-gui"]),
            Ok(Command::Run {
                lang: Language::Zh,
                review: None
            })
        );
    }

    #[test]
    fn parses_sgf_path_for_immediate_review() {
        assert_eq!(
            parse_args(["weiqi-gui", "game.sgf"]),
            Ok(Command::Run {
                lang: Language::Zh,
                review: Some(PathBuf::from("game.sgf"))
            })
        );
        assert_eq!(
            parse_args(["weiqi-gui", "game.sgf", "--lang", "en"]),
            Ok(Command::Run {
                lang: Language::En,
                review: Some(PathBuf::from("game.sgf"))
            })
        );
        assert_eq!(
            parse_args(["weiqi-gui", "--lang=en", "C:\\棋谱\\demo.SGF"]),
            Ok(Command::Run {
                lang: Language::En,
                review: Some(PathBuf::from("C:\\棋谱\\demo.SGF"))
            })
        );
    }

    #[test]
    fn rejects_two_sgf_paths() {
        assert!(parse_args(["weiqi-gui", "a.sgf", "b.sgf"]).is_err());
    }

    #[test]
    fn rejects_unknown_argument() {
        let result = parse_args(["weiqi-gui", "--bogus"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_missing_lang_value() {
        let result = parse_args(["weiqi-gui", "--lang"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_invalid_lang_value() {
        let result = parse_args(["weiqi-gui", "--lang", "fr"]);
        assert!(result.is_err());
    }
}
