//! Windows 中文字体的发现与安装。
//!
//! 优先尝试 TrueType（`.ttf`）再尝试字体集合（`.ttc`），因为前者被所有
//! 字体后端稳定接受。找不到或无法安装时由调用方切换到英文界面。

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

/// 中文模式下找不到字体时的提示。
pub const NO_CJK_FONT_ZH: &str = "未找到中文字体，已切换 English";
/// 英文模式下的同等提示。
pub const NO_CJK_FONT_EN: &str = "No Chinese font found; switched to English.";

/// Windows 常见中文字体文件名，按优先级排列。
const CJK_FONT_FILES: [&str; 5] = [
    "msyh.ttf",   // 微软雅黑（TrueType）
    "msyh.ttc",   // 微软雅黑（字体集合）
    "simhei.ttf", // 黑体
    "simsun.ttc", // 宋体
    "Deng.ttf",   // 等线
];

/// 返回按优先级排列的字体候选路径：系统字体目录在前，用户字体目录在后。
#[must_use]
pub fn default_font_candidates() -> Vec<PathBuf> {
    let mut directories: Vec<PathBuf> = Vec::with_capacity(2);
    if let Some(windir) = std::env::var_os("WINDIR") {
        directories.push(PathBuf::from(windir).join("Fonts"));
    } else {
        directories.push(PathBuf::from(r"C:\Windows\Fonts"));
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        directories.push(
            PathBuf::from(local_app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Fonts"),
        );
    }

    let mut candidates = Vec::with_capacity(directories.len() * CJK_FONT_FILES.len());
    for directory in directories {
        for file in CJK_FONT_FILES {
            candidates.push(directory.join(file));
        }
    }
    candidates
}

/// 按给定顺序返回第一个存在的文件。
#[must_use]
pub fn pick_font_path(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|path| path.is_file()).cloned()
}

/// 尝试把第一个可读的候选字体安装到 `egui`，成功时返回其路径。
///
/// 安装失败（文件不存在、不可读）会继续尝试下一个候选。字体数据是否被
/// 后端接受由 [`fonts_ready`] 在首帧验证。
#[must_use]
pub fn install_fonts(ctx: &egui::Context) -> Option<PathBuf> {
    let candidates = default_font_candidates();
    let (truetype, collections): (Vec<&PathBuf>, Vec<&PathBuf>) =
        candidates.iter().partition(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf"))
        });

    for path in truetype.into_iter().chain(collections) {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let name = path.file_name().map_or_else(
            || String::from("cjk-font"),
            |name| name.to_string_lossy().into_owned(),
        );
        let mut definitions = FontDefinitions::default();
        definitions
            .font_data
            .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            definitions
                .families
                .entry(family)
                .or_default()
                .insert(0, name.clone());
        }
        ctx.set_fonts(definitions);
        return Some(path.clone());
    }
    None
}

/// 当前字体是否覆盖中文示例字。
#[must_use]
pub fn fonts_ready(ctx: &egui::Context) -> bool {
    ctx.fonts_mut(|fonts| fonts.has_glyphs(&egui::FontId::proportional(16.0), "围棋"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("weiqi-gui-font-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test directory");
        dir
    }

    #[test]
    fn picks_first_existing_candidate() {
        let dir = test_dir("order");
        let missing = dir.join("missing.ttf");
        let first = dir.join("first.ttf");
        let second = dir.join("second.ttf");
        std::fs::write(&first, b"font").expect("write first font");
        std::fs::write(&second, b"font").expect("write second font");

        let picked = pick_font_path(&[missing, first.clone(), second]);
        assert_eq!(picked, Some(first));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn returns_none_when_no_candidate_exists() {
        let dir = test_dir("none");
        let picked = pick_font_path(&[dir.join("a.ttf"), dir.join("b.ttc")]);
        assert_eq!(picked, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
