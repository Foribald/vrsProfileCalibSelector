//! The settings tabs (Status first). Each tab edits `SettingsApp::draft`; saving and publishing happen
//! centrally in `ui::SettingsApp`.

mod auto;
mod buttons;
mod devices;
mod general;
mod history;
mod lists;
mod overlay;
mod status;

use eframe::egui;
use eframe::egui::{Color32, RichText, Ui};

use super::SettingsApp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Status,
    General,
    Devices,
    Buttons,
    Profiles,
    Calibrations,
    AutoProfile,
    AutoCalibration,
    Overlay,
    History,
}

impl Tab {
    pub const ALL: [Tab; 10] = [
        Tab::Status,
        Tab::General,
        Tab::Devices,
        Tab::Buttons,
        Tab::Profiles,
        Tab::Calibrations,
        Tab::AutoProfile,
        Tab::AutoCalibration,
        Tab::Overlay,
        Tab::History,
    ];

    /// Match a page by its title, ignoring case and spaces (`autoprofile`, `Auto Profile`).
    pub fn from_name(name: &str) -> Option<Tab> {
        let wanted: String = name.chars().filter(|c| !c.is_whitespace()).collect();
        Tab::ALL.into_iter().find(|t| {
            t.title()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .eq_ignore_ascii_case(&wanted)
        })
    }

    /// Navigation icon (Material Symbols, outlined).
    pub fn icon(self) -> &'static str {
        use crate::ui::theme::icon;
        match self {
            Tab::Status => icon::SPEED,
            Tab::General => icon::SETTINGS,
            Tab::Devices => icon::USB,
            Tab::Buttons => icon::GAMEPAD,
            Tab::Profiles => icon::TUNE,
            Tab::Calibrations => icon::EXPLORE,
            Tab::AutoProfile => icon::SPORTS_SCORE,
            Tab::AutoCalibration => icon::AUTORENEW,
            Tab::Overlay => icon::LAYERS,
            Tab::History => icon::HISTORY,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Tab::Status => "Status",
            Tab::General => "General",
            Tab::Devices => "Devices",
            Tab::Buttons => "Buttons",
            Tab::Profiles => "Profiles",
            Tab::Calibrations => "Calibrations",
            Tab::AutoProfile => "Auto Profile",
            Tab::AutoCalibration => "Auto Calibration",
            Tab::Overlay => "Overlay",
            Tab::History => "History",
        }
    }
}

impl SettingsApp {
    pub(super) fn tab_contents(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        match self.tab {
            Tab::Status => self.status_tab(ui),
            Tab::General => self.general_tab(ui, ctx),
            Tab::Devices => self.devices_tab(ui, ctx),
            Tab::Buttons => self.buttons_tab(ui, ctx),
            Tab::Profiles => self.profiles_tab(ui),
            Tab::Calibrations => self.calibrations_tab(ui),
            Tab::AutoProfile => self.auto_profile_tab(ui),
            Tab::AutoCalibration => self.auto_calibration_tab(ui),
            Tab::Overlay => self.overlay_tab(ui),
            Tab::History => self.history_tab(ui, ctx),
        }
    }
}

// ------------------------------------------------------------------------------ shared widgets

pub(super) fn warn_color(_ui: &Ui) -> Color32 {
    crate::ui::theme::color::WARNING
}

/// Telemetry teal: connected, active, confirmed.
pub(super) fn good_color(_ui: &Ui) -> Color32 {
    crate::ui::theme::color::TEAL
}

pub(super) fn warn_label(ui: &mut Ui, text: impl Into<String>) -> egui::Response {
    let color = warn_color(ui);
    ui.label(RichText::new(text.into()).color(color))
}

pub(super) fn error_label(ui: &mut Ui, text: impl Into<String>) {
    let color = ui.visuals().error_fg_color;
    ui.label(RichText::new(text.into()).color(color));
}

/// Page title with a short explanation below it (design system display + body).
pub(super) fn page_header(ui: &mut Ui, title: &str, blurb: &str) {
    crate::ui::theme::page_header(ui, title, blurb);
}

/// Pick one of `options` (strings). The current value is always shown, flagged when it is not
/// among the options. Returns `true` when the selection changed.
pub(super) fn string_picker(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut String,
    options: &[String],
    placeholder: &str,
) -> bool {
    let mut changed = false;
    let known = options.contains(value);
    let shown = if value.is_empty() {
        placeholder.to_string()
    } else if known {
        value.clone()
    } else {
        format!("{value}  (not found)")
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(shown)
        .width(200.0)
        .show_ui(ui, |ui| {
            for o in options {
                if ui.selectable_label(value == o, o).clicked() && value != o {
                    *value = o.clone();
                    changed = true;
                }
            }
            if options.is_empty() {
                ui.weak("(nothing to choose from)");
            }
        });
    changed
}

/// Like [`string_picker`] for profile names, but falls back to free text while the wheel base
/// has not reported its profiles (so rules stay editable offline).
pub(super) fn profile_picker(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut String,
    available: Option<&[String]>,
) -> bool {
    match available {
        Some(names) if !names.is_empty() => string_picker(ui, id, value, names, "(choose profile)"),
        _ => ui
            .add(
                egui::TextEdit::singleline(value)
                    .hint_text("profile name")
                    .desired_width(200.0),
            )
            .changed(),
    }
}
