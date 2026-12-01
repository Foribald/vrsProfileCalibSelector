//! Settings window (eframe/egui) and tray icon (PLAN §5 Agent D). **Owner: Agent D.**
//!
//! Tabs: General, Devices, Buttons, Profiles, Calibrations, Auto Profile, Auto Calibration,
//! Overlay. Export/Import buttons use `Settings::save` / `Settings::import`.
//!
//! Threading: everything here runs on the main thread. Anything slow (button capture, file
//! dialogs, reading the wheel base) runs on a worker thread and reports back over a channel
//! that is polled once per frame (see [`capture`]). Edits go to a draft copy of the settings;
//! once they have been quiet for a moment the draft is validated, saved atomically and sent to
//! the engine as `EngineEvent::SettingsChanged`.

pub mod capture;
mod demo;
mod io;
pub mod logic;
mod tabs;
pub mod tray;

use eframe::egui;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender};

use crate::core::{
    settings::{OverlaySettings, Settings},
    types::{EngineEvent, SharedState, UiCommand},
};

use self::{
    capture::{ButtonCapture, CaptureJob, CaptureOutcome, CaptureTarget, InputCapture},
    logic::PublishGate,
    tabs::Tab,
    tray::{Tray, TrayAction},
};

/// Called by the Overlay tab's "Preview" button with the overlay settings being edited.
pub type OverlayPreviewFn = Arc<dyn Fn(OverlaySettings) + Send + Sync>;

/// Everything the UI needs from the rest of the app.
pub struct UiContext {
    pub settings: Arc<RwLock<Settings>>,
    pub shared: Arc<RwLock<SharedState>>,
    pub events: Sender<EngineEvent>,
    /// Where edits are saved (`Settings::save`, atomic).
    pub settings_path: PathBuf,
    /// "Press to bind" / "Identify" backend. [`UiContext::new`] uses the real input layer.
    pub capture: Arc<dyn ButtonCapture>,
    /// Overlay "Preview" button. `None` disables the button (until the overlay is wired).
    pub overlay_preview: Option<OverlayPreviewFn>,
    /// Create the tray icon; closing the window then only hides it. Without a tray the close
    /// button quits.
    pub enable_tray: bool,
    /// Start with the window hidden (e.g. after an autostart); the tray opens it.
    pub start_hidden: bool,
    /// Apply the "Start with Windows" setting to the registry Run key. The demo turns this
    /// off so it never touches the real machine configuration.
    pub manage_autostart: bool,
    /// Testing/demo hook: open with this settings file already loaded as a pending import (the
    /// confirmation dialog is shown at once).
    pub preload_import: Option<PathBuf>,
}

impl UiContext {
    /// A context with the real input capture, a tray icon and a visible window.
    pub fn new(
        settings: Arc<RwLock<Settings>>,
        shared: Arc<RwLock<SharedState>>,
        events: Sender<EngineEvent>,
        settings_path: PathBuf,
    ) -> Self {
        Self {
            settings,
            shared,
            events,
            settings_path,
            capture: Arc::new(InputCapture),
            overlay_preview: None,
            enable_tray: true,
            start_hidden: false,
            manage_autostart: true,
            preload_import: None,
        }
    }
}

/// Handles `--ui-demo`: settings window with fake data, no hardware.
pub fn handle_cli(cli: &crate::cli::Cli) -> anyhow::Result<bool> {
    if cli.ui_demo {
        demo::run()?;
        return Ok(true);
    }
    Ok(false)
}

// ------------------------------------------------------------------------------ open requests

static SHOW_REQUESTED: AtomicBool = AtomicBool::new(false);
static REPAINT: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();

/// Ask the running UI to show its settings window. Callable from any thread; this is what a
/// second app launch triggers through `platform::single_instance`.
pub fn request_open_settings() {
    SHOW_REQUESTED.store(true, Ordering::SeqCst);
    if let Some(ctx) = REPAINT.get() {
        ctx.request_repaint();
    }
}

// ------------------------------------------------------------------------------ app state

#[derive(Debug, Clone)]
struct Status {
    text: String,
    error: bool,
    at: Instant,
}

/// A calibration read that has been sent to the wheel base and not answered yet.
struct PendingCapture {
    name: String,
    rx: Receiver<Result<String, String>>,
}

struct SettingsApp {
    ui: UiContext,
    /// What the widgets edit.
    draft: Settings,
    /// What was last saved and sent to the engine.
    published: Settings,
    gate: PublishGate,
    tab: Tab,
    shared: SharedState,
    tray: Option<Tray>,
    /// Real exit requested (tray Exit): the next close is not turned into "hide".
    quitting: bool,
    hidden: bool,
    /// Frames left in which a window that should start hidden is told again to stay hidden:
    /// the first frame can show it despite `with_visible(false)`.
    startup_hide_frames: u8,
    paused: bool,
    last_shared_paused: bool,
    /// Cached state of the registry Run key (reading it every frame would be wasteful).
    autostart_registered: bool,
    status: Option<Status>,
    save_error: Option<String>,

