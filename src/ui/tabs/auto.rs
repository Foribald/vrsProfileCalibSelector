//! Auto Profile (per game) and Auto Calibration (per wheel) tabs.

use eframe::egui;
use eframe::egui::Ui;

use super::{page_header, profile_picker, string_picker, warn_label};
use crate::{
    core::{
        settings::{CalibrationRule, Game, ProfileRule},
        types::DeviceSignature,
    },
    ui::{
        SettingsApp,
        logic::{self, device_label, is_visible, visible_signatures},
    },
};

impl SettingsApp {
    pub(in crate::ui) fn auto_profile_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Auto Profile",
            "Switch the wheel base profile when a game starts. The profile is applied once; \
             pressing the profile button while the game runs wins, and nothing is reverted when \
             the game exits.",
        );
        crate::ui::theme::card(ui, |ui| {
            ui.checkbox(&mut self.draft.auto_profile.enabled, "Enable auto profile");
            ui.add_space(8.0);

            // ---- games
            ui.strong("Games");
            let mut delete_game: Option<usize> = None;
            egui::Grid::new("games_grid")
                .striped(true)
                .num_columns(4)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    for h in ["Game", "Process names", "", ""] {
                        ui.strong(h);
                    }
                    ui.end_row();
                    for i in 0..self.draft.auto_profile.games.len() {
                        let game = &mut self.draft.auto_profile.games[i];
                        if game.builtin {
                            ui.label(&game.name);
                            ui.label(game.exe_names.join(", "));
                            ui.weak("built-in");
                            ui.label("");
                        } else {
                            ui.add(
                                egui::TextEdit::singleline(&mut game.name)
                                    .id_salt(("game_name", i))
                                    .desired_width(160.0),
                            );
                            let buffer = self
                                .exe_buffers
                                .entry(game.id.clone())
                                .or_insert_with(|| game.exe_names.join(", "));
                            if ui
                                .add(
                                    egui::TextEdit::singleline(buffer)
                                        .id_salt(("game_exes", i))
                                        .hint_text("game.exe, other.exe")
                                        .desired_width(300.0),
                                )
                                .changed()
                            {
                                game.exe_names = logic::parse_exe_list(buffer);
                            }
                            ui.weak("custom");
                            if ui
                                .small_button("\u{2715}")
                                .on_hover_text("Delete game")
                                .clicked()
                            {
                                delete_game = Some(i);
                            }
                        }
                        ui.end_row();
                    }
                });
            if let Some(i) = delete_game {
                let removed = self.draft.auto_profile.games.remove(i);
                self.exe_buffers.remove(&removed.id);
                let before = self.draft.auto_profile.rules.len();
                self.draft
                    .auto_profile
                    .rules
                    .retain(|r| r.game_id != removed.id);
                let dropped = before - self.draft.auto_profile.rules.len();
                if dropped > 0 {
                    self.info(format!(
                        "Deleted '{}' and {dropped} rule(s) that used it",
                        removed.name
                    ));
                }
            }

            // ---- add custom game
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Add game:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_game_name)
                        .hint_text("name")
                        .desired_width(140.0),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_game_exes)
                        .hint_text("game.exe, other.exe")
                        .desired_width(260.0),
                );
                let exes = logic::parse_exe_list(&self.new_game_exes);
                let ok = !self.new_game_name.trim().is_empty() && !exes.is_empty();
                if ui.add_enabled(ok, egui::Button::new("Add")).clicked() {
                    let ids: Vec<&str> = self
                        .draft
                        .auto_profile
                        .games
                        .iter()
                        .map(|g| g.id.as_str())
                        .collect();
                    let id = logic::game_id(self.new_game_name.trim(), &ids);
                    self.draft.auto_profile.games.push(Game {
                        id,
                        name: self.new_game_name.trim().to_string(),
                        exe_names: exes,
                        builtin: false,
                    });
                    self.new_game_name.clear();
                    self.new_game_exes.clear();
                }
            });
            ui.add_space(12.0);

            // ---- rules
            ui.strong("Rules");
            let games: Vec<(String, String)> = self
                .draft
                .auto_profile
                .games
                .iter()
                .map(|g| (g.id.clone(), g.name.clone()))
                .collect();
            let game_names: Vec<String> = games.iter().map(|(_, n)| n.clone()).collect();
            let profiles: Option<Vec<String>> =
                self.shared.profiles.as_ref().map(|p| p.names.clone());
            let mut remove: Option<usize> = None;

            if self.draft.auto_profile.rules.is_empty() {
                ui.label("No rules yet.");
            } else {
                egui::Grid::new("profile_rules_grid")
                    .striped(true)
                    .num_columns(5)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for h in ["On", "When this game starts", "Apply profile", "", ""] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for i in 0..self.draft.auto_profile.rules.len() {
                            let rule = &mut self.draft.auto_profile.rules[i];
                            ui.checkbox(&mut rule.enabled, "");

                            let mut game_name = games
                                .iter()
                                .find(|(id, _)| *id == rule.game_id)
                                .map(|(_, n)| n.clone())
                                .unwrap_or_default();
                            if string_picker(
                                ui,
                                ("rule_game", i),
                                &mut game_name,
                                &game_names,
                                "(choose game)",
                            ) && let Some((id, _)) = games.iter().find(|(_, n)| *n == game_name)
                            {
                                rule.game_id = id.clone();
                            }

                            profile_picker(
                                ui,
                                ("rule_profile", i),
                                &mut rule.profile,
                                profiles.as_deref(),
                            );

                            if ui
                                .small_button("\u{2715}")
                                .on_hover_text("Delete rule")
                                .clicked()
                            {
                                remove = Some(i);
                            }
                            ui.horizontal(|ui| {
                                if let Some(p) = &profiles
                                    && !rule.profile.is_empty()
                                    && !p.contains(&rule.profile)
                                {
                                    warn_label(ui, "\u{26A0} profile not on the wheel base");
                                }
                                if rule.profile.is_empty() {
                                    warn_label(ui, "\u{26A0} no profile chosen");
                                }
                            });
                            ui.end_row();
                        }
                    });
            }
            if let Some(i) = remove {
                self.draft.auto_profile.rules.remove(i);
            }
            if ui
                .add_enabled(!games.is_empty(), egui::Button::new("+ Add rule"))
                .clicked()
            {
                let game_id = games.first().map(|(id, _)| id.clone()).unwrap_or_default();
                let profile = profiles
                    .as_ref()
                    .and_then(|p| p.first().cloned())
                    .unwrap_or_default();
                self.draft.auto_profile.rules.push(ProfileRule {
                    enabled: true,
                    game_id,
                    profile,
                });
            }
        });
    }

    pub(in crate::ui) fn auto_calibration_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Auto Calibration",
            "Apply a calibration when a steering wheel (rim) is connected, including at startup. \
             If several configured wheels are connected, the first rule in the table wins.",
        );
        crate::ui::theme::card(ui, |ui| {
            ui.checkbox(
                &mut self.draft.auto_calibration.enabled,
                "Enable auto calibration",
            );
            ui.add_space(8.0);

            let wheels: Vec<DeviceSignature> = visible_signatures(&self.draft);
            // The wheel base's calibration profiles once it reported them (like the profiles in
            // Auto Profile), so a deleted one is no longer offered; the saved ones before that.
            let reported = self.shared.calibration_profiles.as_ref();
            let calibrations: Vec<String> = match reported {
                Some(list) => list.names.clone(),
                None => logic::calibration_names(&self.draft),
            };
            let missing_text = if reported.is_some() {
                "\u{26A0} calibration not on the wheel base"
            } else {
                "\u{26A0} calibration does not exist"
            };
            let mut remove: Option<usize> = None;

            if self.draft.auto_calibration.rules.is_empty() {
                ui.label("No rules yet.");
            } else {
                let hidden: Vec<bool> = self
                    .draft
                    .auto_calibration
                    .rules
                    .iter()
                    .map(|r| !is_visible(&self.draft, &r.wheel))
                    .collect();
                egui::Grid::new("calibration_rules_grid")
                    .striped(true)
                    .num_columns(5)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for h in [
                            "On",
                            "When this wheel connects",
                            "Apply calibration",
                            "",
                            "",
                        ] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for i in 0..self.draft.auto_calibration.rules.len() {
                            let rule = &mut self.draft.auto_calibration.rules[i];
                            ui.checkbox(&mut rule.enabled, "");

                            let mut label = device_label(&rule.wheel);
                            if hidden[i] {
                                label.push_str("  (hidden)");
                            }
                            egui::ComboBox::from_id_salt(("cal_rule_wheel", i))
                                .selected_text(label)
                                .width(280.0)
                                .show_ui(ui, |ui| {
                                    for sig in &wheels {
                                        let selected = logic::same_device(sig, &rule.wheel);
                                        if ui
                                            .selectable_label(selected, device_label(sig))
                                            .clicked()
                                        {
                                            rule.wheel = sig.clone();
                                        }
                                    }
                                    if wheels.is_empty() {
                                        ui.weak("Tick a device in the Devices tab first");
                                    }
                                });

                            string_picker(
                                ui,
                                ("cal_rule_cal", i),
                                &mut rule.calibration,
                                &calibrations,
                                "(choose calibration)",
                            );

                            if ui
                                .small_button("\u{2715}")
                                .on_hover_text("Delete rule")
                                .clicked()
                            {
                                remove = Some(i);
                            }
                            ui.horizontal(|ui| {
                                if hidden[i] {
                                    warn_label(ui, "\u{26A0} wheel is hidden in Devices");
                                }
                                if !rule.calibration.is_empty()
                                    && !calibrations.contains(&rule.calibration)
                                {
                                    warn_label(ui, missing_text);
                                }
                            });
                            ui.end_row();
                        }
                    });
            }
            if let Some(i) = remove {
                self.draft.auto_calibration.rules.remove(i);
            }
            ui.horizontal(|ui| {
                let ok = !wheels.is_empty() && !calibrations.is_empty();
                if ui
                    .add_enabled(ok, egui::Button::new("+ Add rule"))
                    .clicked()
                {
                    self.draft.auto_calibration.rules.push(CalibrationRule {
                        enabled: true,
                        wheel: wheels[0].clone(),
                        calibration: calibrations[0].clone(),
                    });
                }
                if wheels.is_empty() {
                    warn_label(ui, "Tick a wheel in the Devices tab first.");
                } else if calibrations.is_empty() {
                    warn_label(ui, "Create a calibration first.");
                }
            });
        });
    }
}
