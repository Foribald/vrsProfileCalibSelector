//! Profiles and Calibrations tabs: tick the entries the buttons cycle through and order them.

use eframe::egui;
use eframe::egui::{RichText, Ui};

use super::{page_header, warn_label};
use crate::{
    core::types::UiCommand,
    ui::{SettingsApp, logic},
};

enum ListOp {
    Tick(String, bool),
    Up(usize),
    Down(usize),
}

fn apply_list_op(list: &mut Vec<String>, op: ListOp) {
    match op {
        ListOp::Tick(name, on) => logic::set_ticked(list, &name, on),
        ListOp::Up(i) => {
            logic::move_up(list, i);
        }
        ListOp::Down(i) => {
            logic::move_down(list, i);
        }
    }
}

/// Up/down buttons for a ticked row.
fn order_buttons(ui: &mut Ui, list_index: Option<usize>, len: usize, op: &mut Option<ListOp>) {
    ui.horizontal(|ui| {
        match list_index {
            Some(i) => {
                if ui
                    .add_enabled(i > 0, egui::Button::new("\u{25B2}").small())
                    .on_hover_text("Move up")
                    .clicked()
                {
                    *op = Some(ListOp::Up(i));
                }
                if ui
                    .add_enabled(i + 1 < len, egui::Button::new("\u{25BC}").small())
                    .on_hover_text("Move down")
                    .clicked()
                {
                    *op = Some(ListOp::Down(i));
                }
            }
            None => {
                ui.add_space(46.0);
            }
        };
    });
}