    capture_job: Option<CaptureJob>,
    capture_note: Option<String>,
    pending_capture: Option<PendingCapture>,
    new_calibration_name: String,
    /// Rejected (empty or duplicate) calibration names being typed, by committed name.
    cal_name_edits: HashMap<String, String>,

    io: io::IoState,

    /// Text buffers for the comma-separated exe list of custom games, by game id.
    exe_buffers: HashMap<String, String>,
    new_game_name: String,
    new_game_exes: String,
}

impl SettingsApp {
    fn new(ui: UiContext, ctx: &egui::Context) -> Self {
        let initial = ui.settings.read().map(|s| s.clone()).unwrap_or_default();
        let tray = if ui.enable_tray {
            match Tray::new(ctx) {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::warn!("no tray icon: {e}");
                    None
                }
            }
        } else {
            None
        };
        let shared = ui.shared.read().map(|s| s.clone()).unwrap_or_default();
        let paused = shared.paused;
        let hidden = ui.start_hidden && tray.is_some();
        let autostart_registered = ui.manage_autostart && crate::platform::autostart::is_enabled();
        let mut app = Self {
            ui,
            draft: initial.clone(),
            published: initial,
            gate: PublishGate::new(Duration::from_millis(400)),
            tab: Tab::General,
            last_shared_paused: shared.paused,
            shared,
            tray,
            quitting: false,
            hidden,
            startup_hide_frames: if hidden { 10 } else { 0 },
            paused,
            autostart_registered,
            status: None,
            save_error: None,
            capture_job: None,
            capture_note: None,
            pending_capture: None,
            new_calibration_name: String::new(),
            cal_name_edits: HashMap::new(),
            io: io::IoState::default(),
            exe_buffers: HashMap::new(),
            new_game_name: String::new(),
            new_game_exes: String::new(),
        };
        if let Some(path) = app.ui.preload_import.clone() {
            match io::import_from(&path, &app.draft) {
                Ok(pending) => app.io.pending = Some(pending),
                Err(e) => app.error(e),
            }
        }
        app
    }

    // ---- status line

    fn info(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            error: false,
            at: Instant::now(),
        });
    }

    fn error(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            error: true,
            at: Instant::now(),
        });
    }

    // ---- engine plumbing

    fn send(&self, cmd: UiCommand) {
        let _ = self.ui.events.send(EngineEvent::Ui(cmd));
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.send(UiCommand::SetPaused(paused));
        if let Some(t) = &self.tray {
            t.set_paused(paused);
        }
    }

    // ---- saving

    /// Validate, save and publish the draft if it differs from what was last published.
    /// Invalid drafts are kept in memory and shown with their problems, never saved.
    fn publish(&mut self) {
        if self.draft == self.published {
            return;
        }
        if !logic::validation_problems(&self.draft).is_empty() {
            return;
        }
        self.publish_unchecked();
    }

    fn publish_unchecked(&mut self) {
        let autostart_changed = self.draft.general.autostart != self.published.general.autostart;
        match self.draft.save(&self.ui.settings_path) {
            Ok(()) => {
                self.save_error = None;
                self.info("Settings saved");
            }
            Err(e) => {
                let msg = format!("Could not save settings: {e}");
                tracing::error!("{msg}");
                self.save_error = Some(msg);
            }
        }
        if autostart_changed && self.ui.manage_autostart {
            self.sync_autostart();
        }
        self.published = self.draft.clone();
        if let Ok(mut shared_settings) = self.ui.settings.write() {
            *shared_settings = self.draft.clone();
        }
        let _ = self
            .ui
            .events
            .send(EngineEvent::SettingsChanged(Box::new(self.draft.clone())));
        self.gate.reset();
    }

    fn sync_autostart(&mut self) {
        let want = self.draft.general.autostart;
        if let Err(e) = crate::platform::autostart::set_enabled(want) {
            tracing::warn!("autostart: {e:#}");
            self.error(format!("Could not change the Windows startup entry: {e}"));
        }
        self.autostart_registered = crate::platform::autostart::is_enabled();
    }

    /// Replace the settings wholesale (import) and publish at once.
    fn replace_settings(&mut self, new: Settings) {
        self.draft = new;
        self.exe_buffers.clear();
        self.publish_unchecked();
    }

    // ---- per-frame background work (also runs while the window is hidden)

    fn process_background(&mut self, ctx: &egui::Context) {
        if self.startup_hide_frames > 0 {
            self.startup_hide_frames -= 1;
            if self.hidden {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        // Snapshot of the engine state.
        if let Ok(s) = self.ui.shared.read() {
            self.shared = s.clone();
        }
        if self.shared.paused != self.last_shared_paused {
            self.last_shared_paused = self.shared.paused;
            self.paused = self.shared.paused;
            if let Some(t) = &self.tray {
                t.set_paused(self.paused);
            }
        }

        // Settings changed elsewhere and we have no unsaved edits: follow them.
        if self.draft == self.published
            && let Ok(current) = self.ui.settings.read()
            && *current != self.published
        {
            self.published = current.clone();
            self.draft = current.clone();
            self.exe_buffers.clear();
        }

        // Open requests: second app launch, tray.
        if SHOW_REQUESTED.swap(false, Ordering::SeqCst) {
            self.show_window(ctx);
        }
        let actions = self.tray.as_ref().map(Tray::drain).unwrap_or_default();
        for action in actions {
            tracing::info!("tray action: {action:?}");
            match action {
                TrayAction::OpenSettings => self.show_window(ctx),
                TrayAction::Pause => self.set_paused(true),
                TrayAction::Resume => self.set_paused(false),
                TrayAction::Exit => self.quit(ctx),
            }
        }

        self.poll_capture_job();
        self.poll_calibration_capture();
        self.poll_io();
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.flush_pending();
        self.hidden = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.flush_pending();
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Save edits that are still waiting for the debounce, before the window goes away.
    fn flush_pending(&mut self) {
        self.publish();
    }

    // ---- capture jobs

    /// Drop the running capture and tell the input layer to stop waiting, so the engine
    /// reacts to buttons again at once.
    fn cancel_capture(&mut self) {
        if let Some(job) = self.capture_job.take() {
            job.cancel();
        }
    }

    fn start_capture(&mut self, ctx: &egui::Context, target: CaptureTarget) {
        self.cancel_capture();
        self.capture_note = None;
        self.capture_job = Some(CaptureJob::start(
            Arc::clone(&self.ui.capture),
            target,
            Duration::from_secs(15),
            ctx.clone(),
        ));
    }

    fn poll_capture_job(&mut self) {
        let Some(job) = &self.capture_job else { return };
        let Some(outcome) = job.poll() else { return };
        let target = job.target;
        self.capture_job = None;
        match outcome {
            CaptureOutcome::Pressed(sig, button) if sig.is_keyboard() => match target {
                CaptureTarget::Identify => {
                    self.capture_note = Some(
                        "That was a keyboard key. Keys need no identifying: bind them in the \
                         Buttons tab."
                            .into(),
                    );
                }
                CaptureTarget::Binding(i) => {
                    if let Some(b) = self.draft.bindings.get_mut(i) {
                        b.device = sig;
                        b.button = button;
                        self.capture_note = Some(format!(
                            "Bound the {} key",
                            crate::input::keyboard::key_name(button)
                        ));
                    }
                }
            },
            CaptureOutcome::Pressed(sig, button) => {
                if !logic::is_visible(&self.draft, &sig) {
                    logic::set_device_visible(&mut self.draft, &sig, true);
                }
                match target {
                    CaptureTarget::Identify => {
                        self.capture_note = Some(format!(
                            "Identified {} (button {button}). It is now shown in the pickers.",
                            logic::device_label(&sig)
                        ));
                    }
                    CaptureTarget::Binding(i) => {
                        if let Some(b) = self.draft.bindings.get_mut(i) {
                            b.device = sig.clone();
                            b.button = button.clamp(1, crate::core::settings::MAX_BUTTON);
                            self.capture_note = Some(format!(
                                "Bound button {button} on {}",
                                logic::device_label(&sig)
                            ));
                        }
                    }
                }
            }
            CaptureOutcome::TimedOut => {
                self.capture_note = Some("No button was pressed in time.".into());
            }
            CaptureOutcome::Unavailable => {
                self.capture_note = Some("Button capture is not available.".into());
            }
        }
    }

    fn start_calibration_capture(&mut self, name: String) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send(UiCommand::CaptureCalibration(tx));
        self.pending_capture = Some(PendingCapture { name, rx });
    }

    fn poll_calibration_capture(&mut self) {
        let Some(p) = &self.pending_capture else {
            return;
        };
        let result = match p.rx.try_recv() {
            Ok(r) => r,
            Err(crossbeam_channel::TryRecvError::Empty) => return,
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                Err("the wheel base did not answer".to_string())
            }
        };
        let name = p.name.clone();
        self.pending_capture = None;
        match result {
            Ok(profile) => {
                let unique = logic::unique_name(
                    &name,
                    self.draft.calibrations.iter().map(|c| c.name.as_str()),
                );
                self.draft
                    .calibrations
                    .push(crate::core::types::Calibration {
                        name: unique.clone(),
                        calibration_profile: profile.clone(),
                    });
                self.info(format!(
                    "Captured '{unique}': calibration profile '{profile}'"
                ));
            }
            Err(e) => self.error(format!("Could not read the wheel base: {e}")),
        }
    }

    // ---- file dialogs

    fn poll_io(&mut self) {
        let events = self.io.poll();
        for event in events {
            match event {
                io::IoEvent::Exported(path) => self.info(format!("Exported to {}", path.display())),
                io::IoEvent::Imported(pending) => self.io.pending = Some(*pending),
                io::IoEvent::Failed(msg) => self.error(msg),
                io::IoEvent::ConfigToolPicked(path) => {
                    self.draft.general.config_tool_exe = Some(path.display().to_string());
                }
            }
        }
    }

    // ---- drawing

    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let problems = logic::validation_problems(&self.draft);

        egui::Panel::left("tabs")
            .resizable(false)
            .exact_size(150.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                for tab in Tab::ALL {
                    ui.selectable_value(&mut self.tab, tab, tab.title());
                }
            });

        egui::Panel::bottom("status").show(ui, |ui| {
            self.status_bar(ui, &problems);
        });

        egui::CentralPanel::default_margins().show(ui, |ui| {
            if !problems.is_empty() {
                let color = ui.visuals().error_fg_color;
                ui.group(|ui| {
                    ui.colored_label(
                        color,
                        "These settings are invalid and will not be saved until fixed:",
                    );
                    for p in &problems {
                        ui.colored_label(color, format!("  - {p}"));
                    }
                });
                ui.add_space(6.0);
            }
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    self.tab_contents(ui, &ctx);
                });
        });

        self.import_dialog(&ctx);
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, problems: &[String]) {
        ui.horizontal(|ui| {
            let err = ui.visuals().error_fg_color;
            if let Some(e) = &self.save_error {
                ui.colored_label(err, e);
            } else if !problems.is_empty() {
                ui.colored_label(err, format!("{} problem(s), not saved", problems.len()));
            } else if let Some(s) = &self.status {
                let fresh = s.at.elapsed() < Duration::from_secs(10);
                if s.error {
                    ui.colored_label(err, &s.text);
                } else if fresh {
                    ui.label(&s.text);
                } else if self.draft != self.published {
                    ui.weak("Unsaved changes...");
                }
            } else if self.draft != self.published {
                ui.weak("Unsaved changes...");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.paused {
                    ui.colored_label(ui.visuals().warn_fg_color, "PAUSED");
                }
                if let Some(s) = &self.shared.status {
                    ui.weak(s);
                }
            });
        });
    }
}

