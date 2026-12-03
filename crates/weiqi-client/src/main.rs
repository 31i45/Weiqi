//! `weiqi` CLI/TUI 入口：只保留分发与进程退出码。

mod cli;
mod run;

use anyhow::Result;
use clap::Parser;
use weiqi_protocol::PROTOCOL_VERSION;

use crate::cli::{Cli, Commands};
use crate::run::local::{LocalArgs, run_local_command};
use crate::run::online::{run_host, run_online};
use crate::run::review::run_review;

fn main() -> std::process::ExitCode {
    match dispatch(Cli::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::Version => {
            println!(
                "weiqi {} (protocol {})",
                env!("CARGO_PKG_VERSION"),
                PROTOCOL_VERSION
            );
            Ok(())
        }
        Commands::Local {
            size,
            komi,
            main_time,
            byoyomi,
            periods,
            time_system,
            increment,
            stones_per_period,
            ruleset,
            handicap,
            theme,
            ai,
            ai_level,
            ai_seed,
            opponent,
            list_opponents,
            select_opponent,
            rank,
            human_color,
            save,
            engine_cmd,
            continue_game,
            lang,
            no_welcome,
            reset_settings,
        } => run_local_command(LocalArgs {
            size,
            komi,
            main_time,
            byoyomi,
            periods,
            time_system,
            increment,
            stones_per_period,
            ruleset,
            handicap,
            theme,
            ai,
            ai_level,
            ai_seed,
            opponent,
            list_opponents,
            select_opponent,
            rank,
            human_color,
            save,
            engine_cmd,
            continue_game,
            lang,
            no_welcome,
            reset_settings,
        }),
        Commands::Connect {
            server,
            name,
            size,
            komi,
            main_time,
            byoyomi,
            periods,
        } => {
            let time_control = crate::cli::resolve_time_control(main_time, byoyomi, periods)?;
            run_online(server, name, size, komi, time_control, None)
        }
        Commands::Host {
            bind,
            name,
            size,
            komi,
            main_time,
            byoyomi,
            periods,
        } => {
            let time_control = crate::cli::resolve_time_control(main_time, byoyomi, periods)?;
            run_host(bind, name, size, komi, time_control)
        }
        Commands::Review {
            file,
            analysis_cmd,
            lang,
        } => {
            run::ensure_external_support(&analysis_cmd, "--analysis-cmd")?;
            run_review(file, analysis_cmd, lang.language())
        }
        Commands::Engine { command } => run::engine::run_engine(command),
        Commands::Library { command } => run::library::run_library(command),
        Commands::Profile => run::profile::run_profile(),
        Commands::Settings { command } => run::settings::run_settings(command),
    }
}
