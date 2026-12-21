//! Apply only responses belonging to the current session generation.
use super::{OpenCodeUi, Operation, string};
use serde_json::Value;
impl OpenCodeUi {
    pub(super) fn reply(&mut self, id: u64, result: Result<Value, String>) {
        log::debug!("OpenCode response id={id} success={}", result.is_ok());
        let Some(pending) = self.requests.remove(&id) else {
            return;
        };
        // Permission replies and snapshots carry their own session identity.
        let operation = match pending.operation {
            Operation::PermissionAnswer(key) => {
                self.permission_answer_result(key, result);
                return;
            }
            Operation::QuestionAnswer(answer) => {
                match result {
                    Ok(_) => self.confirm_question(*answer),
                    Err(error) => self.question_failed(*answer, error),
                }
                return;
            }
            Operation::Permissions {
                session,
                v2,
                revision,
            } => {
                match result {
                    Ok(value) => self.apply_permission_snapshot(&session, v2, revision, value),
                    Err(error) if v2 && error.contains("404") => {}
                    Err(error) => self.error = Some(error),
                }
                return;
            }
            operation => operation,
        };
        if pending.epoch != self.epoch
            && !matches!(
                operation,
                Operation::Providers | Operation::Agents | Operation::Sessions(_)
            )
        {
            return;
        }
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                if matches!(operation, Operation::Create) {
                    self.issue_launch = None;
                }
                if matches!(operation, Operation::QuestionsV2) && error.contains("404") {
                    return;
                }
                log::warn!("OpenCode request failed; details available in the panel");
                if let Operation::Send { previous_agent, .. } = &operation {
                    self.fail_turn(&Value::String(error), false);
                    if let Some(agent) = previous_agent {
                        self.agent = agent.clone();
                    }
                    self.refresh();
                    return;
                }
                self.error = Some(error.clone());
                if matches!(operation, Operation::Session) && error.contains("404") {
                    self.session = None;
                    self.select_session(None);
                }
                self.status = error;
                return;
            }
        };
        match operation {
            Operation::Providers => self.load_models(value),
            Operation::Agents => self.load_agents(value),
            Operation::Sessions(resume) => {
                self.sessions = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|s| {
                        s["parentID"].is_null() && {
                            let path = std::path::Path::new(string(s, "directory"));
                            path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
                                == self.workspace
                        }
                    })
                    .cloned()
                    .collect();
                self.sessions.sort_by_key(|s| {
                    std::cmp::Reverse(
                        s.pointer("/time/updated")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                    )
                });
                if resume {
                    let chosen = self
                        .session
                        .clone()
                        .or_else(|| self.sessions.first().map(|s| string(s, "id").to_owned()));
                    self.select_session(chosen);
                }
            }
            Operation::Create => {
                self.session = value["id"].as_str().map(str::to_owned);
                self.session_info = value;
                self.refresh();
                self.list_sessions(false);
            }
            Operation::Session => self.session_info = value,
            Operation::History(older) => {
                let v2 = self.uses_v2();
                let rows = (if v2 { &value["data"] } else { &value })
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if v2 {
                    if older || self.history_before.is_none() {
                        self.history_before = value["cursor"].as_str().map(str::to_owned);
                    }
                    if self
                        .queued_prompt
                        .as_ref()
                        .is_some_and(|id| rows.iter().any(|row| row["info"]["id"] == id.as_str()))
                    {
                        self.queued_prompt = None;
                    }
                    for row in rows {
                        self.merge_v2_history(row);
                    }
                    return;
                }
                if older || self.history_before.is_none() {
                    self.history_before = (rows.len() >= 100)
                        .then(|| {
                            rows.first()
                                .and_then(|v| v.pointer("/info/id"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned()
                        })
                        .filter(|s| !s.is_empty());
                }
                for row in rows {
                    self.merge_message(
                        row["info"].clone(),
                        row["parts"].as_array().cloned().unwrap_or_default(),
                    );
                }
            }
            Operation::Status => {
                if let Some(id) = &self.session {
                    self.busy = !self.failures.current_failed()
                        && (self.queued_prompt.is_some()
                            || value[id]["type"].as_str().is_some_and(|s| s != "idle"));
                }
            }
            Operation::Questions => {
                if self.uses_v2() {
                    let Some(forms) = value["data"].as_array() else {
                        self.error = Some("OpenCode returned an invalid form list".into());
                        return;
                    };
                    self.questions = self.session_requests(Value::Array(forms.clone()));
                    let mut drafts = std::mem::take(&mut self.form_answers);
                    drafts.retain(|id, _| {
                        self.answering(id)
                            || self.questions.iter().any(|form| form["id"] == id.as_str())
                    });
                    self.form_answers = drafts;
                    return;
                }
                let mut requests = self.session_requests(value);
                requests.extend(self.questions.iter().filter(|p| p["_v2"] == true).cloned());
                self.questions = requests;
            }
            Operation::QuestionsV2 => {
                let mut rows = value.as_array().cloned().unwrap_or_default();
                for row in &mut rows {
                    row["_v2"] = Value::Bool(true);
                    row["sessionID"] = serde_json::json!(self.session);
                }
                rows.retain(|row| !self.question_confirmed(string(row, "id")));
                let target = &mut self.questions;
                target.retain(|r| r["_v2"] != true);
                for row in rows {
                    if let Some(old) = target.iter_mut().find(|r| r["id"] == row["id"]) {
                        *old = row;
                    } else {
                        target.push(row);
                    }
                }
            }
            Operation::Send { text, draft, .. } => {
                if self.uses_v2() && !self.failures.current_failed() {
                    self.queued_prompt = value["data"]["id"].as_str().map(str::to_owned);
                    self.refresh();
                }
                if draft && self.input.trim() == text {
                    self.input.clear();
                }
            }
            Operation::Abort => {
                self.queued_prompt = None;
                self.turn_cancelled = true;
                self.busy = false;
                self.refresh();
            }
            Operation::QuestionAnswer(_)
            | Operation::PermissionAnswer(_)
            | Operation::Permissions { .. } => unreachable!(),
        }
    }
    fn session_requests(&self, value: Value) -> Vec<Value> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| {
                r["sessionID"].as_str() == self.session.as_deref()
                    && !self.question_confirmed(string(r, "id"))
            })
            .cloned()
            .collect()
    }
}
