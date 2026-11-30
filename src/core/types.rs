//! THE CONTRACT between modules (PLAN §4.1, §4.5).
//!
//! Owned by the Lead. Agents must not edit this file; ask the Lead for changes.
//! Everything that crosses a thread boundary or a module boundary is defined here.

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

use super::settings::{OverlaySettings, Settings};

// --------------------------------------------------------------------------- devices

/// Identity of a game controller / wheel that survives USB port changes (PLAN §3.6).
///
/// `vid`/`pid` are 4-digit upper-case hex strings (`"1FC9"`). The USB port or device instance
/// path is **never** part of the identity. Matching rules live in `input::signature`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct DeviceSignature {
    pub vid: String,
    pub pid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
}

impl DeviceSignature {
    pub fn new(vid: u16, pid: u16) -> Self {
        Self {
            vid: format!("{vid:04X}"),
            pid: format!("{pid:04X}"),
            name: None,
            serial: None,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn vid_u16(&self) -> Option<u16> {
        u16::from_str_radix(self.vid.trim(), 16).ok()
    }

    /// The built-in pseudo-device for PC keyboard keys. Its "button" is the Windows virtual-key
    /// code (see `input::keyboard`). Not a real USB id: 0000:4B42 ("KB").
    pub fn keyboard() -> Self {
        Self {
            vid: "0000".into(),
            pid: "4B42".into(),
            name: Some("Keyboard".into()),
            serial: None,
        }
    }

    pub fn is_keyboard(&self) -> bool {
        self.vid.trim().eq_ignore_ascii_case("0000") && self.pid.trim().eq_ignore_ascii_case("4B42")
    }

    pub fn pid_u16(&self) -> Option<u16> {
        u16::from_str_radix(self.pid.trim(), 16).ok()
    }
}

/// Where a device was found (PLAN §3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscoverySource {
    /// Currently connected HID game controller.
    Hid,
    /// Known to Windows via the joystick OEM registry key (may be unplugged).
    Registry,
    /// Seen by the WinMM joystick API.
    WinMm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub signature: DeviceSignature,
    pub connected: bool,
    pub sources: Vec<DiscoverySource>,
}

// --------------------------------------------------------------------------- selectors

/// The two button-driven pickers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectorKind {
    Profile,
    Calibration,
}

impl SelectorKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Profile => "Profile",
            Self::Calibration => "Calibration",
        }
    }
}

// --------------------------------------------------------------------------- calibration

/// Rotation angle limits in whole degrees, lock to lock (the Config Tool clamps to this range).
pub const ROTATION_DEG_MIN: u16 = 180;
pub const ROTATION_DEG_MAX: u16 = 2160;

/// What a calibration changes on the wheel base (decision D2, revised after spike A1,
/// `docs/sdk-findings.md`): the SDK cannot read or write the steering center as a number. The
/// center lives in named **calibration profiles stored on the wheel base** (created once per rim
/// with the Config Tool's wizard). So a calibration selects one of those and sets the angle.
///
/// `None` means "leave unchanged".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CalibrationValues {
    /// Name of the on-device calibration profile (carries the steering center).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_profile: Option<String>,
    /// Rotation angle, whole degrees lock to lock (per-profile option 3 on the device).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation_deg: Option<u16>,
}

/// A named calibration, stored by the app in `settings.calibrations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calibration {
    pub name: String,
    #[serde(flatten)]
    pub values: CalibrationValues,
}

// --------------------------------------------------------------------------- VRS worker

/// Profiles as currently reported by the wheel base.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProfileList {
    /// Index into `names` of the active profile.
    pub current: usize,
    pub names: Vec<String>,
}

impl ProfileList {
    pub fn current_name(&self) -> Option<&str> {
        self.names.get(self.current).map(String::as_str)
    }
}

