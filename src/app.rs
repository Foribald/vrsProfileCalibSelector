//! Application wiring. **Owner: Lead.**
//!
//! Starts the threads from PLAN §4.1 and runs the UI on the main thread:
//!
//! ```text
//! main ─ UI + tray ──────────────┐
//! input  (raw input)      ───────┤
//! detect (games, wheels)  ───────┤                        ┌─> overlay (Win32 window)
//!   (on foreground change, game exit, plug/unplug, settings change; never on a timer)
//! vrs-bridge (worker replies) ───┼─> engine ─────────────┤
//!   (the engine times its own 100 ms ticks, only while the overlay shows something)
//!                          ───────┤                        └─> vrs-worker (SDK owner)
//! discovery (device list for the UI: on plug/unplug and "Rescan"; every 2 s without
//!   Windows' device notifications)
//! ```

use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Sender, unbounded};

use crate::{
    auto,
    cli::Cli,
    core::{
        engine::{Engine, Hooks},
        paths,
        settings::{OverlaySettings, RuntimeState, Settings},
        types::{
            DeviceSignature, DiscoveredDevice, EngineEvent, OverlayCmd, OverlayModel,
            OverlayStatus, SharedState, VrsCmd, VrsReply,
        },
    },
    input, overlay, platform, ui, vrs,
    vrs::{WheelbaseBackend, lazy::LazyBackend, mock::MockBackend},
};

/// Polling interval if Windows' device notifications are unavailable.
const DISCOVERY_POLL: Duration = Duration::from_secs(2);
/// After a plug/unplug event: wait for the burst of events to settle, then reload; reload once
/// more a little later in case the joystick driver was still setting the device up.
const HOTPLUG_SETTLE: Duration = Duration::from_millis(600);
const HOTPLUG_RECHECK: Duration = Duration::from_secs(3);
/// How long shutdown waits for each thread before giving up on it.
const JOIN_TIMEOUT: Duration = Duration::from_secs(2);

pub fn settings_path(cli: &Cli) -> PathBuf {
    cli.settings_file
        .clone()
        .unwrap_or_else(paths::settings_path)
}

pub fn run(cli: &Cli) -> anyhow::Result<()> {
    let path = settings_path(cli);
    let (settings, recovered) = Settings::load_or_recover(&path);
    if let Some(err) = recovered {
        tracing::warn!("started with default settings: {err}");
    }

    if cli.print_settings {
        println!("# {}", path.display());
        println!("{}", settings.to_json());
        return Ok(());
    }

    // One-shot commands; each module handles its own flags.
    if vrs::handle_cli(cli)?
        || input::handle_cli(cli)?
        || overlay::handle_cli(cli)?
        || ui::handle_cli(cli)?
        || auto::handle_cli(cli)?
    {
        return Ok(());
    }

    run_app(cli, path, settings)
}

