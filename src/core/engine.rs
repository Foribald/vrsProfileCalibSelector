//! The engine thread: combines selectors, auto rules and the VRS worker. **Owner: Lead.**
//!
//! It consumes [`EngineEvent`]s from one channel and emits [`VrsCmd`] / [`OverlayCmd`]. All
//! hardware boundaries are channels or injected closures, and time is passed in, so the whole
//! thing is tested without hardware or sleeping.
//!
//! Both selector `Apply` and auto-rule `Action`s go through one path ([`Engine::apply`]), so a
//! profile change can re-apply the calibration angle (PLAN §4.3).

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender};

use super::{
    selector::{Selector, Tick},
    settings::{BindingAction, RuntimeState, Settings},
    types::{
        Action, CalibrationValues, DetectEvent, DeviceSignature, EngineEvent, InputEvent,
        OverlayCmd, OverlayModel, OverlayStatus, ProfileList, SelectorKind, SharedState, UiCommand,
        VrsCmd, VrsReply,
    },
};
use crate::{auto::rules::RuleState, input::signature};

/// Receives the bound keyboard keys (virtual-key codes).
pub type WatchKeys = Box<dyn Fn(&[u8]) + Send>;

/// Side effects the engine does not own, injected so tests can observe or fake them.
pub struct Hooks {
    /// Speak the applied entry (only called when `general.speak` is on).
    pub speak: Box<dyn Fn(&str) + Send>,
    /// True while the settings window waits for a button ("Press to bind"): presses are ignored.
    pub capturing: Box<dyn Fn() -> bool + Send>,
    /// Where `state.json` (the active calibration) is saved. `None` disables saving.
    pub state_path: Option<PathBuf>,
    /// Tell the input thread which keyboard keys (virtual-key codes) are bound, so it polls only
    /// those.
    pub watch_keys: WatchKeys,
}

impl Hooks {
    /// The real thing: text-to-speech, the input layer's capture flag, the default state file.
    pub fn production() -> Self {
        Self {
            speak: Box::new(crate::platform::tts::speak),
            capturing: Box::new(crate::input::capture_active),
            state_path: Some(super::paths::state_path()),
            watch_keys: Box::new(crate::input::keyboard::set_watched_keys),
        }
    }
}

pub struct Engine {
    settings: Settings,
    shared: Arc<RwLock<SharedState>>,
    vrs: Sender<VrsCmd>,
    overlay: Sender<OverlayCmd>,
    hooks: Hooks,

    profile_sel: Selector,
    calibration_sel: Selector,
    rules: RuleState,

    /// Profiles as last reported by the wheel base (`None` while disconnected).
    profiles: Option<ProfileList>,
    connected: bool,
    /// The calibration the app applied last.
    active_calibration: Option<String>,
    paused: bool,
    /// One entry per `ApplyCalibration` sent, in order (the worker answers in order):
    /// `true` = a silent angle re-apply after a profile change (no overlay, no state change).
    calibration_cmds: VecDeque<bool>,
}

impl Engine {
    pub fn new(
        settings: Settings,
        shared: Arc<RwLock<SharedState>>,
        vrs: Sender<VrsCmd>,
        overlay: Sender<OverlayCmd>,
        active_calibration: Option<String>,
        hooks: Hooks,
    ) -> Self {
        let timeout = timeout_of(&settings);
        let engine = Self {
            profile_sel: Selector::new(SelectorKind::Profile, timeout),
            calibration_sel: Selector::new(SelectorKind::Calibration, timeout),
            settings,
            shared,
            vrs,
            overlay,
            hooks,
            rules: RuleState::default(),
            profiles: None,
            connected: false,
            active_calibration,
            paused: false,
            calibration_cmds: VecDeque::new(),
        };
        engine.sync_watched_keys();
        engine
    }

    /// Run until `Shutdown` or until every sender is gone.
    pub fn run(mut self, events: Receiver<EngineEvent>) {
        while let Ok(event) = events.recv() {
            if !self.handle(event, Instant::now()) {
                break;
            }
        }
        let _ = self.overlay.send(OverlayCmd::Hide);
    }

    /// Keyboard keys that have a binding.
    fn sync_watched_keys(&self) {
        let keys: Vec<u8> = self
            .settings
            .bindings
            .iter()
            .filter(|b| b.device.is_keyboard())
            .map(|b| b.button)
            .collect();
        (self.hooks.watch_keys)(&keys);
    }

