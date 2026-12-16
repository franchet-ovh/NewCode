//! Outgoing App Server requests for turns, sessions, and user responses.

use super::{CodexUi, messages::Message};
use serde_json::{Value, json};
use std::path::Path;

impl CodexUi {
    pub(super) fn send(&mut self, method: &str, params: Value) -> Result<u64, String> {
        let id = self
            .server
            .as_mut()
            .ok_or("Codex is offline".to_string())?
            .request(method, params)?;
        self.requests.insert(id, method.into());
        Ok(id)
    }

    pub(super) fn send_turn(&mut self) {
        log::debug!("Codex prompt submission requested");
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        match self.submit_text(&text) {
            Ok(_) => {
                self.input.clear();
                self.clear_plan();
            }
            Err(error) => {
                self.status = "Request failed".into();
                let detail = crate::logging::redaction::sanitize(&error).join("\n");
                self.messages.push(Message::new("Error", detail));
            }
        }
    }

    pub(super) fn submit_text(&mut self, text: &str) -> Result<u64, String> {
        let thread_id = self.thread_id.clone().ok_or("No active session")?;
        let params = self.turn_params(&thread_id, text);
        let id = self.send("turn/start", params)?;
        self.turn_id = None;
        self.messages.push(Message::new("You", text.into()));
        self.busy = true;
        self.status = "Codex is running…".into();
        Ok(id)
    }

    pub(super) fn turn_params(&self, thread_id: &str, text: &str) -> Value {
        let mut params =
            json!({"threadId":thread_id,"summary":"auto","input":[{"type":"text","text":text}]});
        if !self.model.is_empty() {
            params["model"] = json!(self.model);
        }
        params["effort"] = json!(self.effort);
        if let Some(mode) = &self.mode
            && !self.model.is_empty()
        {
            params["collaborationMode"] = json!({"mode":mode["mode"],"settings":{"model":self.model,"reasoning_effort":self.effort,"developer_instructions":null}});
        }
        params
    }

    pub(super) fn list_sessions(&mut self, cwd: Option<&Path>, cursor: Option<&str>) {
        let directory = self
            .remote_cwd(cwd)
            .or_else(|| std::env::current_dir().ok());
        match self.send(
            "thread/list",
            json!({"cwd":directory,"limit":30,"sortKey":"updated_at","cursor":cursor}),
        ) {
            Ok(_) => {
                if cursor.is_none() {
                    self.sessions.clear();
                    self.sessions_cursor = None;
                }
            }
            Err(error) => self.status = error,
        }
    }

    pub(super) fn open_thread(&mut self, cwd: Option<&Path>, previous: Option<&str>) {
        log::info!("Codex session selection existing={}", previous.is_some());
        if previous
            .is_some_and(|thread| self.agent_jobs.values().any(|job| job.owns_thread(thread)))
        {
            self.status = "This Codex thread is running in Agents".into();
            return;
        }
        let mut params = json!({"cwd":self.remote_cwd(cwd)});
        if !self.model.is_empty() {
            params["model"] = json!(self.model);
        }
        let method = if let Some(id) = previous {
            params["threadId"] = json!(id);
            // Saved thread settings can take precedence over the App Server defaults.
            if let Some(policy) = self.launch_security.approval_policy() {
                params["approvalPolicy"] = json!(policy);
            }
            if let Some(mode) = self.launch_security.sandbox_mode() {
                params["sandbox"] = json!(mode);
            }
            "thread/resume"
        } else {
            "thread/start"
        };
        match self.send(method, params) {
            Ok(_) => {
                self.clear_plan();
                self.status = "Opening session…".into();
            }
            Err(e) => self.status = e,
        }
    }

    pub(super) fn respond_decision(&mut self, index: usize, decision: &str) {
        let pending = self.pending.remove(index);
        let response = json!({"decision":decision});
        if let Some(server) = self.server.as_mut()
            && let Err(e) = server.respond(pending.id, response)
        {
            self.status = e;
        }
    }

    pub(super) fn respond_user_input(
        &mut self,
        id: Value,
        answer_key: Option<String>,
        answer: String,
    ) {
        self.pending.retain(|item| item.id != id);
        if let Some(server) = self.server.as_mut() {
            let key = answer_key.unwrap_or_else(|| "response".into());
            if let Err(e) = server.respond(id, json!({"answers":{key:{"answers":[answer]}}})) {
                self.status = e;
            }
        }
    }
}