fn run_app(cli: &Cli, settings_path: PathBuf, mut settings: Settings) -> anyhow::Result<()> {
    // A second launch asks the running instance to show its window, then exits.
    let Some(instance) = platform::single_instance::acquire()? else {
        tracing::info!("already running; asked it to show its settings window");
        return Ok(());
    };
    instance.on_show_request(ui::request_open_settings);

    // Only the instance that owns the settings fixes (and saves) out-of-range values.
    let fixes = settings.sanitize();
    if !fixes.is_empty() {
        for fix in &fixes {
            tracing::warn!("settings value out of range, fixed: {fix}");
        }
        if let Err(e) = settings.save(&settings_path) {
            tracing::warn!("saving the fixed settings failed: {e}");
        }
    }
    match platform::autostart::upgrade_entry() {
        Ok(true) => tracing::info!("autostart entry updated to start in the tray"),
        Ok(false) => {}
        Err(e) => tracing::warn!("checking the autostart entry failed: {e:#}"),
    }

    let runtime = RuntimeState::load(&paths::state_path());
    let settings_arc = Arc::new(RwLock::new(settings.clone()));
    let shared = Arc::new(RwLock::new(SharedState {
        active_calibration: runtime.active_calibration.clone(),
        ..SharedState::default()
    }));

    let (events_tx, events_rx) = unbounded::<EngineEvent>();
    let (vrs_tx, vrs_rx) = unbounded::<VrsCmd>();
    let (reply_tx, reply_rx) = unbounded::<VrsReply>();

    // Hardware-facing threads.
    let (overlay_tx, overlay_join) = overlay::spawn_overlay(settings.overlay.clone());
    let vrs_join = vrs::spawn_worker(
        make_backend(cli.mock, settings_arc.clone()),
        vrs_rx,
        reply_tx,
    );
    let input_join = input::spawn_input_thread(events_tx.clone());
    let detect_join = auto::spawn_detect_thread(events_tx.clone(), settings_arc.clone());

    // Small helpers: worker replies into the engine channel, device discovery.
    let bridge_join = spawn_named("vrs-bridge", {
        let events = events_tx.clone();
        move || {
            for reply in reply_rx {
                if events.send(EngineEvent::Vrs(reply)).is_err() {
                    break;
                }
            }
        }
    });
    // Dropped at shutdown: the discovery thread wakes up on the disconnect and exits.
    let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(0);
    let discovery_join = spawn_named("discovery", {
        let shared = shared.clone();
        let vrs = vrs_tx.clone();
        move || run_discovery(&shared, &stop_rx, &vrs)
    });

    let engine_join = spawn_named("engine", {
        let engine = Engine::new(
            settings,
            shared.clone(),
            vrs_tx.clone(),
            overlay_tx.clone(),
            runtime.active_calibration,
            Hooks::production(),
        );
        move || engine.run(events_rx)
    });

    // The UI owns the main thread until the user picks Exit.
    let mut ui_ctx = ui::UiContext::new(settings_arc, shared, events_tx.clone(), settings_path);
    ui_ctx.start_hidden = cli.minimized;
    ui_ctx.overlay_preview = Some(overlay_preview(overlay_tx.clone()));
    let ui_result = ui::run(ui_ctx);

    // Shutdown: ask everything to stop, then wait a little for each thread.
    tracing::info!("shutting down");
    drop(stop_tx);
    let _ = events_tx.send(EngineEvent::Shutdown);
    let _ = vrs_tx.send(VrsCmd::Shutdown);
    let _ = overlay_tx.send(OverlayCmd::Shutdown);
    input::stop_input_thread();
    auto::stop_detect_thread();
    drop(events_tx);
    for (name, handle) in [
        ("engine", engine_join),
        ("vrs-worker", vrs_join),
        ("overlay", overlay_join),
        ("input", input_join),
        ("vrs-bridge", bridge_join),
        ("discovery", discovery_join),
        ("detect", detect_join),
    ] {
        join_with_timeout(name, handle, JOIN_TIMEOUT);
    }
    drop(instance);
    ui_result
}

/// Keeps the device list in the window up to date (and WinMM, when in use, see
/// `input::winmm_in_use`) for controllers plugged in after start. Driven by Windows' device notifications; falls back to
/// polling if they are unavailable.
fn run_discovery(
    shared: &Arc<RwLock<SharedState>>,
    stop: &crossbeam_channel::Receiver<()>,
    vrs: &Sender<VrsCmd>,
) {
    let (events_tx, events) = crossbeam_channel::unbounded::<()>();
    // Keeps the channel open even if the watcher could not start (no busy loop on a closed
    // channel).
    let _events_keepalive = events_tx.clone();
    let watcher = match input::hotplug::HotplugWatcher::start(events_tx) {
        Ok(w) => Some(w),
        Err(e) => {
            tracing::warn!("no device notifications ({e}); polling every 2 s instead");
            None
        }
    };
    // The Devices tab's "Rescan" button.
    let (rescan_tx, rescan) = crossbeam_channel::unbounded::<()>();
    // Same reason as above: if the registered sender is ever replaced, `rescan` must not
    // disconnect (a closed channel would spin this loop through scans and reloads).
    let _rescan_keepalive = rescan_tx.clone();
    input::hotplug::set_rescan_channel(Some(rescan_tx));
    // With notifications there is no periodic scan: only events and manual rescans.
    let poll_every = watcher.is_none().then_some(DISCOVERY_POLL);

    let mut connected_before: Option<Vec<DeviceSignature>> = None;
    let mut next_scan = Some(Instant::now()); // initial scan
    let mut settle_at: Option<Instant> = None;
    let mut recheck_at: Option<Instant> = None;
    let mut force_reload = false;
    loop {
        // Sleep until a plug/unplug event, a rescan request, a scheduled scan, or shutdown (the
        // stop channel disconnects). Nothing else wakes this thread.
        let due = [next_scan, settle_at, recheck_at]
            .into_iter()
            .flatten()
            .min();
        let timer = match due {
            Some(t) => crossbeam_channel::at(t),
            None => crossbeam_channel::never(),
        };
        crossbeam_channel::select! {
            recv(events) -> _ => {
                while events.try_recv().is_ok() {}
                let now = Instant::now();
                settle_at = Some(now + HOTPLUG_SETTLE);
                recheck_at = Some(now + HOTPLUG_SETTLE + HOTPLUG_RECHECK);
            }
            recv(rescan) -> _ => {
                while rescan.try_recv().is_ok() {}
                next_scan = Some(Instant::now());
                force_reload = true;
            }
            recv(stop) -> _ => break,
            recv(timer) -> _ => {}
        }
        let now = Instant::now();
        let scan_due = next_scan.is_some_and(|t| now >= t);
        let hotplug = settle_at.is_some_and(|t| now >= t) || recheck_at.is_some_and(|t| now >= t);
        if !scan_due && !hotplug {
            continue;
        }
        if settle_at.is_some_and(|t| now >= t) {
            settle_at = None;
        } else if recheck_at.is_some_and(|t| now >= t) {
            recheck_at = None;
        }
        next_scan = poll_every.map(|every| now + every);

        let mut devices = input::discover_devices();
        let changed = connected_before
            .as_ref()
            .is_some_and(|before| *before != connected_signatures(&devices));
        // WinMM, when in use (not in the app, see `input::winmm_in_use`), only sees a new
        // controller after a reload.
        if hotplug || changed || force_reload {
            tracing::info!("controllers changed");
            if input::reload_joysticks() {
                // The list above is WinMM's view from before the reload: take it again.
                devices = input::discover_devices();
            }
        }
        force_reload = false;
        let connected = connected_signatures(&devices);
        // A controller appeared (the wheel base is one): let the VRS worker connect now instead
        // of waiting. It ignores this while already connected.
        if connected_before
            .as_ref()
            .is_some_and(|before| connected.iter().any(|d| !before.contains(d)))
        {
            let _ = vrs.send(VrsCmd::Reconnect);
        }
        // A controller disappeared (maybe the wheel base): let the worker check now instead of
        // finding out at the next command. It ignores this while offline.
        if connected_before
            .as_ref()
            .is_some_and(|before| before.iter().any(|d| !connected.contains(d)))
        {
            let _ = vrs.send(VrsCmd::CheckConnection);
        }
        connected_before = Some(connected);
        let mut state = shared.write().unwrap_or_else(|p| p.into_inner());
        if state.devices != devices {
            state.devices = devices;
            drop(state);
            // The window only redraws on input otherwise.
            ui::wake_ui();
        }
    }
    input::hotplug::set_rescan_channel(None);
    drop(watcher);
}

