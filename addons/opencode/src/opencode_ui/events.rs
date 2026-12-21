//! Identity-based streaming updates; snapshots repair any stream interruptions.
use super::{Message, OpenCodeUi, Operation, string};
use crate::opencode_server::Event;
use serde_json::Value;
impl OpenCodeUi {
    pub(super) fn process_events(&mut self) {
        for event in self.server.as_ref().map(|s| s.drain()).unwrap_or_default() {
            match event {
                Event::Ready(version) => {
                    self.version = version;
                    self.online = true;
                    self.status = "Loading OpenCode…".into();
                    self.refresh_catalog();
                    self.list_sessions(true);
                }
                Event::Reply(id, result) => self.reply(id, result),
                Event::Data(value) => self.event(value),
                Event::Reconnected => {
                    self.stream_online = true;
                    if let Some(session) = self.session.clone() {
                        self.refresh_permissions(&session, true);
                    }
                    if self.uses_v2() {
                        self.refresh_catalog();
                        self.refresh_v2_snapshot();
                    } else {
                        self.refresh();
                    }
                }
                Event::Disconnected(error) => {
                    self.stream_online = false;
                    self.live_parts.clear();
                    self.status = format!("Reconnecting: {error}");
                }
                Event::Closed(error) => {
                    self.stop();
                    self.error = Some(error.clone());
                    self.status = error;
                }
            }
        }
    }
    fn refresh_catalog(&mut self) {
        for (operation, path) in [
            (Operation::Providers, "/provider"),
            (Operation::Agents, "/agent"),
        ] {
            if !self.requests.values().any(|request| {
                std::mem::discriminant(&request.operation) == std::mem::discriminant(&operation)
            }) {
                self.request(operation, "GET", path.into(), None);
            }
        }
    }

