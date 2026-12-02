//! Tray icon: Open settings, Change history, Pause/Resume buttons, Exit. Closing the window
//! hides it. The tooltip shows whether the wheel base is online and the active profile and
//! calibration.
//! **Owner: Agent D.**
//!
//! `tray-icon` delivers menu clicks through global handlers. We forward them into a channel and
//! wake the main thread ([`super::wake_ui`]): the settings window's loop while it is open, the
//! tray-only message loop while it is closed. Whoever owns the main thread drains [`Tray::drain`].

use std::cell::RefCell;

use crossbeam_channel::{Receiver, unbounded};
use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};

use crate::core::types::SharedState;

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

/// What the tooltip shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayState {
    pub connected: bool,
    pub paused: bool,
    pub profile: Option<String>,
    pub calibration: Option<String>,
}

/// Longest profile / calibration name shown in full (Windows cuts tooltips at 127 UTF-16 units).
const NAME_CHARS: usize = 32;

/// Three lines: a coloured dot with online/offline (and "paused"), the profile, the calibration.
pub fn tooltip(s: &TrayState) -> String {
    let (dot, status) = if s.connected {
        ("\u{1F7E2}", "Wheel base online")
    } else {
        ("\u{1F534}", "Wheel base offline")
    };
    let paused = if s.paused { " (paused)" } else { "" };
    let name = |n: &Option<String>| match n.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() && n.chars().count() > NAME_CHARS => {
            let cut: String = n.chars().take(NAME_CHARS - 1).collect();
            format!("{cut}\u{2026}")
        }
        Some(n) if !n.is_empty() => n.to_string(),
        _ => "\u{2014}".to_string(),
    };
    format!(
        "{dot} {status}{paused}\nProfile: {}\nCalibration: {}",
        name(&s.profile),
        name(&s.calibration)
    )
}

/// A left click (on release) opens the settings window; right click shows the menu instead.
pub fn click_opens_settings(button: MouseButton, state: MouseButtonState) -> bool {
    button == MouseButton::Left && state == MouseButtonState::Up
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
    /// What the tooltip shows now (it is only set again when this changes).
    state: RefCell<TrayState>,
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
            // Left click opens the window (below); only right click shows the menu.
            .with_menu_on_left_click(false)
            .with_tooltip(tooltip(&TrayState::default()))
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
            if let TrayIconEvent::Click {
                button,
                button_state,
                ..
            } = event
                && click_opens_settings(button, button_state)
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
            state: RefCell::new(TrayState::default()),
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
        self.update(|s| s.paused = paused);
    }

    /// Show the wheel base state (online, active profile and calibration) in the tooltip.
    pub fn show_wheel_base(&self, shared: &SharedState) {
        let current = |list: &Option<crate::core::types::ProfileList>| {
            list.as_ref()
                .and_then(|l| l.current_name().map(str::to_owned))
        };
        let profile = current(&shared.profiles);
        let calibration = current(&shared.calibration_profiles);
        self.update(|s| {
            s.connected = shared.vrs_connected;
            s.profile = profile;
            s.calibration = calibration;
        });
    }

    fn update(&self, change: impl FnOnce(&mut TrayState)) {
        let mut state = self.state.borrow_mut();
        let before = state.clone();
        change(&mut state);
        if *state != before {
            let _ = self.icon.set_tooltip(Some(tooltip(&state)));
        }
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
    fn only_left_click_release_opens_settings() {
        use MouseButtonState::{Down, Up};
        assert!(click_opens_settings(MouseButton::Left, Up));
        assert!(!click_opens_settings(MouseButton::Left, Down));
        assert!(!click_opens_settings(MouseButton::Right, Up));
        assert!(!click_opens_settings(MouseButton::Middle, Up));
    }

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
    }

    #[test]
    fn the_tooltip_shows_the_wheel_base_on_three_lines() {
        let offline = tooltip(&TrayState::default());
        assert_eq!(
            offline,
            "\u{1F534} Wheel base offline\nProfile: \u{2014}\nCalibration: \u{2014}"
        );
        let online = tooltip(&TrayState {
            connected: true,
            paused: true,
            profile: Some("iRacing GT3".into()),
            calibration: Some("F28 rim".into()),
        });
        assert_eq!(
            online.lines().collect::<Vec<_>>(),
            [
                "\u{1F7E2} Wheel base online (paused)",
                "Profile: iRacing GT3",
                "Calibration: F28 rim"
            ]
        );
        // The longest possible text still fits the 127 UTF-16 units Windows keeps.
        let long = tooltip(&TrayState {
            connected: false,
            paused: true,
            profile: Some("P".repeat(200)),
            calibration: Some("C".repeat(200)),
        });
        assert!(long.encode_utf16().count() <= 127, "{}", long.len());
        assert!(long.contains('\u{2026}'));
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