impl eframe::App for SettingsApp {
    /// Runs before every `ui` call and also while the window is hidden (tray menu, second
    /// launch): all non-drawing work lives here.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_background(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.tray.is_some() {
            // Closing the window hides it; the app keeps running in the tray.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_window(&ctx);
            return;
        }

        self.draw(ui);

        // Save once the edits have been quiet for a moment.
        let changed = self.draft != self.published;
        let held = ctx.input(|i| i.pointer.any_down());
        if self.gate.poll(changed, held, Instant::now()) {
            self.publish();
        }
        if changed {
            ctx.request_repaint_after(self.gate.quiet() / 2);
        }
        if self.capture_job.is_some() || self.pending_capture.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

/// Direct3D 12 only, unless `WGPU_BACKEND` is set. The Vulkan loader found on some Windows
/// machines (seen with an Intel UHD driver on the dev box) crashes the process while the first
/// window is being set up; DX12 is always present on Windows 10/11.
fn wgpu_configuration() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, wgpu::Backends};
    let mut config = WgpuConfiguration::default();
    if std::env::var_os("WGPU_BACKEND").is_none()
        && let WgpuSetup::CreateNew(create) = &mut config.wgpu_setup
    {
        create.instance_descriptor.backends = Backends::DX12;
    }
    config
}

/// Run the settings window + tray on the **main thread** until the app exits.
pub fn run(ctx: UiContext) -> anyhow::Result<()> {
    let (rgba, w, h) = tray::icon_rgba(64);
    let viewport = egui::ViewportBuilder::default()
        .with_title("VRS Profile & Calibration Selector")
        .with_inner_size([940.0, 660.0])
        .with_min_inner_size([780.0, 520.0])
        .with_visible(!(ctx.start_hidden && ctx.enable_tray))
        .with_icon(egui::IconData {
            rgba,
            width: w,
            height: h,
        });
    let options = eframe::NativeOptions {
        viewport,
        wgpu_options: wgpu_configuration(),
        ..Default::default()
    };
    eframe::run_native(
        "VrsProfileCalibSelector",
        options,
        Box::new(move |cc| {
            let _ = REPAINT.set(cc.egui_ctx.clone());
            Ok(Box::new(SettingsApp::new(ctx, &cc.egui_ctx)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("settings window failed: {e}"))
}
