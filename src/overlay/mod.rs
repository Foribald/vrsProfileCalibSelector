//! The on-screen selection list (PLAN §3.2). **Owner: Agent C.**

pub mod win32;

use crossbeam_channel::Sender;

use crate::{cli::Cli, core::types::OverlayCmd};

/// Start the overlay thread (own Win32 message loop). Returns the command channel.
pub fn spawn_overlay(
    _settings: crate::core::settings::OverlaySettings,
) -> (Sender<OverlayCmd>, std::thread::JoinHandle<()>) {
    todo!("Agent C (C2)")
}

/// Handles `--overlay-demo`: cycles a fake list for visual checks over a borderless game.
pub fn handle_cli(cli: &Cli) -> anyhow::Result<bool> {
    if cli.overlay_demo {
        println!("not implemented yet (Agent C: --overlay-demo)");
        return Ok(true);
    }
    Ok(false)
}
