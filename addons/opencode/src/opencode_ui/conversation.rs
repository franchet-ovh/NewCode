//! Readable streaming messages, tools, reasoning, and completed Plan continuation.
use super::{OpenCodeUi, short, string};
use crate::assistant_ui::content;
use crate::ui_theme as theme;
impl OpenCodeUi {
    pub(super) fn conversation(&mut self, ui: &mut egui::Ui) {
        let height = ui.available_height().max(0.0);
        let mut go = false;
        let go_ready = self.go_ready();
        let can_send = self.can_send();
        egui::ScrollArea::vertical()
            .id_salt(("assistant_conversation", &self.session))
            .auto_shrink([false, false])
            .max_height(height)
            .min_scrolled_height(height)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.history_before.is_some()
                    && ui
                        .add_enabled(
                            !self.locked(),
                            focus_addon_support::ui_theme::control_button("Load earlier messages"),
                        )
                        .clicked()
                {
                    self.older_messages();
                }
                let failures = self.failures.conversation_errors(&self.messages);
                let answers: Vec<_> = self
                    .session
                    .as_ref()
                    .and_then(|session| self.answered_questions.get(session))
                    .into_iter()
                    .flatten()
                    .map(|answer| (answer.position(&self.messages), answer))
                    .collect();
                let show_answers = |ui: &mut egui::Ui, position| {
                    for (_, answer) in answers.iter().filter(|(at, _)| *at == position) {
                        answer.show(ui);
                    }
                };
                if self.messages.is_empty()
                    && failures.is_empty()
                    && answers.is_empty()
                    && self.questions.is_empty()
                {
                    crate::assistant_ui::empty(ui);
                }
                show_failures(ui, &failures, 0);
                show_answers(ui, (0, None));
                for (index, message) in self.messages.iter().enumerate() {
                    ui.push_id((&self.session, &message.id), |ui| {
                        let role = if string(&message.info, "role") == "user" {
                            "You"
                        } else {
                            "OpenCode"
                        };
                        content::message(ui, role, |ui| {
                            ui.set_min_width(ui.available_width());
                            content::heading(ui, role);
                            for (part_index, part) in message.parts.iter().enumerate() {
                                let part_id = string(part, "id");
                                let part_id = if part_id.is_empty() {
                                    egui::Id::new(("part", part_index))
                                } else {
                                    egui::Id::new(("part", part_id))
                                };
                                ui.push_id(part_id, |ui| match string(part, "type") {
                                    "text" => {
                                        let text = string(part, "text");
                                        if !text.is_empty() {
                                            if role == "You" {
                                                content::literal(ui, text);
                                            } else {
                                                content::markdown(ui, &mut self.markdown, text);
                                            }
                                        }
                                    }
                                    "reasoning" => {
                                        let text = string(part, "text");
                                        if !text.trim().is_empty() {
                                            content::reasoning(
                                                ui,
                                                &mut self.markdown,
                                                string(part, "id"),
                                                text,
                                            );
                                        }
                                    }
                                    "tool" => {
                                        let state = &part["state"];
                                        let label = format!(
                                            "{} · {}",
                                            string(part, "tool"),
                                            string(state, "status")
                                        );
                                        egui::CollapsingHeader::new(label)
                                            .id_salt(string(part, "id"))
                                            .show(ui, |ui| {
                                                if let Some(command) = state
                                                    .pointer("/input/command")
                                                    .and_then(serde_json::Value::as_str)
                                                {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(command)
                                                                .monospace(),
                                                        )
                                                        .wrap()
                                                        .selectable(true),
                                                    );
                                                }
                                                for key in ["title", "output", "error"] {
                                                    let text = string(state, key);
                                                    if !text.is_empty() {
                                                        ui.add(
                                                            egui::Label::new(text)
                                                                .wrap()
                                                                .selectable(true),
                                                        );
                                                    }
                                                }
                                            });
                                    }
                                    "file" => {
                                        ui.label(format!(
                                            "File: {}",
                                            short(string(part, "filename"), 80)
                                        ));
                                    }
                                    _ => {}
                                });
                                show_answers(ui, (index + 1, Some(part_index)));
                            }
                            if let Some(usage) = crate::agent_worker::message_usage(&message.info) {
                                ui.weak(usage.display());
                            }
                            if index + 1 == self.messages.len() && go_ready {
                                go = ui
                                    .add_enabled_ui(can_send, |ui| {
                                        theme::action_button(
                                            ui,
                                            theme::Icon::Send,
                                            "Go",
                                            focus_addon_sdk::ButtonRole::Primary,
                                        )
                                    })
                                    .inner
                                    .on_hover_text("Switch to Build and send Go")
                                    .clicked();
                            }
                        });
                    });
                    show_answers(ui, (index + 1, None));
                    ui.add_space(10.0);
                    show_failures(ui, &failures, index + 1);
                }
                if self.busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak("OpenCode is working…");
                    });
                }
                if !self.questions.is_empty() {
                    // Fill unused viewport space on short transcripts. Long prompts
                    // and transcripts still use the conversation scrollbar.
                    let id = ui.make_persistent_id("pending_question_height");
                    let previous = ui.data_mut(|data| data.get_temp::<f32>(id));
                    let remaining = ui.available_height();
                    ui.add_space((remaining - previous.unwrap_or(remaining)).max(0.0));
                    let height = ui
                        .scope(|ui| self.pending_questions(ui))
                        .response
                        .rect
                        .height();
                    if previous != Some(height) {
                        ui.data_mut(|data| data.insert_temp(id, height));
                        if remaining > height || previous.is_some_and(|height| remaining > height) {
                            ui.ctx()
                                .request_discard("Align questions above the composer");
                        }
                    }
                }
            });
        if go {
            self.submit(true);
        }
    }
}

fn show_failures(ui: &mut egui::Ui, failures: &[(usize, &str)], position: usize) {
    for (_, detail) in failures.iter().filter(|(index, _)| *index == position) {
        show_failure(ui, detail);
    }
}

fn show_failure(ui: &mut egui::Ui, detail: &str) {
    content::message(ui, "Error", |ui| {
        content::heading(ui, "Error");
        content::literal(ui, detail);
    });
    ui.add_space(10.0);
}