/// Commands to the VRS worker thread (the only owner of the SDK).
#[derive(Debug)]
pub enum VrsCmd {
    /// Re-read the profile and calibration-profile lists (and connection state).
    Refresh,
    ApplyProfile(String),
    ApplyCalibration {
        name: String,
        values: CalibrationValues,
    },
    /// Read the active calibration profile and rotation angle currently set on the device.
    ReadCalibration(Sender<Result<CalibrationValues, String>>),
    Shutdown,
}

/// Replies from the VRS worker. Errors are plain messages so replies are `Clone`-free and simple.
#[derive(Debug)]
pub enum VrsReply {
    Connection {
        connected: bool,
    },
    Profiles(Result<ProfileList, String>),
    /// The calibration profiles stored on the wheel base (`current` = the active one).
    CalibrationProfiles(Result<ProfileList, String>),
    ProfileApplied {
        name: String,
        result: Result<(), String>,
    },
    CalibrationApplied {
        name: String,
        result: Result<(), String>,
    },
}

// --------------------------------------------------------------------------- input / detection

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// Rising edge only; `button` is 1-based. A button already held at connect never fires.
    ButtonDown { device: DeviceSignature, button: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectEvent {
    GameStarted {
        game_id: String,
    },
    GameStopped {
        game_id: String,
    },
    /// Also emitted once at startup for wheels that are already connected.
    WheelConnected(DeviceSignature),
    WheelDisconnected(DeviceSignature),
}

/// What auto rules (and selectors) ask the engine to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    ApplyProfile(String),
    ApplyCalibration(String),
}

// --------------------------------------------------------------------------- overlay

/// Result line shown briefly after an apply attempt.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OverlayStatus {
    #[default]
    None,
    Applied(String),
    Failed(String),
}

/// Everything the overlay needs to draw one frame (PLAN §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverlayModel {
    pub title: String,
    pub items: Vec<String>,
    /// Highlighted line. The countdown is drawn on this line.
    pub highlight: usize,
    /// Currently active entry, marked with `•`.
    pub active: Option<usize>,
    /// Whole seconds left (ceil), shown on the highlighted line. `None` once applied.
    pub countdown_s: Option<u32>,
    pub status: OverlayStatus,
}

#[derive(Debug, Clone)]
pub enum OverlayCmd {
    Show(OverlayModel),
    Hide,
    /// Position/size/opacity changed in settings.
    Reconfigure(OverlaySettings),
    Shutdown,
}

// --------------------------------------------------------------------------- engine plumbing

/// UI → engine requests.
#[derive(Debug)]
pub enum UiCommand {
    RefreshLists,
    ApplyProfileNow(String),
    ApplyCalibrationNow(String),
    /// Read the device's active calibration profile and angle so the UI can store them as a new
    /// calibration.
    CaptureCalibration(Sender<Result<CalibrationValues, String>>),
    /// Pause/resume button handling and auto rules (tray menu).
    SetPaused(bool),
}

/// Everything the engine thread consumes (one channel, many producers).
#[derive(Debug)]
pub enum EngineEvent {
    Input(InputEvent),
    Detect(DetectEvent),
    Vrs(VrsReply),
    Ui(UiCommand),
    /// New settings (UI edit or import). The engine rebuilds bindings and rules.
    SettingsChanged(Box<Settings>),
    /// Periodic 100 ms tick that drives selector deadlines and overlay countdown.
    Tick,
    Shutdown,
}

/// Read-mostly state the UI polls each frame (behind `Arc<RwLock<_>>`, see [`crate::app`]).
#[derive(Debug, Clone, Default)]
pub struct SharedState {
    pub vrs_connected: bool,
    pub profiles: Option<ProfileList>,
    /// Calibration profiles stored on the wheel base.
    pub calibration_profiles: Option<ProfileList>,
    pub devices: Vec<DiscoveredDevice>,
    /// Name of the calibration the app applied last.
    pub active_calibration: Option<String>,
    pub paused: bool,
    /// Last error/status line for the UI status bar.
    pub status: Option<String>,
}