    /// Handle one event. Returns `false` when the engine should stop.
    pub fn handle(&mut self, event: EngineEvent, now: Instant) -> bool {
        match event {
            EngineEvent::Input(InputEvent::ButtonDown { device, button }) => {
                self.on_button(&device, button, now);
            }
            EngineEvent::Detect(event) => self.on_detect(&event),
            EngineEvent::Vrs(reply) => self.on_vrs(reply),
            EngineEvent::Ui(cmd) => self.on_ui(cmd),
            EngineEvent::SettingsChanged(settings) => self.on_settings(*settings),
            EngineEvent::Tick => self.on_tick(now),
            EngineEvent::Shutdown => return false,
        }
        true
    }

    // ------------------------------------------------------------------ buttons and selectors

    fn on_button(&mut self, device: &DeviceSignature, button: u8, now: Instant) {
        if self.paused || (self.hooks.capturing)() {
            return;
        }
        let mut profile = false;
        let mut calibration = false;
        for b in &self.settings.bindings {
            if b.button == button && signature::matches(&b.device, device) {
                match b.action {
                    BindingAction::Profile => profile = true,
                    BindingAction::Calibration => calibration = true,
                }
            }
        }
        if profile {
            self.press(SelectorKind::Profile, now);
        }
        if calibration {
            self.press(SelectorKind::Calibration, now);
        }
    }

    fn selector(&mut self, kind: SelectorKind) -> &mut Selector {
        match kind {
            SelectorKind::Profile => &mut self.profile_sel,
            SelectorKind::Calibration => &mut self.calibration_sel,
        }
    }

    /// The entries a selector cycles through, and which of them is active.
    fn items(&self, kind: SelectorKind) -> (Vec<String>, Option<String>) {
        match kind {
            SelectorKind::Profile => {
                let on_device = self.profiles.as_ref();
                let items = self
                    .settings
                    .profile_list
                    .iter()
                    // Entries that no longer exist on the device are skipped (PLAN §3.3).
                    .filter(|n| on_device.is_none_or(|p| p.names.iter().any(|d| d == *n)))
                    .cloned()
                    .collect();
                (
                    items,
                    on_device.and_then(|p| p.current_name()).map(str::to_owned),
                )
            }
            SelectorKind::Calibration => {
                let items = self
                    .settings
                    .calibration_list
                    .iter()
                    .filter(|n| self.settings.calibrations.iter().any(|c| &c.name == *n))
                    .cloned()
                    .collect();
                (items, self.active_calibration.clone())
            }
        }
    }

    fn press(&mut self, kind: SelectorKind, now: Instant) {
        let other = match kind {
            SelectorKind::Profile => SelectorKind::Calibration,
            SelectorKind::Calibration => SelectorKind::Profile,
        };
        if self.selector(kind).is_open() {
            // Later presses only move the highlight; the list was snapshotted when it opened.
            self.selector(kind).press(now, &[], None);
            self.show_open(kind, now);
            return;
        }
        if !self.connected {
            self.fail(kind, "Wheel base not connected");
            return;
        }
        let (items, active) = self.items(kind);
        if items.is_empty() {
            let what = match kind {
                SelectorKind::Profile => "No profiles selected (Profiles tab)",
                SelectorKind::Calibration => "No calibrations selected (Calibrations tab)",
            };
            self.fail(kind, what);
            return;
        }
        self.selector(other).cancel();
        self.selector(kind).press(now, &items, active.as_deref());
        self.show_open(kind, now);
    }

    fn show_open(&mut self, kind: SelectorKind, now: Instant) {
        if let Some(model) = self.selector(kind).model(now) {
            let _ = self.overlay.send(OverlayCmd::Show(model));
        }
    }

    fn cancel_selectors(&mut self) {
        let open = self.profile_sel.is_open() || self.calibration_sel.is_open();
        self.profile_sel.cancel();
        self.calibration_sel.cancel();
        if open {
            let _ = self.overlay.send(OverlayCmd::Hide);
        }
    }

    fn on_tick(&mut self, now: Instant) {
        for kind in [SelectorKind::Profile, SelectorKind::Calibration] {
            let before = self.selector(kind).model(now);
            match self.selector(kind).tick(now) {
                Tick::None => {
                    if let Some(model) = before {
                        let _ = self.overlay.send(OverlayCmd::Show(model));
                    }
                }
                Tick::Closed => {
                    let _ = self.overlay.send(OverlayCmd::Hide);
                }
                Tick::Apply(name) => {
                    // Keep the list on screen, without a countdown, until the result arrives.
                    if let Some(mut model) = before {
                        model.countdown_s = None;
                        let _ = self.overlay.send(OverlayCmd::Show(model));
                    }
                    self.apply(match kind {
                        SelectorKind::Profile => Action::ApplyProfile(name),
                        SelectorKind::Calibration => Action::ApplyCalibration(name),
                    });
                }
            }
        }
    }

