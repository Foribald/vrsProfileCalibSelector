//! Settings window (eframe/egui) and tray icon (PLAN §5 Agent D). **Owner: Agent D.**
//!
//! Tabs: General, Devices, Buttons, Profiles, Calibrations, Auto Profile, Auto Calibration,
//! Overlay. Export/Import buttons use `Settings::save` / `Settings::import`.
//!
//! Window lifetime: the settings window (and its GPU renderer) only exists while it is open.
//! Closing it ends the eframe run, which frees the renderer; the app then keeps running in the
//! tray with a plain Win32 message loop on the main thread, and "Open settings" starts a new
//! eframe run (eframe keeps its event loop between runs). With "minimize to tray" off, closing
//! the window exits the app.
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
pub mod theme;
pub mod tray;

use eframe::egui;
use std::{
    cell::Cell,
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;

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
#[derive(Clone)]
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
    /// Start in the tray without opening the window (e.g. after an autostart).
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
/// The page the window should show when it opens or comes to the front (tray "Change history").
static OPEN_TAB: Mutex<Option<Tab>> = Mutex::new(None);
/// The open window's egui context (`None` while the app runs in the tray only).
static WINDOW_CTX: Mutex<Option<egui::Context>> = Mutex::new(None);
/// The main thread, which runs either the window or the tray-only message loop.
static UI_THREAD: OnceLock<u32> = OnceLock::new();
/// Thread message that wakes the tray-only loop.
const WM_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x51;

/// Ask the running UI to show its settings window. Callable from any thread; this is what a
/// second app launch triggers through `platform::single_instance`.
pub fn request_open_settings() {
    SHOW_REQUESTED.store(true, Ordering::SeqCst);
    wake_ui();
}

/// Wake whichever loop owns the main thread: repaint the open window, or post a message to the
/// tray-only loop.
pub(crate) fn wake_ui() {
    if let Some(ctx) = WINDOW_CTX
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
    {
        ctx.request_repaint();
        return;
    }
    if let Some(&thread) = UI_THREAD.get() {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::PostThreadMessageW,
        };
        // SAFETY: posting a message without pointers to a thread id we recorded.
        let _ = unsafe { PostThreadMessageW(thread, WM_WAKE, WPARAM(0), LPARAM(0)) };
    }
}

/// Repaint the settings window if it is open (shared state changed). Unlike [`wake_ui`] this
/// never wakes the tray-only loop, which shows nothing that needs it.
pub(crate) fn repaint_window() {
    if let Some(ctx) = WINDOW_CTX
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
    {
        ctx.request_repaint();
    }
}

/// The SDK problem was already brought to the user's attention (window opened on General).
/// Reset when the problem goes away, so a new one is announced again.
static SDK_PROBLEM_ANNOUNCED: AtomicBool = AtomicBool::new(false);

/// `true` once per appearance of an SDK problem: the moment to show the window on General.
fn announce_sdk_problem(shared: &SharedState) -> bool {
    if shared.sdk_problem.is_some() {
        !SDK_PROBLEM_ANNOUNCED.swap(true, Ordering::SeqCst)
    } else {
        SDK_PROBLEM_ANNOUNCED.store(false, Ordering::SeqCst);
        false
    }
}

/// The page asked for by the tray while the window was closed (taken once).
fn take_open_tab() -> Option<Tab> {
    OPEN_TAB.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// How a window run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowOutcome {
    /// Closed with "minimize to tray": keep running in the tray.
    ToTray,
    /// Exit the app.
    Exit,
}

// ------------------------------------------------------------------------------ app state

#[derive(Debug, Clone)]
struct Status {
    text: String,
    error: bool,
    at: Instant,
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
    tray: Option<Rc<Tray>>,
    /// How this window run ends (read by [`run`] after eframe returns).
    outcome: Rc<Cell<WindowOutcome>>,
    /// The window is closing; do not handle the close request again.
    closing: bool,
    paused: bool,
    last_shared_paused: bool,
    /// Cached state of the registry Run key (reading it every frame would be wasteful).
    autostart_registered: bool,
    status: Option<Status>,
    save_error: Option<String>,

    capture_job: Option<CaptureJob>,
    capture_note: Option<String>,
    /// The app icon as a texture, for the rail's brand header.
    brand: Option<egui::TextureHandle>,
    /// Height of the rail's hardware card in the last frame (it is pushed to the bottom).
    rail_card_h: f32,

