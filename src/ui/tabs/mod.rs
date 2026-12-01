//! The settings tabs (Status first). Each tab edits `SettingsApp::draft`; saving and publishing happen
//! centrally in `ui::SettingsApp`.

mod auto;
mod buttons;
mod devices;
mod general;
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
}

impl Tab {
    pub const ALL: [Tab; 9] = [
        Tab::Status,
        Tab::General,
        Tab::Devices,
        Tab::Buttons,
        Tab::Profiles,
        Tab::Calibrations,
        Tab::AutoProfile,
        Tab::AutoCalibration,
        Tab::Overlay,
    ];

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
        }
    }
}

// ------------------------------------------------------------------------------ shared widgets

pub(super) fn warn_color(ui: &Ui) -> Color32 {
    ui.visuals().warn_fg_color
}

pub(super) fn good_color(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(110, 200, 120)
    } else {
        Color32::from_rgb(30, 130, 50)
    }
}

pub(super) fn warn_label(ui: &mut Ui, text: impl Into<String>) -> egui::Response {
    let color = warn_color(ui);
    ui.label(RichText::new(text.into()).color(color))
}

pub(super) fn error_label(ui: &mut Ui, text: impl Into<String>) {
    let color = ui.visuals().error_fg_color;
    ui.label(RichText::new(text.into()).color(color));
}

/// A section title with a short explanation below it.
pub(super) fn page_header(ui: &mut Ui, title: &str, blurb: &str) {
    ui.heading(title);
    if !blurb.is_empty() {
        ui.label(RichText::new(blurb).weak());
    }
    ui.add_space(8.0);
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