    pub(super) fn merge_message(&mut self, info: Value, parts: Vec<Value>) {
        let id = string(&info, "id").to_owned();
        if id.is_empty() {
            return;
        }
        let position = self.messages.iter().position(|m| m.id == id);
        let message = if let Some(index) = position {
            &mut self.messages[index]
        } else {
            self.messages.push(Message {
                id,
                ..Default::default()
            });
            self.messages.last_mut().unwrap()
        };
        if !info["error"].is_null() && info["error"] != message.info["error"] {
            message.error = Some(super::failures::diagnostic(&info["error"]));
        }
        message.info = info;
        for part in parts {
            merge_part(&mut message.parts, part);
        }
        self.messages
            .sort_by(|a, b| a.transcript_key().cmp(&b.transcript_key()));
    }
    pub(super) fn event(&mut self, event: Value) {
        log::trace!("OpenCode stream event received");
        let kind = string(&event, "type");
        if self.uses_v2() {
            self.v2_event(&event, kind);
            return;
        }
        let props = event
            .get("properties")
            .or_else(|| event.get("data"))
            .unwrap_or(&Value::Null);
        if matches!(
            kind,
            "session.created" | "session.updated" | "session.deleted"
        ) {
            let info = &props["info"];
            let id = string(info, "id");
            if let Some(entry) = self.sessions.iter_mut().find(|s| string(s, "id") == id) {
                *entry = info.clone();
            }
            if self.session.as_deref() == Some(id) && kind == "session.updated" {
                self.session_info = info.clone();
            }
            return;
        }
        if self.permission_event(kind, props) {
            return;
        }
        let session = props["sessionID"]
            .as_str()
            .or_else(|| props["sessionId"].as_str())
            .or_else(|| props.pointer("/part/sessionID").and_then(Value::as_str))
            .or_else(|| props.pointer("/info/sessionID").and_then(Value::as_str));
        if session != self.session.as_deref() || session.is_none() {
            return;
        }
        if let Some(id) = event["id"].as_str() {
            if self.seen_events.len() > 20_000 {
                self.seen_events.clear();
            }
            if !self.seen_events.insert(id.to_string()) {
                return;
            }
        }
        if kind.starts_with("session.next.") {
            self.next_stream = true;
            self.next_event(kind, props);
            return;
        }
        if kind == "question.v2.asked" {
            let mut request = props.clone();
            request["_v2"] = Value::Bool(true);
            if !self.question_confirmed(string(&request, "id")) {
                upsert(&mut self.questions, request);
            }
            return;
        }
        match kind {
            "message.updated" => self.merge_message(props["info"].clone(), vec![]),
            "message.part.updated" => {
                let part = &props["part"];
                let id = string(part, "messageID");
                if let Some(message) = self.messages.iter_mut().find(|m| m.id == id) {
                    merge_part(&mut message.parts, part.clone());
                } else {
                    self.refresh();
                }
            }
            "message.part.delta" if !self.next_stream => {
                let id = string(props, "messageID");
                let part_id = string(props, "partID");
                if let Some(part) = self
                    .messages
                    .iter_mut()
                    .find(|m| m.id == id)
                    .and_then(|m| m.parts.iter_mut().find(|p| string(p, "id") == part_id))
                {
                    let field = string(props, "field");
                    let previous = string(part, field).to_owned();
                    part[field] = Value::String(previous + string(props, "delta"));
                } else {
                    self.refresh();
                }
            }
            "message.removed" => self.messages.retain(|m| m.id != string(props, "messageID")),
            "message.part.removed" => {
                for message in &mut self.messages {
                    message
                        .parts
                        .retain(|p| string(p, "id") != string(props, "partID"));
                }
            }
            "session.status" => {
                self.busy =
                    !self.failures.current_failed() && string(&props["status"], "type") != "idle";
            }
            "session.idle" => {
                self.status = "Ready".into();
                self.busy = false;
                self.refresh();
            }
            "session.error" => {
                self.fail_turn(&props["error"], true);
                self.refresh();
            }
            "question.asked" if !self.question_confirmed(string(props, "id")) => {
                upsert(&mut self.questions, props.clone());
            }
            "question.replied" | "question.v2.replied" => {
                self.question_finished(string(props, "requestID"), true);
            }
            "question.rejected" | "question.v2.rejected" => {
                self.question_finished(string(props, "requestID"), false);
            }
            _ => {}
        }
    }
    pub(super) fn merge_v2_history(&mut self, row: Value) {
        let info = &row["info"];
        let id = string(info, "id");
        let mut parts = row["parts"].as_array().cloned().unwrap_or_default();
        let completed = !info["time"]["completed"].is_null();
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            if !completed {
                for part in std::mem::take(&mut message.parts) {
                    let part_id = string(&part, "id");
                    if self.live_parts.contains(&(id.into(), part_id.into())) {
                        merge_part(&mut parts, part);
                    }
                }
            }
            message.parts.clear();
        }
        if completed {
            self.live_parts.retain(|(message, _)| message != id);
        }
        self.merge_message(info.clone(), parts);
    }

    fn v2_event(&mut self, event: &Value, kind: &str) {
        if matches!(
            kind,
            "model.updated"
                | "provider.updated"
                | "agent.updated"
                | "credential.updated"
                | "credential.switched"
                | "integration.updated"
                | "models-dev.refreshed"
                | "config.updated"
        ) {
            if event["location"]["directory"]
                .as_str()
                .is_none_or(|directory| std::path::Path::new(directory) == self.workspace)
            {
                self.refresh_catalog();
            }
            return;
        }
        let data = &event["data"];
        if self.permission_event(kind, data) {
            return;
        }
        let session = data["sessionID"]
            .as_str()
            .or_else(|| data["sessionId"].as_str())
            .or_else(|| data["form"]["sessionID"].as_str());
        if kind == "session.deleted" {
            self.sessions.retain(|row| row["id"].as_str() != session);
        }
        if session.is_none() || session != self.session.as_deref() {
            return;
        }
        if let Some(id) = event["id"].as_str() {
            if self.seen_events.len() >= 20_000 {
                self.seen_events.clear();
            }
            if !self.seen_events.insert(id.to_owned()) {
                return;
            }
        }
        match kind {
            "form.created" | "form.replied" | "form.cancelled" => {
                if kind != "form.created" {
                    let id = data["form"]["id"]
                        .as_str()
                        .or_else(|| data["formID"].as_str())
                        .or_else(|| data["formId"].as_str())
                        .unwrap_or_else(|| string(data, "id"));
                    self.question_finished(id, kind == "form.replied");
                }
                self.request(
                    Operation::Questions,
                    "GET",
                    format!("/api/session/{}/form", session.unwrap()),
                    None,
                );
            }
            "session.execution.started" => self.busy = !self.failures.current_failed(),
            "session.inbox.delivered"
            | "session.renamed"
            | "session.usage.updated"
            | "session.deleted" => self.refresh_v2_snapshot(),
            "session.execution.succeeded"
            | "session.execution.interrupted"
            | "session.execution.failed" => {
                self.queued_prompt = None;
                self.busy = false;
                self.turn_cancelled =
                    self.failures.current_failed() || kind != "session.execution.succeeded";
                if kind == "session.execution.failed" {
                    self.fail_turn(&data["error"], true);
                } else {
                    self.status = "Ready".into();
                }
                self.refresh_v2_snapshot();
            }
            "session.step.ended" | "session.step.failed" => self.refresh_v2_snapshot(),
            kind if kind.starts_with("session.text.")
                || kind.starts_with("session.reasoning.")
                || kind.starts_with("session.step.")
                || kind.starts_with("session.tool.") =>
            {
                self.v2_stream_part(event, kind);
            }
            _ => {}
        }
    }

    fn v2_stream_part(&mut self, event: &Value, kind: &str) {
        use serde_json::json;
        let mut data = event["data"].clone();
        let message = string(&data, "assistantMessageID").to_owned();
        if message.is_empty()
            || self
                .messages
                .iter()
                .any(|item| item.id == message && !item.info["time"]["completed"].is_null())
        {
            return;
        }
        data["timestamp"] = event["created"].clone();
        if let Some(ordinal) = data["ordinal"].as_u64() {
            let category = if kind.starts_with("session.reasoning.") {
                "reasoning"
            } else {
                "text"
            };
            let part = format!("{category}:{ordinal}");
            let key = (message.clone(), part.clone());
            let already_visible = self
                .messages
                .iter()
                .find(|m| m.id == message)
                .is_some_and(|m| m.parts.iter().any(|item| item["id"] == part.as_str()));
            if kind.ends_with(".started") && !already_visible {
                self.live_parts.insert(key.clone());
            }
            if kind.ends_with(".delta") && !self.live_parts.contains(&key) {
                return;
            }
            data[if category == "text" {
                "textID"
            } else {
                "reasoningID"
            }] = json!(part);
        } else if kind.starts_with("session.tool.") {
            data["callID"] = data["id"].clone();
            if let Some(id) = data["id"].as_str() {
                self.live_parts.insert((message, id.into()));
            }
        }
        self.next_event(&kind.replacen("session.", "session.next.", 1), &data);
    }
}
fn merge_part(parts: &mut Vec<Value>, part: Value) {
    if let Some(old) = parts
        .iter_mut()
        .find(|p| string(p, "id") == string(&part, "id"))
    {
        *old = part;
    } else {
        parts.push(part);
    }
}
fn upsert(items: &mut Vec<Value>, value: Value) {
    if let Some(old) = items
        .iter_mut()
        .find(|p| string(p, "id") == string(&value, "id"))
    {
        *old = value;
    } else {
        items.push(value);
    }
}