    io: io::IoState,

    /// Text buffers for the comma-separated exe list of custom games, by game id.
    exe_buffers: HashMap<String, String>,
    new_game_name: String,
    new_game_exes: String,
}

impl SettingsApp {
    fn new(ui: UiContext, tray: Option<Rc<Tray>>, outcome: Rc<Cell<WindowOutcome>>) -> Self {
        let initial = ui.settings.read().map(|s| s.clone()).unwrap_or_default();
        let shared = ui.shared.read().map(|s| s.clone()).unwrap_or_default();
        let paused = shared.paused;
        let autostart_registered = ui.manage_autostart && crate::platform::autostart::is_enabled();
        let mut app = Self {
            ui,
            draft: initial.clone(),
            published: initial,
            gate: PublishGate::new(Duration::from_millis(400)),
            // Demo/screenshot hook: start on a given page (e.g. VRS_UI_DEMO_TAB=calibrations).
            tab: take_open_tab()
                .or_else(|| {
                    std::env::var("VRS_UI_DEMO_TAB")
                        .ok()
                        .and_then(|t| Tab::from_name(&t))
                })
                .unwrap_or(Tab::Status),
            last_shared_paused: shared.paused,
            shared,
            tray,
            outcome,
            closing: false,
            paused,
            autostart_registered,
            status: None,
            save_error: None,
            capture_job: None,
            capture_note: None,
            brand: None,
            rail_card_h: 170.0,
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

    /// Time left before switching is allowed again (right after startup or after the wheel base
    /// connected, see `general.settle_delay_s`).
    fn hold_left(&self) -> Option<Duration> {
        self.shared
            .changes_held_until
            .and_then(|until| until.checked_duration_since(Instant::now()))
            .filter(|left| !left.is_zero())
    }

    /// "Wheel base just connected: switching possible in N s", while that is the case.
    fn hold_notice(&self, ui: &mut egui::Ui) {
        if let Some(left) = self.hold_left() {
            tabs::warn_label(
                ui,
                format!(
                    "Wheel base just connected: switching is possible in {} s",
                    left.as_secs_f32().ceil() as u64
                ),
            );
        }
    }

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
        // Snapshot of the engine state.
        if let Ok(s) = self.ui.shared.read() {
            self.shared = s.clone();
        }
        if let Some(t) = &self.tray {
            t.show_wheel_base(&self.shared);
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

        // The calibrations follow the wheel base's calibration profiles (added and deleted ones),
        // whichever page is open.
        if let Some(list) = &self.shared.calibration_profiles {
            logic::sync_calibrations(&mut self.draft, &list.names);
        }

        // Without the SDK nothing works: lead the user to the Config Tool path first.
        if announce_sdk_problem(&self.shared) {
            self.tab = Tab::General;
            self.show_window(ctx);
        }

        // Open requests: second app launch, tray.
        if SHOW_REQUESTED.swap(false, Ordering::SeqCst) {
            self.show_window(ctx);
        }
        let actions = self.tray.as_ref().map(|t| t.drain()).unwrap_or_default();
        for action in actions {
            tracing::info!("tray action: {action:?}");
            match action {
                TrayAction::OpenSettings => self.show_window(ctx),
                TrayAction::OpenHistory => {
                    self.tab = Tab::History;
                    self.show_window(ctx);
                }
                TrayAction::Pause => self.set_paused(true),
                TrayAction::Resume => self.set_paused(false),
                TrayAction::Exit => self.quit(ctx),
            }
        }

        self.poll_capture_job();
        self.poll_io();
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Tray "Exit": close the window and end the app.
    fn quit(&mut self, ctx: &egui::Context) {
        self.prepare_close(WindowOutcome::Exit);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Save pending edits, stop a running capture, and record how this run ends.
    fn prepare_close(&mut self, outcome: WindowOutcome) {
        self.flush_pending();
        self.cancel_capture();
        self.outcome.set(outcome);
        self.closing = true;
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
        use theme::color::*;
        let ctx = ui.ctx().clone();
        let problems = logic::validation_problems(&self.draft);

        egui::Panel::left("rail")
            .resizable(false)
            .exact_size(288.0)
            .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin {
                left: 16,
                right: 0,
                top: 16,
                bottom: 16,
            }))
            .show(ui, |ui| self.rail(ui, &ctx));

        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(SURFACE)
                    .inner_margin(egui::Margin::symmetric(24, 8)),
            )
            .show(ui, |ui| {
                self.status_bar(ui, &problems);
            });

        egui::CentralPanel::default_margins()
            .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin {
                left: 24,
                right: 24,
                top: 20,
                bottom: 8,
            }))
            .show(ui, |ui| {
                self.sdk_problem_banner(ui);
                if !problems.is_empty() {
                    egui::Frame::new()
                        .fill(ERROR_CONTAINER.gamma_multiply(0.25))
                        .stroke(egui::Stroke::new(1.0, ERROR.gamma_multiply(0.4)))
                        .corner_radius(12)
                        .inner_margin(12)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.colored_label(
                                ERROR,
                                "These settings are invalid and will not be saved until fixed:",
                            );
                            for p in &problems {
                                ui.colored_label(ERROR, format!("  - {p}"));
                            }
                        });
                    ui.add_space(12.0);
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        self.tab_contents(ui, &ctx);
                        ui.add_space(16.0);
                    });
            });

        self.import_dialog(&ctx);
    }

    /// On every page while the VRS SDK cannot be loaded: the app cannot do anything until the
    /// Config Tool path is right.
    fn sdk_problem_banner(&mut self, ui: &mut egui::Ui) {
        use theme::color::*;
        let Some(why) = self.shared.sdk_problem.clone() else {
            return;
        };
        egui::Frame::new()
            .fill(ERROR_CONTAINER.gamma_multiply(0.25))
            .stroke(egui::Stroke::new(1.0, ERROR.gamma_multiply(0.4)))
            .corner_radius(12)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new(
                        "Set the DirectForce Config Tool path first: the VRS SDK could not be \
                         loaded, so the app cannot talk to the wheel base.",
                    )
                    .color(ERROR)
                    .strong(),
                );
                ui.label(egui::RichText::new(why.lines().next().unwrap_or(&why)).color(ERROR));
                if self.tab != Tab::General {
                    ui.add_space(4.0);
                    if theme::secondary_button(ui, "Go to General").clicked() {
                        self.tab = Tab::General;
                    }
                } else {
                    ui.weak("Fix it in the DirectForce Config Tool section below.");
                }
            });
        ui.add_space(12.0);
    }

    /// The rounded left rail: brand, the crimson highlight action, pill navigation, and the
    /// hardware status card at the bottom.
    fn rail(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        use egui::RichText;
        use theme::color::*;
        let connected = self.shared.vrs_connected;
        egui::Frame::new()
            .fill(SURFACE_LOW)
            .corner_radius(24)
            .stroke(egui::Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.3)))
            .inner_margin(16)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(ui.available_height());
                // Everything scrolls when the window is too short for it (small window, high
                // display scaling); otherwise the hardware card sits at the bottom.
                let viewport_h = ui.available_height();
                // A visible bar (only when it overflows) so it is clear the rail scrolls.
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                egui::ScrollArea::vertical()
                    .id_salt("rail_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let top = ui.cursor().top();

                        // Brand header with the hardware status dot.
                        ui.horizontal(|ui| {
                            let texture = self.brand.get_or_insert_with(|| {
                                let (rgba, w, h) = tray::app_icon(64);
                                ctx.load_texture(
                                    "brand",
                                    egui::ColorImage::from_rgba_unmultiplied(
                                        [w as usize, h as usize],
                                        &rgba,
                                    ),
                                    egui::TextureOptions::LINEAR,
                                )
                            });
                            ui.add(
                                egui::Image::from_texture(egui::load::SizedTexture::from_handle(
                                    texture,
                                ))
                                .fit_to_exact_size(egui::vec2(36.0, 36.0))
                                .corner_radius(18),
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.label(
                                    RichText::new("VRS")
                                        .font(theme::title_lg())
                                        .color(ON_SURFACE),
                                );
                                ui.label(theme::muted("DirectForce Pro"));
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    theme::dot(ui, if connected { TEAL } else { ERROR }, 5.0);
                                },
                            );
                        });
                        ui.add_space(16.0);

                        // Highlight action.
                        let label = if self.paused {
                            format!("{}  Resume Switching", theme::icon::PLAY)
                        } else {
                            format!("{}  Pause Switching", theme::icon::PAUSE)
                        };
                        let width = ui.available_width();
                        if theme::primary_button(ui, &label, width)
                            .on_hover_text("Pause or resume the wheel buttons and the auto rules")
                            .clicked()
                        {
                            self.set_paused(!self.paused);
                        }
                        ui.add_space(16.0);

                        // Pill navigation.
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for tab in Tab::ALL {
                            let count = match tab {
                                Tab::Profiles => self.draft.profile_list.len(),
                                Tab::Calibrations => self.draft.calibration_list.len(),
                                Tab::Buttons => self.draft.bindings.len(),
                                _ => 0,
                            };
                            let badge = (count > 0).then(|| count.to_string());
                            if theme::nav_item(ui, self.tab == tab, tab.icon(), tab.title(), badge)
                                .clicked()
                            {
                                self.tab = tab;
                            }
                        }

                        // Hardware status card, pushed to the bottom of the rail when there is room.
                        let spare = viewport_h - (ui.cursor().top() - top) - self.rail_card_h;
                        if spare > 0.0 {
                            ui.add_space(spare);
                        }
                        {
                            let card = egui::Frame::new()
                                .fill(SURFACE_CONTAINER)
                                .corner_radius(16)
                                .stroke(egui::Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.3)))
                                .inner_margin(16)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 6.0;
                                        theme::status_badge(
                                            ui,
                                            connected,
                                            if connected {
                                                "Wheel Base Connected"
                                            } else {
                                                "Wheel Base Offline"
                                            },
                                        );
                                        let dash = "\u{2014}".to_string();
                                        let profile = self
                                            .shared
                                            .profiles
                                            .as_ref()
                                            .and_then(|p| p.current_name().map(str::to_string))
                                            .unwrap_or_else(|| dash.clone());
                                        let calibration = self
                                            .shared
                                            .calibration_profiles
                                            .as_ref()
                                            .and_then(|p| p.current_name().map(str::to_string))
                                            .unwrap_or_else(|| dash.clone());
                                        theme::kv_row(
                                            ui,
                                            "Profile",
                                            theme::mono(profile).color(ON_SURFACE),
                                        );
                                        theme::kv_row(
                                            ui,
                                            "Calibration",
                                            theme::mono(calibration).color(ON_SURFACE),
                                        );
                                        use crate::core::settings::BindingAction;
                                        for (label, action) in [
                                            ("Profile Button", BindingAction::Profile),
                                            ("Calibration Button", BindingAction::Calibration),
                                        ] {
                                            let (short, full) = logic::binding_summary(
                                                &self.draft.bindings,
                                                action,
                                            );
                                            theme::kv_row_tip(
                                                ui,
                                                label,
                                                theme::mono(short).color(PRIMARY),
                                                &full,
                                            );
                                        }
                                    });
                                });
                            let height = card.response.rect.height();
                            if (height - self.rail_card_h).abs() > 0.5 {
                                self.rail_card_h = height;
                                ui.ctx().request_repaint();
                            }
                        }
                    });
            });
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

        if ctx.input(|i| i.viewport().close_requested()) && !self.closing {
            // The window really closes (its renderer is freed). With "minimize to tray" the app
            // keeps running in the tray; otherwise it exits.
            let to_tray = self.tray.is_some() && self.draft.general.minimize_to_tray;
            self.prepare_close(if to_tray {
                WindowOutcome::ToTray
            } else {
                WindowOutcome::Exit
            });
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
        if self.capture_job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        // Count down, and enable switching again when the hold after a connection ends.
        if let Some(left) = self.hold_left() {
            ctx.request_repaint_after(left.min(Duration::from_millis(500)));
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

/// Run the UI on the **main thread** until the app exits: the settings window while it is open,
/// the tray icon all the time (if enabled).
pub fn run(ctx: UiContext) -> anyhow::Result<()> {
    // SAFETY: no preconditions.
    let _ = UI_THREAD.set(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() });
    let tray = if ctx.enable_tray {
        match Tray::new() {
            Ok(t) => Some(Rc::new(t)),
            Err(e) => {
                tracing::warn!("no tray icon: {e}");
                None
            }
        }
    } else {
        None
    };
    let mut open = !(ctx.start_hidden && tray.is_some());
    loop {
        if open || SHOW_REQUESTED.swap(false, Ordering::SeqCst) {
            SHOW_REQUESTED.store(false, Ordering::SeqCst);
            if run_window(ctx.clone(), tray.clone())? == WindowOutcome::Exit {
                return Ok(());
            }
        }
        let Some(tray) = &tray else {
            return Ok(());
        };
        tracing::info!("settings window closed; running in the tray");
        release_idle_memory();
        match tray_loop(&ctx, tray) {
            TrayLoopEnd::OpenSettings => open = true,
            TrayLoopEnd::Exit => return Ok(()),
        }
    }
}

/// One run of the settings window, until it closes.
fn run_window(ctx: UiContext, tray: Option<Rc<Tray>>) -> anyhow::Result<WindowOutcome> {
    tracing::info!("opening the settings window");
    let (rgba, w, h) = tray::app_icon(64);
    let viewport = egui::ViewportBuilder::default()
        .with_title("VRS Profile & Calibration Selector")
        .with_inner_size([1200.0, 860.0])
        // Short windows are fine: the rail and every page scroll.
        .with_min_inner_size([1020.0, 480.0])
        .with_icon(egui::IconData {
            rgba,
            width: w,
            height: h,
        });
    let options = eframe::NativeOptions {
        viewport,
        wgpu_options: wgpu_configuration(),
        run_and_return: true,
        // Called only when eframe creates its (reused) event loop, i.e. for the first window.
        event_loop_builder: Some(Box::new(|_| {
            tracing::info!("settings window: creating the event loop");
        })),
        ..Default::default()
    };
    let outcome = Rc::new(Cell::new(WindowOutcome::Exit));
    let app_outcome = Rc::clone(&outcome);
    let result = eframe::run_native(
        "VrsProfileCalibSelector",
        options,
        Box::new(move |cc| {
            tracing::info!("settings window: created");
            theme::apply(&cc.egui_ctx);
            // The event loop that runs this window has just registered itself for keyboard raw
            // input, which stops bound keys from reaching the input thread: take it back.
            crate::input::reclaim_keyboard();
            *WINDOW_CTX.lock().unwrap_or_else(|p| p.into_inner()) = Some(cc.egui_ctx.clone());
            Ok(Box::new(SettingsApp::new(ctx, tray, app_outcome)))
        }),
    );
    *WINDOW_CTX.lock().unwrap_or_else(|p| p.into_inner()) = None;
    result.map_err(|e| anyhow::anyhow!("settings window failed: {e}"))?;
    Ok(outcome.get())
}

/// After the window closed: Direct3D and the graphics driver keep memory in the process once
/// loaded. Ask Windows to page out what is not in use, so the tray-only app does not hold that
/// RAM (Windows can reuse it; it is paged back in only if touched again).
fn release_idle_memory() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // SAFETY: (-1, -1) is the documented "trim as much as possible" request for this process.
    let _ = unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

enum TrayLoopEnd {
    OpenSettings,
    Exit,
}

/// While the window is closed: a plain message loop (the tray icon's messages arrive here) until
/// the user opens the settings or exits. Pause/Resume are handled here too.
fn tray_loop(ctx: &UiContext, tray: &Tray) -> TrayLoopEnd {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, TranslateMessage,
    };
    loop {
        if SHOW_REQUESTED.swap(false, Ordering::SeqCst) {
            return TrayLoopEnd::OpenSettings;
        }
        // Woken by every engine state change (see `wake_ui`), so the tooltip stays current.
        if let Ok(shared) = ctx.shared.read() {
            tray.show_wheel_base(&shared);
            // Started in the tray (e.g. with Windows) but the SDK is missing: say so now.
            if announce_sdk_problem(&shared) {
                *OPEN_TAB.lock().unwrap_or_else(|p| p.into_inner()) = Some(Tab::General);
                return TrayLoopEnd::OpenSettings;
            }
        }
        for action in tray.drain() {
            tracing::info!("tray action: {action:?}");
            match action {
                TrayAction::OpenSettings => return TrayLoopEnd::OpenSettings,
                TrayAction::OpenHistory => {
                    *OPEN_TAB.lock().unwrap_or_else(|p| p.into_inner()) = Some(Tab::History);
                    return TrayLoopEnd::OpenSettings;
                }
                TrayAction::Exit => return TrayLoopEnd::Exit,
                TrayAction::Pause | TrayAction::Resume => {
                    let paused = action == TrayAction::Pause;
                    let _ = ctx
                        .events
                        .send(EngineEvent::Ui(UiCommand::SetPaused(paused)));
                    tray.set_paused(paused);
                }
            }
        }
        let mut msg = MSG::default();
        // SAFETY: standard message loop on this thread; `msg` is a valid out pointer.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            return TrayLoopEnd::Exit; // WM_QUIT or error
        }
        // SAFETY: `msg` was filled by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
