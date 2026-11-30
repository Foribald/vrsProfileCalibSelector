//! Tray icon: Open settings, Pause/Resume buttons, Exit. Closing the window hides it.
//! **Owner: Agent D.**
//!
//! `tray-icon` delivers menu clicks through global handlers. We forward them into a channel and
//! call `egui::Context::request_repaint`, which wakes the eframe loop even while the window is
//! hidden (eframe then runs `App::logic`, where the app drains [`Tray::drain`]).

use crossbeam_channel::{Receiver, unbounded};
use eframe::egui;
use tray_icon::{
    MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};

pub const TOOLTIP: &str = "VRS Profile & Calibration Selector";

const ID_OPEN: &str = "open";
const ID_PAUSE: &str = "pause";
const ID_RESUME: &str = "resume";
const ID_EXIT: &str = "exit";

/// What the user asked for in the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    OpenSettings,
    Pause,
    Resume,
    Exit,
}

/// Map a menu item id to its action.
pub fn action_for_id(id: &str) -> Option<TrayAction> {
    match id {
        ID_OPEN => Some(TrayAction::OpenSettings),
        ID_PAUSE => Some(TrayAction::Pause),
        ID_RESUME => Some(TrayAction::Resume),
        ID_EXIT => Some(TrayAction::Exit),
        _ => None,
    }
}

/// Tooltip text for the current state.
pub fn tooltip(paused: bool) -> String {
    if paused {
        format!("{TOOLTIP} (paused)")
    } else {
        TOOLTIP.to_string()
    }
}

/// Which of the Pause / Resume items is enabled: `(pause_enabled, resume_enabled)`.
pub fn menu_enabled(paused: bool) -> (bool, bool) {
    (!paused, paused)
}

pub struct Tray {
    icon: TrayIcon,
    pause: MenuItem,
    resume: MenuItem,
    rx: Receiver<TrayAction>,
}

impl Tray {
    /// Create the tray icon. Must run on the thread that runs the event loop (the main thread).
    pub fn new(ctx: &egui::Context) -> anyhow::Result<Self> {
        let (tx, rx) = unbounded();

        let open = MenuItem::with_id(MenuId::new(ID_OPEN), "Open settings", true, None);
        let (pause_on, resume_on) = menu_enabled(false);
        let pause = MenuItem::with_id(MenuId::new(ID_PAUSE), "Pause", pause_on, None);
        let resume = MenuItem::with_id(MenuId::new(ID_RESUME), "Resume", resume_on, None);
        let exit = MenuItem::with_id(MenuId::new(ID_EXIT), "Exit", true, None);
        let menu = Menu::new();
        menu.append(&open)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&pause)?;
        menu.append(&resume)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&exit)?;

        let (rgba, w, h) = icon_rgba(32);
        let icon = tray_icon::Icon::from_rgba(rgba, w, h)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(TOOLTIP)
            .with_icon(icon)
            .build()?;

        {
            let tx = tx.clone();
            let ctx = ctx.clone();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                tracing::info!("tray menu event: {}", event.id.0);
                if let Some(action) = action_for_id(&event.id.0) {
                    let _ = tx.send(action);
                    ctx.request_repaint();
                }
            })));
        }
        {
            let ctx = ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                if let TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } = event
                {
                    let _ = tx.send(TrayAction::OpenSettings);
                    ctx.request_repaint();
                }
            }));
        }

        Ok(Self {
            icon: tray,
            pause,
            resume,
            rx,
        })
    }

    /// Everything clicked since the last call.
    pub fn drain(&self) -> Vec<TrayAction> {
        self.rx.try_iter().collect()
    }

    /// Reflect the paused state in the menu and tooltip.
    pub fn set_paused(&self, paused: bool) {
        let (pause_on, resume_on) = menu_enabled(paused);
        self.pause.set_enabled(pause_on);
        self.resume.set_enabled(resume_on);
        let _ = self.icon.set_tooltip(Some(tooltip(paused)));
    }
}

/// A small steering-wheel glyph on a blue disc, as straight RGBA. Returns `(pixels, w, h)`.
pub fn icon_rgba(size: u32) -> (Vec<u8>, u32, u32) {
    let s = size as f32;
    let c = (s - 1.0) / 2.0;
    let scale = s / 32.0;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    // Soft edge: coverage of a shape whose signed distance (inside < 0) is `d`.
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let r = (dx * dx + dy * dy).sqrt();
            let disc = cover(r - 15.5 * scale);
            // wheel rim: ring between radii 8.5 and 11
            let ring = cover((r - 9.75 * scale).abs() - 1.25 * scale);
            // hub
            let hub = cover(r - 3.2 * scale);
            // spokes: left, right and down bars
            let bar_h = cover(dy.abs() - 1.3 * scale).min(cover(dx.abs() - 9.0 * scale));
            let bar_v = cover(dx.abs() - 1.3 * scale).min(cover(dy - 9.0 * scale));
            let glyph = ring
                .max(hub)
                .max(bar_h)
                .max(if dy > 0.0 { bar_v } else { 0.0 });
            let glyph = glyph.min(disc);
            let (br, bg, bb) = (28.0, 110.0, 200.0);
            let rr = br + (255.0 - br) * glyph;
            let gg = bg + (255.0 - bg) * glyph;
            let bb2 = bb + (255.0 - bb) * glyph;
            out.extend_from_slice(&[rr as u8, gg as u8, bb2 as u8, (disc * 255.0) as u8]);
        }
    }
    (out, size, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(action_for_id("open"), Some(TrayAction::OpenSettings));
        assert_eq!(action_for_id("pause"), Some(TrayAction::Pause));
        assert_eq!(action_for_id("resume"), Some(TrayAction::Resume));
        assert_eq!(action_for_id("exit"), Some(TrayAction::Exit));
        assert_eq!(action_for_id("???"), None);
    }

    #[test]
    fn pause_and_resume_are_exclusive() {
        assert_eq!(menu_enabled(false), (true, false));
        assert_eq!(menu_enabled(true), (false, true));
        assert!(tooltip(true).contains("paused"));
        assert!(!tooltip(false).contains("paused"));
    }

    #[test]
    fn icon_is_square_rgba_with_transparent_corners() {
        for size in [16, 32, 64] {
            let (px, w, h) = icon_rgba(size);
            assert_eq!((w, h), (size, size));
            assert_eq!(px.len(), (size * size * 4) as usize);
            assert_eq!(px[3], 0, "top-left corner is transparent");
            let mid = ((size / 2 * size + size / 2) * 4) as usize;
            assert_eq!(px[mid + 3], 255, "centre is opaque");
            assert!(
                tray_icon::Icon::from_rgba(px, w, h).is_ok(),
                "accepted by tray-icon"
            );
        }
    }
}
