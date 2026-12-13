//! cardplan: one CLI for every card plan. A thin client of the REST API.

mod cli;
mod client;
mod commands;
mod editor;
mod output;
mod settings;
mod state;
mod target;
mod write;

use client::Failure;
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = cli::Cli::parse_args(std::env::args_os()).unwrap_or_else(|e| e.exit());
    let env = settings::Env::current();
    match commands::run(&cli, &env) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            output::failure(&failure);
            match failure {
                Failure::Unknown => ExitCode::from(write::EXIT_UNKNOWN),
                Failure::Replayed => ExitCode::from(write::EXIT_REPLAYED),
                Failure::Local(_) | Failure::Api { .. } => ExitCode::FAILURE,
            }
        }
    }
}
