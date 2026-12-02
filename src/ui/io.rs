//! Export / import of the settings file and other file dialogs (D2).
//!
//! The native dialogs block, so each one runs on a worker thread and answers over a channel.
//! The file reading and writing are plain functions ([`export_to`], [`import_from`]) so they can
//! be tested without a window. On any failure the current settings are left untouched.

use eframe::egui;
use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, TryRecvError};

use super::{
    SettingsApp,
    capture::spawn_task,
    logic::{SettingsDiff, diff_settings},
};
use crate::core::{
    history::{self, HistoryEntry},
    settings::Settings,
};

/// A validated import waiting for the user's confirmation.
#[derive(Debug, Clone)]
pub struct PendingImport {
    pub path: PathBuf,
    pub settings: Settings,
    pub diff: SettingsDiff,
}

pub enum IoEvent {
    Exported(PathBuf),
    Imported(Box<PendingImport>),
    Failed(String),
    ConfigToolPicked(PathBuf),
}

type DialogResult<T> = Option<Result<T, String>>;

enum Job {
    Export(Receiver<DialogResult<PathBuf>>),
    Import(Receiver<DialogResult<Box<PendingImport>>>),
    ConfigTool(Receiver<Option<PathBuf>>),
}

#[derive(Default)]
pub struct IoState {
    jobs: Vec<Job>,
    pub pending: Option<PendingImport>,
}

pub const EXPORT_FILE_NAME: &str = "VrsProfileCalibSelector-settings.json";
pub const HISTORY_FILE_NAME: &str = "VrsProfileCalibSelector-history.json";

/// Write `settings` to `path` (atomic). Used for **export**.
pub fn export_to(settings: &Settings, path: &Path) -> Result<(), String> {
    settings.save(path).map_err(|e| e.to_string())
}

/// Read, migrate and validate `path`, and describe what it would change compared with
/// `current`. Used for **import**.
pub fn import_from(path: &Path, current: &Settings) -> Result<PendingImport, String> {
    // Strict: migrate, then validate. A UTF-8 byte order mark (Notepad) is accepted.
    let settings = Settings::import(path).map_err(|e| e.to_string())?;
    let diff = diff_settings(current, &settings);
    Ok(PendingImport {
        path: path.to_path_buf(),
        settings,
        diff,
    })
}

impl IoState {
    /// A dialog is open or a file is being read.
    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn start_export(&mut self, ctx: &egui::Context, settings: Settings) {
        let rx = spawn_task(ctx.clone(), move || {
            let path = rfd::FileDialog::new()
                .set_title("Export settings")
                .set_file_name(EXPORT_FILE_NAME)
                .add_filter("JSON", &["json"])
                .save_file()?;
            Some(
                export_to(&settings, &path)
                    .map(|()| path)
                    .map_err(|e| format!("Export failed: {e}")),
            )
        });
        self.jobs.push(Job::Export(rx));
    }

    /// "Export JSON" on the History page: the changes as shown (newest first).
    pub fn start_history_export(&mut self, ctx: &egui::Context, changes: Vec<HistoryEntry>) {
        let rx = spawn_task(ctx.clone(), move || {
            let path = rfd::FileDialog::new()
                .set_title("Export change history")
                .set_file_name(HISTORY_FILE_NAME)
                .add_filter("JSON", &["json"])
                .save_file()?;
            Some(
                history::save_to(&changes, &path)
                    .map(|()| path)
                    .map_err(|e| format!("Export failed: {e}")),
            )
        });
        self.jobs.push(Job::Export(rx));
    }

    pub fn start_import(&mut self, ctx: &egui::Context, current: Settings) {
        let rx = spawn_task(ctx.clone(), move || {
            let path = rfd::FileDialog::new()
                .set_title("Import settings")
                .add_filter("JSON", &["json"])
                .pick_file()?;
            Some(
                import_from(&path, &current)
                    .map(Box::new)
                    .map_err(|e| format!("Import failed, settings unchanged: {e}")),
            )
        });
        self.jobs.push(Job::Import(rx));
    }

    pub fn start_config_tool_pick(&mut self, ctx: &egui::Context) {
        let rx = spawn_task(ctx.clone(), || {
            rfd::FileDialog::new()
                .set_title("Select the DirectForce Config Tool")
                .add_filter("Program", &["exe"])
                .pick_file()
        });
        self.jobs.push(Job::ConfigTool(rx));
    }

