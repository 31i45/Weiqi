//! 把 egui 的键鼠输入映射为 `weiqi-client` 的 [`Event`]。
//!
//! 这里是纯函数层：不持有状态、不访问上下文，便于单测覆盖全部映射。

use eframe::egui;
use weiqi_client::app_core::{Event, Key};
use weiqi_core::Point;

/// 把 egui 按键映射为客户端按键；未映射的按键返回 `None`。
#[must_use]
pub fn key_event(key: egui::Key) -> Option<Key> {
    match key {
        egui::Key::ArrowUp => Some(Key::Up),
        egui::Key::ArrowDown => Some(Key::Down),
        egui::Key::ArrowLeft => Some(Key::Left),
        egui::Key::ArrowRight => Some(Key::Right),
        egui::Key::Enter => Some(Key::Enter),
        egui::Key::Escape => Some(Key::Cancel),
        egui::Key::P => Some(Key::Pass),
        egui::Key::R => Some(Key::Resign),
        egui::Key::U => Some(Key::Undo),
        egui::Key::N => Some(Key::Requeue),
        egui::Key::S => Some(Key::Save),
        egui::Key::H => Some(Key::Hint),
        egui::Key::Num1 => Some(Key::Candidate(1)),
        egui::Key::Num2 => Some(Key::Candidate(2)),
        egui::Key::Num3 => Some(Key::Candidate(3)),
        egui::Key::T => Some(Key::ToggleCoordinates),
        egui::Key::M => Some(Key::ToggleMoveNumbers),
        egui::Key::D => Some(Key::DeadStone),
        egui::Key::Space => Some(Key::Pause),
        egui::Key::Questionmark => Some(Key::Help),
        egui::Key::Q => Some(Key::Quit),
        _ => None,
    }
}

/// 把字符快捷键映射为客户端按键；字符按小写处理。
///
/// `Esc` 与 `Enter` 没有字符形式，由 [`key_event`] 覆盖。
#[must_use]
pub fn shortcut_key(ch: char) -> Option<Key> {
    match ch.to_ascii_lowercase() {
        'p' => Some(Key::Pass),
        'r' => Some(Key::Resign),
        'u' => Some(Key::Undo),
        'n' => Some(Key::Requeue),
        's' => Some(Key::Save),
        'h' => Some(Key::Hint),
        '1' => Some(Key::Candidate(1)),
        '2' => Some(Key::Candidate(2)),
        '3' => Some(Key::Candidate(3)),
        't' => Some(Key::ToggleCoordinates),
        'm' | '#' => Some(Key::ToggleMoveNumbers),
        'd' => Some(Key::DeadStone),
        ' ' => Some(Key::Pause),
        '?' => Some(Key::Help),
        'q' => Some(Key::Quit),
        _ => None,
    }
}

/// 按 `LocalApp` 的双击语义生成点击事件。
///
/// 光标已在目标点时只发一次点击（直接落子）；否则连发两次：第一次移动
/// 光标，第二次在同一交叉点落子。
#[must_use]
pub fn click_events(cursor: Point, target: Point) -> Vec<Event> {
    if cursor == target {
        vec![Event::Click(target)]
    } else {
        vec![Event::Click(target), Event::Click(target)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_events_cover_documented_shortcuts() {
        assert_eq!(key_event(egui::Key::P), Some(Key::Pass));
        assert_eq!(key_event(egui::Key::R), Some(Key::Resign));
        assert_eq!(key_event(egui::Key::U), Some(Key::Undo));
        assert_eq!(key_event(egui::Key::N), Some(Key::Requeue));
        assert_eq!(key_event(egui::Key::S), Some(Key::Save));
        assert_eq!(key_event(egui::Key::H), Some(Key::Hint));
        assert_eq!(key_event(egui::Key::Num1), Some(Key::Candidate(1)));
        assert_eq!(key_event(egui::Key::Num2), Some(Key::Candidate(2)));
        assert_eq!(key_event(egui::Key::Num3), Some(Key::Candidate(3)));
        assert_eq!(key_event(egui::Key::T), Some(Key::ToggleCoordinates));
        assert_eq!(key_event(egui::Key::M), Some(Key::ToggleMoveNumbers));
        assert_eq!(key_event(egui::Key::D), Some(Key::DeadStone));
        assert_eq!(key_event(egui::Key::Space), Some(Key::Pause));
        assert_eq!(key_event(egui::Key::Questionmark), Some(Key::Help));
        assert_eq!(key_event(egui::Key::Q), Some(Key::Quit));
        assert_eq!(key_event(egui::Key::Escape), Some(Key::Cancel));
        assert_eq!(key_event(egui::Key::Enter), Some(Key::Enter));
    }

    #[test]
    fn arrow_keys_move_the_cursor() {
        assert_eq!(key_event(egui::Key::ArrowUp), Some(Key::Up));
        assert_eq!(key_event(egui::Key::ArrowDown), Some(Key::Down));
        assert_eq!(key_event(egui::Key::ArrowLeft), Some(Key::Left));
        assert_eq!(key_event(egui::Key::ArrowRight), Some(Key::Right));
    }

    #[test]
    fn unmapped_keys_are_ignored() {
        assert_eq!(key_event(egui::Key::A), None);
        assert_eq!(key_event(egui::Key::F5), None);
    }

    #[test]
    fn shortcut_keys_are_case_insensitive() {
        assert_eq!(shortcut_key('P'), Some(Key::Pass));
        assert_eq!(shortcut_key('p'), Some(Key::Pass));
        assert_eq!(shortcut_key('R'), Some(Key::Resign));
        assert_eq!(shortcut_key('u'), Some(Key::Undo));
        assert_eq!(shortcut_key('N'), Some(Key::Requeue));
        assert_eq!(shortcut_key('s'), Some(Key::Save));
        assert_eq!(shortcut_key('H'), Some(Key::Hint));
        assert_eq!(shortcut_key('1'), Some(Key::Candidate(1)));
        assert_eq!(shortcut_key('2'), Some(Key::Candidate(2)));
        assert_eq!(shortcut_key('3'), Some(Key::Candidate(3)));
        assert_eq!(shortcut_key('t'), Some(Key::ToggleCoordinates));
        assert_eq!(shortcut_key('m'), Some(Key::ToggleMoveNumbers));
        assert_eq!(shortcut_key('M'), Some(Key::ToggleMoveNumbers));
        assert_eq!(shortcut_key('#'), Some(Key::ToggleMoveNumbers));
        assert_eq!(shortcut_key('d'), Some(Key::DeadStone));
        assert_eq!(shortcut_key('D'), Some(Key::DeadStone));
        assert_eq!(shortcut_key(' '), Some(Key::Pause));
        assert_eq!(shortcut_key('?'), Some(Key::Help));
        assert_eq!(shortcut_key('q'), Some(Key::Quit));
        assert_eq!(shortcut_key('x'), None);
    }

    #[test]
    fn click_on_cursor_is_a_single_play() {
        let point = Point::new(3, 4);
        let events = click_events(point, point);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Event::Click(p) if p == point));
    }

    #[test]
    fn click_elsewhere_moves_cursor_then_plays() {
        let cursor = Point::new(4, 4);
        let target = Point::new(2, 6);
        let events = click_events(cursor, target);
        assert_eq!(events.len(), 2);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::Click(p) if *p == target))
        );
    }
}
