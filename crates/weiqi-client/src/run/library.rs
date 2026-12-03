//! `weiqi library`：本机棋谱库的列出、查看、删除与错题重试。

use anyhow::Result;
use weiqi_client::app_local::LocalApp;
use weiqi_client::library;
use weiqi_client::local_settings::LocalSettings;
use weiqi_core::{Color, GameRecord, GameState};

use crate::cli::{AiLevelArg, LibraryCommands};
use crate::run::ensure_external_support;
use crate::run::local::{
    prepare_local_setup, resolve_local_settings, run_local_session, run_review_after,
};
use crate::run::review::run_review_text;

/// 执行 `weiqi library` 子命令。
pub(crate) fn run_library(command: LibraryCommands) -> Result<()> {
    let dir = library::default_dir().map_err(|err| anyhow::anyhow!(err))?;
    match command {
        LibraryCommands::List => {
            let (entries, warnings) = library::list(&dir);
            for warning in warnings {
                eprintln!("warning: {warning}");
            }
            println!("library: {}", dir.display());
            if entries.is_empty() {
                println!("no archived games yet; finished local games are archived automatically");
                return Ok(());
            }
            println!(
                "{:<24} {:<4} {:<6} {:<6} {:<8} OPPONENT",
                "ID", "SZ", "KOMI", "MOVES", "RESULT"
            );
            for entry in entries {
                println!(
                    "{:<24} {:<4} {:<6} {:<6} {:<8} {}",
                    entry.id,
                    entry.size,
                    entry.komi,
                    entry.moves,
                    entry.result.as_deref().unwrap_or("-"),
                    entry.opponent.as_deref().unwrap_or("-")
                );
            }
            Ok(())
        }
        LibraryCommands::Show { id } => {
            let game = library::read(&dir, &id).map_err(|err| anyhow::anyhow!(err))?;
            let meta = &game.meta;
            println!("id: {}", game.id);
            println!("path: {}", game.path.display());
            println!(
                "{}x{} komi {:.1} | {} moves | date {} | result {}",
                game.record.config.size,
                game.record.config.size,
                game.record.config.komi,
                game.record.moves.len(),
                meta.date.as_deref().unwrap_or("-"),
                meta.result.as_deref().unwrap_or("-")
            );
            println!(
                "black: {} | white: {}",
                meta.black_name.as_deref().unwrap_or("-"),
                meta.white_name.as_deref().unwrap_or("-")
            );
            print!("{}", game.text);
            if !game.text.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        LibraryCommands::Delete { id } => {
            let path = library::remove(&dir, &id).map_err(|err| anyhow::anyhow!(err))?;
            println!("deleted {}", path.display());
            Ok(())
        }
        LibraryCommands::Review {
            id,
            analysis_cmd,
            lang,
        } => {
            ensure_external_support(&analysis_cmd, "--analysis-cmd")?;
            let game = library::read(&dir, &id).map_err(|err| anyhow::anyhow!(err))?;
            let theme = LocalSettings::load().settings.theme();
            run_review_text(
                &game.text,
                analysis_cmd,
                lang.language(),
                theme,
                vec![format!("reviewing archived game {}", game.id)],
            )
        }
        LibraryCommands::Retry {
            id,
            at,
            opponent,
            seed,
        } => {
            let game = library::read(&dir, &id).map_err(|err| anyhow::anyhow!(err))?;
            let (state, human) =
                retry_position(&game.record, at).map_err(|err| anyhow::anyhow!(err))?;
            let loaded = LocalSettings::load();
            if let Some(warning) = &loaded.warning {
                eprintln!("warning: {warning}");
            }
            let resolved = resolve_local_settings(
                Some(state.config().size),
                Some(state.config().komi),
                true,
                AiLevelArg::Normal,
                opponent.as_deref(),
                &[],
                &loaded.settings,
            );
            let setup = prepare_local_setup(
                state.config().size,
                state.config().komi,
                AiLevelArg::Normal,
                seed,
                true,
                &[],
                resolved.opponent,
            )?;
            let config = state.config().clone();
            let mut app = LocalApp::practice(
                config,
                setup.ai,
                human,
                state,
                format!("retrying move {at} of {id}"),
            );
            app.set_coordinates(loaded.settings.show_coordinates);
            let outcome = run_local_session(app, setup, None, false, false)?;
            run_review_after(outcome, loaded.settings.language, loaded.settings.theme())
        }
    }
}

/// 构造「重下第 `at` 手」的局面：棋盘回到第 `at - 1` 手之后，人类执该手颜色。
pub(crate) fn retry_position(record: &GameRecord, at: usize) -> Result<(GameState, Color), String> {
    let total = record.moves.len();
    if at == 0 || at > total {
        return Err(format!("--at must be between 1 and {total}"));
    }
    let mut record = record.clone();
    record.moves.truncate(at - 1);
    let state = GameState::replay_record(&record).map_err(|err| err.to_string())?;
    if state.result().is_some() {
        return Err(format!("game finished before move {at}"));
    }
    let human = state.to_move();
    Ok((state, human))
}

#[cfg(test)]
mod tests {
    use weiqi_core::{GameConfig, Move, Point, handicap_points};

    use super::*;
    fn retry_record() -> GameRecord {
        GameRecord::new(
            GameConfig::with_komi(9, 6.5).expect("config"),
            vec![
                Move::Play(weiqi_core::Point::new(4, 4)),
                Move::Play(weiqi_core::Point::new(3, 3)),
                Move::Play(weiqi_core::Point::new(2, 2)),
            ],
        )
    }

    #[test]
    fn retry_position_rewinds_to_before_the_move() {
        let record = retry_record();

        let (state, human) = retry_position(&record, 1).expect("move 1");
        assert_eq!(state.move_number(), 0);
        assert_eq!(human, Color::Black);

        let (state, human) = retry_position(&record, 2).expect("move 2");
        assert_eq!(state.move_number(), 1);
        assert_eq!(human, Color::White);

        let (state, human) = retry_position(&record, 3).expect("move 3");
        assert_eq!(state.move_number(), 2);
        assert_eq!(human, Color::Black);
    }

    fn handicap_retry_record() -> GameRecord {
        GameRecord {
            config: GameConfig::with_komi(19, 7.5).expect("config"),
            moves: vec![Move::Play(Point::new(9, 9)), Move::Play(Point::new(9, 10))],
            setup: handicap_points(19, 3)
                .into_iter()
                .map(|point| (point, Color::Black))
                .collect(),
            to_move: Color::White,
        }
    }

    #[test]
    fn retry_position_keeps_handicap_setup_and_to_move() {
        let record = handicap_retry_record();

        let (state, human) = retry_position(&record, 2).expect("move 2");
        assert_eq!(state.setup().len(), 3);
        for &(point, _) in state.setup() {
            assert_eq!(state.board().get(point), Some(Color::Black));
        }
        let size = state.config().size;
        let stones = (0..size)
            .flat_map(|y| (0..size).map(move |x| Point::new(x, y)))
            .filter(|&point| state.board().get(point).is_some())
            .count();
        assert_eq!(stones, 4);
        assert_eq!(state.move_number(), 1);
        assert_eq!(state.to_move(), Color::Black);
        assert_eq!(human, state.to_move());
    }

    #[test]
    fn retry_position_rejects_out_of_range() {
        let record = retry_record();
        assert!(retry_position(&record, 0).is_err());
        assert!(retry_position(&record, 4).is_err());
    }
}