/// Connected controllers in a stable order, to tell whether a scan found a change.
fn connected_signatures(devices: &[DiscoveredDevice]) -> Vec<DeviceSignature> {
    let mut connected: Vec<DeviceSignature> = devices
        .iter()
        .filter(|d| d.connected)
        .map(|d| d.signature.clone())
        .collect();
    connected.sort_by(|a, b| (&a.vid, &a.pid, &a.serial).cmp(&(&b.vid, &b.pid, &b.serial)));
    connected
}

/// The backend the VRS worker owns: the mock, or the real SDK created on demand (so a missing
/// Config Tool is retried instead of being fatal).
fn make_backend(
    mock: bool,
    settings: Arc<RwLock<Settings>>,
) -> impl FnOnce() -> Box<dyn WheelbaseBackend> + Send + 'static {
    move || -> Box<dyn WheelbaseBackend> {
        if mock {
            tracing::info!("using the mock wheel base (--mock)");
            return Box::new(MockBackend::default());
        }
        Box::new(LazyBackend::new(Box::new(move || {
            let configured = settings
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .general
                .config_tool_exe
                .clone();
            let exe = vrs::commands::resolve_config_tool(configured.as_deref());
            vrs::commands::real_backend_from(&exe)
                .map(|b| Box::new(b) as Box<dyn WheelbaseBackend>)
                .map_err(|e| format!("{e:#}"))
        })))
    }
}

/// The Overlay tab's "Preview" button: show a sample list with the edited settings for 3 s.
fn overlay_preview(overlay: Sender<OverlayCmd>) -> ui::OverlayPreviewFn {
    Arc::new(move |settings: OverlaySettings| {
        let _ = overlay.send(OverlayCmd::Reconfigure(settings));
        let _ = overlay.send(OverlayCmd::Show(OverlayModel {
            title: "Preview".into(),
            items: vec!["GT3 Sprint".into(), "Formula".into(), "Hypercar".into()],
            highlight: 1,
            active: Some(0),
            countdown_s: Some(5),
            status: OverlayStatus::None,
        }));
        let overlay = overlay.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(3));
            let _ = overlay.send(OverlayCmd::Hide);
        });
    })
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .unwrap_or_else(|e| panic!("spawning thread {name}: {e}"))
}

/// Join `handle`, but give up (and say so) if it does not finish in time.
fn join_with_timeout(name: &str, handle: JoinHandle<()>, timeout: Duration) {
    let (done_tx, done_rx) = crossbeam_channel::bounded(1);
    thread::spawn(move || {
        let _ = done_tx.send(handle.join().is_ok());
    });
    match done_rx.recv_timeout(timeout) {
        Ok(true) => {}
        Ok(false) => tracing::warn!("thread {name} panicked"),
        Err(_) => tracing::warn!("thread {name} did not stop within {timeout:?}"),
    }
}
