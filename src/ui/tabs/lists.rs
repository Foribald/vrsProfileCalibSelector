//! Profiles and Calibrations tabs: tick the entries the buttons cycle through and order them.

use eframe::egui;
use eframe::egui::{RichText, Ui};

use super::{error_label, good_color, page_header, warn_label};
use crate::{
    core::types::{Calibration, CalibrationValues, ROTATION_DEG_MAX, ROTATION_DEG_MIN, UiCommand},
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
            ui.label("The wheel base has not reported its profiles yet. The saved list is shown.");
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
                            let good = good_color(ui);
                            ui.label(RichText::new("\u{2022} active").color(good));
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
    }

    pub(in crate::ui) fn calibrations_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Calibrations",
            "A calibration selects one of the calibration profiles stored on the wheel base (it holds the steering center of a rim) and sets a rotation angle. Create or recalibrate those profiles in the DirectForce Config Tool. Capture the \
             current wheel base values while holding the rim straight, edit them, and tick the \
             ones the calibration button should cycle through.",
        );

        // ---- capture / add
        ui.horizontal(|ui| {
            ui.label("Name:");
            ui.add(
                egui::TextEdit::singleline(&mut self.new_calibration_name)
                    .hint_text("e.g. F28 rim")
                    .desired_width(160.0),
            );
            let name_ok = !self.new_calibration_name.trim().is_empty();
            let waiting = self.pending_capture.is_some();
            if ui
                .add_enabled(
                    name_ok && !waiting && self.shared.vrs_connected,
                    egui::Button::new("Capture current as..."),
                )
                .on_hover_text(
                    "Reads the active calibration profile and angle now set on the wheel base",
                )
                .clicked()
            {
                let name = self.new_calibration_name.trim().to_string();
                self.start_calibration_capture(name);
                self.new_calibration_name.clear();
            }
            if ui
                .add_enabled(name_ok, egui::Button::new("Add manually"))
                .clicked()
            {
                let unique = logic::unique_name(
                    self.new_calibration_name.trim(),
                    self.draft.calibrations.iter().map(|c| c.name.as_str()),
                );
                self.draft.calibrations.push(Calibration {
                    name: unique,
                    values: CalibrationValues {
                        calibration_profile: None,
                        rotation_deg: Some(540),
                    },
                });
                self.new_calibration_name.clear();
            }
            if self.pending_capture.is_some() {
                ui.spinner();
                ui.label("Reading the wheel base...");
            } else if !self.shared.vrs_connected {
                warn_label(ui, "Wheel base not connected: capture is unavailable");
            }
        });
        ui.add_space(6.0);

        // ---- table
        let names = logic::calibration_names(&self.draft);
        let rows = calibration_rows(&self.draft.calibration_list, &names);
        let len = self.draft.calibration_list.len();
        let active = self.shared.active_calibration.clone();
        let connected = self.shared.vrs_connected;
        let device_profiles: Vec<String> = self
            .shared
            .calibration_profiles
            .as_ref()
            .map(|p| p.names.clone())
            .unwrap_or_default();

        let mut op: Option<ListOp> = None;
        let mut rename: Option<(String, String)> = None;
        let mut delete: Option<String> = None;
        let mut apply: Option<String> = None;

        if rows.is_empty() {
            ui.label("No calibrations yet.");
        }
        egui::Grid::new("calibrations_grid")
            .striped(true)
            .num_columns(7)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                for h in ["Use", "Order", "Name", "Calibration profile", "Angle", "", ""] {
                    ui.strong(h);
                }
                ui.end_row();
                for row in &rows {
                    let mut ticked = row.list_index.is_some();
                    if ui.checkbox(&mut ticked, "").changed() {
                        op = Some(ListOp::Tick(row.name.clone(), ticked));
                    }
                    order_buttons(ui, row.list_index, len, &mut op);

                    let Some(ci) = row.cal_index else {
                        // listed but deleted
                        ui.label(RichText::new(&row.name).strikethrough());
                        ui.label("");
                        ui.label("");
                        warn_label(ui, "\u{26A0} does not exist (skipped)");
                        ui.label("");
                        ui.end_row();
                        continue;
                    };

                    // A name that is empty or already taken is kept in a side buffer and never
                    // reaches the settings, so the draft stays valid while the user types.
                    let committed = self.draft.calibrations[ci].name.clone();
                    let mut name = self
                        .cal_name_edits
                        .get(&committed)
                        .cloned()
                        .unwrap_or_else(|| committed.clone());
                    let edit = ui.add_sized(
                        [150.0, ui.spacing().interact_size.y],
                        egui::TextEdit::singleline(&mut name).id_salt(("cal_name", ci)),
                    );
                    if edit.changed() {
                        if logic::calibration_name_available(&names, ci, &name) {
                            self.cal_name_edits.remove(&committed);
                            rename = Some((committed.clone(), name.clone()));
                        } else {
                            self.cal_name_edits.insert(committed.clone(), name.clone());
                        }
                    } else if !edit.has_focus() {
                        // leaving the field with a rejected name reverts it
                        self.cal_name_edits.remove(&committed);
                    }
                    let problem = if self.cal_name_edits.contains_key(&committed) {
                        Some(if name.trim().is_empty() {
                            "name must not be empty"
                        } else {
                            "name already used"
                        })
                    } else {
                        logic::calibration_name_problem(&self.draft, ci)
                    };
                    let values = &mut self.draft.calibrations[ci].values;
                    calibration_profile_combo(
                        ui,
                        ("cal_profile", ci),
                        &mut values.calibration_profile,
                        &device_profiles,
                    );
                    rotation_editor(ui, &mut values.rotation_deg);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(connected, egui::Button::new("Apply now").small())
                            .on_hover_text("Select this calibration profile and set the angle on the wheel base")
                            .clicked()
                        {
                            apply = Some(row.name.clone());
                        }
                        if ui
                            .small_button("\u{2715}")
                            .on_hover_text("Delete")
                            .clicked()
                        {
                            delete = Some(row.name.clone());
                        }
                    });
                    ui.horizontal(|ui| {
                        if let Some(p) = problem {
                            error_label(ui, p);
                        } else if active.as_deref() == Some(row.name.as_str()) {
                            let good = good_color(ui);
                            ui.label(RichText::new("\u{2022} active").color(good));
                        }
                    });
                    ui.end_row();
                }
            });

        if let Some(op) = op {
            apply_list_op(&mut self.draft.calibration_list, op);
        }
        if let Some((old, new)) = rename {
            logic::rename_calibration(&mut self.draft, &old, &new);
        }
        if let Some(name) = delete {
            logic::remove_calibration(&mut self.draft, &name);
        }
        if let Some(name) = apply {
            self.send(UiCommand::ApplyCalibrationNow(name.clone()));
            self.info(format!("Applying calibration '{name}'..."));
        }
    }
}

