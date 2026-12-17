//! Correlated response handling for initialization, sessions, catalogs, and usage.

use super::{
    CodexUi,
    catalog::startup_mode,
    messages::{Message, diagnostic, history_message},
};
use serde_json::{Value, json};
use std::path::Path;

impl CodexUi {
    pub(super) fn handle_response(&mut self, id: &Value, event: &Value, cwd: Option<&Path>) {
        let result = event.get("result").cloned().unwrap_or(Value::Null);
        let error = (!event["error"].is_null())
            .then(|| diagnostic(&event["error"], "Codex request failed"));
        if self.initializing_id == id.as_u64() {
            self.initializing_id = None;
            if let Some(error) = error {
                log::warn!("Codex request failed; details available in panel");
                self.server = None;
                self.status = format!("Initialize failed: {error}");
                return;
            }
            if let Some(server) = self.server.as_mut() {
                let _ = server.notify("initialized", json!({}));
            }
            let _ = self.send("model/list", json!({}));
            let _ = self.send("collaborationMode/list", json!({}));
            self.refresh_usage();
            self.list_sessions(cwd, None);
            self.status = "Finding previous session…".into();
        } else if let Some(method) = id.as_u64().and_then(|id| self.requests.remove(&id)) {
            if let Some(error) = error {
                if self
                    .issue_launch
                    .as_ref()
                    .is_some_and(|launch| Some(launch.request) == id.as_u64())
                {
                    self.issue_launch = None;
                    self.busy = false;
                }
                log::warn!("Codex request failed; details available in panel");
                self.reject_go(id);
                if method == "account/rateLimits/read" {
                    self.usage_error = error;
                } else {
                    self.messages.push(Message::new("Error", error));
                    self.status = "Request failed".into();
                }
                if method == "turn/start" {
                    self.busy = false;
                }
                return;
            }
            match method.as_str() {
                "turn/start" if self.busy && self.turn_id.is_none() => {
                    self.turn_id = result["turn"]["id"].as_str().map(str::to_owned);
                }
                "thread/list" => {
                    if let Some(sessions) = result.get("data").and_then(Value::as_array) {
                        for session in sessions {
                            if let Some(existing) = self
                                .sessions
                                .iter_mut()
                                .find(|s| s.get("id") == session.get("id"))
                            {
                                *existing = session.clone();
                            } else {
                                self.sessions.push(session.clone());
                            }
                        }
                    }
                    self.sessions_cursor = result
                        .get("nextCursor")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if self.resume_latest {
                        self.resume_latest = false;
                        let remembered = self.resume_thread.take();
                        let previous = remembered.or_else(|| {
                            self.sessions
                                .first()
                                .and_then(|s| s.get("id"))
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        });
                        self.open_thread(cwd, previous.as_deref());
                    }
                }
                "thread/start" | "thread/resume" => {
                    self.session_full_access =
                        result.pointer("/sandbox/type").and_then(Value::as_str)
                            == Some("dangerFullAccess");
                    self.thread_id = result
                        .pointer("/thread/id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if let Some(model) = result.get("model").and_then(Value::as_str) {
                        self.model = model.into();
                    }
                    self.effort = result
                        .get("reasoningEffort")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if let Some(thread) = result.get("thread") {
                        self.sessions.retain(|s| s.get("id") != thread.get("id"));
                        self.sessions.insert(0, thread.clone());
                    }
                    self.busy = false;
                    self.turn_id = None;
                    self.requests.retain(|_, method| method != "turn/start");
                    self.messages.clear();
                    self.token_usage = Value::Null;
                    self.turn_usage = Default::default();
                    if let Some(turns) = result.pointer("/thread/turns").and_then(Value::as_array) {
                        for turn in turns {
                            if let Some(items) = turn.get("items").and_then(Value::as_array) {
                                for item in items {
                                    if let Some(message) = history_message(item) {
                                        self.messages.push(message);
                                    }
                                }
                            }
                            if turn["status"] == "failed" || !turn["error"].is_null() {
                                self.record_turn_error(turn["id"].as_str(), &turn["error"]);
                            }
                            if turn.get("status").and_then(Value::as_str) == Some("inProgress") {
                                self.busy = true;
                                self.turn_id =
                                    turn.get("id").and_then(Value::as_str).map(str::to_string);
                            }
                        }
                    }
                    if let Some(thread) = result.get("thread") {
                        self.restore_plan(thread);
                    }
                    self.status = if self.busy {
                        "Codex is running…"
                    } else {
                        "Ready"
                    }
                    .into();
                    self.submit_issue(id);
                }
                "model/list" => {
                    self.models.extend(
                        result
                            .get("data")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default(),
                    );
                    if let Some(cursor) = result.get("nextCursor").and_then(Value::as_str) {
                        let _ = self.send("model/list", json!({"cursor":cursor}));
                    }
                }
                "collaborationMode/list" => {
                    self.modes = result
                        .get("data")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    self.mode = self
                        .mode
                        .as_ref()
                        .and_then(|old| {
                            self.modes
                                .iter()
                                .find(|mode| mode["mode"] == old["mode"])
                                .cloned()
                        })
                        .or_else(|| startup_mode(&self.modes));
                }
                "account/rateLimits/read" => {
                    self.usage = result;
                    self.usage_error.clear();
                }
                _ => {}
            }
        }
    }
}
