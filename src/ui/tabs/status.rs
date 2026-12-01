//! Status tab: what is active on the wheel base now, and one-click switching.

use eframe::egui;
use eframe::egui::{RichText, Ui};

use super::{good_color, page_header, warn_label};
use crate::{
    core::types::{ProfileList, UiCommand},
    ui::SettingsApp,
};

/// What a click in one of the two lists asks for.
enum Switch {
    Profile(String),
    Calibration(String),
}

impl SettingsApp {
    pub(in crate::ui) fn status_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Status",
            "What is active on the wheel base right now. Click a profile or a calibration to \
             switch to it.",
        );

        let connected = self.shared.vrs_connected;
        ui.horizontal(|ui| {
            if connected {
                let good = good_color(ui);
                ui.label(RichText::new("\u{25CF} Wheel base connected").color(good));
            } else {
                warn_label(ui, "\u{25CB} Wheel base not connected");
            }
            if ui.button("Refresh").clicked() {
                self.send(UiCommand::RefreshLists);
            }
            if self.paused {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "Buttons and auto rules are paused (switching here still works)",
                );
            }
        });
        ui.add_space(10.0);

        let profiles = self.shared.profiles.clone();
        let calibrations = self.shared.calibration_profiles.clone();
        let mut switch: Option<Switch> = None;

        ui.columns(2, |cols| {
            if let Some(name) = status_column(&mut cols[0], "Profile", profiles.as_ref(), connected)
            {
                switch = Some(Switch::Profile(name));
            }
            if let Some(name) = status_column(
                &mut cols[1],
                "Calibration",
                calibrations.as_ref(),
                connected,
            ) {
                switch = Some(Switch::Calibration(name));
            }
        });

        match switch {
            Some(Switch::Profile(name)) => {
                self.send(UiCommand::ApplyProfileNow(name.clone()));
                self.info(format!("Switching to profile '{name}'..."));
            }
            Some(Switch::Calibration(name)) => {
                // A calibration is the wheel base's calibration profile of the same name.
                self.send(UiCommand::ApplyCalibrationNow {
                    name: name.clone(),
                    calibration_profile: name.clone(),
                });
                self.info(format!("Switching to calibration '{name}'..."));
            }
            None => {}
        }
    }
}

/// One column: the active entry in large type, then every entry as a clickable line.
/// Returns the entry the user clicked (never the active one).
fn status_column(
    ui: &mut Ui,
    title: &str,
    list: Option<&ProfileList>,
    connected: bool,
) -> Option<String> {
    ui.strong(title);
    let active = list.and_then(|l| l.current_name());
    ui.label(
        RichText::new(active.unwrap_or("\u{2014}"))
            .size(24.0)
            .strong(),
    );
    ui.add_space(8.0);

    let Some(list) = list else {
        ui.weak(if connected {
            "Waiting for the wheel base..."
        } else {
            "Not available while the wheel base is not connected."
        });
        return None;
    };
    if list.names.is_empty() {
        ui.weak("None stored on the wheel base.");
        return None;
    }
    let mut clicked = None;
    for name in &list.names {
        let is_active = active == Some(name.as_str());
        let text = if is_active {
            RichText::new(format!("\u{25B6} {name}")).strong()
        } else {
            RichText::new(format!("   {name}"))
        };
        let response = ui
            .add_enabled(connected, egui::Button::selectable(is_active, text))
            .on_hover_text(if is_active {
                "Active now"
            } else {
                "Click to switch to it"
            });
        if response.clicked() && !is_active {
            clicked = Some(name.clone());
        }
    }
    clicked
}
