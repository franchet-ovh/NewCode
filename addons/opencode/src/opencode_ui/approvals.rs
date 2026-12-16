//! Provider-owned permissions and single/multiple-choice questions.
use super::{OpenCodeUi, Operation, string};
use crate::ui_theme as theme;
use serde_json::json;
impl OpenCodeUi {
    pub(super) fn approvals(&mut self, ui: &mut egui::Ui) {
        if !self.has_permissions() && self.questions.is_empty() {
            return;
        }
        let mut action = None;
        let mut form_action = None;
        let v2 = self.uses_v2();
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
                for question in &self.questions {
                    let id = string(question, "id");
                    let answering = self.answering(id);
                    if v2 {
                        let answers = self.form_answers.entry(id.into()).or_default();
                        ui.push_id(id, |ui| {
                            crate::assistant_ui::content::approval_frame(ui).show(ui, |ui| {
                                ui.add_enabled_ui(self.stream_online && !answering, |ui| {
                                    if let Some((method, body)) =
                                        super::forms::form(ui, question, answers)
                                    {
                                        form_action = Some((id.to_owned(), method, body));
                                    }
                                });
                            });
                        });
                        continue;
                    }
                    let questions = question["questions"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    let answers = self.answers.entry(id.into()).or_default();
                    answers.selected.resize(questions.len(), vec![]);
                    answers.custom.resize(questions.len(), String::new());
                    ui.push_id(id, |ui| {
                        crate::assistant_ui::content::approval_frame(ui).show(ui, |ui| {
                            ui.add_enabled_ui(!answering, |ui| {
                                for (index, question) in questions.iter().enumerate() {
                                    ui.push_id(index, |ui| {
                                        ui.strong(string(question, "header"));
                                        ui.add(
                                            egui::Label::new(string(question, "question")).wrap(),
                                        );
                                        for option in
                                            question["options"].as_array().into_iter().flatten()
                                        {
                                            let label = string(option, "label");
                                            let selected =
                                                answers.selected[index].iter().any(|s| s == label);
                                            if ui
                                                .selectable_label(selected, label)
                                                .on_hover_text(string(option, "description"))
                                                .clicked()
                                            {
                                                if question["multiple"] != true {
                                                    answers.selected[index].clear();
                                                }
                                                if selected {
                                                    answers.selected[index].retain(|s| s != label);
                                                } else {
                                                    answers.selected[index].push(label.into());
                                                }
                                            }
                                        }
                                        if question["custom"] != false {
                                            ui.add(
                                                focus_addon_support::ui_theme::singleline(
                                                    &mut answers.custom[index],
                                                )
                                                .hint_text("Your answer…")
                                                .desired_width(f32::INFINITY),
                                            );
                                        }
                                    });
                                }
                                let complete = answers.selected.iter().zip(&answers.custom).all(
                                    |(choices, text)| {
                                        !choices.is_empty() || !text.trim().is_empty()
                                    },
                                );
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            complete,
                                            focus_addon_support::ui_theme::control_button(
                                                "Submit answer",
                                            ),
                                        )
                                        .clicked()
                                    {
                                        let values: Vec<Vec<String>> = answers
                                            .selected
                                            .iter()
                                            .zip(&answers.custom)
                                            .zip(&questions)
                                            .map(|((choices, text), question)| {
                                                let mut result = if !text.trim().is_empty()
                                                    && question["multiple"] != true
                                                {
                                                    vec![]
                                                } else {
                                                    choices.clone()
                                                };
                                                if !text.trim().is_empty() {
                                                    result.push(text.trim().into());
                                                }
                                                result
                                            })
                                            .collect();
                                        action = Some((
                                            id.to_owned(),
                                            format!("/question/{id}/reply"),
                                            Some(json!({"answers":values})),
                                        ));
                                    }
                                    if ui
                                        .add(focus_addon_support::ui_theme::control_button(
                                            "Dismiss",
                                        ))
                                        .clicked()
                                    {
                                        action = Some((
                                            id.to_owned(),
                                            format!("/question/{id}/reject"),
                                            None,
                                        ));
                                    }
                                });
                            });
                        })
                    });
                }
            });
        if let Some((key, reply)) = permission_action {
            self.answer_permission(key, reply);
        }
        if let Some((id, method, body)) = form_action
            && let Some(session) = &self.session
        {
            let suffix = if method == "POST" { "/reply" } else { "" };
            self.request(
                Operation::QuestionAnswer { id: id.clone() },
                method,
                format!("/api/session/{session}/form/{id}{suffix}"),
                body,
            );
        }
        if let Some((id, mut path, body)) = action {
            if self
                .questions
                .iter()
                .any(|r| string(r, "id") == id && r["_v2"] == true)
                && let Some(session) = &self.session
            {
                path = format!("/api/session/{session}{path}");
            }
            self.request(Operation::QuestionAnswer { id }, "POST", path, body);
        }
    }

    fn answering(&self, id: &str) -> bool {
        self.requests.values().any(|p| {
            p.epoch == self.epoch
                && matches!(&p.operation, Operation::QuestionAnswer { id: current } if current == id)
        })
    }
}