/// One line of the calibrations table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CalRow {
    name: String,
    /// Index into `settings.calibrations` (`None`: listed but deleted).
    cal_index: Option<usize>,
    /// Position in `calibration_list` when ticked.
    list_index: Option<usize>,
}

/// Ticked calibrations in list order first (deleted ones flagged by `cal_index == None`), then
/// the rest in table order.
fn calibration_rows(list: &[String], names: &[String]) -> Vec<CalRow> {
    let mut rows: Vec<CalRow> = list
        .iter()
        .enumerate()
        .map(|(li, n)| CalRow {
            name: n.clone(),
            cal_index: names.iter().position(|x| x == n),
            list_index: Some(li),
        })
        .collect();
    for (ci, n) in names.iter().enumerate() {
        if !rows.iter().any(|r| r.cal_index == Some(ci)) {
            rows.push(CalRow {
                name: n.clone(),
                cal_index: Some(ci),
                list_index: None,
            });
        }
    }
    rows
}

/// Dropdown of the calibration profiles stored on the wheel base. `None` = leave unchanged.
/// A stored name that the device does not have is kept and shown with a warning.
fn calibration_profile_combo(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut Option<String>,
    on_device: &[String],
) {
    let missing = |name: &str| !on_device.is_empty() && !on_device.iter().any(|n| n == name);
    let shown = match value {
        None => "(unchanged)".to_string(),
        Some(n) if missing(n) => format!("\u{26A0} {n}"),
        Some(n) => n.clone(),
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(shown)
        .width(150.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, "(unchanged)");
            for n in on_device {
                ui.selectable_value(value, Some(n.clone()), n);
            }
            if let Some(n) = value.clone()
                && missing(&n)
            {
                ui.selectable_value(
                    value,
                    Some(n.clone()),
                    format!("\u{26A0} {n} (not on device)"),
                );
            }
        });
}

/// Optional whole-degree rotation angle: a tick to set it, then the value.
fn rotation_editor(ui: &mut egui::Ui, value: &mut Option<u16>) {
    ui.horizontal(|ui| {
        let mut on = value.is_some();
        if ui
            .checkbox(&mut on, "")
            .on_hover_text("Set the rotation angle (unticked = leave unchanged)")
            .changed()
        {
            *value = on.then_some(540);
        }
        if let Some(deg) = value {
            ui.add(
                egui::DragValue::new(deg)
                    .range(ROTATION_DEG_MIN..=ROTATION_DEG_MAX)
                    .speed(5.0)
                    .suffix(" deg"),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn calibration_rows_order_and_flags() {
        let rows = calibration_rows(&names(&["B", "Gone"]), &names(&["A", "B", "C"]));
        let flat: Vec<_> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.cal_index, r.list_index))
            .collect();
        assert_eq!(
            flat,
            [
                ("B", Some(1), Some(0)),
                ("Gone", None, Some(1)),
                ("A", Some(0), None),
                ("C", Some(2), None)
            ]
        );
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
