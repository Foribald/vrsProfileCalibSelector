//! Well-known file locations (PLAN §3.8).
//!
//! * settings + state: `%APPDATA%\VrsProfileCalibSelector\`
//! * logs + extracted SDK: `%LOCALAPPDATA%\VrsProfileCalibSelector\`

use std::path::{Path, PathBuf};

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

/// `path` for display, with the user's folders written as `%LOCALAPPDATA%`, `%APPDATA%` or
/// `%USERPROFILE%`, so the Windows user name does not show (e.g. in screenshots).
pub fn display(path: &Path) -> String {
    let b = base();
    // Most specific first: both AppData folders are inside the profile.
    let folders = [
        (b.data_local_dir(), "%LOCALAPPDATA%"),
        (b.config_dir(), "%APPDATA%"),
        (b.home_dir(), "%USERPROFILE%"),
    ];
    display_with(path, &folders)
}

fn display_with(path: &Path, folders: &[(&Path, &str)]) -> String {
    let text = path.display().to_string();
    for (folder, var) in folders {
        let prefix = folder.display().to_string();
        let prefix = prefix.trim_end_matches(['\\', '/']);
        // Windows paths are case-insensitive; only replace a whole folder name.
        if text.len() >= prefix.len()
            && text.is_char_boundary(prefix.len())
            && text[..prefix.len()].eq_ignore_ascii_case(prefix)
            && matches!(text[prefix.len()..].chars().next(), None | Some('\\' | '/'))
        {
            return format!("{var}{}", &text[prefix.len()..]);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders() -> Vec<(PathBuf, &'static str)> {
        vec![
            (
                PathBuf::from(r"C:\Users\someone\AppData\Local"),
                "%LOCALAPPDATA%",
            ),
            (
                PathBuf::from(r"C:\Users\someone\AppData\Roaming"),
                "%APPDATA%",
            ),
            (PathBuf::from(r"C:\Users\someone"), "%USERPROFILE%"),
        ]
    }

    fn show(p: &str) -> String {
        let f = folders();
        let refs: Vec<(&Path, &str)> = f.iter().map(|(p, v)| (p.as_path(), *v)).collect();
        display_with(Path::new(p), &refs)
    }

    #[test]
    fn user_folders_are_shown_as_variables() {
        assert_eq!(
            show(r"C:\Users\someone\AppData\Local\DirectForce\DirectForce Config tool.exe"),
            r"%LOCALAPPDATA%\DirectForce\DirectForce Config tool.exe"
        );
        assert_eq!(
            show(r"C:\Users\someone\AppData\Roaming\VrsProfileCalibSelector\settings.json"),
            r"%APPDATA%\VrsProfileCalibSelector\settings.json"
        );
        assert_eq!(
            show(r"c:\users\SOMEONE\Downloads\DirectForce.app.exe"),
            r"%USERPROFILE%\Downloads\DirectForce.app.exe"
        );
    }

    #[test]
    fn other_paths_are_unchanged() {
        assert_eq!(show(r"D:\VRS\tool.exe"), r"D:\VRS\tool.exe");
        // A sibling folder whose name merely starts the same is not the profile.
        assert_eq!(
            show(r"C:\Users\someone2\tool.exe"),
            r"C:\Users\someone2\tool.exe"
        );
    }
}
