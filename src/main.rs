// GUI subsystem: no console window when started from Explorer / autostart. CLI flags attach to
// the parent console (see `platform::console`).
#![windows_subsystem = "windows"]
// Phase 0 skeleton: most contract items are unused until the agents' code lands.
// Phase 2 (Lead) removes this allow.
#![allow(dead_code)]

mod app;
mod auto;
mod cli;
mod core;
mod input;
mod overlay;
mod platform;
mod ui;
mod vrs;

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let cli = cli::Cli::parse();
    if cli.console || cli.is_one_shot() {
        platform::console::attach();
    }
    let _log_guard = core::logging::init(cli.console);

    match app::run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err:#}");
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
