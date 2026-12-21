//! Provider-owned permissions.
use super::OpenCodeUi;
use crate::ui_theme as theme;
impl OpenCodeUi {
    pub(super) fn approvals(&mut self, ui: &mut egui::Ui) {
        if !self.has_permissions() {
            return;
        }
        let mut permission_action = None;
        egui::ScrollArea::vertical()
            .id_salt(("opencode_approvals", &self.session))
            .max_height((ui.available_height() * 0.4).min(200.0))
            .show(ui, |ui| {
                for (key, permission) in self.permissions.pending(self.session.as_deref()) {
                    let data = &permission.data;
                    ui.push_id(key, |ui| {
                        crate::assistant_ui::content::approval_frame(ui).show(ui, |ui| {
                            ui.colored_label(
                                theme::colors(ui).warning,
                                format!(
                                    "Permission requested for {}",
                                    data["permission"]
                                        .as_str()
                                        .or_else(|| data["action"].as_str())
                                        .unwrap_or("Tool")
                                ),
                            );
                            egui::ScrollArea::vertical()
                                .id_salt("permission_context")
                                .max_height(80.0)
                                .show(ui, |ui| {
                                    let command = data
                                        .pointer("/metadata/command")
                                        .and_then(serde_json::Value::as_str);
                                    if let Some(command) = command {
                                        crate::assistant_ui::content::literal(ui, command);
                                    }
                                    for pattern in data
                                        .get("patterns")
                                        .or_else(|| data.get("resources"))
                                        .and_then(serde_json::Value::as_array)
                                        .into_iter()
                                        .flatten()
                                        .filter_map(serde_json::Value::as_str)
                                        .filter(|pattern| Some(*pattern) != command)
                                    {
                                        crate::assistant_ui::content::literal(ui, pattern);
                                    }
                                });
                            ui.add_enabled_ui(
                                self.stream_online && permission.can_answer(),
                                |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        for (label, reply) in [
                                            ("Allow once", "once"),
                                            ("Always allow", "always"),
                                            ("Deny", "reject"),
                                        ] {
                                            if ui
                                                .add(focus_addon_support::ui_theme::control_button(
                                                    label,
                                                ))
                                                .clicked()
                                            {
                                                permission_action = Some((key.clone(), reply));
                                            }
                                        }
                                    });
                                },
                            );
                        })
                    });
                }
            });
        if let Some((key, reply)) = permission_action {
            self.answer_permission(key, reply);
        }
    }
}
