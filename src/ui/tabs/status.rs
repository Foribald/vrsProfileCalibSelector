//! Status tab: what is active on the wheel base now, as selectable cards (click to switch).

use eframe::egui::{self, Ui, Vec2};

use super::page_header;
use crate::{
    core::types::{ProfileList, UiCommand},
    ui::{
        SettingsApp,
        theme::{self, color},
    },
};

/// What a click on a card asks for.
enum Switch {
    Profile(String),
    Calibration(String),
}

const CARD: Vec2 = Vec2::new(220.0, 100.0);

impl SettingsApp {
    pub(in crate::ui) fn status_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Status",
            "What is active on the wheel base right now. Click a card to switch to it.",
        );

        let connected = self.shared.vrs_connected;
        ui.horizontal(|ui| {
            theme::status_badge(
                ui,
                connected,
                if connected {
                    "Wheel Base Connected"
                } else {
                    "Wheel Base Offline"
                },
            );
            if theme::secondary_button(ui, "Refresh").clicked() {
                self.send(UiCommand::RefreshLists);
            }
            if self.paused {
                ui.label(
                    egui::RichText::new("Switching paused: wheel buttons and auto rules are off")
                        .font(theme::body_sm())
                        .color(color::WARNING),
                );
            }
        });
        ui.add_space(16.0);

        let profiles = self.shared.profiles.clone();
        let calibrations = self.shared.calibration_profiles.clone();
        let mut switch: Option<Switch> = None;

        theme::card(ui, |ui| {
            theme::section(
                ui,
                "Wheelbase Profiles",
                "Stored on the wheel base. The profile button cycles through the ones in your list.",
            );
            if let Some(name) =
                card_grid(ui, profiles.as_ref(), &self.draft.profile_list, connected)
            {
                switch = Some(Switch::Profile(name));
            }
        });
        ui.add_space(16.0);
        theme::card(ui, |ui| {
            theme::section(
                ui,
                "Calibrations",
                "Calibration profiles stored on the wheel base (steering center per rim).",
            );
            if let Some(name) = card_grid(
                ui,
                calibrations.as_ref(),
                &self.draft.calibration_list,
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

/// One card per entry; returns the entry the user clicked (never the active one).
fn card_grid(
    ui: &mut Ui,
    list: Option<&ProfileList>,
    cycle: &[String],
    connected: bool,
) -> Option<String> {
    let Some(list) = list else {
        ui.label(theme::muted(if connected {
            "Waiting for the wheel base..."
        } else {
            "Not available while the wheel base is offline."
        }));
        return None;
    };
    if list.names.is_empty() {
        ui.label(theme::muted("None stored on the wheel base."));
        return None;
    }
    let active = list.current_name();
    let mut clicked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(16.0, 16.0);
        for name in &list.names {
            let is_active = active == Some(name.as_str());
            let footer = match cycle.iter().position(|n| n == name) {
                Some(i) => (format!("#{}", i + 1), color::TEAL),
                None => ("\u{2014}".to_string(), color::OUTLINE),
            };
            let response = theme::choice_card(
                ui,
                CARD,
                name,
                is_active,
                "Button cycle",
                (&footer.0, footer.1),
                connected,
            );
            if response.clicked() && !is_active {
                clicked = Some(name.clone());
            }
        }
    });
    clicked
}