    // ------------------------------------------------------------------ the one apply path

    /// Selector timeouts, auto rules and the settings window all end up here.
    fn apply(&mut self, action: Action) {
        match action {
            Action::ApplyProfile(name) => {
                if !self.connected {
                    self.fail(SelectorKind::Profile, "Wheel base not connected");
                    return;
                }
                let _ = self.vrs.send(VrsCmd::ApplyProfile(name));
            }
            Action::ApplyCalibration(name) => {
                if !self.connected {
                    self.fail(SelectorKind::Calibration, "Wheel base not connected");
                    return;
                }
                let Some(cal) = self.settings.calibrations.iter().find(|c| c.name == name) else {
                    tracing::warn!("calibration '{name}' is not defined");
                    self.fail(
                        SelectorKind::Calibration,
                        &format!("Calibration '{name}' not found"),
                    );
                    return;
                };
                let values = cal.values.clone();
                self.send_calibration(name, values, false);
            }
        }
    }

    fn send_calibration(&mut self, name: String, values: CalibrationValues, silent: bool) {
        self.calibration_cmds.push_back(silent);
        let _ = self.vrs.send(VrsCmd::ApplyCalibration { name, values });
    }

    // ------------------------------------------------------------------ replies from the VRS worker

    fn on_vrs(&mut self, reply: VrsReply) {
        match reply {
            VrsReply::Connection { connected } => {
                self.connected = connected;
                if !connected {
                    self.profiles = None;
                    // The device is gone: whatever the user was choosing cannot be applied.
                    self.cancel_selectors();
                    self.calibration_cmds.clear();
                }
                self.update_shared(|s| {
                    s.vrs_connected = connected;
                    if !connected {
                        s.profiles = None;
                        s.calibration_profiles = None;
                    }
                });
            }
            VrsReply::Profiles(Ok(list)) => {
                self.profiles = Some(list.clone());
                self.update_shared(|s| s.profiles = Some(list));
            }
            VrsReply::Profiles(Err(e)) => {
                tracing::warn!("reading profiles failed: {e}");
                self.update_shared(|s| s.status = Some(format!("Reading profiles failed: {e}")));
            }
            VrsReply::CalibrationProfiles(Ok(list)) => {
                self.update_shared(|s| s.calibration_profiles = Some(list));
            }
            VrsReply::CalibrationProfiles(Err(e)) => {
                tracing::warn!("reading calibration profiles failed: {e}");
                self.update_shared(|s| {
                    s.status = Some(format!("Reading calibration profiles failed: {e}"));
                });
            }
            VrsReply::ProfileApplied { name, result } => match result {
                Ok(()) => {
                    self.succeed(SelectorKind::Profile, &name);
                    self.reapply_angle();
                }
                Err(e) => self.fail(
                    SelectorKind::Profile,
                    &format!("Profile change failed: {e}"),
                ),
            },
            VrsReply::CalibrationApplied { name, result } => {
                let silent = self.calibration_cmds.pop_front().unwrap_or(false);
                match (result, silent) {
                    (Ok(()), true) => tracing::debug!("angle of '{name}' re-applied"),
                    (Err(e), true) => {
                        tracing::warn!("re-applying the angle of '{name}' failed: {e}");
                        self.fail(
                            SelectorKind::Calibration,
                            &format!("Angle re-apply failed: {e}"),
                        );
                    }
                    (Ok(()), false) => {
                        self.set_active_calibration(Some(name.clone()));
                        self.succeed(SelectorKind::Calibration, &name);
                    }
                    (Err(e), false) => self.fail(
                        SelectorKind::Calibration,
                        &format!("Calibration change failed: {e}"),
                    ),
                }
            }
        }
    }

    /// A profile switch restores that profile's own angle on the device. With the setting on,
    /// put the active calibration's angle back (PLAN §4.3). The calibration profile (center) is
    /// device-level and untouched, so only the angle is written.
    fn reapply_angle(&mut self) {
        if !self.settings.general.calibration_overrides_profile_angle {
            return;
        }
        let Some(active) = self.active_calibration.clone() else {
            return;
        };
        let Some(angle) = self
            .settings
            .calibrations
            .iter()
            .find(|c| c.name == active)
            .and_then(|c| c.values.rotation_deg)
        else {
            return;
        };
        self.send_calibration(
            active,
            CalibrationValues {
                calibration_profile: None,
                rotation_deg: Some(angle),
            },
            true,
        );
    }

