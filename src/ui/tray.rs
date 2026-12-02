//! Tray icon: Open settings, Pause/Resume buttons, Exit. Closing the window hides it.
//! **Owner: Agent D.**
//!
//! `tray-icon` delivers menu clicks through global handlers. We forward them into a channel and
//! wake the main thread ([`super::wake_ui`]): the settings window's loop while it is open, the
//! tray-only message loop while it is closed. Whoever owns the main thread drains [`Tray::drain`].

use crossbeam_channel::{Receiver, unbounded};
use tray_icon::{
    MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};

pub const TOOLTIP: &str = "VRS Profile & Calibration Selector";

const ID_OPEN: &str = "open";
const ID_HISTORY: &str = "history";
const ID_PAUSE: &str = "pause";
const ID_RESUME: &str = "resume";
const ID_EXIT: &str = "exit";

/// What the user asked for in the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    OpenSettings,
    /// Open the window on the History page.
    OpenHistory,
    Pause,
    Resume,
    Exit,
}

/// Map a menu item id to its action.
pub fn action_for_id(id: &str) -> Option<TrayAction> {
    match id {
        ID_OPEN => Some(TrayAction::OpenSettings),
        ID_HISTORY => Some(TrayAction::OpenHistory),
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
    pub fn new() -> anyhow::Result<Self> {
        let (tx, rx) = unbounded();

        let open = MenuItem::with_id(MenuId::new(ID_OPEN), "Open settings", true, None);
        let history = MenuItem::with_id(MenuId::new(ID_HISTORY), "Change history", true, None);
        let (pause_on, resume_on) = menu_enabled(false);
        let pause = MenuItem::with_id(MenuId::new(ID_PAUSE), "Pause", pause_on, None);
        let resume = MenuItem::with_id(MenuId::new(ID_RESUME), "Resume", resume_on, None);
        let exit = MenuItem::with_id(MenuId::new(ID_EXIT), "Exit", true, None);
        let menu = Menu::new();
        menu.append(&open)?;
        menu.append(&history)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&pause)?;
        menu.append(&resume)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&exit)?;

        let (rgba, w, h) = app_icon(32);
        let icon = tray_icon::Icon::from_rgba(rgba, w, h)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(TOOLTIP)
            .with_icon(icon)
            .build()?;

        {
            let tx = tx.clone();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                tracing::info!("tray menu event: {}", event.id.0);
                if let Some(action) = action_for_id(&event.id.0) {
                    let _ = tx.send(action);
                    super::wake_ui();
                }
            })));
        }
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = event
            {
                let _ = tx.send(TrayAction::OpenSettings);
                super::wake_ui();
            }
        }));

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

/// The application icon as straight RGBA, `(pixels, w, h)`: 32 px for the tray, 64 px for the
/// window (generated from `assets/icon-256.png`; the exe's Explorer icon is `assets/app.ico`).
pub fn app_icon(size: u32) -> (Vec<u8>, u32, u32) {
    match size {
        32 => (include_bytes!("../../assets/icon-32.rgba").to_vec(), 32, 32),
        _ => (include_bytes!("../../assets/icon-64.rgba").to_vec(), 64, 64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(action_for_id("open"), Some(TrayAction::OpenSettings));
        assert_eq!(action_for_id("history"), Some(TrayAction::OpenHistory));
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
    fn app_icons_are_square_rgba_accepted_by_tray_icon() {
        for size in [32, 64] {
            let (px, w, h) = app_icon(size);
            assert_eq!((w, h), (size, size));
            assert_eq!(px.len(), (size * size * 4) as usize);
            assert!(
                tray_icon::Icon::from_rgba(px, w, h).is_ok(),
                "accepted by tray-icon"
            );
        }
    }
}
