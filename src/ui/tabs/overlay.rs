//! Overlay tab: where and how the selection overlay is drawn.

use eframe::egui;
use eframe::egui::Ui;

use super::page_header;
use crate::{
    core::settings::{Anchor, OverlaySettings},
    ui::SettingsApp,
};

pub fn anchor_label(a: Anchor) -> &'static str {
    match a {
        Anchor::TopLeft => "Top left",
        Anchor::TopRight => "Top right",
        Anchor::BottomLeft => "Bottom left",
        Anchor::BottomRight => "Bottom right",
        Anchor::Center => "Center",
    }
}

const ANCHORS: [Anchor; 5] = [
    Anchor::TopLeft,
    Anchor::TopRight,
    Anchor::BottomLeft,
    Anchor::BottomRight,
    Anchor::Center,
];

impl SettingsApp {
    pub(in crate::ui) fn overlay_tab(&mut self, ui: &mut Ui) {
        page_header(
            ui,
            "Overlay",
            "The click-through list shown while you select a profile or calibration. Games in \
             exclusive fullscreen draw over it: use borderless or windowed mode, or turn on \
             spoken announcements in General.",
        );
        crate::ui::theme::card(ui, |ui| {
            let o: &mut OverlaySettings = &mut self.draft.overlay;

            egui::Grid::new("overlay_grid")
                .num_columns(2)
                .spacing([14.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Monitor");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut o.monitor).range(0..=15));
                        ui.weak("0 = primary monitor");
                    });
                    ui.end_row();

                    ui.label("Anchor");
                    egui::ComboBox::from_id_salt("overlay_anchor")
                        .selected_text(anchor_label(o.anchor))
                        .show_ui(ui, |ui| {
                            for a in ANCHORS {
                                ui.selectable_value(&mut o.anchor, a, anchor_label(a));
                            }
                        });
                    ui.end_row();

                    ui.label("Offset");
                    ui.horizontal(|ui| {
                        ui.label("X");
                        ui.add(
                            egui::DragValue::new(&mut o.offset[0])
                                .range(-5000..=5000)
                                .suffix(" px"),
                        );
                        ui.label("Y");
                        ui.add(
                            egui::DragValue::new(&mut o.offset[1])
                                .range(-5000..=5000)
                                .suffix(" px"),
                        );
                    });
                    ui.end_row();

                    ui.label("Font size");
                    ui.add(egui::Slider::new(&mut o.font_px, 8..=200).suffix(" px"));
                    ui.end_row();

                    ui.label("Opacity");
                    ui.add(egui::Slider::new(&mut o.opacity, 0.05..=1.0).fixed_decimals(2));
                    ui.end_row();
                });

            ui.add_space(12.0);
            let preview = self.ui.overlay_preview.clone();
            ui.horizontal(|ui| {
                let button = ui.add_enabled(preview.is_some(), egui::Button::new("Preview"));
                let button = if preview.is_none() {
                    button.on_disabled_hover_text(
                        "The overlay is not connected to the settings window yet",
                    )
                } else {
                    button.on_hover_text("Show the overlay with these settings for a moment")
                };
                if button.clicked()
                    && let Some(preview) = preview
                {
                    preview(self.draft.overlay.clone());
                    self.info("Overlay preview requested");
                }
                ui.weak("Changes are applied live as you edit.");
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_anchor_has_a_distinct_label() {
        let labels: Vec<_> = ANCHORS.iter().map(|a| anchor_label(*a)).collect();
        let mut dedup = labels.clone();
        dedup.sort();
        dedup.dedup();
        assert_eq!(dedup.len(), ANCHORS.len());
    }
}