impl SettingsApp {
    pub(in crate::ui) fn profiles_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Profiles",
            "All profiles stored on the wheel base. Tick the ones the profile button should cycle \
             through and put them in the order you want.",
        );
        crate::ui::theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Refresh from wheel base").clicked() {
                    self.send(UiCommand::RefreshLists);
                }
                if !self.shared.vrs_connected {
                    warn_label(ui, "Wheel base not connected");
                }
            });
            ui.add_space(6.0);

            let reported = self.shared.profiles.clone();
            // Without a device list nothing can be called "missing".
            let available: Vec<String> = match &reported {
                Some(p) => p.names.clone(),
                None => self.draft.profile_list.clone(),
            };
            if reported.is_none() {
                ui.label(
                    "The wheel base has not reported its profiles yet. The saved list is shown.",
                );
            }
            let active = reported
                .as_ref()
                .and_then(|p| p.current_name())
                .map(str::to_string);
            let rows = logic::list_rows(&self.draft.profile_list, &available);
            let len = self.draft.profile_list.len();
            let mut op: Option<ListOp> = None;
            let mut apply: Option<String> = None;

            egui::Grid::new("profiles_grid")
                .striped(true)
                .num_columns(5)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    for h in ["Use", "Order", "Profile", "", ""] {
                        ui.strong(h);
                    }
                    ui.end_row();
                    for row in &rows {
                        let mut ticked = row.ticked;
                        if ui.checkbox(&mut ticked, "").changed() {
                            op = Some(ListOp::Tick(row.name.clone(), ticked));
                        }
                        order_buttons(ui, row.list_index, len, &mut op);
                        if row.missing {
                            ui.label(RichText::new(&row.name).strikethrough());
                        } else if row.ticked {
                            ui.strong(&row.name);
                        } else {
                            ui.label(&row.name);
                        }
                        ui.horizontal(|ui| {
                            if row.missing {
                                warn_label(ui, "\u{26A0} no longer on the wheel base (skipped)");
                            } else if active.as_deref() == Some(row.name.as_str()) {
                                crate::ui::theme::active_pill(ui);
                            }
                        });
                        if !row.missing
                            && ui
                                .add_enabled(
                                    self.shared.vrs_connected,
                                    egui::Button::new("Apply now").small(),
                                )
                                .clicked()
                        {
                            apply = Some(row.name.clone());
                        }
                        ui.end_row();
                    }
                });
            if rows.is_empty() {
                ui.label("No profiles to show.");
            }
            if let Some(op) = op {
                apply_list_op(&mut self.draft.profile_list, op);
            }
            if let Some(name) = apply {
                self.send(UiCommand::ApplyProfileNow(name.clone()));
                self.info(format!("Applying profile '{name}'..."));
            }
        });
    }

    pub(in crate::ui) fn calibrations_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Calibrations",
            "All calibration profiles stored on the wheel base. Each one holds the steering center \
             of a rim; create or recalibrate them once per rim in the DirectForce Config Tool. Tick \
             the ones the calibration button should cycle through and put them in the order you \
             want.",
        );
        crate::ui::theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Refresh from wheel base").clicked() {
                    self.send(UiCommand::RefreshLists);
                }
                if !self.shared.vrs_connected {
                    warn_label(ui, "Wheel base not connected");
                }
            });
            ui.add_space(6.0);

            let reported = self.shared.calibration_profiles.clone();
            if let Some(list) = &reported {
                // Every calibration profile on the device is a calibration (same name), so the
                // auto-calibration rules and the engine can refer to it.
                logic::sync_calibrations(&mut self.draft, &list.names);
            }
            // Without a device list nothing can be called "missing".
            let available: Vec<String> = match &reported {
                Some(p) => p.names.clone(),
                None => self.draft.calibration_list.clone(),
            };
            if reported.is_none() {
                ui.label(
                "The wheel base has not reported its calibration profiles yet. The saved list is \
                 shown.",
            );
            }
            let active = reported
                .as_ref()
                .and_then(|p| p.current_name())
                .map(str::to_string);
            let rows = logic::list_rows(&self.draft.calibration_list, &available);
            let len = self.draft.calibration_list.len();
            let mut op: Option<ListOp> = None;
            let mut apply: Option<String> = None;

            egui::Grid::new("calibrations_grid")
                .striped(true)
                .num_columns(5)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    for h in ["Use", "Order", "Calibration profile", "", ""] {
                        ui.strong(h);
                    }
                    ui.end_row();
                    for row in &rows {
                        let mut ticked = row.ticked;
                        if ui.checkbox(&mut ticked, "").changed() {
                            op = Some(ListOp::Tick(row.name.clone(), ticked));
                        }
                        order_buttons(ui, row.list_index, len, &mut op);
                        if row.missing {
                            ui.label(RichText::new(&row.name).strikethrough());
                        } else if row.ticked {
                            ui.strong(&row.name);
                        } else {
                            ui.label(&row.name);
                        }
                        ui.horizontal(|ui| {
                            if row.missing {
                                warn_label(ui, "\u{26A0} no longer on the wheel base (skipped)");
                            } else if active.as_deref() == Some(row.name.as_str()) {
                                crate::ui::theme::active_pill(ui);
                            }
                        });
                        if !row.missing
                            && ui
                                .add_enabled(
                                    self.shared.vrs_connected,
                                    egui::Button::new("Apply now").small(),
                                )
                                .on_hover_text("Select this calibration profile on the wheel base")
                                .clicked()
                        {
                            apply = Some(row.name.clone());
                        }
                        ui.end_row();
                    }
                });
            if rows.is_empty() {
                ui.label("No calibration profiles to show.");
            }
            if let Some(op) = op {
                apply_list_op(&mut self.draft.calibration_list, op);
            }
            if let Some(name) = apply {
                self.send(UiCommand::ApplyCalibrationNow {
                    calibration_profile: name.clone(),
                    name: name.clone(),
                });
                self.info(format!("Applying calibration '{name}'..."));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn list_ops_apply() {
        let mut l = names(&["A", "B", "C"]);
        apply_list_op(&mut l, ListOp::Down(0));
        assert_eq!(l, ["B", "A", "C"]);
        apply_list_op(&mut l, ListOp::Up(2));
        assert_eq!(l, ["B", "C", "A"]);
        apply_list_op(&mut l, ListOp::Tick("D".into(), true));
        apply_list_op(&mut l, ListOp::Tick("B".into(), false));
        assert_eq!(l, ["C", "A", "D"]);
    }
}
