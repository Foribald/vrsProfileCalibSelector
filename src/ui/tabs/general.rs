//! General tab: wheel base status, pause, startup, timeout, voice, Config Tool path, settings file.

use eframe::egui;
use eframe::egui::{RichText, Ui};

use super::{error_label, good_color, page_header, warn_label};
use crate::{
    core::{paths, types::UiCommand},
    ui::SettingsApp,
};

impl SettingsApp {
    pub(in crate::ui) fn general_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "General",
            "Connection, startup behaviour and where the VRS SDK is taken from.",
        );
        crate::ui::theme::card(ui, |ui| {
            // ---- wheel base
            crate::ui::theme::inset(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new("Wheel base").font(crate::ui::theme::title_md()));
                ui.horizontal(|ui| {
                    if self.shared.vrs_connected {
                        let good = good_color(ui);
                        ui.label(RichText::new("\u{25CF} Connected").color(good));
                        if let Some(p) = self.shared.profiles.as_ref() {
                            ui.label(format!(
                                "{} profiles, active: {}",
                                p.names.len(),
                                p.current_name().unwrap_or("?")
                            ));
                        }
                    } else {
                        warn_label(ui, "\u{25CF} Not connected");
                        ui.weak("(connects when the wheel base is plugged in, or click Refresh)");
                    }
                    if ui.button("Refresh").clicked() {
                        self.send(UiCommand::RefreshLists);
                    }
                });
                ui.horizontal(|ui| {
                    let label = if self.paused {
                        "Resume buttons and auto rules"
                    } else {
                        "Pause buttons and auto rules"
                    };
                    if ui.button(label).clicked() {
                        let new = !self.paused;
                        self.set_paused(new);
                    }
                    if self.paused {
                        warn_label(ui, "Paused: button presses and auto rules are ignored.");
                    }
                });
                ui.weak(
                "The DirectForce Config Tool and VRS ONE can stay open, but they do not refresh \
                 their display after this app changes a profile or calibration.",
            );
            });
            ui.add_space(8.0);

            // ---- behaviour
            crate::ui::theme::inset(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new("Behaviour").font(crate::ui::theme::title_md()));
                let autostart_is_on = self.autostart_registered;
                ui.checkbox(&mut self.draft.general.autostart, "Start with Windows");
                if self.ui.manage_autostart
                    && self.draft.general.autostart != autostart_is_on
                    && self.draft.general.autostart == self.published.general.autostart
                {
                    ui.weak(format!(
                        "  (Windows startup entry is currently {})",
                        if autostart_is_on { "on" } else { "off" }
                    ));
                }

                ui.horizontal(|ui| {
                    ui.label("Selection timeout:");
                    ui.add(
                        egui::DragValue::new(&mut self.draft.general.selection_timeout_ms)
                            .range(500..=60_000)
                            .speed(25.0)
                            .suffix(" ms"),
                    );
                    ui.weak(format!(
                        "= {:.1} s without a press before the highlighted entry is applied",
                        self.draft.general.selection_timeout_ms as f32 / 1000.0
                    ));
                });

                ui.checkbox(
                &mut self.draft.general.minimize_to_tray,
                "Closing the window keeps the app running in the tray (otherwise closing exits)",
            );

                ui.checkbox(
                    &mut self.draft.general.speak,
                    "Speak the applied entry (text to speech, useful in exclusive fullscreen)",
                );
            });
            ui.add_space(8.0);

            // ---- config tool
            crate::ui::theme::inset(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new("DirectForce Config Tool (source of the VRS SDK)")
                        .font(crate::ui::theme::title_md()),
                );
                let default_path = paths::default_config_tool_exe();
                let mut text = self
                    .draft
                    .general
                    .config_tool_exe
                    .clone()
                    .unwrap_or_default();
                ui.horizontal(|ui| {
                    let edit = egui::TextEdit::singleline(&mut text)
                        .hint_text(default_path.display().to_string())
                        .desired_width((ui.available_width() - 190.0).max(200.0));
                    if ui.add(edit).changed() {
                        self.draft.general.config_tool_exe =
                            (!text.trim().is_empty()).then(|| text.trim().to_string());
                    }
                    if ui
                        .add_enabled(!self.io.busy(), egui::Button::new("Browse..."))
                        .clicked()
                    {
                        self.io.start_config_tool_pick(ctx);
                    }
                    if ui
                        .add_enabled(!text.is_empty(), egui::Button::new("Clear"))
                        .clicked()
                    {
                        self.draft.general.config_tool_exe = None;
                    }
                });
                match self.draft.general.config_tool_exe.as_deref() {
                    Some(p) if !std::path::Path::new(p).is_file() => {
                        error_label(ui, "That file does not exist.");
                    }
                    Some(_) => {}
                    None => {
                        ui.weak(format!(
                            "Empty = default location ({}){}",
                            default_path.display(),
                            if default_path.is_file() {
                                ""
                            } else {
                                ", which was not found"
                            }
                        ));
                    }
                }
            });
            ui.add_space(8.0);

            // ---- settings file
            crate::ui::theme::inset(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(egui::RichText::new("Settings file").font(crate::ui::theme::title_md()));
                ui.weak(format!(
                    "Saved automatically to {}",
                    self.ui.settings_path.display()
                ));
                ui.horizontal(|ui| {
                    let idle = !self.io.busy() && self.io.pending.is_none();
                    if ui
                        .add_enabled(idle, egui::Button::new("Export..."))
                        .on_hover_text("Write all settings to a file you choose")
                        .clicked()
                    {
                        if self.draft != self.published
                            && !crate::ui::logic::validation_problems(&self.draft).is_empty()
                        {
                            self.error("Fix the validation problems before exporting.");
                        } else {
                            self.flush_pending();
                            let settings = self.draft.clone();
                            self.io.start_export(ctx, settings);
                        }
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("Import..."))
                        .on_hover_text("Replace all settings with the contents of a file")
                        .clicked()
                    {
                        self.flush_pending();
                        let current = self.draft.clone();
                        self.io.start_import(ctx, current);
                    }
                    if self.io.busy() {
                        ui.spinner();
                        ui.weak("waiting for the file dialog...");
                    }
                });
            });
        });
    }
}
