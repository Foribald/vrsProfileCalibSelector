//! Devices tab: discovered controllers, "show" ticks, identify by pressing a button.

use eframe::egui;
use eframe::egui::{RichText, Ui};

use super::{good_color, page_header, warn_label};
use crate::{
    core::types::DiscoverySource,
    ui::{
        SettingsApp,
        capture::CaptureTarget,
        logic::{self, ambiguous_devices, is_vrs_device, merged_devices},
    },
};

fn source_label(s: DiscoverySource) -> &'static str {
    match s {
        DiscoverySource::Hid => "HID",
        DiscoverySource::Registry => "Windows",
        DiscoverySource::WinMm => "WinMM",
    }
}

impl SettingsApp {
    pub(in crate::ui) fn devices_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "Devices",
            "Tick the controllers you use. Only ticked devices appear in the Buttons and Auto \
             Calibration pickers.",
        );
        crate::ui::theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                let capturing = self.capture_job.is_some();
                if ui
                    .add_enabled(
                        !capturing,
                        egui::Button::new("Identify by pressing a button"),
                    )
                    .on_hover_text("Press any button on a controller to find it in the list")
                    .clicked()
                {
                    self.start_capture(ctx, CaptureTarget::Identify);
                }
                if ui
                    .button("Rescan")
                    .on_hover_text("Scan for controllers now")
                    .clicked()
                {
                    if crate::input::hotplug::request_rescan() {
                        self.info("Rescanning controllers...");
                    } else {
                        self.info("Device scanning is not running");
                    }
                }
                self.capture_status(ui);
            });
            ui.add_space(6.0);

            let rows = merged_devices(&self.shared.devices, &self.draft);
            if rows.is_empty() {
                ui.label(
                "No controllers found yet. Plug one in, or press a button on it and use Identify.",
            );
                return;
            }
            let ambiguous = ambiguous_devices(&self.shared.devices);
            let mut set_visible: Option<(usize, bool)> = None;

            egui::Grid::new("devices_grid")
                .striped(true)
                .num_columns(6)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    for h in ["Show", "Name", "VID:PID", "Serial", "Seen by", "Status"] {
                        ui.strong(h);
                    }
                    ui.end_row();

                    for (i, row) in rows.iter().enumerate() {
                        let sig = &row.signature;
                        let mut visible = logic::is_visible(&self.draft, sig);
                        if ui.checkbox(&mut visible, "").changed() {
                            set_visible = Some((i, visible));
                        }
                        ui.horizontal(|ui| {
                            ui.label(sig.name.as_deref().unwrap_or("(unnamed)"));
                            if is_vrs_device(sig) {
                                ui.label(RichText::new("VRS").strong().small());
                            }
                        });
                        ui.monospace(format!(
                            "{}:{}",
                            sig.vid.to_uppercase(),
                            sig.pid.to_uppercase()
                        ));
                        ui.label(sig.serial.as_deref().unwrap_or("-"));
                        let sources = if row.saved_only {
                            "saved".to_string()
                        } else {
                            row.sources
                                .iter()
                                .map(|s| source_label(*s))
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        ui.label(sources);
                        ui.horizontal(|ui| {
                            if row.connected {
                                let good = good_color(ui);
                                ui.label(RichText::new("\u{25CF} Connected").color(good));
                            } else {
                                ui.weak("\u{25CB} Not connected");
                            }
                            if !row.saved_only && ambiguous.contains(&i) {
                                warn_label(ui, "\u{26A0} identical twin, no serial").on_hover_text(
                                    "Another device has the same VID, PID and name and no serial \
                                     number, so they cannot be told apart. The first one is used.",
                                );
                            }
                        });
                        ui.end_row();
                    }
                });

            if let Some((i, visible)) = set_visible {
                let sig = rows[i].signature.clone();
                logic::set_device_visible(&mut self.draft, &sig, visible);
            }

            ui.add_space(8.0);
            ui.weak(
                "Identical wheels are told apart by serial number when they have one. Devices are \
             identified by VID/PID, never by USB port, so replugging into another port is fine.",
            );
        });
    }

    /// Progress or result line of the running / last capture.
    pub(in crate::ui) fn capture_status(&mut self, ui: &mut Ui) {
        if let Some(job) = &self.capture_job {
            ui.spinner();
            ui.label(format!(
                "Press a button on the controller... ({} s left)",
                job.remaining().as_secs() + 1
            ));
            if ui.button("Cancel").clicked() {
                self.cancel_capture();
            }
        } else if let Some(note) = &self.capture_note {
            ui.label(note);
        }
    }
}
