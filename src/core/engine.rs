//! The engine thread: combines selectors, auto rules and the VRS worker. **Owner: Lead.**
//!
//! It consumes [`EngineEvent`]s from one channel and emits [`VrsCmd`] / [`OverlayCmd`]. All
//! hardware boundaries are channels or injected closures, and time is passed in, so the whole
//! thing is tested without hardware or sleeping.
//!
//! Both selector `Apply` and auto-rule `Action`s go through one path ([`Engine::apply`]).

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender};

use super::{
    history::{History, HistoryEntry, Source},
    selector::{Selector, Tick},
    settings::{BindingAction, RuntimeState, Settings},
    types::{
        Action, DetectEvent, DeviceSignature, EngineEvent, InputEvent, OverlayCmd, OverlayModel,
        OverlayStatus, ProfileList, SelectorKind, SharedState, UiCommand, VrsCmd, VrsReply,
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
    /// Where the change history (`history.json`) is kept. `None`: memory only.
    pub history_path: Option<PathBuf>,
    /// Tell the input thread which keyboard keys (virtual-key codes) are bound, so it polls only
    /// those.
    pub watch_keys: WatchKeys,
    /// The settings changed: the detect thread re-reads them (it is not woken otherwise).
    pub settings_changed: Box<dyn Fn() + Send>,
    /// The shared state changed: the open window repaints, or the tray-only loop updates the
    /// tray tooltip (neither is woken otherwise).
    pub shared_changed: Box<dyn Fn() + Send>,
}

impl Hooks {
    /// The real thing: text-to-speech, the input layer's capture flag, the default state file.
    pub fn production() -> Self {
        Self {
            speak: Box::new(crate::platform::tts::speak),
            capturing: Box::new(crate::input::capture_active),
            state_path: Some(super::paths::state_path()),
            history_path: Some(super::paths::history_path()),
            watch_keys: Box::new(crate::input::keyboard::set_watched_keys),
            settings_changed: Box::new(crate::auto::notify_settings_changed),
            shared_changed: Box::new(crate::ui::wake_ui),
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
    /// The active calibration (see [`Engine::resync_active_calibration`]).
    active_calibration: Option<String>,
    /// The calibration profile `active_calibration` was applied with (or derived from). Together
    /// they say "this calibration is active as long as the device has this profile selected",
    /// which also covers a calibration applied from the window before it was saved.
    active_profile: Option<String>,
    /// Calibration profile of every `ApplyCalibration` in flight, by calibration name.
    sent_profiles: HashMap<String, String>,
    /// Calibration profiles as last reported by the wheel base (`None` while disconnected).
    calibration_profiles: Option<ProfileList>,
    paused: bool,
    /// Auto-rule results that arrived while the wheel base was not connected yet (typically at
    /// logon: the wheel is detected before the SDK has connected). Replayed on connect; only the
    /// latest of each kind is kept.
    /// (game id, profile): dropped when that game stops or auto profile is turned off.
    deferred_profile: Option<(String, String)>,
    /// (wheel, calibration): dropped when that wheel goes or auto calibration is turned off.
    deferred_calibration: Option<(DeviceSignature, String)>,
    /// A failure that happened while a list was open; shown once no list is open.
    pending_frame: Option<OverlayModel>,
    /// Ticks until the result frame on screen has expired (a pending frame waits for it).
    status_ticks: u8,
    /// Changes sent to the worker and not answered yet, oldest first, with who asked for them
    /// (the worker answers in order).
    in_flight: VecDeque<(SelectorKind, String, Source)>,
    history: History,
    /// Changes are held back until then (see [`settle_of`]); `None`: no hold.
    hold_until: Option<Instant>,
    /// Time of the event being handled.
    now: Instant,
}

/// Tick period while something is on screen (countdown, frame timing).
pub const TICK: Duration = Duration::from_millis(100);

/// How long result frames stay on screen, in 100 ms ticks (the overlay hides them itself after
/// about 1 s / 2 s; a pending frame is shown after that).
const APPLIED_TICKS: u8 = 11;
const FAILED_TICKS: u8 = 21;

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
        let active_profile = active_calibration
            .as_deref()
            .and_then(|n| settings.calibrations.iter().find(|c| c.name == n))
            .map(|c| c.calibration_profile.clone());
        let history = History::load(hooks.history_path.clone());
        let now = Instant::now();
        // Startup counts like a connection: nothing changes in the first seconds.
        let settle = settle_of(&settings);
        let hold_until = (!settle.is_zero()).then(|| now + settle);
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
            active_profile,
            sent_profiles: HashMap::new(),
            calibration_profiles: None,
            paused: false,
            deferred_profile: None,
            deferred_calibration: None,
            pending_frame: None,
            status_ticks: 0,
            in_flight: VecDeque::new(),
            history,
            hold_until,
            now,
        };
        let changes = Arc::new(engine.history.list());
        engine.update_shared(|s| {
            s.history = changes;
            s.changes_held_until = hold_until;
        });
        engine.sync_watched_keys();
        engine
    }

    /// Run until `Shutdown` or until every sender is gone.
    ///
    /// Idle, the engine sleeps until an event arrives. Only while something is on screen (an
    /// open list, a result frame, a held-back failure) or changes are held back does it tick
    /// itself every [`TICK`] to drive the countdown, the frame timing and the end of the hold;
    /// nothing else wakes it up.
    pub fn run(mut self, events: Receiver<EngineEvent>) {
        // The startup hold needs ticks before any event arrives.
        let mut next_tick: Option<Instant> = self.needs_tick().then(|| Instant::now() + TICK);
        loop {
            let event = match next_tick {
                Some(due) => {
                    match events.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Ok(event) => Some(event),
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => None,
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match events.recv() {
                    Ok(event) => Some(event),
                    Err(_) => break,
                },
            };
            let now = Instant::now();
            if let Some(event) = event
                && !self.handle(event, now)
            {
                break;
            }
            if next_tick.is_some_and(|due| now >= due) {
                self.handle(EngineEvent::Tick, now);
                next_tick = None;
            }
            if self.needs_tick() {
                next_tick.get_or_insert(now + TICK);
            } else {
                next_tick = None;
            }
        }
        let _ = self.overlay.send(OverlayCmd::Hide);
    }

    /// Something time-driven is going on (countdown, frame timing).
    fn needs_tick(&self) -> bool {
        self.list_open()
            || self.status_ticks > 0
            || self.pending_frame.is_some()
            || self.hold_until.is_some()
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
        self.now = now;
        self.end_hold_if_due();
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
        // The user switched to the other button: whatever happens, the other list closes.
        self.selector(other).cancel();
        if !self.connected {
            self.fail(kind, "Wheel base not connected");
            return;
        }
        if let Some(wait) = self.hold_message() {
            self.fail(kind, &wait);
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
                    // The highlighted entry was active when the list opened. If something else
                    // was applied meanwhile (auto rule, the window), the user's pick still counts.
                    let picked = before
                        .as_ref()
                        .and_then(|m| m.items.get(m.highlight).cloned());
                    let (_, active_now) = self.items(kind);
                    match picked {
                        Some(name) if active_now.as_deref() != Some(name.as_str()) => {
                            self.apply_pick(kind, name, before);
                        }
                        _ => {
                            let _ = self.overlay.send(OverlayCmd::Hide);
                        }
                    }
                }
                Tick::Apply(name) => self.apply_pick(kind, name, before),
            }
        }
        // A failure held back while a list was open: show it once nothing else is on screen.
        if self.status_ticks > 0 {
            self.status_ticks -= 1;
        } else if !self.list_open()
            && let Some(frame) = self.pending_frame.take()
        {
            let _ = self.overlay.send(OverlayCmd::Show(frame));
            self.status_ticks = FAILED_TICKS;
        }
    }

    /// The list timed out on `name`: keep the list on screen without a countdown until the
    /// result arrives, and hold back pending frames meanwhile.
    fn apply_pick(&mut self, kind: SelectorKind, name: String, before: Option<OverlayModel>) {
        if let Some(mut model) = before {
            model.countdown_s = None;
            let _ = self.overlay.send(OverlayCmd::Show(model));
        }
        self.status_ticks = FAILED_TICKS;
        let action = match kind {
            SelectorKind::Profile => Action::ApplyProfile(name),
            SelectorKind::Calibration => Action::ApplyCalibration(name),
        };
        self.apply(action, Source::Button);
    }

    fn list_open(&self) -> bool {
        self.profile_sel.is_open() || self.calibration_sel.is_open()
    }

    // ------------------------------------------------------------------ the one apply path

    /// Selector timeouts, auto rules and the settings window all end up here.
    fn apply(&mut self, action: Action, source: Source) {
        match action {
            Action::ApplyProfile(name) => {
                if !self.connected {
                    self.fail(SelectorKind::Profile, "Wheel base not connected");
                    return;
                }
                if let Some(wait) = self.hold_message() {
                    self.fail(SelectorKind::Profile, &wait);
                    return;
                }
                self.update_shared(|s| s.applying = Some((SelectorKind::Profile, name.clone())));
                self.in_flight
                    .push_back((SelectorKind::Profile, name.clone(), source));
                let _ = self.vrs.send(VrsCmd::ApplyProfile(name));
            }
            Action::ApplyCalibration(name) => {
                if !self.connected {
                    self.fail(SelectorKind::Calibration, "Wheel base not connected");
                    return;
                }
                if let Some(wait) = self.hold_message() {
                    self.fail(SelectorKind::Calibration, &wait);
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
                let calibration_profile = cal.calibration_profile.clone();
                self.send_calibration(name, calibration_profile, source);
            }
        }
    }

    fn send_calibration(&mut self, name: String, calibration_profile: String, source: Source) {
        self.sent_profiles
            .insert(name.clone(), calibration_profile.clone());
        self.in_flight
            .push_back((SelectorKind::Calibration, name.clone(), source));
        self.update_shared(|s| s.applying = Some((SelectorKind::Calibration, name.clone())));
        let _ = self.vrs.send(VrsCmd::ApplyCalibration {
            name,
            calibration_profile,
        });
    }

    // ------------------------------------------------------------------ replies from the VRS worker

    fn on_vrs(&mut self, reply: VrsReply) {
        match reply {
            VrsReply::SdkProblem(problem) => {
                if let Some(why) = &problem {
                    tracing::warn!("VRS SDK unavailable, asking for the Config Tool path: {why}");
                }
                self.update_shared(|s| s.sdk_problem = problem);
            }
            VrsReply::Connection { connected } => {
                let was_connected = self.connected;
                self.connected = connected;
                if !connected {
                    self.profiles = None;
                    self.calibration_profiles = None;
                    // The device is gone: whatever the user was choosing cannot be applied.
                    self.cancel_selectors();
                    self.in_flight.clear();
                }
                if connected && !was_connected {
                    // Auto-rule results that waited for the connection wait for the hold too.
                    self.start_hold();
                    if self.hold_until.is_none() {
                        self.replay_deferred();
                    }
                }
                if !connected {
                    self.end_hold();
                }
                self.update_shared(|s| {
                    s.vrs_connected = connected;
                    if !connected {
                        s.profiles = None;
                        s.calibration_profiles = None;
                        s.applying = None;
                    }
                });
            }
            // The worker re-reads the list after a change: only then is the new active entry
            // known, so that is when a change counts as done.
            VrsReply::Profiles(Ok(list)) => {
                self.profiles = Some(list.clone());
                self.update_shared(|s| {
                    s.profiles = Some(list);
                    clear_applying(s, SelectorKind::Profile);
                });
            }
            VrsReply::Profiles(Err(e)) => {
                tracing::warn!("reading profiles failed: {e}");
                self.update_shared(|s| {
                    s.status = Some(format!("Reading profiles failed: {e}"));
                    clear_applying(s, SelectorKind::Profile);
                });
            }
            VrsReply::CalibrationProfiles(Ok(list)) => {
                self.calibration_profiles = Some(list.clone());
                self.update_shared(|s| {
                    s.calibration_profiles = Some(list);
                    clear_applying(s, SelectorKind::Calibration);
                });
                self.resync_active_calibration();
            }
            VrsReply::CalibrationProfiles(Err(e)) => {
                tracing::warn!("reading calibration profiles failed: {e}");
                self.update_shared(|s| {
                    s.status = Some(format!("Reading calibration profiles failed: {e}"));
                    clear_applying(s, SelectorKind::Calibration);
                });
            }
            VrsReply::ProfileApplied { name, result } => {
                let source = self.take_source(SelectorKind::Profile, &name);
                match result {
                    Ok(changed) => self.succeed(SelectorKind::Profile, &name, changed, &source),
                    Err(e) => {
                        self.update_shared(|s| clear_applying(s, SelectorKind::Profile));
                        self.record(SelectorKind::Profile, &name, &source, Some(e.clone()));
                        self.fail(
                            SelectorKind::Profile,
                            &format!("Profile change failed: {e}"),
                        );
                    }
                }
            }
            VrsReply::CalibrationApplied { name, result } => {
                let source = self.take_source(SelectorKind::Calibration, &name);
                if result.is_err() {
                    self.update_shared(|s| clear_applying(s, SelectorKind::Calibration));
                }
                let sent = self.sent_profiles.remove(&name);
                match result {
                    Ok(changed) => {
                        let profile = sent.or_else(|| {
                            self.settings
                                .calibrations
                                .iter()
                                .find(|c| c.name == name)
                                .map(|c| c.calibration_profile.clone())
                        });
                        // The device now has this profile selected, even before the worker's
                        // refresh arrives (a settings change in between must not undo it).
                        if let Some(p) = &profile {
                            self.mark_device_calibration_profile(p);
                        }
                        self.set_active(profile.map(|p| (name.clone(), p)));
                        self.succeed(SelectorKind::Calibration, &name, changed, &source);
                    }
                    Err(e) => {
                        self.record(SelectorKind::Calibration, &name, &source, Some(e.clone()));
                        self.fail(
                            SelectorKind::Calibration,
                            &format!("Calibration change failed: {e}"),
                        );
                    }
                }
            }
        }
    }

    /// Which calibration is active is decided by the calibration profile selected on the device:
    /// * the remembered calibration stays active while the device has the profile it was applied
    ///   with (this also covers one applied from the window before it was saved);
    /// * otherwise the saved calibration that uses the device's profile is active (or none);
    /// * until the device has reported its calibration profiles, the remembered one is kept.
    fn resync_active_calibration(&mut self) {
        let Some(list) = self.calibration_profiles.as_ref() else {
            return;
        };
        let derived = match list.current_name() {
            None => None,
            Some(on_device) => {
                if self.active_calibration.is_some()
                    && self.active_profile.as_deref() == Some(on_device)
                {
                    return;
                }
                self.settings
                    .calibrations
                    .iter()
                    .find(|c| c.calibration_profile == on_device)
                    .map(|c| (c.name.clone(), c.calibration_profile.clone()))
            }
        };
        self.set_active(derived);
    }

    /// Reflect a successful selection in the device list we hold (and the window's copy).
    fn mark_device_calibration_profile(&mut self, profile: &str) {
        let index = self
            .calibration_profiles
            .as_ref()
            .and_then(|l| l.names.iter().position(|n| n == profile));
        if let (Some(list), Some(i)) = (self.calibration_profiles.as_mut(), index) {
            list.current = i;
            let list = list.clone();
            self.update_shared(|s| s.calibration_profiles = Some(list));
        }
    }

    // ------------------------------------------------------------------ settle hold

    /// The wheel base just connected: hold changes back for [`settle_of`].
    fn start_hold(&mut self) {
        let settle = settle_of(&self.settings);
        if settle.is_zero() {
            return;
        }
        let until = self.now + settle;
        tracing::info!(
            "wheel base connected: no changes for {} s",
            settle.as_secs()
        );
        self.hold_until = Some(until);
        self.update_shared(|s| s.changes_held_until = Some(until));
    }

    fn end_hold(&mut self) {
        if self.hold_until.take().is_some() {
            self.update_shared(|s| s.changes_held_until = None);
        }
    }

    /// End the hold once its time is up, then apply what auto rules decided meanwhile.
    fn end_hold_if_due(&mut self) {
        if self.hold_until.is_some_and(|until| self.now >= until) {
            self.end_hold();
            if self.connected {
                tracing::info!("wheel base settled: changes allowed");
                self.replay_deferred();
            }
        }
    }

    /// While changes are held back: what to tell the user.
    fn hold_message(&self) -> Option<String> {
        let left = self.hold_until?.checked_duration_since(self.now)?;
        if left.is_zero() {
            return None;
        }
        Some(format!(
            "Wheel base just connected: wait {} s",
            left.as_secs_f32().ceil() as u64
        ))
    }

    /// Apply what auto rules decided while the wheel base was not connected (or during the
    /// hold after it connected).
    fn replay_deferred(&mut self) {
        let profile = self.deferred_profile.take();
        let calibration = self.deferred_calibration.take();
        if self.paused {
            return;
        }
        if let Some((game_id, profile)) = profile
            && self.settings.auto_profile.enabled
        {
            tracing::info!("applying the deferred auto profile '{profile}'");
            let why = self.game_started_reason(&game_id);
            self.apply(Action::ApplyProfile(profile), Source::Auto(why));
        }
        if let Some((wheel, calibration)) = calibration
            && self.settings.auto_calibration.enabled
        {
            tracing::info!("applying the deferred auto calibration '{calibration}'");
            let why = wheel_connected_reason(&wheel);
            self.apply(Action::ApplyCalibration(calibration), Source::Auto(why));
        }
    }

    /// Set the active calibration (name, calibration profile); persists the name to `state.json`.
    fn set_active(&mut self, active: Option<(String, String)>) {
        let (name, profile) = match active {
            Some((n, p)) => (Some(n), Some(p)),
            None => (None, None),
        };
        self.active_profile = profile;
        if name == self.active_calibration {
            return;
        }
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
        // A deferred action whose reason is gone must not be applied later.
        match event {
            DetectEvent::GameStopped { game_id }
                if self
                    .deferred_profile
                    .as_ref()
                    .is_some_and(|(g, _)| g == game_id) =>
            {
                self.deferred_profile = None;
            }
            DetectEvent::WheelDisconnected(wheel)
                if self
                    .deferred_calibration
                    .as_ref()
                    .is_some_and(|(w, _)| signature::matches(w, wheel)) =>
            {
                self.deferred_calibration = None;
            }
            _ => {}
        }
        // Always feed the rules so they know what is running; paused only drops the actions.
        let actions = crate::auto::rules::on_event(&mut self.rules, event, &self.settings);
        if self.paused {
            return;
        }
        for action in actions {
            tracing::info!(?action, "auto rule");
            if self.connected && self.hold_until.is_none() {
                let why = match event {
                    DetectEvent::GameStarted { game_id } => self.game_started_reason(game_id),
                    DetectEvent::WheelConnected(wheel) => wheel_connected_reason(wheel),
                    _ => "Auto rule".to_string(),
                };
                self.apply(action, Source::Auto(why));
                continue;
            }
            // Not connected yet (logon), unplugged, or just connected (hold): apply as soon as it
            // connects and the hold is over.
            match (action, event) {
                (Action::ApplyProfile(p), DetectEvent::GameStarted { game_id }) => {
                    self.deferred_profile = Some((game_id.clone(), p));
                }
                (Action::ApplyCalibration(c), DetectEvent::WheelConnected(wheel)) => {
                    self.deferred_calibration = Some((wheel.clone(), c));
                }
                (action, _) => tracing::debug!(?action, "auto action dropped: not connected"),
            }
        }
    }

    fn on_ui(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::RefreshLists => {
                let _ = self.vrs.send(VrsCmd::Refresh);
            }
            UiCommand::ApplyProfileNow(name) => {
                self.apply(Action::ApplyProfile(name), Source::Window);
            }
            UiCommand::ApplyCalibrationNow {
                name,
                calibration_profile,
            } => {
                if !self.connected {
                    self.fail(SelectorKind::Calibration, "Wheel base not connected");
                } else if let Some(wait) = self.hold_message() {
                    self.fail(SelectorKind::Calibration, &wait);
                } else {
                    self.send_calibration(name, calibration_profile, Source::Window);
                }
            }
            UiCommand::SetPaused(paused) => {
                self.paused = paused;
                if paused {
                    self.cancel_selectors();
                    self.deferred_profile = None;
                    self.deferred_calibration = None;
                }
                self.update_shared(|s| s.paused = paused);
            }
        }
    }

    fn on_settings(&mut self, mut settings: Settings) {
        for fix in settings.sanitize() {
            tracing::warn!("settings value out of range, using {fix}");
        }
        let timeout = timeout_of(&settings);
        self.profile_sel.set_timeout(timeout);
        self.calibration_sel.set_timeout(timeout);
        // A new Config Tool path may make the SDK loadable: try now instead of waiting.
        if settings.general.config_tool_exe != self.settings.general.config_tool_exe
            && !self.connected
        {
            let _ = self.vrs.send(VrsCmd::Reconnect);
        }
        if settings.overlay != self.settings.overlay {
            let _ = self
                .overlay
                .send(OverlayCmd::Reconfigure(settings.overlay.clone()));
        }
        self.settings = settings;
        (self.hooks.settings_changed)();
        self.sync_watched_keys();
        if !self.settings.auto_profile.enabled {
            self.deferred_profile = None;
        }
        if !self.settings.auto_calibration.enabled {
            self.deferred_calibration = None;
        }
        // The window publishes its whole draft, which already holds every calibration it applied.
        // So an active name that is missing now was renamed or deleted: follow it by its profile.
        if let Some(name) = self.active_calibration.clone()
            && !self.settings.calibrations.iter().any(|c| c.name == name)
        {
            let by_profile = self.active_profile.as_deref().and_then(|p| {
                self.settings
                    .calibrations
                    .iter()
                    .find(|c| c.calibration_profile == p)
                    .map(|c| (c.name.clone(), c.calibration_profile.clone()))
            });
            self.set_active(by_profile);
        }
        self.resync_active_calibration();
    }

    // ------------------------------------------------------------------ feedback

    /// History text for an auto profile: `iRacing started`.
    fn game_started_reason(&self, game_id: &str) -> String {
        let game = self
            .settings
            .auto_profile
            .games
            .iter()
            .find(|g| g.id == game_id)
            .map_or(game_id, |g| g.name.as_str());
        format!("{game} started")
    }

    /// Who asked for the change the worker just answered (the oldest one in flight for it).
    fn take_source(&mut self, kind: SelectorKind, name: &str) -> Source {
        self.in_flight
            .iter()
            .position(|(k, n, _)| *k == kind && n == name)
            .and_then(|i| self.in_flight.remove(i))
            .map_or(Source::Window, |(_, _, source)| source)
    }

    /// Add a change (or a failed one) to the history and publish it.
    fn record(&mut self, kind: SelectorKind, name: &str, source: &Source, error: Option<String>) {
        self.history
            .push(HistoryEntry::now(kind, name, source, error));
        let changes = Arc::new(self.history.list());
        self.update_shared(|s| s.history = changes);
    }

    /// The worker confirmed a change. `changed == false`: the entry was already active, so
    /// nothing was written; an auto rule then stays silent (no frame, no speech, no history),
    /// while a button or the window still gets its confirmation.
    fn succeed(&mut self, kind: SelectorKind, name: &str, changed: bool, source: &Source) {
        if !changed && source.is_auto() {
            tracing::info!(
                "{} '{name}' already active ({}): nothing to change",
                kind.title(),
                source.describe()
            );
            self.update_shared(|s| s.status = None);
            return;
        }
        if changed {
            tracing::info!("{} '{name}' applied", kind.title());
            self.record(kind, name, source, None);
        } else {
            tracing::info!("{} '{name}' was already active", kind.title());
        }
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
    /// about 1 s (applied) or 2 s (failed). While the user is choosing from an open list (an auto
    /// rule or the window applied something meanwhile), the list stays and no frame is shown.
    fn status_frame(&mut self, kind: SelectorKind, status: OverlayStatus) {
        let failed = matches!(status, OverlayStatus::Failed(_));
        let frame = OverlayModel {
            title: kind.title().to_owned(),
            status,
            ..OverlayModel::default()
        };
        if self.list_open() {
            // Successes are not worth interrupting for; failures are shown after the list.
            if failed {
                self.pending_frame = Some(frame);
            }
            return;
        }
        self.status_ticks = if failed { FAILED_TICKS } else { APPLIED_TICKS };
        let _ = self.overlay.send(OverlayCmd::Show(frame));
    }

    fn update_shared(&self, f: impl FnOnce(&mut SharedState)) {
        let mut guard = self
            .shared
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut guard);
        drop(guard);
        (self.hooks.shared_changed)();
    }
}

