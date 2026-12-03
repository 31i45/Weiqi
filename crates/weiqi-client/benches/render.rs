//! TUI 渲染帧预算：19 路满盘 + 侧栏 + 分析面板，断言单帧 < 16 ms。
//!
//! 运行：`cargo bench -p weiqi-client`（release 档，`harness = false`）。
//! 只测渲染路径，不涉及终端 IO；`TestBackend` 与单测使用同一实现。

use std::hint::black_box;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use weiqi_client::app_core::{
    AnalysisPanel, BoardView, GaugeView, Sidebar, SidebarItem, StatusBar, ViewModel,
};
use weiqi_client::ui;
use weiqi_core::{Color, Point};

/// 单帧预算：16 ms（架构 §13）。
const BUDGET: Duration = Duration::from_millis(16);
const WARMUP: usize = 10;
const FRAMES: usize = 120;

fn mid_game_view() -> ViewModel {
    let mut stones = Vec::new();
    for y in 0..19u8 {
        for x in 0..19u8 {
            if (x + y) % 2 == 0 {
                let color = if (x + y) % 4 == 0 {
                    Color::Black
                } else {
                    Color::White
                };
                stones.push((Point::new(x, y), color));
            }
        }
    }
    ViewModel {
        board: BoardView {
            size: 19,
            stones,
            cursor: Some(Point::new(9, 9)),
            last_move: Some(Point::new(8, 8)),
            coordinates: true,
            dead: Vec::new(),
            candidates: Vec::new(),
            move_numbers: Vec::new(),
            marks: Vec::new(),
            show_move_numbers: false,
            ownership: Vec::new(),
            territory: Vec::new(),
        },
        sidebar: Some(Sidebar {
            title: String::from("Moves"),
            items: (1..=200)
                .map(|i| SidebarItem {
                    text: format!("{i:>3} Q16"),
                    highlight: i == 200,
                })
                .collect(),
        }),
        move_list: None,
        gauge: Some(GaugeView {
            ratio: 0.5,
            label: String::from("10:00"),
        }),
        status: StatusBar {
            lines: [
                String::from("Black to move"),
                String::from("opponent novice_20k"),
                String::from("? help"),
            ],
        },
        analysis: Some(AnalysisPanel {
            title: String::from("Analysis"),
            lines: (0..6).map(|i| format!("candidate {i}: 55.0%")).collect(),
            candidates: Vec::new(),
            candidate_line: None,
            curve: (0..200).map(|i| i as f32 / 200.0).collect(),
            score_curve: (0..200).map(|i| i as f32 - 100.0).collect(),
            curve_nodes: (0..200).collect(),
            heuristic: false,
        }),
        coach: None,
        help: false,
        black: None,
        white: None,
        score: None,
        result: None,
        dialog: None,
        scoring: None,
        lang: weiqi_client::app_core::Language::default(),
        theme: weiqi_client::app_core::Theme::default(),
    }
}

fn main() {
    let view = mid_game_view();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");

    for _ in 0..WARMUP {
        terminal
            .draw(|frame| ui::render(frame, black_box(&view)))
            .expect("warmup draw");
    }

    let mut total = Duration::ZERO;
    let mut worst = Duration::ZERO;
    for _ in 0..FRAMES {
        let start = Instant::now();
        terminal
            .draw(|frame| ui::render(frame, black_box(&view)))
            .expect("draw");
        let elapsed = start.elapsed();
        total += elapsed;
        worst = worst.max(elapsed);
    }

    let average = total / FRAMES as u32;
    println!("render: frames={FRAMES} avg={average:?} max={worst:?}");
    assert!(worst < BUDGET, "单帧渲染 {worst:?} 超过预算 {BUDGET:?}");
}
