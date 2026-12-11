//! General tab: wheel base status and pause, startup and tray, behaviour (timeout, voice),
//! Config Tool path (SDK source), settings file.

use eframe::egui;
use eframe::egui::{RichText, Ui};

use super::{error_label, good_color, page_header, warn_label};
use crate::{
    core::{paths, types::UiCommand},
    ui::{SettingsApp, theme},
    vrs,
};

/// A titled inset block of the General card.
fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    theme::inset(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).font(theme::title_md()));
        add(ui);
    });
    ui.add_space(8.0);
}

impl SettingsApp {
    pub(in crate::ui) fn general_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "General",
            "Connection, startup behaviour and where the VRS SDK is taken from.",
        );
        // Without the SDK nothing else works, so its source comes first until it loads.
        let sdk_first = self.shared.sdk_problem.is_some();
        theme::card(ui, |ui| {
            if sdk_first {
                self.config_tool_section(ui, ctx);
            }
            self.wheel_base_section(ui);
            self.startup_section(ui);
            self.behaviour_section(ui);
            if !sdk_first {
                self.config_tool_section(ui, ctx);
            }
            self.settings_file_section(ui, ctx);
        });
    }

    fn wheel_base_section(&mut self, ui: &mut Ui) {
        section(ui, "Wheel base", |ui| {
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
    }

    fn startup_section(&mut self, ui: &mut Ui) {
        section(ui, "Startup & Tray", |ui| {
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
            ui.checkbox(
                &mut self.draft.general.minimize_to_tray,
                "Closing the window keeps the app running in the tray (otherwise closing exits)",
            );
        });
    }

    fn behaviour_section(&mut self, ui: &mut Ui) {
        section(ui, "Behaviour", |ui| {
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
            ui.horizontal(|ui| {
                ui.label("Startup delay:");
                ui.add(
                    egui::DragValue::new(&mut self.draft.general.settle_delay_s)
                        .range(0..=crate::core::settings::MAX_SETTLE_DELAY_S)
                        .speed(0.1)
                        .suffix(" s"),
                );
                ui.weak(
                    "nothing is switched for this long after the app starts and after the wheel \
                     base connects (0 = no delay)",
                );
            });
            ui.checkbox(
                &mut self.draft.general.speak,
                "Speak the applied entry (text to speech, useful in exclusive fullscreen)",
            );
        });
    }

    fn config_tool_section(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        section(
            ui,
            "DirectForce Config Tool (source of the VRS SDK)",
            |ui| {
                ui.weak(
                    "The app reads VRS's SDK files out of the DirectForce Config Tool program. It \
                 does not need to be installed, and the app never runs it. Point this to either \
                 the installed DirectForce Config tool.exe or the file as downloaded from VRS \
                 (e.g. DirectForce.1.0.0.1.app.exe): both are the same program. VRS ONE cannot \
                 be used: it does not contain the SDK.",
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
                        .hint_text(paths::display(&default_path))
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
                            "Empty = default install location ({}){}",
                            paths::display(&default_path),
                            if default_path.is_file() {
                                ""
                            } else {
                                ", which was not found"
                            }
                        ));
                    }
                }
                self.sdk_extraction_row(ui);
            },
        );
    }

    fn settings_file_section(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        section(ui, "Settings file", |ui| {
            ui.weak(format!(
                "Saved automatically to {}",
                paths::display(&self.ui.settings_path)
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
    }

    /// Where the SDK was extracted, whether it is current, and the "Re-extract SDK" button.
    fn sdk_extraction_row(&mut self, ui: &mut Ui) {
        let exe = vrs::commands::resolve_config_tool(self.draft.general.config_tool_exe.as_deref());
        let sdk_dir = paths::sdk_dir();
        let loaded = vrs::real::sdk_loaded();
        let up_to_date = vrs::bundle::is_up_to_date(&exe, &sdk_dir);
        ui.horizontal_wrapped(|ui| {
            let button = ui
                .add_enabled(exe.is_file(), egui::Button::new("Re-extract SDK"))
                .on_hover_text(
                    "Take the SDK files out of the Config Tool again, e.g. after updating it. \
                     This also happens by itself at startup when the Config Tool file changed.",
                )
                .on_disabled_hover_text("Set the path of the Config Tool first.");
            if button.clicked() {
                match vrs::bundle::invalidate(&sdk_dir) {
                    Err(e) => self.error(format!("Cannot reset the SDK extraction: {e:#}")),
                    // Loaded SDK files are in use until the app exits (never unloaded).
                    Ok(()) if loaded => self.info(
                        "The SDK will be extracted again when the app next starts. \
                         Restart it: Exit from the tray menu, then start it again.",
                    ),
                    Ok(()) => {
                        // Nothing loaded yet: a reconnect extracts and loads it right away.
                        self.flush_pending();
                        self.send(UiCommand::RefreshLists);
                        self.info("Extracting the VRS SDK from the Config Tool...");
                    }
                }
            }
            if loaded && !up_to_date {
                warn_label(
                    ui,
                    "The Config Tool changed since its SDK was loaded (or a re-extract was asked \
                     for). Restart the app to use the new SDK files.",
                );
            } else if up_to_date {
                ui.weak(format!(
                    "SDK files extracted to {}",
                    paths::display(&sdk_dir)
                ));
            } else if self.shared.sdk_problem.is_some() {
                // The banner above the page says why.
                error_label(ui, "No SDK files extracted.");
            } else {
                ui.weak("The SDK files are extracted when the app first connects.");
            }
        });
    }
}
