//! History tab: the last profile and calibration changes, newest first, with "Export JSON".

use eframe::egui::{self, RichText, Ui};

use super::page_header;
use crate::{
    core::history::{self, MAX_ENTRIES, Mode},
    ui::{
        SettingsApp,
        theme::{self, color},
    },
};

impl SettingsApp {
    pub(in crate::ui) fn history_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "History",
            &format!(
                "The last {MAX_ENTRIES} profile and calibration changes, newest first. Auto: an \
                 auto rule made it; Manual: a wheel button, a key or the Status page."
            ),
        );
        let changes = self.shared.history.clone();

        ui.horizontal(|ui| {
            let idle = !self.io.busy() && !changes.is_empty();
            let export = ui
                .add_enabled_ui(idle, |ui| {
                    theme::secondary_button(ui, &format!("{}  Export JSON", theme::icon::DOWNLOAD))
                })
                .inner
                .on_hover_text("Save the whole history as a JSON file");
            if export.clicked() {
                self.io.start_history_export(ctx, changes.to_vec());
            }
            ui.label(theme::muted(match changes.len() {
                0 => "No changes yet".to_string(),
                1 => "1 change".to_string(),
                n => format!("{n} changes"),
            }));
        });
        ui.add_space(12.0);

        if changes.is_empty() {
            return;
        }
        theme::card(ui, |ui| {
            egui::Grid::new("history")
                .num_columns(6)
                .striped(true)
                .spacing([20.0, 10.0])
                .show(ui, |ui| {
                    for title in ["Time", "Type", "Name", "Mode", "Trigger", "Result"] {
                        ui.label(
                            RichText::new(title)
                                .font(theme::label_sm())
                                .color(color::OUTLINE),
                        );
                    }
                    ui.end_row();
                    for change in changes.iter() {
                        ui.label(
                            theme::mono(history::display_time(&change.time))
                                .color(color::ON_SURFACE),
                        );
                        ui.label(theme::muted(change.kind.title()));
                        ui.label(RichText::new(&change.name).color(color::ON_SURFACE));
                        let mode_color = match change.mode {
                            Mode::Auto => color::TEAL,
                            Mode::Manual => color::PRIMARY,
                        };
                        theme::tag(ui, change.mode.title(), mode_color);
                        ui.label(theme::muted(&change.trigger));
                        match &change.error {
                            None => {
                                ui.label(RichText::new("Applied").color(color::TEAL));
                            }
                            Some(e) => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("Failed: {e}")).color(color::ERROR),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(e);
                            }
                        }
                        ui.end_row();
                    }
                });
        });
    }
}
