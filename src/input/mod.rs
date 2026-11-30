//! Controller input and device discovery (PLAN §3.6, §3.7). **Owner: Agent B.**

pub mod discovery;
pub mod signature;
pub mod winmm;

use std::time::Duration;

use crossbeam_channel::Sender;

use crate::{
    cli::Cli,
    core::types::{DeviceSignature, DiscoveredDevice, EngineEvent},
};

/// Start the input thread: polls every WinMM joystick every 20 ms and sends
/// `EngineEvent::Input(InputEvent::ButtonDown { .. })` for rising edges only.
/// A button already held when a device appears (startup, reconnect) must not fire.
pub fn spawn_input_thread(_events: Sender<EngineEvent>) -> std::thread::JoinHandle<()> {
    todo!("Agent B (B1)")
}

/// Block until some button is pressed on any connected controller, or `timeout` passes.
/// Used by the UI's "Press to bind" and "Press to identify" (B4).
pub fn capture_next_button(_timeout: Duration) -> Option<(DeviceSignature, u8)> {
    todo!("Agent B (B4)")
}

/// All devices from every discovery source, merged and de-duplicated (B2).
pub fn discover_devices() -> Vec<DiscoveredDevice> {
    todo!("Agent B (B2)")
}

/// Signatures of controllers that are connected right now (B5). Used by auto-calibration.
pub fn connected_signatures() -> Vec<DeviceSignature> {
    todo!("Agent B (B5)")
}

/// Handles `--list-controllers` (devices plus live button numbers).
pub fn handle_cli(cli: &Cli) -> anyhow::Result<bool> {
    if cli.list_controllers {
        println!("not implemented yet (Agent B: --list-controllers)");
        return Ok(true);
    }
    Ok(false)
}
