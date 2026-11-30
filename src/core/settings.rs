//! Settings schema, load/save, migration, validation, import/export (PLAN §3.8).
//!
//! * Every struct is `#[serde(default)]`, so older files with missing fields still load and
//!   unknown fields are ignored.
//! * `schema_version` is checked in [`Settings::parse`]; add a step to [`migrate`] when bumping
//!   [`CURRENT_SCHEMA_VERSION`].
//! * Saves are atomic (write `.tmp`, fsync, rename).

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::types::{Calibration, DeviceSignature, ROTATION_DEG_MAX, ROTATION_DEG_MIN};

pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// WinMM exposes at most 32 buttons per joystick.
pub const MAX_BUTTON: u8 = 32;

/// Highest virtual-key code of a keyboard binding.
pub const MAX_KEY: u8 = 254;

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("i/o error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("settings are not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(
        "settings file is from a newer version (schema {found}, this app supports {supported})"
    )]
    TooNew { found: u32, supported: u32 },
    #[error("settings are not a JSON object")]
    NotAnObject,
    #[error("invalid settings: {}", .0.join("; "))]
    Invalid(Vec<String>),
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> SettingsError + '_ {
    move |source| SettingsError::Io {
        path: path.to_path_buf(),
        source,
    }
}

// ------------------------------------------------------------------------------ schema

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    pub general: General,
    pub overlay: OverlaySettings,
    /// Devices the user chose to show in pickers (and their `visible` flag).
    pub devices: Vec<KnownDevice>,
    pub bindings: Vec<Binding>,
    /// Ordered subset of device profile **names** the profile button cycles through.
    pub profile_list: Vec<String>,
    /// Ordered subset of calibration **names** the calibration button cycles through.
    pub calibration_list: Vec<String>,
    pub auto_profile: AutoProfile,
    pub auto_calibration: AutoCalibration,
    pub calibrations: Vec<Calibration>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            general: General::default(),
            overlay: OverlaySettings::default(),
            devices: Vec::new(),
            bindings: Vec::new(),
            profile_list: Vec::new(),
            calibration_list: Vec::new(),
            auto_profile: AutoProfile::default(),
            auto_calibration: AutoCalibration::default(),
            calibrations: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub autostart: bool,
    /// Idle time after the last press before the highlighted entry is applied.
    pub selection_timeout_ms: u32,
    /// Announce the applied entry with text-to-speech.
    pub speak: bool,
    /// Override for the DirectForce Config Tool path (SDK source). `None` = default location.
    pub config_tool_exe: Option<String>,
    /// Re-apply the active calibration's angle after each profile change (PLAN §4.3).
    pub calibration_overrides_profile_angle: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            autostart: false,
            selection_timeout_ms: 5000,
            speak: false,
            config_tool_exe: None,
            calibration_overrides_profile_angle: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Center,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlaySettings {
    /// Monitor index (0 = primary).
    pub monitor: u32,
    pub anchor: Anchor,
    /// Pixel offset from the anchor corner.
    pub offset: [i32; 2],
    pub font_px: u32,
    /// 0.0 (invisible) ..= 1.0 (opaque).
    pub opacity: f32,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            monitor: 0,
            anchor: Anchor::TopLeft,
            offset: [40, 40],
            font_px: 28,
            opacity: 0.85,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct KnownDevice {
    #[serde(flatten)]
    pub signature: DeviceSignature,
    /// Shown in the binding and wheel pickers.
    pub visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingAction {
    Profile,
    Calibration,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub action: BindingAction,
    pub device: DeviceSignature,
    /// 1-based button number.
    pub button: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Game {
    pub id: String,
    pub name: String,
    /// Process image names, matched case-insensitively.
    pub exe_names: Vec<String>,
    /// Built-in definitions are re-added on load if the user deleted them from the file.
    pub builtin: bool,
}

pub fn builtin_games() -> Vec<Game> {
    vec![
        Game {
            id: "iracing".into(),
            name: "iRacing".into(),
            exe_names: vec!["iRacingSim64DX11.exe".into(), "iRacingSim64DX12.exe".into()],
            builtin: true,
        },
        Game {
            id: "lmu".into(),
            name: "Le Mans Ultimate".into(),
            exe_names: vec!["Le Mans Ultimate.exe".into()],
            builtin: true,
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoProfile {
    pub enabled: bool,
    pub games: Vec<Game>,
    pub rules: Vec<ProfileRule>,
}

impl Default for AutoProfile {
    fn default() -> Self {
        Self {
            enabled: false,
            games: builtin_games(),
            rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProfileRule {
    pub enabled: bool,
    pub game_id: String,
    pub profile: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AutoCalibration {
    pub enabled: bool,
    pub rules: Vec<CalibrationRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CalibrationRule {
    pub enabled: bool,
    pub wheel: DeviceSignature,
    pub calibration: String,
}

// ------------------------------------------------------------------------------ logic

/// Bring an older settings document up to [`CURRENT_SCHEMA_VERSION`].
///
/// A missing `schema_version` counts as version 0. Add one `if version < N` step per bump.
fn migrate(doc: &mut Value) -> Result<(), SettingsError> {
    let obj = doc.as_object_mut().ok_or(SettingsError::NotAnObject)?;
    let version = obj
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(SettingsError::TooNew {
            found: version,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    // v0 -> v1: the field itself was introduced; the layout is otherwise identical.
    // v1 -> v2: calibrations lost `center_offset` (the SDK cannot set a numeric center, see
    // docs/sdk-findings.md) and gained `calibration_profile`; `rotation_deg` became whole degrees.
    if version < 2
        && let Some(cals) = obj.get_mut("calibrations").and_then(Value::as_array_mut)
    {
        for cal in cals.iter_mut().filter_map(Value::as_object_mut) {
            cal.remove("center_offset");
            let deg = cal.get("rotation_deg").and_then(Value::as_f64).map(|d| {
                d.round()
                    .clamp(f64::from(ROTATION_DEG_MIN), f64::from(ROTATION_DEG_MAX))
                    as u64
            });
            match deg {
                Some(d) => cal.insert("rotation_deg".into(), d.into()),
                None => cal.remove("rotation_deg"),
            };
        }
    }
    obj.insert("schema_version".into(), CURRENT_SCHEMA_VERSION.into());
    Ok(())
}

impl Settings {
    /// Parse a settings document: migrate, deserialize, re-add missing built-in games.
    /// Does not run [`Settings::validate`].
    pub fn parse(json: &str) -> Result<Settings, SettingsError> {
        // Editors such as Notepad may prepend a UTF-8 byte order mark.
        let json = json.strip_prefix('\u{feff}').unwrap_or(json);
        let mut doc: Value = serde_json::from_str(json)?;
        migrate(&mut doc)?;
        let mut settings: Settings = serde_json::from_value(doc)?;
        settings.ensure_builtin_games();
        Ok(settings)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("settings are always serializable")
    }

    /// Re-add built-in game definitions that are missing, and refresh built-in exe names so new
    /// app versions can fix them. User-added games are untouched.
    pub fn ensure_builtin_games(&mut self) {
        for builtin in builtin_games() {
            match self
                .auto_profile
                .games
                .iter_mut()
                .find(|g| g.id == builtin.id)
            {
                Some(existing) if existing.builtin => *existing = builtin,
                Some(_) => {} // user took over this id; leave it alone
                None => self.auto_profile.games.push(builtin),
            }
        }
    }

    /// Hard errors that make a document unusable (used for imports).
    pub fn validate(&self) -> Result<(), SettingsError> {
        let mut problems = Vec::new();

        if !(500..=60_000).contains(&self.general.selection_timeout_ms) {
            problems.push(format!(
                "selection_timeout_ms must be 500..=60000 (got {})",
                self.general.selection_timeout_ms
            ));
        }
        if !(0.05..=1.0).contains(&self.overlay.opacity) {
            problems.push(format!(
                "overlay.opacity must be 0.05..=1.0 (got {})",
                self.overlay.opacity
            ));
        }
        if !(8..=200).contains(&self.overlay.font_px) {
            problems.push(format!(
                "overlay.font_px must be 8..=200 (got {})",
                self.overlay.font_px
            ));
        }
        for b in &self.bindings {
            let max = if b.device.is_keyboard() {
                MAX_KEY
            } else {
                MAX_BUTTON
            };
            if b.button == 0 || b.button > max {
                problems.push(format!(
                    "binding for {:?} has button {} (must be 1..={max})",
                    b.action, b.button
                ));
            }
            if b.device.vid_u16().is_none() || b.device.pid_u16().is_none() {
                problems.push(format!(
                    "binding for {:?} has an invalid device id {}:{}",
                    b.action, b.device.vid, b.device.pid
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for g in &self.auto_profile.games {
            if g.id.trim().is_empty() {
                problems.push("a game has an empty id".into());
            } else if !seen.insert(g.id.as_str()) {
                problems.push(format!("duplicate game id '{}'", g.id));
            }
        }
        for r in &self.auto_profile.rules {
            if !self.auto_profile.games.iter().any(|g| g.id == r.game_id) {
                problems.push(format!(
                    "auto-profile rule refers to unknown game '{}'",
                    r.game_id
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for c in &self.calibrations {
            if c.name.trim().is_empty() {
                problems.push("a calibration has an empty name".into());
            } else if !seen.insert(c.name.as_str()) {
                problems.push(format!("duplicate calibration name '{}'", c.name));
            }
            if let Some(deg) = c.values.rotation_deg
                && !(ROTATION_DEG_MIN..=ROTATION_DEG_MAX).contains(&deg)
            {
                problems.push(format!(
                    "calibration '{}': rotation_deg must be {ROTATION_DEG_MIN}..={ROTATION_DEG_MAX} (got {deg})",
                    c.name
                ));
            }
            if c.values
                .calibration_profile
                .as_deref()
                .is_some_and(|p| p.trim().is_empty())
            {
                problems.push(format!(
                    "calibration '{}' has an empty calibration_profile",
                    c.name
                ));
            }
        }

        if problems.is_empty() {
            Ok(())
        } else {
            Err(SettingsError::Invalid(problems))
        }
    }

    /// Load from `path`. A missing file yields defaults. A corrupt file is an error
    /// (use [`Settings::load_or_recover`] at startup).
    pub fn load(path: &Path) -> Result<Settings, SettingsError> {
        match fs::read_to_string(path) {
            Ok(text) => Settings::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(io_err(path)(e)),
        }
    }

    /// Startup loader: if the file is unreadable or corrupt, move it aside as
    /// `<name>.bad` (keeping the user's data) and start from defaults.
    pub fn load_or_recover(path: &Path) -> (Settings, Option<SettingsError>) {
        match Settings::load(path) {
            Ok(s) => (s, None),
            Err(err) => {
                let bad = path.with_extension("json.bad");
                let _ = fs::rename(path, &bad);
                tracing::warn!("settings unusable ({err}); moved to {}", bad.display());
                (Settings::default(), Some(err))
            }
        }
    }

    /// Atomic save: write a sibling `.tmp`, fsync, then rename over the target.
    /// Also used for **export** (any destination path).
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(io_err(dir))?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = fs::File::create(&tmp).map_err(io_err(&tmp))?;
            f.write_all(self.to_json().as_bytes())
                .map_err(io_err(&tmp))?;
            f.sync_all().map_err(io_err(&tmp))?;
        }
        fs::rename(&tmp, path).map_err(io_err(path))
    }

    /// **Import**: strict. Missing file, invalid JSON, a newer schema or failed validation are
    /// all errors, and the caller's current settings stay untouched.
    pub fn import(path: &Path) -> Result<Settings, SettingsError> {
        let text = fs::read_to_string(path).map_err(io_err(path))?;
        let settings = Settings::parse(&text)?;
        settings.validate()?;
        Ok(settings)
    }
}

// ------------------------------------------------------------------------------ runtime state

/// Small state that is not user configuration (`state.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RuntimeState {
    /// The calibration the app applied last, so the overlay can mark it with `•`.
    pub active_calibration: Option<String>,
}

impl RuntimeState {
    pub fn load(path: &Path) -> RuntimeState {
        fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(io_err(dir))?;
        }
        let json = serde_json::to_string_pretty(self).expect("state is always serializable");
        fs::write(path, json).map_err(io_err(path))
    }
}

// ------------------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    /// The example document from docs/PLAN.md §3.8.
    const PLAN_EXAMPLE: &str = r#"{
      "schema_version": 2,
      "general": { "autostart": true, "selection_timeout_ms": 5000, "speak": false,
                   "config_tool_exe": null, "calibration_overrides_profile_angle": true },
      "overlay": { "monitor": 0, "anchor": "top_left", "offset": [40, 40],
                   "font_px": 28, "opacity": 0.85 },
      "devices": [ { "vid": "1FC9", "pid": "8253", "name": "Ascher F28-SC", "serial": null, "visible": true } ],
      "bindings": [ { "action": "profile",     "device": { "vid": "1FC9", "pid": "8253" }, "button": 7 },
                    { "action": "calibration", "device": { "vid": "1FC9", "pid": "8253" }, "button": 8 } ],
      "profile_list":     [ "iRacing GT3", "iRacing Formula", "LMU Hypercar" ],
      "calibration_list": [ "F28 rim", "Formula rim" ],
      "auto_profile": { "enabled": true,
                        "games": [ { "id": "iracing", "name": "iRacing",
                                     "exe_names": ["iRacingSim64DX11.exe", "iRacingSim64DX12.exe"], "builtin": true },
                                   { "id": "lmu", "name": "Le Mans Ultimate",
                                     "exe_names": ["Le Mans Ultimate.exe"], "builtin": true } ],
                        "rules": [ { "enabled": true, "game_id": "iracing", "profile": "iRacing GT3" } ] },
      "auto_calibration": { "enabled": true,
                            "rules": [ { "enabled": true, "wheel": { "vid": "1FC9", "pid": "8253" }, "calibration": "F28 rim" } ] },
      "calibrations": [ { "name": "F28 rim",     "calibration_profile": "F28 rim",     "rotation_deg": 540 },
                        { "name": "Formula rim", "calibration_profile": "Formula rim", "rotation_deg": 360 } ]
    }"#;

    fn sample() -> Settings {
        let mut s = Settings::default();
        s.general.autostart = true;
        s.general.selection_timeout_ms = 3000;
        s.profile_list = vec!["A".into(), "B".into()];
        s.calibrations.push(Calibration {
            name: "Rim".into(),
            values: super::super::types::CalibrationValues {
                calibration_profile: Some("Rim A".into()),
                rotation_deg: Some(540),
            },
        });
        s.bindings.push(Binding {
            action: BindingAction::Profile,
            device: DeviceSignature::new(0x1FC9, 0x8253).with_name("Wheel"),
            button: 7,
        });
        s
    }

    #[test]
    fn default_round_trips() {
        let s = Settings::default();
        assert_eq!(Settings::parse(&s.to_json()).unwrap(), s);
    }

    #[test]
    fn populated_round_trips() {
        let s = sample();
        assert_eq!(Settings::parse(&s.to_json()).unwrap(), s);
    }

    #[test]
    fn plan_example_parses_and_validates() {
        let s = Settings::parse(PLAN_EXAMPLE).unwrap();
        s.validate().unwrap();
        assert_eq!(s.bindings.len(), 2);
        assert_eq!(s.bindings[0].device.vid_u16(), Some(0x1FC9));
        assert_eq!(
            s.calibrations[1].values.calibration_profile.as_deref(),
            Some("Formula rim")
        );
        assert_eq!(s.calibrations[1].values.rotation_deg, Some(360));
        assert!(s.auto_calibration.enabled);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let s = Settings::parse(
            r#"{"schema_version":1,"future_thing":{"a":1},"general":{"nope":true}}"#,
        )
        .unwrap();
        assert_eq!(s.general, General::default());
    }

    #[test]
    fn missing_schema_version_is_migrated() {
        let s = Settings::parse(r#"{"profile_list":["X"]}"#).unwrap();
        assert_eq!(s.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(s.profile_list, vec!["X".to_string()]);
    }

    #[test]
    fn v1_calibrations_are_migrated_to_v2() {
        let v1 = r#"{ "schema_version": 1, "calibrations": [
            { "name": "A", "center_offset": 1234.5, "rotation_deg": 540.0 },
            { "name": "B", "center_offset": 0.0,    "rotation_deg": 99999.4 },
            { "name": "C", "center_offset": 7.0 } ] }"#;
        let s = Settings::parse(v1).unwrap();
        assert_eq!(s.schema_version, CURRENT_SCHEMA_VERSION);
        let deg: Vec<_> = s
            .calibrations
            .iter()
            .map(|c| c.values.rotation_deg)
            .collect();
        assert_eq!(deg, vec![Some(540), Some(ROTATION_DEG_MAX), None]);
        assert!(
            s.calibrations
                .iter()
                .all(|c| c.values.calibration_profile.is_none())
        );
        s.validate().unwrap();
        // The migrated document is stable.
        assert_eq!(Settings::parse(&s.to_json()).unwrap(), s);
    }

    #[test]
    fn utf8_bom_is_accepted() {
        let s = Settings::parse("\u{feff}{\"profile_list\":[\"X\"]}").unwrap();
        assert_eq!(s.profile_list, vec!["X".to_string()]);
    }

    #[test]
    fn validate_checks_calibration_values() {
        let mut s = sample();
        s.calibrations[0].values.rotation_deg = Some(50);
        s.calibrations[0].values.calibration_profile = Some("  ".into());
        let SettingsError::Invalid(p) = s.validate().unwrap_err() else {
            panic!("expected Invalid")
        };
        assert_eq!(p.len(), 2, "{p:?}");
    }

    #[test]
    fn newer_schema_is_rejected() {
        let err = Settings::parse(r#"{"schema_version":999}"#).unwrap_err();
        assert!(matches!(err, SettingsError::TooNew { found: 999, .. }));
    }

    #[test]
    fn non_object_is_rejected() {
        assert!(matches!(
            Settings::parse("[1,2]").unwrap_err(),
            SettingsError::NotAnObject
        ));
        assert!(matches!(
            Settings::parse("nope").unwrap_err(),
            SettingsError::Json(_)
        ));
    }

    #[test]
    fn builtin_games_are_restored_but_custom_ones_kept() {
        let mut s = Settings::default();
        s.auto_profile.games.retain(|g| g.id != "lmu");
        s.auto_profile.games.push(Game {
            id: "ac".into(),
            name: "AC".into(),
            exe_names: vec!["acs.exe".into()],
            builtin: false,
        });
        let s = Settings::parse(&s.to_json()).unwrap();
        let ids: Vec<_> = s.auto_profile.games.iter().map(|g| g.id.as_str()).collect();
        assert!(ids.contains(&"lmu") && ids.contains(&"iracing") && ids.contains(&"ac"));
    }

    #[test]
    fn builtin_exe_names_are_refreshed() {
        let mut s = Settings::default();
        s.auto_profile.games[0].exe_names = vec!["old.exe".into()];
        s.ensure_builtin_games();
        assert!(
            s.auto_profile.games[0]
                .exe_names
                .contains(&"iRacingSim64DX11.exe".to_string())
        );
    }

    #[test]
    fn validate_rejects_bad_values() {
        let mut s = sample();
        s.general.selection_timeout_ms = 10;
        s.bindings[0].button = 0;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "nope".into(),
            profile: "P".into(),
        });
        s.calibrations.push(s.calibrations[0].clone());
        let SettingsError::Invalid(p) = s.validate().unwrap_err() else {
            panic!("expected Invalid")
        };
        assert_eq!(p.len(), 4, "{p:?}");
    }

    #[test]
    fn save_is_atomic_and_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("settings.json");
        let mut s = sample();
        s.save(&path).unwrap();
        s.general.selection_timeout_ms = 7000;
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["settings.json"], "no .tmp left behind");
    }

    #[test]
    fn load_missing_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            Settings::load(&dir.path().join("none.json")).unwrap(),
            Settings::default()
        );
    }

    #[test]
    fn corrupt_file_is_moved_aside_on_recover() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, "{ not json").unwrap();
        let (s, err) = Settings::load_or_recover(&path);
        assert_eq!(s, Settings::default());
        assert!(err.is_some());
        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("settings.json.bad")).unwrap(),
            "{ not json"
        );
    }

    #[test]
    fn export_import_round_trip_and_strict_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("export.json");
        let s = sample();
        s.save(&path).unwrap();
        assert_eq!(Settings::import(&path).unwrap(), s);

        let mut bad = s.clone();
        bad.bindings[0].button = 99;
        bad.save(&path).unwrap();
        assert!(matches!(
            Settings::import(&path).unwrap_err(),
            SettingsError::Invalid(_)
        ));
        assert!(matches!(
            Settings::import(&dir.path().join("missing.json")).unwrap_err(),
            SettingsError::Io { .. }
        ));
    }

    #[test]
    fn runtime_state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert_eq!(RuntimeState::load(&path), RuntimeState::default());
        let st = RuntimeState {
            active_calibration: Some("Rim".into()),
        };
        st.save(&path).unwrap();
        assert_eq!(RuntimeState::load(&path), st);
    }

    #[test]
    fn keyboard_bindings_allow_key_codes_up_to_254() {
        let mut s = sample();
        s.bindings.push(Binding {
            action: BindingAction::Calibration,
            device: DeviceSignature::keyboard(),
            button: 0x78, // F9
        });
        s.validate().unwrap();
        assert_eq!(Settings::parse(&s.to_json()).unwrap(), s);

        // The same number on a real controller is out of range.
        s.bindings[1].device = DeviceSignature::new(0x1FC9, 0x8253);
        assert!(s.validate().is_err());
        s.bindings[1].device = DeviceSignature::keyboard();
        s.bindings[1].button = 255;
        assert!(s.validate().is_err());
    }

    #[test]
    fn keyboard_signature_is_recognised_case_insensitively() {
        assert!(DeviceSignature::keyboard().is_keyboard());
        let mut k = DeviceSignature::keyboard();
        k.pid = "4b42".into();
        assert!(k.is_keyboard());
        assert!(!DeviceSignature::new(0x1FC9, 0x8253).is_keyboard());
    }
}
