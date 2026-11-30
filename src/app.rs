//! Application wiring. **Owner: Lead.**
//!
//! Phase 0: load settings and dispatch one-shot CLI flags. Phase 2 starts the threads from
//! PLAN §4.1 (engine, input, vrs, overlay, detect) and runs the UI on the main thread.

use std::path::PathBuf;

use crate::{
    auto,
    cli::Cli,
    core::{paths, settings::Settings},
    input, overlay, ui, vrs,
};

pub fn settings_path(cli: &Cli) -> PathBuf {
    cli.settings_file
        .clone()
        .unwrap_or_else(paths::settings_path)
}

pub fn run(cli: &Cli) -> anyhow::Result<()> {
    let path = settings_path(cli);
    let (settings, recovered) = Settings::load_or_recover(&path);
    if let Some(err) = recovered {
        tracing::warn!("started with default settings: {err}");
    }

    if cli.print_settings {
        println!("# {}", path.display());
        println!("{}", settings.to_json());
        return Ok(());
    }

    // One-shot commands; each module handles its own flags.
    if vrs::handle_cli(cli)?
        || input::handle_cli(cli)?
        || overlay::handle_cli(cli)?
        || ui::handle_cli(cli)?
        || auto::handle_cli(cli)?
    {
        return Ok(());
    }

    tracing::info!(
        mock = cli.mock,
        "app wiring (engine, threads, UI) lands in Phase 2; nothing to run yet"
    );
    Ok(())
}
