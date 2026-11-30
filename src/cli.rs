//! Command line. **Owner: Lead.** Flags are declared here up front; each agent implements the
//! handler for its own flags in its module (`vrs::handle_cli`, `input::handle_cli`, ...), so no
//! two agents edit this file.

use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "VrsProfileCalibSelector", version, about)]
pub struct Cli {
    /// Use the fake wheel base and fake devices (no hardware needed).
    #[arg(long)]
    pub mock: bool,

    /// Show a console (attach to the parent shell or open one) and log to stderr.
    #[arg(long)]
    pub console: bool,

    /// Start in the tray without showing the settings window (used by "Start with Windows").
    #[arg(long)]
    pub minimized: bool,

    /// Use this settings file instead of %APPDATA%\VrsProfileCalibSelector\settings.json.
    #[arg(long, value_name = "PATH")]
    pub settings_file: Option<PathBuf>,

    /// Print the effective settings (and where they were loaded from), then exit.
    #[arg(long)]
    pub print_settings: bool,

    // ---- Agent A (vrs) ----
    /// List wheel base profiles (* = active).
    #[arg(long)]
    pub list: bool,

    /// Switch the wheel base to this profile name, then exit.
    #[arg(long, value_name = "PROFILE")]
    pub select: Option<String>,

    /// Print the wheel base's active calibration profile and rotation angle.
    #[arg(long)]
    pub read_calibration: bool,

    /// Select a calibration profile (use `-` to leave it) and set the rotation angle in whole
    /// degrees (use `-` to leave it) on the wheel base.
    #[arg(long, num_args = 2, value_names = ["CALIBRATION_PROFILE", "ANGLE"])]
    pub apply_calibration: Option<Vec<String>>,

    // ---- Agent B (input) ----
    /// List controllers and show live button numbers.
    #[arg(long)]
    pub list_controllers: bool,

    // ---- Agent D (ui) ----
    /// Open the settings window with fake data (mock wheel base and devices), no hardware needed.
    #[arg(long)]
    pub ui_demo: bool,

    // ---- Agent E (auto) ----
    /// Print game start/stop and wheel connect/disconnect events as they are detected.
    #[arg(long)]
    pub detect_demo: bool,

    // ---- Agent C (overlay) ----
    /// Cycle a fake list in the overlay for visual checks.
    #[arg(long)]
    pub overlay_demo: bool,
}

impl Cli {
    /// Any flag that prints to the terminal and exits.
    pub fn is_one_shot(&self) -> bool {
        self.print_settings
            || self.list
            || self.select.is_some()
            || self.read_calibration
            || self.apply_calibration.is_some()
            || self.list_controllers
            || self.overlay_demo
            || self.detect_demo
    }
}
