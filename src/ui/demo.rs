//! `--ui-demo`: the full settings UI with fake data, a throw-away settings file and a fake
//! engine that logs what the UI sends. Never touches the user's real settings or hardware.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use crossbeam_channel::{Receiver, unbounded};

use super::{UiContext, capture::FakeCapture};
use crate::{
    core::{
        settings::{Binding, BindingAction, CalibrationRule, KnownDevice, ProfileRule, Settings},
        types::{
            Calibration, CalibrationValues, DeviceSignature, DiscoveredDevice, DiscoverySource,
            EngineEvent, ProfileList, SharedState, UiCommand,
        },
    },
    platform::single_instance,
    vrs::mock::{MOCK_CALIBRATION_PROFILES, MOCK_PROFILES},
};

const DEMO_MUTEX: &str = r"Local\VrsProfileCalibSelector.UiDemo";
const DEMO_EVENT: &str = r"Local\VrsProfileCalibSelector.UiDemo.Show";

fn dev(vid: u16, pid: u16, name: &str, serial: Option<&str>) -> DeviceSignature {
    let mut s = DeviceSignature::new(vid, pid).with_name(name);
    s.serial = serial.map(str::to_string);
    s
}

/// The fake controllers: a VRS base, two identical wheels (told apart by serial), an unplugged
/// rim known only from the registry, and two identical serial-less joysticks (ambiguous).
pub fn demo_devices() -> Vec<DiscoveredDevice> {
    use DiscoverySource::{Hid, Registry, WinMm};
    let d = |signature, connected, sources: &[DiscoverySource]| DiscoveredDevice {
        signature,
        connected,
        sources: sources.to_vec(),
    };
    vec![
        d(
            dev(0x0483, 0xA355, "VRS DirectForce Pro", None),
            true,
            &[Hid, WinMm, Registry],
        ),
        d(
            dev(0x1FC9, 0x8253, "Ascher F28-SC", Some("A0001")),
            true,
            &[Hid, WinMm, Registry],
        ),
        d(
            dev(0x1FC9, 0x8253, "Ascher F28-SC", Some("A0002")),
            true,
            &[Hid, WinMm],
        ),
        d(
            dev(0x0EB7, 0x0E03, "Formula V2 Rim", None),
            false,
            &[Registry],
        ),
        d(
            dev(0x046D, 0xC215, "USB Joystick", None),
            true,
            &[Hid, WinMm],
        ),
        d(dev(0x046D, 0xC215, "USB Joystick", None), true, &[Hid]),
    ]
}

pub fn demo_shared() -> SharedState {
    SharedState {
        vrs_connected: true,
        profiles: Some(ProfileList {
            current: 0,
            names: MOCK_PROFILES.iter().map(|(n, _)| n.to_string()).collect(),
        }),
        calibration_profiles: Some(ProfileList {
            current: 0,
            names: MOCK_CALIBRATION_PROFILES
                .iter()
                .map(|n| n.to_string())
                .collect(),
        }),
        devices: demo_devices(),
        active_calibration: Some("F28 rim".into()),
        paused: false,
        status: Some("Demo data".into()),
    }
}

pub fn demo_settings() -> Settings {
    let f28a = dev(0x1FC9, 0x8253, "Ascher F28-SC", Some("A0001"));
    let f28b = dev(0x1FC9, 0x8253, "Ascher F28-SC", Some("A0002"));
    let formula = dev(0x0EB7, 0x0E03, "Formula V2 Rim", None);
    let cal = |name: &str, profile: &str, rotation_deg: u16| Calibration {
        name: name.into(),
        values: CalibrationValues {
            calibration_profile: Some(profile.into()),
            rotation_deg: Some(rotation_deg),
        },
    };

    let mut s = Settings::default();
    s.general.autostart = false;
    s.devices = vec![
        KnownDevice {
            signature: f28a.clone(),
            visible: true,
        },
        KnownDevice {
            signature: f28b.clone(),
            visible: true,
        },
        KnownDevice {
            signature: formula.clone(),
            visible: true,
        },
        KnownDevice {
            signature: dev(0x046D, 0xC215, "USB Joystick", None),
            visible: false,
        },
    ];
    s.bindings = vec![
        Binding {
            action: BindingAction::Profile,
            device: f28a.clone(),
            button: 7,
        },
        Binding {
            action: BindingAction::Calibration,
            device: f28a.clone(),
            button: 8,
        },
        Binding {
            action: BindingAction::Profile,
            device: formula.clone(),
            button: 3,
        },
    ];
    // "Old Drift Setup" no longer exists on the device: shows the warning.
    s.profile_list = vec![
        "iRacing GT3".into(),
        "LMU Hypercar".into(),
        "Old Drift Setup".into(),
        "iRacing Formula".into(),
    ];
    s.calibrations = vec![
        cal("F28 rim", "F28 rim", 540),
        cal("Formula rim", "Formula rim", 360),
        cal("GT rim", "GT rim", 900),
    ];
    s.calibration_list = vec!["F28 rim".into(), "Formula rim".into()];
    s.auto_profile.enabled = true;
    s.auto_profile.games.push(crate::core::settings::Game {
        id: "custom-assetto-corsa".into(),
        name: "Assetto Corsa".into(),
        exe_names: vec!["acs.exe".into(), "AssettoCorsa.exe".into()],
        builtin: false,
    });
    s.auto_profile.rules = vec![
        ProfileRule {
            enabled: true,
            game_id: "iracing".into(),
            profile: "iRacing GT3".into(),
        },
        ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "LMU Hypercar".into(),
        },
        ProfileRule {
            enabled: false,
            game_id: "custom-assetto-corsa".into(),
            profile: "Rally".into(),
        },
    ];
    s.auto_calibration.enabled = true;
    s.auto_calibration.rules = vec![
        CalibrationRule {
            enabled: true,
            wheel: f28a,
            calibration: "F28 rim".into(),
        },
        CalibrationRule {
            enabled: true,
            wheel: formula,
            calibration: "Formula rim".into(),
        },
    ];
    s
}

