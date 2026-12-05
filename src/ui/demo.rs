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
        history::{HistoryEntry, Source},
        settings::{Binding, BindingAction, CalibrationRule, KnownDevice, ProfileRule, Settings},
        types::{
            Calibration, DeviceSignature, DiscoveredDevice, DiscoverySource, EngineEvent,
            ProfileList, SharedState, UiCommand,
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
        // Screenshot hook: show the "set the Config Tool path" state.
        sdk_problem: std::env::var_os("VRS_UI_DEMO_NO_SDK").map(|_| {
            "the DirectForce Config Tool was not found at \
             %LOCALAPPDATA%\\DirectForce\\DirectForce Config tool.exe."
                .to_string()
        }),
        profiles: Some(ProfileList {
            current: 0,
            names: MOCK_PROFILES.iter().map(|n| n.to_string()).collect(),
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
        applying: None,
        history: Arc::new(demo_history()),
        // VRS_UI_DEMO_HOLD=<seconds>: show the window as right after the wheel base connected.
        changes_held_until: std::env::var("VRS_UI_DEMO_HOLD")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|s| std::time::Instant::now() + std::time::Duration::from_secs(s)),
    }
}

/// A few past changes for the History page, newest first.
fn demo_history() -> Vec<HistoryEntry> {
    use crate::core::{history::Mode, types::SelectorKind::*};
    let e = |time: &str, kind, name: &str, mode, trigger: &str, error: Option<&str>| HistoryEntry {
        time: format!("2026-12-01T{time}+01:00"),
        kind,
        name: name.into(),
        mode,
        trigger: trigger.into(),
        error: error.map(Into::into),
    };
    vec![
        e(
            "21:12:40",
            Profile,
            "iRacing GT3",
            Mode::Auto,
            "iRacing started",
            None,
        ),
        e(
            "20:58:03",
            Calibration,
            "F28 rim",
            Mode::Manual,
            "Button or key",
            None,
        ),
        e(
            "20:57:51",
            Profile,
            "Rally",
            Mode::Manual,
            "Settings window",
            None,
        ),
        e(
            "20:41:17",
            Calibration,
            "Formula rim",
            Mode::Auto,
            "Formula V2 Rim connected",
            Some("SetCurrentCalibrationProfile(2) was refused"),
        ),
        e(
            "19:05:22",
            Calibration,
            "F28 rim",
            Mode::Auto,
            "Ascher F28-SC connected",
            None,
        ),
    ]
}

/// How long the fake wheel base takes to apply a change (shows the spinner).
const DEMO_APPLY_TIME: std::time::Duration = std::time::Duration::from_millis(900);

/// Like the real engine: mark the change in flight, wait, then apply it and clear the mark,
/// repainting the window at each step.
fn demo_apply(
    shared: &Arc<RwLock<SharedState>>,
    kind: crate::core::types::SelectorKind,
    name: String,
    apply: impl FnOnce(&mut SharedState),
) {
    let applied = Some((kind, name.clone()));
    if let Ok(mut s) = shared.write() {
        s.applying = Some((kind, name));
    }
    crate::ui::repaint_window();
    std::thread::sleep(DEMO_APPLY_TIME);
    if let Ok(mut s) = shared.write() {
        apply(&mut s);
        s.applying = None;
        if let Some((kind, name)) = applied {
            let entry = HistoryEntry::now(kind, &name, &Source::Window, None);
            Arc::make_mut(&mut s.history).insert(0, entry);
        }
    }
    crate::ui::repaint_window();
}

pub fn demo_settings() -> Settings {
    let f28a = dev(0x1FC9, 0x8253, "Ascher F28-SC", Some("A0001"));
    let f28b = dev(0x1FC9, 0x8253, "Ascher F28-SC", Some("A0002"));
    let formula = dev(0x0EB7, 0x0E03, "Formula V2 Rim", None);
    let cal = |name: &str, profile: &str| Calibration {
        name: name.into(),
        calibration_profile: profile.into(),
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
        cal("F28 rim", "F28 rim"),
        cal("Formula rim", "Formula rim"),
        cal("GT rim", "GT rim"),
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
                UiCommand::SetPaused(p) => {
                    if let Ok(mut s) = shared.write() {
                        s.paused = p;
                    }
                }
                UiCommand::ApplyProfileNow(name) => {
                    use crate::core::types::SelectorKind;
                    demo_apply(&shared, SelectorKind::Profile, name.clone(), |s| {
                        if let Some(p) = s.profiles.as_mut()
                            && let Some(i) = p.names.iter().position(|n| *n == name)
                        {
                            p.current = i;
                        }
                    });
                }
                UiCommand::ApplyCalibrationNow { name, .. } => {
                    use crate::core::types::SelectorKind;
                    demo_apply(&shared, SelectorKind::Calibration, name.clone(), |s| {
                        if let Some(p) = s.calibration_profiles.as_mut()
                            && let Some(i) = p.names.iter().position(|n| *n == name)
                        {
                            p.current = i;
                        }
                        s.active_calibration = Some(name);
                    });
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
    // Screenshot hook: switch to this profile 3 s after start, as a click on its card would
    // (shows the spinner, then the new active card without any mouse movement).
    if let Ok(name) = std::env::var("VRS_UI_DEMO_APPLY") {
        let tx = tx.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let _ = tx.send(EngineEvent::Ui(UiCommand::ApplyProfileNow(name)));
        });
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
