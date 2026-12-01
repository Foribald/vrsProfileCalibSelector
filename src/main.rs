// GUI subsystem: no console window when started from Explorer / autostart. CLI flags attach to
// the parent console (see `platform::console`).
#![windows_subsystem = "windows"]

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
    core::logging::init(cli.console);
    std::panic::set_hook(Box::new(|info| tracing::error!("panic: {info}")));
    platform::crash::install();

    match app::run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err:#}");
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
