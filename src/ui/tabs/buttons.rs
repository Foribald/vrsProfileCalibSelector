//! Buttons tab: which controller button triggers which selector.

use eframe::egui;
use eframe::egui::Ui;

use super::{page_header, warn_label};
use crate::{
    core::{
        settings::{Binding, BindingAction, MAX_BUTTON},
        types::DeviceSignature,
    },
    input::keyboard,
    ui::{
        SettingsApp,
        capture::CaptureTarget,
        logic::{self, binding_devices, device_label, is_visible, visible_signatures},
    },
};

/// F9: the key a new keyboard binding starts on.
const KEY_DEFAULT: u8 = 0x78;

fn action_label(a: BindingAction) -> &'static str {
    match a {
        BindingAction::Profile => "Next profile",
        BindingAction::Calibration => "Next calibration",
    }
}

impl SettingsApp {
    pub(in crate::ui) fn buttons_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "Buttons",
            "Each press opens the list (highlighting the active entry), more presses step \
             through it, and the highlighted entry is applied after the selection timeout. \
             Controller buttons and PC keyboard keys both work, and several per action are \
             fine, for example one on each rim. A bound key still reaches the game and every \
             other program, so function keys or the numeric keypad are good choices.",
        );
        crate::ui::theme::card(ui, |ui| {
            let visible = visible_signatures(&self.draft);
            let pickable = binding_devices(&self.draft);
            let mut remove: Option<usize> = None;
            let mut start_bind: Option<usize> = None;
            let mut cancel_bind = false;
            let binding_in_progress = match &self.capture_job {
                Some(job) => match job.target {
                    CaptureTarget::Binding(i) => Some(i),
                    CaptureTarget::Identify => None,
                },
                None => None,
            };
            let any_capture = self.capture_job.is_some();

            if self.draft.bindings.is_empty() {
                ui.label("No buttons bound yet.");
            } else {
                let dups = duplicate_indices(&self.draft.bindings);
                egui::Grid::new("bindings_grid")
                    .striped(true)
                    .num_columns(5)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        for h in ["Action", "Device", "Button / key", "", ""] {
                            ui.strong(h);
                        }
                        ui.end_row();

                        for i in 0..self.draft.bindings.len() {
                            let shown = is_visible(&self.draft, &self.draft.bindings[i].device);
                            let binding = &mut self.draft.bindings[i];

                            egui::ComboBox::from_id_salt(("bind_action", i))
                                .selected_text(action_label(binding.action))
                                .show_ui(ui, |ui| {
                                    for a in [BindingAction::Profile, BindingAction::Calibration] {
                                        ui.selectable_value(
                                            &mut binding.action,
                                            a,
                                            action_label(a),
                                        );
                                    }
                                });

                            let mut label = device_label(&binding.device);
                            if !shown {
                                label.push_str("  (hidden)");
                            }
                            egui::ComboBox::from_id_salt(("bind_device", i))
                                .selected_text(label)
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    for sig in &pickable {
                                        let selected = logic::same_device(sig, &binding.device);
                                        if ui
                                            .selectable_label(selected, device_label(sig))
                                            .clicked()
                                        {
                                            binding.device = sig.clone();
                                            // Keep the number meaningful for the new kind of device.
                                            if sig.is_keyboard() {
                                                if !keyboard::is_bindable(binding.button) {
                                                    binding.button = KEY_DEFAULT;
                                                }
                                            } else {
                                                binding.button = binding.button.min(MAX_BUTTON);
                                            }
                                        }
                                    }
                                    if visible.is_empty() {
                                        ui.weak(
                                        "Tick a controller in the Devices tab to bind its buttons",
                                    );
                                    }
                                });

                            if binding.device.is_keyboard() {
                                ui.label(keyboard::key_name(binding.button));
                            } else {
                                ui.add(
                                    egui::DragValue::new(&mut binding.button)
                                        .range(1..=MAX_BUTTON)
                                        .prefix("Button "),
                                );
                            }

                            if binding_in_progress == Some(i) {
                                if ui.button("Cancel").clicked() {
                                    cancel_bind = true;
                                }
                            } else if ui
                                .add_enabled(!any_capture, egui::Button::new("Press to bind"))
                                .clicked()
                            {
                                start_bind = Some(i);
                            }

                            ui.horizontal(|ui| {
                                if ui.button("\u{2715}").on_hover_text("Remove").clicked() {
                                    remove = Some(i);
                                }
                                if !shown {
                                    warn_label(ui, "\u{26A0} device is hidden");
                                }
                                if dups.contains(&i) {
                                    warn_label(ui, "\u{26A0} same button used twice");
                                }
                            });
                            ui.end_row();
                        }
                    });
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                // A ticked controller if there is one, otherwise the keyboard.
                let default_device = visible
                    .first()
                    .cloned()
                    .unwrap_or_else(DeviceSignature::keyboard);
                for action in [BindingAction::Profile, BindingAction::Calibration] {
                    let add = ui.button(format!("+ Add '{}' button", action_label(action)));
                    if add.clicked() {
                        self.draft.bindings.push(Binding {
                            action,
                            device: default_device.clone(),
                            button: if default_device.is_keyboard() {
                                KEY_DEFAULT
                            } else {
                                1
                            },
                        });
                    }
                }
                if visible.is_empty() {
                    ui.weak("No controllers shown yet (Devices tab). Keyboard keys work already.");
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| self.capture_status(ui));

            if let Some(i) = remove {
                self.draft.bindings.remove(i);
                // a running bind for a later row would now point at the wrong binding
                self.cancel_capture();
            }
            if cancel_bind {
                self.cancel_capture();
            }
            if let Some(i) = start_bind {
                self.start_capture(ctx, CaptureTarget::Binding(i));
            }
        });
    }
}

/// Bindings that use the same device button as an earlier or later binding.
fn duplicate_indices(bindings: &[Binding]) -> Vec<usize> {
    (0..bindings.len())
        .filter(|&i| {
            bindings.iter().enumerate().any(|(j, b)| {
                j != i
                    && b.button == bindings[i].button
                    && logic::same_device(&b.device, &bindings[i].device)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(button: u8, pid: u16) -> Binding {
        Binding {
            action: BindingAction::Profile,
            device: DeviceSignature::new(1, pid),
            button,
        }
    }

    #[test]
    fn duplicates_are_same_device_and_button() {
        let list = vec![b(1, 1), b(1, 2), b(1, 1), b(2, 1)];
        assert_eq!(duplicate_indices(&list), vec![0, 2]);
        assert!(duplicate_indices(&[]).is_empty());
    }
}
