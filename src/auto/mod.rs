//! Auto profile (per game) and auto calibration (per wheel) (PLAN §3.4, §3.5). **Owner: Agent E.**

pub mod games;
pub mod rules;
pub mod wheels;

use crossbeam_channel::Sender;

use crate::core::types::EngineEvent;

/// Start the detection thread: every 2 s run game detection and wheel presence, send
/// `EngineEvent::Detect(..)`. Settings changes are picked up via the shared settings handle.
pub fn spawn_detect_thread(
    _events: Sender<EngineEvent>,
    _settings: std::sync::Arc<std::sync::RwLock<crate::core::settings::Settings>>,
) -> std::thread::JoinHandle<()> {
    todo!("Agent E")
}

/// Handles `--detect-demo`: print detection events until Ctrl+C.
pub fn handle_cli(cli: &crate::cli::Cli) -> anyhow::Result<bool> {
    if cli.detect_demo {
        println!("not implemented yet (Agent E: --detect-demo)");
        return Ok(true);
    }
    Ok(false)
}