/// History text for an auto calibration: `Ascher F28 connected` (or its VID:PID).
fn wheel_connected_reason(wheel: &DeviceSignature) -> String {
    let label = wheel
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map_or_else(
            || format!("{}:{}", wheel.vid.to_uppercase(), wheel.pid.to_uppercase()),
            str::to_owned,
        );
    format!("{label} connected")
}

/// The change of this kind in flight is done (or failed).
fn clear_applying(s: &mut SharedState, kind: SelectorKind) {
    if s.applying.as_ref().is_some_and(|(k, _)| *k == kind) {
        s.applying = None;
    }
}

fn timeout_of(settings: &Settings) -> Duration {
    Duration::from_millis(u64::from(settings.general.selection_timeout_ms))
}

/// After startup and after the wheel base connects, no profile or calibration is changed for
/// this long (`general.settle_delay_s`; zero: no hold): the wheel base settles first. Auto-rule
/// results wait and are applied when it ends; button presses and the window's requests are
/// refused meanwhile. A changed value applies from the next hold on.
fn settle_of(settings: &Settings) -> Duration {
    Duration::from_secs(u64::from(settings.general.settle_delay_s))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use super::*;
    use crate::core::{
        history::Mode,
        settings::{Binding, CalibrationRule, DEFAULT_SETTLE_DELAY_S, ProfileRule},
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
        repaints: Arc<AtomicUsize>,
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
                    calibration_profile: "F28 rim".into(),
                },
                Calibration {
                    name: "Formula rim".into(),
                    calibration_profile: "Formula rim".into(),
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

    /// The default hold after startup / connection.
    const SETTLE: Duration = Duration::from_secs(DEFAULT_SETTLE_DELAY_S as u64);

    fn rig_with(mut settings: Settings) -> Rig {
        // Most tests are about what happens once the wheel base has settled.
        settings.general.settle_delay_s = 0;
        rig_full(settings)
    }

    /// With the default hold after startup / connection ([`SETTLE`]).
    fn rig_settling(settings: Settings) -> Rig {
        assert_eq!(settings.general.settle_delay_s, DEFAULT_SETTLE_DELAY_S);
        rig_full(settings)
    }

    fn rig_full(settings: Settings) -> Rig {
        let (vrs_tx, vrs) = crossbeam_channel::unbounded();
        let (overlay_tx, overlay) = crossbeam_channel::unbounded();
        let shared = Arc::new(RwLock::new(SharedState::default()));
        let spoken = Arc::new(Mutex::new(Vec::new()));
        let capturing = Arc::new(AtomicBool::new(false));
        let watched = Arc::new(Mutex::new(Vec::new()));
        let repaints = Arc::new(AtomicUsize::new(0));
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
            history_path: None,
            watch_keys: {
                let w = watched.clone();
                Box::new(move |k| *w.lock().unwrap() = k.to_vec())
            },
            settings_changed: Box::new(|| {}),
            shared_changed: {
                let n = repaints.clone();
                Box::new(move || {
                    n.fetch_add(1, Ordering::SeqCst);
                })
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
            repaints,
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
    fn calibration_selection_applies_the_stored_calibration_profile() {
        let mut r = rig();
        r.press(8, Duration::ZERO);
        r.press(8, Duration::from_secs(1)); // Formula rim
        r.tick(Duration::from_secs(1) + T);
        let cmds = r.vrs_cmds();
        let [
            VrsCmd::ApplyCalibration {
                name,
                calibration_profile,
            },
        ] = &cmds[..]
        else {
            panic!("{cmds:?}")
        };
        assert_eq!(name, "Formula rim");
        assert_eq!(calibration_profile, "Formula rim");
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
    fn sdk_problem_is_shown_until_it_clears() {
        let mut r = rig();
        r.engine
            .on_vrs(VrsReply::SdkProblem(Some("Config Tool not found".into())));
        assert_eq!(
            r.shared.read().unwrap().sdk_problem.as_deref(),
            Some("Config Tool not found")
        );
        r.engine.on_vrs(VrsReply::SdkProblem(None));
        assert_eq!(r.shared.read().unwrap().sdk_problem, None);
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
    fn profile_applied_shows_status_and_speaks() {
        let mut s = settings();
        s.general.speak = true;
        let mut r = rig_with(s);
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Ok(true),
        });
        let m = r.last_model().unwrap();
        assert_eq!(m.status, OverlayStatus::Applied("GT3".into()));
        assert_eq!(r.spoken.lock().unwrap().as_slice(), ["Profile GT3"]);
        assert!(
            r.vrs_cmds().is_empty(),
            "a profile change sends nothing else"
        );
    }

    #[test]
    fn calibration_applied_updates_active_state_and_overlay() {
        let mut r = rig();
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Ok(true),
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
        assert!(r.vrs_cmds().is_empty());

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
        r.engine
            .apply(Action::ApplyCalibration("Ghost".into()), Source::Window);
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
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "F28".into(),
                calibration_profile: "F28 rim".into(),
            }),
            r.t0,
        );
        let cmds = r.vrs_cmds();
        assert!(
            matches!(
                &cmds[..],
                [
                    VrsCmd::Refresh,
                    VrsCmd::ApplyProfile(_),
                    VrsCmd::ApplyCalibration { .. }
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

    #[test]
    fn auto_actions_before_the_wheel_base_connects_are_applied_on_connect() {
        let mut s = settings();
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "Formula rim".into(),
        });
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "iracing".into(),
            profile: "Hypercar".into(),
        });
        let mut r = rig_with(s);
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        r.overlay_cmds();
        // Logon: the wheel and the game are detected before the SDK has connected.
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            r.t0,
        );
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::GameStarted {
                game_id: "iracing".into(),
            }),
            r.t0,
        );
        assert!(r.vrs_cmds().is_empty(), "nothing can be applied yet");
        assert!(r.overlay_cmds().is_empty(), "and no failure is shown");

        r.engine.on_vrs(VrsReply::Connection { connected: true });
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [
                VrsCmd::ApplyProfile(p),
                VrsCmd::ApplyCalibration { name, .. }
            ] if p == "Hypercar" && name == "Formula rim"),
            "{cmds:?}"
        );
        // Only once.
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        r.engine.on_vrs(VrsReply::Connection { connected: true });
        assert!(r.vrs_cmds().is_empty());
    }

    fn held_until(r: &Rig) -> Option<Instant> {
        r.shared.read().unwrap().changes_held_until
    }

    #[test]
    fn nothing_changes_in_the_first_seconds_after_the_wheel_base_connects() {
        let mut r = rig_settling(settings());
        assert!(held_until(&r).is_some(), "the window is told to wait");
        r.overlay_cmds();

        // A button press says why nothing opens.
        r.press(7, Duration::from_secs(1));
        let m = r.last_model().expect("a frame is shown");
        let wait = format!("wait {} s", SETTLE.as_secs() - 1);
        assert!(
            matches!(&m.status, OverlayStatus::Failed(why) if why.contains(&wait)),
            "{:?}",
            m.status
        );
        assert!(m.items.is_empty(), "no list opens");
        // The window's requests are refused too.
        let at = r.t0 + Duration::from_secs(2);
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyProfileNow("Rally".into())),
            at,
        );
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "F28".into(),
                calibration_profile: "F28 rim".into(),
            }),
            at,
        );
        assert!(r.vrs_cmds().is_empty(), "nothing is sent to the wheel base");
        assert!(r.engine.needs_tick(), "the engine wakes up to end the hold");

        // Once the hold is over, switching works again.
        r.tick(SETTLE);
        assert_eq!(held_until(&r), None);
        r.press(7, SETTLE + Duration::from_millis(100));
        assert_eq!(
            r.last_model().unwrap().items,
            ["GT3", "Formula", "Hypercar"]
        );
    }

    #[test]
    fn auto_rules_wait_for_the_end_of_the_hold() {
        let mut s = settings();
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "Formula rim".into(),
        });
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "iracing".into(),
            profile: "Hypercar".into(),
        });
        let mut r = rig_settling(s);
        r.overlay_cmds();
        let at = r.t0 + Duration::from_secs(1);
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            at,
        );
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::GameStarted {
                game_id: "iracing".into(),
            }),
            at,
        );
        r.tick(Duration::from_secs(3));
        assert!(r.vrs_cmds().is_empty(), "held back");
        assert!(r.overlay_cmds().is_empty(), "without a failure on screen");

        r.tick(SETTLE);
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [
                VrsCmd::ApplyProfile(p),
                VrsCmd::ApplyCalibration { name, .. }
            ] if p == "Hypercar" && name == "Formula rim"),
            "{cmds:?}"
        );
    }

    #[test]
    fn every_reconnection_starts_a_new_hold() {
        let mut r = rig_settling(settings());
        r.tick(SETTLE);
        assert_eq!(held_until(&r), None);

        let gone = r.t0 + SETTLE + Duration::from_secs(1);
        r.engine.handle(
            EngineEvent::Vrs(VrsReply::Connection { connected: false }),
            gone,
        );
        let back = SETTLE + Duration::from_secs(5);
        r.engine.handle(
            EngineEvent::Vrs(VrsReply::Connection { connected: true }),
            r.t0 + back,
        );
        assert_eq!(held_until(&r), Some(r.t0 + back + SETTLE));
        r.overlay_cmds();
        r.press(7, back + Duration::from_secs(2));
        let wait = format!("wait {} s", SETTLE.as_secs() - 2);
        assert!(matches!(
            &r.last_model().unwrap().status,
            OverlayStatus::Failed(why) if why.contains(&wait)
        ));

        // Unplugged during the hold: the hold ends with the connection.
        r.engine.handle(
            EngineEvent::Vrs(VrsReply::Connection { connected: false }),
            r.t0 + back + Duration::from_secs(3),
        );
        assert_eq!(held_until(&r), None);
        assert_eq!(r.engine.hold_until, None);
    }

    #[test]
    fn the_hold_lasts_as_long_as_configured() {
        let mut s = settings();
        s.general.settle_delay_s = 3;
        let mut r = rig_full(s);
        r.overlay_cmds();
        r.press(7, Duration::from_secs(1));
        assert!(matches!(
            &r.last_model().unwrap().status,
            OverlayStatus::Failed(why) if why.contains("wait 2 s")
        ));
        r.tick(Duration::from_secs(3));
        assert_eq!(held_until(&r), None);

        // A changed value applies from the next connection on.
        let mut s = settings();
        s.general.settle_delay_s = 7;
        r.engine.handle(
            EngineEvent::SettingsChanged(Box::new(s)),
            r.t0 + Duration::from_secs(4),
        );
        let back = r.t0 + Duration::from_secs(6);
        r.engine.handle(
            EngineEvent::Vrs(VrsReply::Connection { connected: false }),
            r.t0 + Duration::from_secs(5),
        );
        r.engine.handle(
            EngineEvent::Vrs(VrsReply::Connection { connected: true }),
            back,
        );
        assert_eq!(held_until(&r), Some(back + Duration::from_secs(7)));
    }

    fn device_calibration_profiles(current: usize) -> VrsReply {
        VrsReply::CalibrationProfiles(Ok(ProfileList {
            current,
            names: vec!["F28 rim".into(), "Formula rim".into(), "GT rim".into()],
        }))
    }

    #[test]
    fn the_active_calibration_follows_the_device() {
        let mut r = rig();
        // The app remembers F28, but the device has "Formula rim" selected (changed in the
        // Config Tool, or a stale state.json).
        r.engine.on_vrs(device_calibration_profiles(1));
        assert_eq!(r.engine.active_calibration.as_deref(), Some("Formula rim"));
        assert_eq!(
            r.shared.read().unwrap().active_calibration.as_deref(),
            Some("Formula rim")
        );
        // So F28 can be selected and applied from the wheel again.
        r.press(8, Duration::ZERO);
        assert_eq!(
            r.last_model().unwrap().highlight,
            1,
            "Formula rim is active"
        );
        r.press(8, Duration::from_secs(1)); // wraps to F28
        r.tick(Duration::from_secs(1) + T);
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [VrsCmd::ApplyCalibration { name, .. }] if name == "F28"),
            "{cmds:?}"
        );

        // A device profile that no calibration refers to: nothing is active.
        r.engine.on_vrs(device_calibration_profiles(2));
        assert_eq!(r.engine.active_calibration, None);
    }

    #[test]
    fn renaming_the_active_calibration_keeps_it_active() {
        let mut r = rig();
        let mut s = settings();
        s.calibrations[0].name = "F28 renamed".into();
        s.calibration_list[0] = "F28 renamed".into();
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s)), r.t0);
        assert_eq!(r.engine.active_calibration.as_deref(), Some("F28 renamed"));
        assert_eq!(
            r.shared.read().unwrap().active_calibration.as_deref(),
            Some("F28 renamed")
        );
    }

    #[test]
    fn a_result_never_closes_a_list_the_user_is_choosing_from() {
        let mut r = rig();
        r.press(7, Duration::ZERO);
        r.press(7, Duration::from_secs(1)); // Hypercar
        r.overlay_cmds();
        // An auto rule's profile change finishes meanwhile.
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Ok(true),
        });
        assert!(r.overlay_cmds().is_empty(), "the open list stays on screen");
        r.tick(Duration::from_secs(1) + T);
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [VrsCmd::ApplyProfile(n)] if n == "Hypercar"),
            "the user's choice is still applied: {cmds:?}"
        );
    }

    #[test]
    fn apply_now_uses_the_calibration_profile_sent_by_the_window() {
        let mut r = rig();
        // "Brand new" is not in the engine's settings yet (not saved).
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "Brand new".into(),
                calibration_profile: "GT rim".into(),
            }),
            r.t0,
        );
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [VrsCmd::ApplyCalibration { name, calibration_profile }]
                if name == "Brand new" && calibration_profile == "GT rim"),
            "{cmds:?}"
        );
    }

    #[test]
    fn a_pick_counts_even_if_something_else_was_applied_meanwhile() {
        let mut r = rig();
        r.press(8, Duration::ZERO); // calibration list, F28 (active) highlighted
        // An auto rule switches to "Formula rim" while the list is open.
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Ok(true),
        });
        r.vrs_cmds();
        // The user keeps F28 highlighted and waits: F28 is no longer active, so apply it.
        r.tick(T);
        let cmds = r.vrs_cmds();
        assert!(
            matches!(&cmds[..], [VrsCmd::ApplyCalibration { name, .. }] if name == "F28"),
            "{cmds:?}"
        );
    }

    fn disconnected_rig_with_auto_rules() -> Rig {
        let mut s = settings();
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "Formula rim".into(),
        });
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "iracing".into(),
            profile: "Hypercar".into(),
        });
        let mut r = rig_with(s);
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        r
    }

    #[test]
    fn pausing_drops_deferred_auto_actions() {
        let mut r = disconnected_rig_with_auto_rules();
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            r.t0,
        );
        r.engine
            .handle(EngineEvent::Ui(UiCommand::SetPaused(true)), r.t0);
        r.engine.on_vrs(VrsReply::Connection { connected: true });
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn deferred_actions_are_dropped_when_their_reason_is_gone() {
        let mut r = disconnected_rig_with_auto_rules();
        let game = |started: bool| {
            let game_id = "iracing".to_string();
            EngineEvent::Detect(if started {
                DetectEvent::GameStarted { game_id }
            } else {
                DetectEvent::GameStopped { game_id }
            })
        };
        r.engine.handle(game(true), r.t0);
        r.engine.handle(game(false), r.t0);
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            r.t0,
        );
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelDisconnected(wheel())),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::Connection { connected: true });
        assert!(
            r.vrs_cmds().is_empty(),
            "game quit and wheel unplugged meanwhile"
        );

        // Auto calibration turned off while the action waits.
        let mut r = disconnected_rig_with_auto_rules();
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            r.t0,
        );
        let mut s = r.engine.settings.clone();
        s.auto_calibration.enabled = false;
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s)), r.t0);
        r.engine.on_vrs(VrsReply::Connection { connected: true });
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn an_unsaved_calibration_applied_from_the_window_stays_active() {
        let mut r = rig();
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "Brand new".into(),
                calibration_profile: "GT rim".into(),
            }),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Brand new".into(),
            result: Ok(true),
        });
        // The worker's refresh arrives before the window has saved "Brand new".
        r.engine.on_vrs(device_calibration_profiles(2));
        assert_eq!(r.engine.active_calibration.as_deref(), Some("Brand new"));
        // Then the settings with "Brand new" arrive: still active.
        let mut s = settings();
        s.calibrations.push(crate::core::types::Calibration {
            name: "Brand new".into(),
            calibration_profile: "GT rim".into(),
        });
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s)), r.t0);
        assert_eq!(r.engine.active_calibration.as_deref(), Some("Brand new"));
    }

    #[test]
    fn a_failure_while_a_list_is_open_is_shown_when_it_closes() {
        let mut r = rig();
        r.press(7, Duration::ZERO); // profile list open, active entry highlighted
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Err("refused".into()),
        });
        r.overlay_cmds();
        r.tick(T); // the list closes without applying anything
        let last = r.last_model().expect("the held-back failure is shown");
        assert_eq!(last.title, "Calibration");
        assert!(matches!(last.status, OverlayStatus::Failed(ref t) if t.contains("refused")));
    }

    #[test]
    fn an_apply_is_not_undone_by_a_settings_change_before_the_refresh() {
        let mut r = rig();
        r.engine.on_vrs(device_calibration_profiles(0)); // device on "F28 rim"
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "Formula rim".into(),
                calibration_profile: "Formula rim".into(),
            }),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Ok(true),
        });
        // The window autosaves before the worker's refresh arrives (or the refresh fails).
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(settings())), r.t0);
        assert_eq!(r.engine.active_calibration.as_deref(), Some("Formula rim"));
        let shared = r.shared.read().unwrap();
        assert_eq!(
            shared
                .calibration_profiles
                .as_ref()
                .and_then(|l| l.current_name()),
            Some("Formula rim")
        );
    }

    #[test]
    fn an_edited_calibration_applied_before_saving_stays_active() {
        let mut r = rig();
        // F28 is saved with "F28 rim"; the window sends its edited profile "GT rim".
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "F28".into(),
                calibration_profile: "GT rim".into(),
            }),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "F28".into(),
            result: Ok(true),
        });
        r.engine.on_vrs(device_calibration_profiles(2)); // device on "GT rim"
        assert_eq!(r.engine.active_calibration.as_deref(), Some("F28"));
    }

    #[test]
    fn an_unsaved_calibration_deleted_before_saving_is_not_kept_active() {
        let mut r = rig();
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "Brand new".into(),
                calibration_profile: "Formula rim".into(),
            }),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Brand new".into(),
            result: Ok(true),
        });
        // The draft that arrives no longer has "Brand new": follow its profile.
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(settings())), r.t0);
        assert_eq!(r.engine.active_calibration.as_deref(), Some("Formula rim"));
    }

    #[test]
    fn a_pending_failure_does_not_cover_the_applying_frame() {
        let mut r = rig();
        r.press(7, Duration::ZERO);
        r.press(7, Duration::from_secs(1)); // Hypercar
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Err("refused".into()),
        });
        r.overlay_cmds();
        r.tick(Duration::from_secs(1) + T); // applies Hypercar
        let frames = r.overlay_cmds();
        assert!(
            !frames.iter().any(|c| matches!(c,
                OverlayCmd::Show(m) if matches!(m.status, OverlayStatus::Failed(_)))),
            "the list stays while Hypercar is being applied: {frames:?}"
        );
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "Hypercar".into(),
            result: Ok(true),
        });
        assert_eq!(
            r.last_model().unwrap().status,
            OverlayStatus::Applied("Hypercar".into())
        );
        // After the applied frame has had its time, the held-back failure is shown.
        for i in 1..=APPLIED_TICKS + 1 {
            r.tick(Duration::from_secs(1) + T + Duration::from_millis(100 * u64::from(i)));
        }
        assert!(r.overlay_cmds().iter().any(|c| matches!(c,
            OverlayCmd::Show(m) if matches!(m.status, OverlayStatus::Failed(_)))));
    }

    #[test]
    fn settings_arriving_at_runtime_are_sanitized() {
        let mut r = rig();
        let mut s = settings();
        s.general.selection_timeout_ms = 0;
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s)), r.t0);
        r.press(7, Duration::ZERO);
        r.tick(Duration::from_millis(100));
        assert!(r.engine.profile_sel.is_open(), "500 ms minimum, still open");
    }

    #[test]
    fn idle_needs_no_tick_but_an_open_list_does() {
        let mut r = rig();
        assert!(!r.engine.needs_tick(), "nothing on screen: sleep");
        r.press(7, Duration::ZERO);
        assert!(r.engine.needs_tick(), "countdown running");
        r.tick(T); // one press, timeout: closes without applying
        assert!(!r.engine.needs_tick(), "closed: sleep again");

        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Ok(true),
        });
        assert!(r.engine.needs_tick(), "a result frame is showing");
        for i in 1..=APPLIED_TICKS {
            r.tick(T + Duration::from_millis(100 * u64::from(i)));
        }
        assert!(!r.engine.needs_tick(), "frame expired: sleep again");
    }

    #[test]
    fn run_ticks_itself_while_a_list_is_open() {
        let mut s = settings();
        s.general.selection_timeout_ms = 500;
        let Rig { engine, vrs, .. } = rig_with(s);
        let (tx, rx) = crossbeam_channel::unbounded();
        let worker = std::thread::spawn(move || engine.run(rx));
        let press = || {
            EngineEvent::Input(InputEvent::ButtonDown {
                device: wheel(),
                button: 7,
            })
        };
        tx.send(press()).unwrap(); // opens on the active profile (Formula)
        tx.send(press()).unwrap(); // Hypercar
        // No Tick events are sent: the engine must time the 500 ms selection itself.
        let cmd = vrs
            .recv_timeout(Duration::from_secs(3))
            .expect("applied after the timeout");
        assert!(
            matches!(cmd, VrsCmd::ApplyProfile(ref n) if n == "Hypercar"),
            "{cmd:?}"
        );
        tx.send(EngineEvent::Shutdown).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn a_new_config_tool_path_triggers_a_reconnect_while_offline() {
        let mut r = rig();
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        let mut s = settings();
        s.general.config_tool_exe = Some(r"D:\VRS\DirectForce Config tool.exe".into());
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s.clone())), r.t0);
        assert!(matches!(r.vrs_cmds()[..], [VrsCmd::Reconnect]));
        // Same path again: nothing.
        r.engine
            .handle(EngineEvent::SettingsChanged(Box::new(s)), r.t0);
        assert!(r.vrs_cmds().is_empty());
    }

    #[test]
    fn a_change_is_applying_until_the_worker_reports_the_new_list() {
        let mut r = rig();
        let before = r.repaints.load(Ordering::SeqCst);
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyProfileNow("Rally".into())),
            r.t0,
        );
        assert_eq!(
            r.shared.read().unwrap().applying,
            Some((SelectorKind::Profile, "Rally".into()))
        );
        assert!(
            r.repaints.load(Ordering::SeqCst) > before,
            "the window repaints"
        );

        // Applied, but the new active entry is only known with the list that follows.
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "Rally".into(),
            result: Ok(true),
        });
        assert!(r.shared.read().unwrap().applying.is_some());
        r.engine.on_vrs(VrsReply::Profiles(Ok(ProfileList {
            current: 3,
            names: vec![
                "GT3".into(),
                "Formula".into(),
                "Hypercar".into(),
                "Rally".into(),
            ],
        })));
        assert_eq!(r.shared.read().unwrap().applying, None);

        // A failure ends it at once.
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyCalibrationNow {
                name: "F28".into(),
                calibration_profile: "F28 rim".into(),
            }),
            r.t0,
        );
        assert!(r.shared.read().unwrap().applying.is_some());
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "F28".into(),
            result: Err("boom".into()),
        });
        assert_eq!(r.shared.read().unwrap().applying, None);

        // Going offline ends it too.
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyProfileNow("GT3".into())),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        assert_eq!(r.shared.read().unwrap().applying, None);
    }

    fn auto_rig() -> Rig {
        let mut s = settings();
        s.general.speak = true;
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
        r.overlay_cmds();
        r
    }

    fn history(r: &Rig) -> Vec<HistoryEntry> {
        r.shared.read().unwrap().history.to_vec()
    }

    #[test]
    fn an_auto_rule_that_finds_the_entry_already_active_stays_silent() {
        let mut r = auto_rig();
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "Hypercar".into(),
            result: Ok(false),
        });
        assert!(
            r.last_model().is_none(),
            "no frame for a change that was not needed"
        );
        assert!(r.spoken.lock().unwrap().is_empty());
        assert!(history(&r).is_empty(), "nothing changed, nothing recorded");
    }

    #[test]
    fn an_auto_change_is_shown_and_recorded_with_its_reason() {
        let mut r = auto_rig();
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "Hypercar".into(),
            result: Ok(true),
        });
        assert_eq!(
            r.last_model().unwrap().status,
            OverlayStatus::Applied("Hypercar".into())
        );
        let h = history(&r);
        assert_eq!(h.len(), 1);
        assert_eq!(
            (
                h[0].kind,
                h[0].name.as_str(),
                h[0].mode,
                h[0].trigger.as_str()
            ),
            (
                SelectorKind::Profile,
                "Hypercar",
                Mode::Auto,
                "iRacing started"
            )
        );
        assert_eq!(h[0].error, None);
    }

    #[test]
    fn a_manual_pick_of_the_active_entry_is_confirmed_but_not_recorded() {
        let mut r = rig();
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyProfileNow("Formula".into())),
            r.t0,
        );
        r.overlay_cmds();
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "Formula".into(),
            result: Ok(false),
        });
        assert_eq!(
            r.last_model().unwrap().status,
            OverlayStatus::Applied("Formula".into())
        );
        assert!(history(&r).is_empty());
    }

    #[test]
    fn button_window_and_failed_changes_are_recorded_newest_first() {
        let mut r = rig();
        // A button pick: open the calibration list, move once, let it time out.
        r.press(8, Duration::ZERO);
        r.press(8, Duration::from_millis(100));
        r.tick(Duration::from_millis(100) + T);
        let cmds = r.vrs_cmds();
        let Some(VrsCmd::ApplyCalibration { name, .. }) = cmds.last() else {
            panic!("{cmds:?}");
        };
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: name.clone(),
            result: Ok(true),
        });
        r.engine.handle(
            EngineEvent::Ui(UiCommand::ApplyProfileNow("GT3".into())),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::ProfileApplied {
            name: "GT3".into(),
            result: Err("refused".into()),
        });
        let h = history(&r);
        assert_eq!(h.len(), 2, "{h:?}");
        assert_eq!(
            (h[0].mode, h[0].trigger.as_str(), h[0].error.as_deref()),
            (Mode::Manual, "Settings window", Some("refused"))
        );
        assert_eq!(
            (
                h[1].kind,
                h[1].mode,
                h[1].trigger.as_str(),
                h[1].error.as_deref()
            ),
            (
                SelectorKind::Calibration,
                Mode::Manual,
                "Button or key",
                None
            )
        );
    }

    #[test]
    fn a_deferred_auto_calibration_names_the_wheel() {
        let mut s = settings();
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "Formula rim".into(),
        });
        let mut r = rig_with(s);
        r.engine.on_vrs(VrsReply::Connection { connected: false });
        r.engine.handle(
            EngineEvent::Detect(DetectEvent::WheelConnected(wheel())),
            r.t0,
        );
        r.engine.on_vrs(VrsReply::Connection { connected: true });
        r.vrs_cmds();
        r.engine.on_vrs(VrsReply::CalibrationApplied {
            name: "Formula rim".into(),
            result: Ok(true),
        });
        let h = history(&r);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].mode, Mode::Auto);
        assert!(h[0].trigger.ends_with(" connected"), "{}", h[0].trigger);
    }
}
