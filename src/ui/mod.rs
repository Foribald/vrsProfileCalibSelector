//! Settings window (eframe/egui) and tray icon (PLAN §5 Agent D). **Owner: Agent D.**
//!
//! Tabs: General, Devices, Buttons, Profiles, Calibrations, Auto Profile, Auto Calibration,
//! Overlay. Export/Import buttons use `Settings::save` / `Settings::import`.

pub mod tray;

use std::sync::{Arc, RwLock};

use crossbeam_channel::Sender;

use crate::core::{
    settings::Settings,
    types::{EngineEvent, SharedState},
};

/// Everything the UI needs from the rest of the app.
pub struct UiContext {
    pub settings: Arc<RwLock<Settings>>,
    pub shared: Arc<RwLock<SharedState>>,
    pub events: Sender<EngineEvent>,
}

/// Handles `--ui-demo`: settings window with fake data, no hardware.
pub fn handle_cli(cli: &crate::cli::Cli) -> anyhow::Result<bool> {
    if cli.ui_demo {
        println!("not implemented yet (Agent D: --ui-demo)");
        return Ok(true);
    }
    Ok(false)
}

/// Run the settings window + tray on the **main thread** until the app exits.
pub fn run(_ctx: UiContext) -> anyhow::Result<()> {
    todo!("Agent D (D1, D3)")
}