    fn set_active_calibration(&mut self, name: Option<String>) {
        self.active_calibration = name.clone();
        self.update_shared(|s| s.active_calibration = name.clone());
        if let Some(path) = &self.hooks.state_path {
            let state = RuntimeState {
                active_calibration: name,
            };
            if let Err(e) = state.save(path) {
                tracing::warn!("saving the active calibration failed: {e}");
            }
        }
    }

    // ------------------------------------------------------------------ other inputs

    fn on_detect(&mut self, event: &DetectEvent) {
        // Always feed the rules so they know what is running; paused only drops the actions.
        let actions = crate::auto::rules::on_event(&mut self.rules, event, &self.settings);
        if self.paused {
            return;
        }
        for action in actions {
            tracing::info!(?action, "auto rule");
            self.apply(action);
        }
    }

    fn on_ui(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::RefreshLists => {
                let _ = self.vrs.send(VrsCmd::Refresh);
            }
            UiCommand::ApplyProfileNow(name) => self.apply(Action::ApplyProfile(name)),
            UiCommand::ApplyCalibrationNow(name) => self.apply(Action::ApplyCalibration(name)),
            UiCommand::CaptureCalibration(reply) => {
                let _ = self.vrs.send(VrsCmd::ReadCalibration(reply));
            }
            UiCommand::SetPaused(paused) => {
                self.paused = paused;
                if paused {
                    self.cancel_selectors();
                }
                self.update_shared(|s| s.paused = paused);
            }
        }
    }

    fn on_settings(&mut self, settings: Settings) {
        let timeout = timeout_of(&settings);
        self.profile_sel.set_timeout(timeout);
        self.calibration_sel.set_timeout(timeout);
        if settings.overlay != self.settings.overlay {
            let _ = self
                .overlay
                .send(OverlayCmd::Reconfigure(settings.overlay.clone()));
        }
        self.settings = settings;
        self.sync_watched_keys();
    }

    // ------------------------------------------------------------------ feedback

    fn succeed(&mut self, kind: SelectorKind, name: &str) {
        self.status_frame(kind, OverlayStatus::Applied(name.to_owned()));
        self.update_shared(|s| s.status = None);
        if self.settings.general.speak {
            (self.hooks.speak)(&format!("{} {name}", kind.title()));
        }
    }

    fn fail(&mut self, kind: SelectorKind, reason: &str) {
        tracing::warn!("{}: {reason}", kind.title());
        self.status_frame(kind, OverlayStatus::Failed(reason.to_owned()));
        let reason = reason.to_owned();
        self.update_shared(|s| s.status = Some(reason));
    }

    /// One result frame: title, no list, no countdown. The overlay hides it on its own after
    /// about 1 s (applied) or 2 s (failed).
    fn status_frame(&mut self, kind: SelectorKind, status: OverlayStatus) {
        self.profile_sel.cancel();
        self.calibration_sel.cancel();
        let _ = self.overlay.send(OverlayCmd::Show(OverlayModel {
            title: kind.title().to_owned(),
            status,
            ..OverlayModel::default()
        }));
    }

    fn update_shared(&self, f: impl FnOnce(&mut SharedState)) {
        let mut guard = self
            .shared
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut guard);
    }
}

