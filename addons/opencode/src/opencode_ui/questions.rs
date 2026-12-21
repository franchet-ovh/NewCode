//! Pending prompts and confirmed answers in the conversation.
use super::{Message, OpenCodeUi, Operation, string};
use crate::assistant_ui::content;
use serde_json::{Value, json};

impl OpenCodeUi {
    pub(super) fn pending_questions(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        let mut form_action = None;
        let v2 = self.uses_v2();
        for question in &self.questions {
            let id = string(question, "id");
            let answering = self.answering(id);
            if v2 {
                let answers = self.form_answers.entry(id.into()).or_default();
                ui.push_id(id, |ui| {
                    crate::assistant_ui::content::approval_frame(ui).show(ui, |ui| {
                        ui.add_enabled_ui(self.stream_online && !answering, |ui| {
                            if let Some((method, body)) = super::forms::form(ui, question, answers)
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
                                ui.add(egui::Label::new(string(question, "question")).wrap());
                                for option in question["options"].as_array().into_iter().flatten() {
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
                        let complete = answers
                            .selected
                            .iter()
                            .zip(&answers.custom)
                            .all(|(choices, text)| !choices.is_empty() || !text.trim().is_empty());
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    complete,
                                    focus_addon_support::ui_theme::control_button("Submit answer"),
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
                                .add(focus_addon_support::ui_theme::control_button("Dismiss"))
                                .clicked()
                            {
                                action =
                                    Some((id.to_owned(), format!("/question/{id}/reject"), None));
                            }
                        });
                    });
                })
            });
        }
        if let Some((id, method, body)) = form_action
            && let Some(session) = &self.session
        {
            let suffix = if method == "POST" { "/reply" } else { "" };
            self.submit_question(
                &id,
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
            self.submit_question(&id, "POST", path, body);
        }
    }
}

#[derive(Clone)]
pub(super) struct Submission {
    session: String,
    id: String,
    prompt: Value,
    body: Option<Value>,
    tail: Option<(u64, String, Option<String>)>,
}

impl Message {
    pub(super) fn transcript_key(&self) -> (u64, &str) {
        (
            self.info
                .pointer("/time/created")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            &self.id,
        )
    }
}

impl OpenCodeUi {
    pub(super) fn answering(&self, id: &str) -> bool {
        self.requests.values().any(|p| {
            matches!(&p.operation, Operation::QuestionAnswer(answer)
                if Some(answer.session.as_str()) == self.session.as_deref() && answer.id == id)
        })
    }

    pub(super) fn submit_question(
        &mut self,
        id: &str,
        method: &str,
        path: String,
        body: Option<Value>,
    ) {
        let (Some(session), Some(prompt)) = (
            &self.session,
            self.questions.iter().find(|prompt| prompt["id"] == id),
        ) else {
            return;
        };
        if self.answering(id) {
            return;
        }
        let tail = self.messages.last().map(|message| {
            let (time, id) = message.transcript_key();
            let part = message.parts.last().and_then(|part| part["id"].as_str());
            (time, id.to_owned(), part.map(str::to_owned))
        });
        let submission = Submission {
            session: session.clone(),
            id: id.to_owned(),
            prompt: prompt.clone(),
            body: body.clone(),
            tail,
        };
        self.request(
            Operation::QuestionAnswer(Box::new(submission)),
            method,
            path,
            body,
        );
    }

    pub(super) fn question_finished(&mut self, id: &str, replied: bool) {
        if id.is_empty() {
            return;
        }
        let request = self.requests.iter().find_map(|(&key, pending)| {
            matches!(&pending.operation, Operation::QuestionAnswer(answer)
                if Some(answer.session.as_str()) == self.session.as_deref() && answer.id == id)
            .then_some(key)
        });
        if let Some(request) = request {
            let Operation::QuestionAnswer(answer) =
                self.requests.remove(&request).unwrap().operation
            else {
                unreachable!()
            };
            if replied {
                self.confirm_question(*answer);
            }
        }
        self.clear_question(id);
    }

    pub(super) fn clear_question(&mut self, id: &str) {
        self.questions.retain(|q| q["id"] != id);
        self.answers.remove(id);
        self.form_answers.remove(id);
    }

