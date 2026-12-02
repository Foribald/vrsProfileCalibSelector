//! Well-known file locations (PLAN §3.8).
//!
//! * settings + state: `%APPDATA%\VrsProfileCalibSelector\`
//! * logs + extracted SDK: `%LOCALAPPDATA%\VrsProfileCalibSelector\`

use std::path::PathBuf;

use directories::BaseDirs;

pub const APP_DIR_NAME: &str = "VrsProfileCalibSelector";

fn base() -> BaseDirs {
    BaseDirs::new().expect("no home directory available")
}

/// `%APPDATA%\VrsProfileCalibSelector`
pub fn config_dir() -> PathBuf {
    base().config_dir().join(APP_DIR_NAME)
}

/// `%LOCALAPPDATA%\VrsProfileCalibSelector`
pub fn local_data_dir() -> PathBuf {
    base().data_local_dir().join(APP_DIR_NAME)
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

/// Small runtime state (e.g. the last applied calibration), kept next to the settings.
pub fn state_path() -> PathBuf {
    config_dir().join("state.json")
}

/// The last profile and calibration changes, kept next to the settings.
pub fn history_path() -> PathBuf {
    config_dir().join("history.json")
}

pub fn logs_dir() -> PathBuf {
    local_data_dir().join("logs")
}

/// Where the VRS SDK files are extracted to.
pub fn sdk_dir() -> PathBuf {
    local_data_dir().join("sdk")
}

/// Default location of the DirectForce Config Tool that holds the SDK.
pub fn default_config_tool_exe() -> PathBuf {
    base()
        .data_local_dir()
        .join("DirectForce")
        .join("DirectForce Config tool.exe")
}