fn timeout_of(settings: &Settings) -> Duration {
    Duration::from_millis(u64::from(settings.general.selection_timeout_ms))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;
    use crate::core::{
        settings::{Binding, CalibrationRule, ProfileRule},
        types::{Calibration, DeviceSignature},
    };

    const T: Duration = Duration::from_millis(5000);

    struct Rig {
        engine: Engine,
        vrs: Receiver<VrsCmd>,
        overlay: Receiver<OverlayCmd>,
        shared: Arc<RwLock<SharedState>>,
        spoken: Arc<Mutex<Vec<String>>>,
        capturing: Arc<AtomicBool>,
        watched: Arc<Mutex<Vec<u8>>>,
        t0: Instant,
    }

    fn wheel() -> DeviceSignature {
        DeviceSignature::new(0x1FC9, 0x8253)
    }

    fn settings() -> Settings {
        Settings {
            profile_list: vec!["GT3".into(), "Formula".into(), "Hypercar".into()],
            calibration_list: vec!["F28".into(), "Formula rim".into()],
            calibrations: vec![
                Calibration {
                    name: "F28".into(),
                    values: CalibrationValues {
                        calibration_profile: Some("F28 rim".into()),
                        rotation_deg: Some(540),
                    },
                },
                Calibration {
                    name: "Formula rim".into(),
                    values: CalibrationValues {
                        calibration_profile: Some("Formula rim".into()),
                        rotation_deg: None,
                    },
                },
            ],
            bindings: vec![
                Binding {
                    action: BindingAction::Profile,
                    device: wheel(),
                    button: 7,
                },
                Binding {
                    action: BindingAction::Calibration,
                    device: wheel(),
                    button: 8,
                },
            ],
            ..Settings::default()
        }
    }

    fn rig_with(settings: Settings) -> Rig {
        let (vrs_tx, vrs) = crossbeam_channel::unbounded();
        let (overlay_tx, overlay) = crossbeam_channel::unbounded();
        let shared = Arc::new(RwLock::new(SharedState::default()));
        let spoken = Arc::new(Mutex::new(Vec::new()));
        let capturing = Arc::new(AtomicBool::new(false));
        let watched = Arc::new(Mutex::new(Vec::new()));
        let hooks = Hooks {
            speak: {
                let spoken = spoken.clone();
                Box::new(move |t| spoken.lock().unwrap().push(t.to_owned()))
            },
            capturing: {
                let c = capturing.clone();
                Box::new(move || c.load(Ordering::SeqCst))
            },
            state_path: None,
            watch_keys: {
                let w = watched.clone();
                Box::new(move |k| *w.lock().unwrap() = k.to_vec())
            },
        };
        let mut engine = Engine::new(
            settings,
            shared.clone(),
            vrs_tx,
            overlay_tx,
            Some("F28".into()),
            hooks,
        );
        // The worker reports a connected wheel base with these profiles.
        engine.on_vrs(VrsReply::Connection { connected: true });
        engine.on_vrs(VrsReply::Profiles(Ok(ProfileList {
            current: 1,
            names: vec![
                "GT3".into(),
                "Formula".into(),
                "Hypercar".into(),
                "Rally".into(),
            ],
        })));
        Rig {
            engine,
            vrs,
            overlay,
            shared,
            spoken,
            capturing,
            watched,
            t0: Instant::now(),
        }
    }

    fn rig() -> Rig {
        rig_with(settings())
    }

    impl Rig {
        fn press(&mut self, button: u8, at: Duration) {
            self.engine.handle(
                EngineEvent::Input(InputEvent::ButtonDown {
                    device: wheel(),
                    button,
                }),
                self.t0 + at,
            );
        }

        fn tick(&mut self, at: Duration) {
            self.engine.handle(EngineEvent::Tick, self.t0 + at);
        }

        fn vrs_cmds(&self) -> Vec<VrsCmd> {
            self.vrs.try_iter().collect()
        }

        fn overlay_cmds(&self) -> Vec<OverlayCmd> {
            self.overlay.try_iter().collect()
        }

        fn last_model(&self) -> Option<OverlayModel> {
            self.overlay_cmds().into_iter().rev().find_map(|c| match c {
                OverlayCmd::Show(m) => Some(m),
                _ => None,
            })
        }
    }

    #[test]
    fn first_press_opens_the_list_on_the_active_entry() {
        let mut r = rig();
        r.press(7, Duration::ZERO);
        let m = r.last_model().expect("overlay shown");
        assert_eq!(m.title, "Profile");
        assert_eq!(m.items, ["GT3", "Formula", "Hypercar"]);
        assert_eq!(
            m.highlight, 1,
            "the active profile (Formula) is highlighted"
        );
        assert_eq!(m.active, Some(1));
        assert_eq!(m.countdown_s, Some(5));
        assert!(r.vrs_cmds().is_empty(), "nothing is applied yet");
    }

    #[test]
    fn presses_advance_wrap_and_timeout_applies() {
        let mut r = rig();
        r.press(7, Duration::ZERO); // Formula
        r.press(7, Duration::from_secs(1)); // Hypercar
        r.press(7, Duration::from_secs(2)); // wraps to GT3
        assert_eq!(r.last_model().unwrap().highlight, 0);
        r.tick(Duration::from_secs(2) + T - Duration::from_millis(1));
        assert!(r.vrs_cmds().is_empty());
        r.tick(Duration::from_secs(2) + T);
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [VrsCmd::ApplyProfile(n)] if n == "GT3"),
            "{cmds:?}"
        );
    }

    #[test]
    fn one_press_then_timeout_applies_nothing() {
        let mut r = rig();
        r.press(7, Duration::ZERO);
        r.overlay_cmds();
        r.tick(T);
        assert!(r.vrs_cmds().is_empty(), "active entry re-selected = no-op");
        assert!(
            r.overlay_cmds()
                .iter()
                .any(|c| matches!(c, OverlayCmd::Hide))
        );
    }

    #[test]
    fn entries_missing_on_the_device_are_skipped() {
        let mut s = settings();
        s.profile_list = vec!["GT3".into(), "Gone".into(), "Rally".into()];
        let mut r = rig_with(s);
        r.press(7, Duration::ZERO);
        assert_eq!(r.last_model().unwrap().items, ["GT3", "Rally"]);
    }

    #[test]
    fn other_selector_cancels_the_first() {
        let mut r = rig();
        r.press(7, Duration::ZERO);
        r.press(8, Duration::from_secs(1));
        let m = r.last_model().unwrap();
        assert_eq!(m.title, "Calibration");
        assert_eq!(m.items, ["F28", "Formula rim"]);
        assert_eq!(m.highlight, 0, "F28 is the active calibration");
        // The profile selector must not fire later.
        r.tick(Duration::from_secs(1) + T);
        assert!(r.vrs_cmds().is_empty(), "calibration F28 is already active");
    }

    #[test]
    fn calibration_selection_applies_the_stored_values() {
        let mut r = rig();
        r.press(8, Duration::ZERO);
        r.press(8, Duration::from_secs(1)); // Formula rim
        r.tick(Duration::from_secs(1) + T);
        let cmds = r.vrs_cmds();
        let [VrsCmd::ApplyCalibration { name, values }] = &cmds[..] else {
            panic!("{cmds:?}")
        };
        assert_eq!(name, "Formula rim");
        assert_eq!(values.calibration_profile.as_deref(), Some("Formula rim"));
        assert_eq!(values.rotation_deg, None);
    }

    #[test]
    fn unbound_buttons_and_other_devices_are_ignored() {
        let mut r = rig();
        r.press(3, Duration::ZERO);
        r.engine.handle(
            EngineEvent::Input(InputEvent::ButtonDown {
                device: DeviceSignature::new(0x046D, 0xC215),
                button: 7,
            }),
            r.t0,
        );
        assert!(r.overlay_cmds().is_empty());
    }

    #[test]
    fn not_connected_shows_a_failure_instead_of_a_list() {
        let mut r = rig();
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        r.overlay_cmds();
        r.press(7, Duration::ZERO);
        let m = r.last_model().unwrap();
        assert!(m.items.is_empty());
        assert_eq!(
            m.status,
            OverlayStatus::Failed("Wheel base not connected".into())
        );
        assert_eq!(
            r.shared.read().unwrap().status.as_deref(),
            Some("Wheel base not connected")
        );
    }

    #[test]
    fn empty_list_says_what_to_do() {
        let mut s = settings();
        s.calibration_list.clear();
        let mut r = rig_with(s);
        r.press(8, Duration::ZERO);
        let m = r.last_model().unwrap();
        assert!(matches!(m.status, OverlayStatus::Failed(ref t) if t.contains("Calibrations tab")));
    }

    #[test]
    fn losing_the_wheel_base_cancels_an_open_selector() {
        let mut r = rig();
        r.press(7, Duration::ZERO);
        r.press(7, Duration::from_secs(1));
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        r.overlay_cmds();
        r.tick(Duration::from_secs(1) + T);
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn pause_and_capture_ignore_presses() {
        let mut r = rig();
        r.engine
            .handle(EngineEvent::Ui(UiCommand::SetPaused(true)), r.t0);
        assert!(r.shared.read().unwrap().paused);
        r.press(7, Duration::ZERO);
        assert!(r.overlay_cmds().is_empty());
        r.engine
            .handle(EngineEvent::Ui(UiCommand::SetPaused(false)), r.t0);

        r.capturing.store(true, Ordering::SeqCst);
        r.press(7, Duration::ZERO);
        assert!(
            r.overlay_cmds().is_empty(),
            "binding a button must not open the overlay"
        );
        r.capturing.store(false, Ordering::SeqCst);
        r.press(7, Duration::ZERO);
        assert!(r.last_model().is_some());
    }

    #[test]
    fn pausing_closes_an_open_selector() {
        let mut r = rig();
        r.press(7, Duration::ZERO);
        r.press(7, Duration::from_secs(1));
        r.engine
            .handle(EngineEvent::Ui(UiCommand::SetPaused(true)), r.t0);
        r.tick(Duration::from_secs(1) + T);
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn profile_applied_shows_status_speaks_and_reapplies_the_angle() {
        let mut s = settings();
        s.general.speak = true;
        let mut r = rig_with(s);
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Ok(()),
        });
        let m = r.last_model().unwrap();
        assert_eq!(m.status, OverlayStatus::Applied("GT3".into()));
        assert_eq!(r.spoken.lock().unwrap().as_slice(), ["Profile GT3"]);
        // Active calibration F28 has an angle: only the angle is re-applied.
        let cmds = r.vrs_cmds();
        let [VrsCmd::ApplyCalibration { name, values }] = &cmds[..] else {
            panic!("{cmds:?}")
        };
        assert_eq!(name, "F28");
        assert_eq!(values.calibration_profile, None);
        assert_eq!(values.rotation_deg, Some(540));
        // Its reply is silent: no overlay, no spoken text, still F28.
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "F28".into(),
            result: Ok(()),
        });
        assert!(r.overlay_cmds().is_empty());
        assert_eq!(r.spoken.lock().unwrap().len(), 1);
    }

    #[test]
    fn angle_is_not_reapplied_when_the_setting_is_off_or_there_is_no_angle() {
        let mut s = settings();
        s.general.calibration_overrides_profile_angle = false;
        let mut r = rig_with(s);
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Ok(()),
        });
        assert!(r.vrs_cmds().is_empty());

        // Active calibration without an angle ("Formula rim"): nothing to restore.
        let mut r = rig();
        r.engine.active_calibration = Some("Formula rim".into());
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Ok(()),
        });
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn calibration_applied_updates_active_state_and_overlay() {
        let mut r = rig();
        r.engine.calibration_cmds.push_back(false);
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Ok(()),
        });
        assert_eq!(r.engine.active_calibration.as_deref(), Some("Formula rim"));
        assert_eq!(
            r.shared.read().unwrap().active_calibration.as_deref(),
            Some("Formula rim")
        );
        assert_eq!(
            r.last_model().unwrap().status,
            OverlayStatus::Applied("Formula rim".into())
        );
    }

    #[test]
    fn replies_are_matched_to_commands_in_order() {
        let mut r = rig();
        // A silent angle re-apply is queued first, then a real calibration change.
        r.engine.calibration_cmds.extend([true, false]);
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "F28".into(),
            result: Ok(()),
        });
        assert!(r.overlay_cmds().is_empty());
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Ok(()),
        });
        assert_eq!(r.engine.active_calibration.as_deref(), Some("Formula rim"));
    }

    #[test]
    fn failures_are_shown_and_do_not_change_state() {
        let mut r = rig();
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Err("write rejected".into()),
        });
        assert!(matches!(
            r.last_model().unwrap().status,
            OverlayStatus::Failed(ref t) if t.contains("write rejected")
        ));
        assert!(
            r.vrs_cmds().is_empty(),
            "no angle re-apply after a failed switch"
        );

        r.engine.calibration_cmds.push_back(false);
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Err("boom".into()),
        });
        assert_eq!(r.engine.active_calibration.as_deref(), Some("F28"));
    }

    #[test]
    fn game_start_applies_the_rule_profile_once() {
        let mut s = settings();
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "iracing".into(),
            profile: "Hypercar".into(),
        });
        let mut r = rig_with(s);
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::GameStarted {
                game_id: "iracing".into(),
            }),
            r.t0,
        );
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [VrsCmd::ApplyProfile(n)] if n == "Hypercar"),
            "{cmds:?}"
        );
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::GameStopped {
                game_id: "iracing".into(),
            }),
            r.t0,
        );
        assert!(r.vrs_cmds().is_empty(), "no revert when the game exits");
    }

    #[test]
    fn wheel_connect_applies_the_rule_calibration() {
        let mut s = settings();
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "Formula rim".into(),
        });
        let mut r = rig_with(s);
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            r.t0,
        );
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [VrsCmd::ApplyCalibration { name, .. }] if name == "Formula rim"),
            "{cmds:?}"
        );
    }

    #[test]
    fn auto_rule_for_an_undefined_calibration_shows_a_failure() {
        let mut s = settings();
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "Ghost".into(),
        });
        let mut r = rig_with(s);
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            r.t0,
        );
        // The rules skip unknown calibrations themselves; a direct apply reports it.
        r.engine.apply(Action::ApplyCalibration("Ghost".into()));
        assert!(matches!(
            r.last_model().unwrap().status,
            OverlayStatus::Failed(ref t) if t.contains("Ghost")
        ));
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn paused_drops_auto_actions() {
        let mut s = settings();
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "GT3".into(),
        });
        let mut r = rig_with(s);
        r.engine
            .handle(EngineEvent::Ui(UiCommand::SetPaused(true)), r.t0);
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::GameStarted {
                game_id: "lmu".into(),
            }),
            r.t0,
        );
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn ui_commands_reach_the_worker() {
        let mut r = rig();
        r.engine
            .handle(EngineEvent::Ui(UiCommand::RefreshLists), r.t0);
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyProfileNow("Rally".into())),
            r.t0,
        );
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow("F28".into())),
            r.t0,
        );
        let (tx, _rx) = crossbeam_channel::bounded(1);
        r.engine
            .handle(EngineEvent::Ui(UiCommand::CaptureCalibration(tx)), r.t0);
        let cmds = r.vrs_cmds();
        assert!(
            matches!(
                &cmds[..],
                [
                    VrsCmd::Refresh,
                    VrsCmd::ApplyProfile(_),
                    VrsCmd::ApplyCalibration { .. },
                    VrsCmd::ReadCalibration(_)
                ]
            ),
            "{cmds:?}"
        );
    }

    #[test]
    fn settings_change_updates_timeout_bindings_and_overlay() {
        let mut r = rig();
        let mut s = settings();
        s.general.selection_timeout_ms = 2000;
        s.overlay.font_px = 40;
        s.bindings[0].button = 9;
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s)), r.t0);
        assert!(
            r.overlay_cmds()
                .iter()
                .any(|c| matches!(c, OverlayCmd::Reconfigure(o) if o.font_px == 40))
        );
        r.press(7, Duration::ZERO);
        assert!(r.overlay_cmds().is_empty(), "button 7 is no longer bound");
        r.press(9, Duration::ZERO);
        assert_eq!(r.last_model().unwrap().countdown_s, Some(2));
    }

    #[test]
    fn profiles_and_calibration_profiles_reach_the_shared_state() {
        let mut r = rig();
        r.engine
            .on_vrs(VrsReply::CalibrationProfiles(Ok(ProfileList {
                current: 0,
                names: vec!["F28 rim".into()],
            })));
        let shared = r.shared.read().unwrap();
        assert!(shared.vrs_connected);
        assert_eq!(shared.profiles.as_ref().unwrap().names.len(), 4);
        assert_eq!(
            shared.calibration_profiles.as_ref().unwrap().names,
            ["F28 rim"]
        );
    }

    #[test]
    fn shutdown_stops_the_engine() {
        let mut r = rig();
        assert!(r.engine.handle(EngineEvent::Tick, r.t0));
        assert!(!r.engine.handle(EngineEvent::Shutdown, r.t0));
    }

    #[test]
    fn run_ends_on_shutdown_and_hides_the_overlay() {
        let r = rig();
        let Rig {
            engine, overlay, ..
        } = r;
        let (tx, rx) = crossbeam_channel::unbounded();
        tx.send(EngineEvent::Shutdown).unwrap();
        engine.run(rx);
        assert!(matches!(overlay.try_iter().last(), Some(OverlayCmd::Hide)));
    }

    fn keyboard_binding(action: BindingAction, vk: u8) -> Binding {
        Binding {
            action,
            device: DeviceSignature::keyboard(),
            button: vk,
        }
    }

    #[test]
    fn keyboard_keys_work_like_buttons() {
        let mut s = settings();
        s.bindings
            .push(keyboard_binding(BindingAction::Profile, 0x78)); // F9
        let mut r = rig_with(s);
        r.engine.handle(
            EngineEvent::Input(InputEvent::ButtonDown {
                device: DeviceSignature::keyboard(),
                button: 0x78,
            }),
            r.t0,
        );
        let m = r.last_model().expect("the F9 key opened the profile list");
        assert_eq!(m.title, "Profile");
        // Another key, or the same number on a controller, does nothing.
        r.engine.handle(
            EngineEvent::Input(InputEvent::ButtonDown {
                device: DeviceSignature::keyboard(),
                button: 0x79,
            }),
            r.t0,
        );
        assert!(r.overlay_cmds().is_empty());
    }

    #[test]
    fn only_bound_keys_are_watched_and_changes_are_published() {
        let mut s = settings();
        s.bindings
            .push(keyboard_binding(BindingAction::Profile, 0x78));
        s.bindings
            .push(keyboard_binding(BindingAction::Calibration, 0x79));
        let mut r = rig_with(s.clone());
        assert_eq!(*r.watched.lock().unwrap(), [0x78, 0x79]);

        s.bindings
            .retain(|b| !(b.device.is_keyboard() && b.button == 0x79));
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s.clone())), r.t0);
        assert_eq!(*r.watched.lock().unwrap(), [0x78]);

        s.bindings.retain(|b| !b.device.is_keyboard());
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s)), r.t0);
        assert!(r.watched.lock().unwrap().is_empty());
    }
}