    pub(super) fn confirm_question(&mut self, answer: Submission) {
        if self.session.as_deref() == Some(&answer.session) {
            self.clear_question(&answer.id);
        }
        if answer.body.is_some() {
            let entries = self
                .answered_questions
                .entry(answer.session.clone())
                .or_default();
            if !entries.iter().any(|entry| entry.id == answer.id) {
                entries.push(answer);
            }
        }
    }

    pub(super) fn question_failed(&mut self, answer: Submission, error: String) {
        if self.session.as_deref() != Some(&answer.session) {
            return;
        }
        if !self.questions.iter().any(|q| q["id"] == answer.id) {
            self.questions.push(answer.prompt);
        }
        self.error = Some(error.clone());
        self.status = error;
    }

    pub(super) fn question_confirmed(&self, id: &str) -> bool {
        self.current_answers().iter().any(|answer| answer.id == id)
    }

    pub(super) fn current_answers(&self) -> &[Submission] {
        self.session
            .as_ref()
            .and_then(|session| self.answered_questions.get(session))
            .map_or(&[], Vec::as_slice)
    }
}

impl Submission {
    // The first coordinate counts messages. An optional part puts the entry inside
    // that message, immediately after the associated tool or captured tail part.
    pub(super) fn position(&self, messages: &[Message]) -> (usize, Option<usize>) {
        let tool = &self.prompt["tool"];
        if let Some(message_id) = tool["messageID"].as_str()
            && let Some((index, message)) = messages
                .iter()
                .enumerate()
                .find(|(_, m)| m.id == message_id)
            && let Some(part) = message.parts.iter().position(|part| {
                part["type"] == "tool"
                    && (tool["callID"]
                        .as_str()
                        .is_some_and(|id| part["callID"] == id || part["id"] == id)
                        || tool["partID"].as_str().is_some_and(|id| part["id"] == id))
            })
        {
            return (index + 1, Some(part));
        }
        let Some((time, id, part)) = &self.tail else {
            return (0, None);
        };
        if let Some((index, message)) = messages.iter().enumerate().find(|(_, m)| &m.id == id) {
            let part = part
                .as_ref()
                .and_then(|id| message.parts.iter().position(|part| part["id"] == *id));
            return (index + 1, part);
        }
        (
            messages
                .iter()
                .take_while(|m| m.transcript_key() <= (*time, id.as_str()))
                .count(),
            None,
        )
    }

    pub(super) fn show(&self, ui: &mut egui::Ui) {
        let Some(body) = &self.body else { return };
        let questions = self.prompt["questions"].as_array();
        let title = questions
            .and_then(|rows| rows.first())
            .map(|question| string(question, "header"))
            .unwrap_or_else(|| string(&self.prompt, "title"));
        let title = if title.is_empty() {
            "Answered question"
        } else {
            title
        };
        let id = egui::Id::new(("opencode_answer", &self.session, &self.id));
        ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
            egui::CollapsingHeader::new(title)
                .id_salt("answer")
                .show(ui, |ui| {
                    if let Some(questions) = questions {
                        for (index, question) in questions.iter().enumerate() {
                            ui.strong(string(question, "header"));
                            content::literal(ui, string(question, "question"));
                            show_value(ui, &body["answers"][index], question);
                        }
                    } else {
                        for field in self.prompt["fields"].as_array().into_iter().flatten() {
                            let key = string(field, "key");
                            if let Some(answer) = body["answer"].get(key) {
                                ui.strong(field["title"].as_str().unwrap_or(key));
                                if let Some(description) = field["description"].as_str() {
                                    content::literal(ui, description);
                                }
                                show_value(ui, answer, field);
                            }
                        }
                    }
                });
        });
    }
}

fn show_value(ui: &mut egui::Ui, value: &Value, field: &Value) {
    for value in value
        .as_array()
        .map_or(std::slice::from_ref(value), Vec::as_slice)
    {
        let label = field["options"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|option| option["value"] == *value && value.is_string())
            .and_then(|option| option["label"].as_str());
        let boolean = value
            .as_bool()
            .map(|value| if value { "Yes" } else { "No" });
        if let Some(text) = label.or_else(|| value.as_str()).or(boolean) {
            content::literal(ui, text);
        } else {
            content::literal(ui, &value.to_string());
        }
    }
}