    /// Collect finished dialogs. A worker that died counts as a failure.
    pub fn poll(&mut self) -> Vec<IoEvent> {
        let mut events = Vec::new();
        self.jobs.retain(|job| match job {
            Job::Export(rx) => match rx.try_recv() {
                Ok(Some(Ok(path))) => {
                    events.push(IoEvent::Exported(path));
                    false
                }
                Ok(Some(Err(msg))) => {
                    events.push(IoEvent::Failed(msg));
                    false
                }
                Ok(None) => false,
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => {
                    events.push(IoEvent::Failed("Export dialog failed".into()));
                    false
                }
            },
            Job::Import(rx) => match rx.try_recv() {
                Ok(Some(Ok(p))) => {
                    events.push(IoEvent::Imported(p));
                    false
                }
                Ok(Some(Err(msg))) => {
                    events.push(IoEvent::Failed(msg));
                    false
                }
                Ok(None) => false,
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => {
                    events.push(IoEvent::Failed("Import dialog failed".into()));
                    false
                }
            },
            Job::ConfigTool(rx) => match rx.try_recv() {
                Ok(Some(path)) => {
                    events.push(IoEvent::ConfigToolPicked(path));
                    false
                }
                Ok(None) => false,
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => false,
            },
        });
        events
    }
}

impl SettingsApp {
    /// Confirmation window for a pending import: summary diff, then Replace or Cancel.
    pub(super) fn import_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.io.pending.clone() else {
            return;
        };
        let mut replace = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("import_confirm")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Import settings?");
            ui.label(format!("File: {}", pending.path.display()));
            ui.add_space(6.0);
            if pending.diff.is_empty() {
                ui.label("The file is identical to the current settings.");
            } else {
                ui.label("Importing replaces ALL current settings. Changes:");
                for line in pending.diff.lines() {
                    ui.label(format!("  {line}"));
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Replace settings").clicked() {
                    replace = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if replace {
            self.io.pending = None;
            let path = pending.path.display().to_string();
            self.replace_settings(pending.settings);
            self.info(format!("Imported settings from {path}"));
        } else if cancel || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.io.pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        settings::{Binding, BindingAction},
        types::{Calibration, DeviceSignature},
    };

    fn sample() -> Settings {
        let mut s = Settings::default();
        s.general.speak = true;
        s.profile_list = vec!["A".into(), "B".into()];
        s.calibrations.push(Calibration {
            name: "Rim".into(),
            calibration_profile: "Rim".into(),
        });
        s.bindings.push(Binding {
            action: BindingAction::Profile,
            device: DeviceSignature::new(0x1FC9, 0x8253).with_name("F28"),
            button: 7,
        });
        s
    }

    #[test]
    fn export_import_round_trips_and_reports_diff() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.json");
        let original = sample();
        export_to(&original, &path).unwrap();

        let imported = import_from(&path, &Settings::default()).unwrap();
        assert_eq!(imported.settings, original);
        assert!(!imported.diff.is_empty());
        assert_eq!(imported.diff.section("Buttons").unwrap().added, 1);
        assert_eq!(imported.diff.section("Calibrations").unwrap().added, 1);
        assert_eq!(imported.diff.section("Profile list").unwrap().new, 2);

        // importing what is already current shows no changes
        assert!(import_from(&path, &original).unwrap().diff.is_empty());
    }

    #[test]
    fn failed_import_reports_an_error_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let current = sample();

        let missing = import_from(&dir.path().join("nope.json"), &current).unwrap_err();
        assert!(missing.contains("nope.json"), "{missing}");

        let garbage = dir.path().join("garbage.json");
        std::fs::write(&garbage, "{ not json").unwrap();
        assert!(
            import_from(&garbage, &current)
                .unwrap_err()
                .contains("JSON")
        );

        let mut bad = sample();
        bad.bindings[0].button = 99;
        let invalid = dir.path().join("invalid.json");
        bad.save(&invalid).unwrap();
        let err = import_from(&invalid, &current).unwrap_err();
        assert!(err.contains("button 99"), "{err}");

        // a BOM is tolerated, nothing else about the file is relaxed
        let bom = dir.path().join("bom.json");
        std::fs::write(&bom, format!("\u{feff}{}", sample().to_json())).unwrap();
        assert_eq!(
            import_from(&bom, &Settings::default()).unwrap().settings,
            sample()
        );

        let newer = dir.path().join("newer.json");
        std::fs::write(&newer, r#"{"schema_version": 99}"#).unwrap();
        assert!(import_from(&newer, &current).unwrap_err().contains("newer"));
    }

    #[test]
    fn export_failure_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        // a directory where the file should be
        let blocked = dir.path().join("blocked.json");
        std::fs::create_dir(&blocked).unwrap();
        assert!(export_to(&sample(), &blocked).is_err());
    }
}