/// The fake engine: log every event, answer calibration reads, mirror pause and applies into
/// the shared state like the real engine would.
fn fake_engine(rx: Receiver<EngineEvent>, shared: Arc<RwLock<SharedState>>, log_path: PathBuf) {
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();
    let mut canned = 0usize;
    for event in rx {
        let line = match &event {
            EngineEvent::SettingsChanged(s) => format!(
                "SettingsChanged: {} bindings, {} profiles, {} calibrations, {} auto-profile rules, {} auto-calibration rules, timeout {} ms",
                s.bindings.len(),
                s.profile_list.len(),
                s.calibrations.len(),
                s.auto_profile.rules.len(),
                s.auto_calibration.rules.len(),
                s.general.selection_timeout_ms
            ),
            other => format!("{other:?}"),
        };
        tracing::info!("demo engine: {line}");
        if let Some(f) = log.as_mut() {
            let _ = writeln!(f, "{line}");
        }
        if let EngineEvent::Ui(cmd) = event {
            match cmd {
                UiCommand::CaptureCalibration(reply) => {
                    canned += 1;
                    std::thread::sleep(Duration::from_millis(400));
                    let _ = reply.send(Ok(CalibrationValues {
                        calibration_profile: Some(
                            MOCK_CALIBRATION_PROFILES[canned % MOCK_CALIBRATION_PROFILES.len()]
                                .to_string(),
                        ),
                        rotation_deg: Some(540),
                    }));
                }
                UiCommand::SetPaused(p) => {
                    if let Ok(mut s) = shared.write() {
                        s.paused = p;
                    }
                }
                UiCommand::ApplyProfileNow(name) => {
                    if let Ok(mut s) = shared.write()
                        && let Some(p) = s.profiles.as_mut()
                        && let Some(i) = p.names.iter().position(|n| *n == name)
                    {
                        p.current = i;
                    }
                }
                UiCommand::ApplyCalibrationNow(name) => {
                    if let Ok(mut s) = shared.write() {
                        s.active_calibration = Some(name);
                    }
                }
                UiCommand::RefreshLists => {}
            }
        }
    }
}

/// Where the demo keeps its files (removed on exit).
fn demo_dir() -> PathBuf {
    std::env::temp_dir().join(format!(
        "VrsProfileCalibSelector-ui-demo-{}",
        std::process::id()
    ))
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

pub fn run() -> anyhow::Result<()> {
    // A second `--ui-demo` opens the first one's window instead of starting another.
    let Some(guard) = single_instance::acquire_named(DEMO_MUTEX, DEMO_EVENT)? else {
        return Ok(());
    };
    guard.on_show_request(super::request_open_settings);

    let dir = demo_dir();
    fs::create_dir_all(&dir)?;
    let settings_path = dir.join("settings.json");
    let log_path = dir.join("engine-events.log");

    let settings = demo_settings();
    settings.save(&settings_path)?;
    let settings = Arc::new(RwLock::new(settings));
    let shared = Arc::new(RwLock::new(demo_shared()));
    let (tx, rx) = unbounded();

    {
        let shared = Arc::clone(&shared);
        let log_path = log_path.clone();
        std::thread::spawn(move || fake_engine(rx, shared, log_path));
    }

    tracing::info!(
        "ui demo: settings in {}, engine events logged to {}",
        settings_path.display(),
        log_path.display()
    );

    let mut ctx = UiContext::new(settings, shared, tx, settings_path);
    ctx.capture = Arc::new(FakeCapture {
        delay: Duration::from_millis(1500),
        result: Some((dev(0x1FC9, 0x8253, "Ascher F28-SC", Some("A0002")), 5)),
    });
    ctx.manage_autostart = false;
    ctx.preload_import = std::env::var_os("VRS_UI_DEMO_IMPORT").map(PathBuf::from);
    ctx.overlay_preview = Some(Arc::new(|o| {
        tracing::info!("demo: overlay preview requested: {o:?}");
    }));
    let result = super::run(ctx);
    cleanup(&dir);
    drop(guard);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::logic::{ambiguous_devices, soft_warnings, validation_problems};

    #[test]
    fn demo_settings_are_valid_and_round_trip() {
        let s = demo_settings();
        assert!(validation_problems(&s).is_empty());
        assert_eq!(Settings::parse(&s.to_json()).unwrap(), s);
    }

    #[test]
    fn demo_data_shows_the_interesting_cases() {
        let shared = demo_shared();
        let s = demo_settings();
        let names = &shared.profiles.as_ref().unwrap().names;
        assert_eq!(names.len(), MOCK_PROFILES.len());
        // a listed profile that is gone from the device
        assert_eq!(soft_warnings(&s, Some(names)).len(), 1);
        // two identical wheels, an unplugged device, and an ambiguous serial-less pair
        let devices = &shared.devices;
        assert_eq!(
            devices
                .iter()
                .filter(|d| d.signature.name.as_deref() == Some("Ascher F28-SC"))
                .count(),
            2
        );
        assert!(devices.iter().any(|d| !d.connected));
        assert_eq!(ambiguous_devices(devices).len(), 2);
    }
}
