//! OpenCode adapter for the shared, noninteractive agent-worker protocol.
use crate::opencode_server::{Event, Protocol, Server};
use focus_addon_sdk::{
    AgentResult, AgentSessionDeletion, AgentTokenUsage, AgentUsageSnapshot, AgentWorkerEvent,
    AgentWorkerInput,
};
use focus_addon_support::agent::{diagnostic, emit, plan_schema, prompt, schema, validate};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
mod v2;

fn request(
    server: &mut Server,
    method: &str,
    path: String,
    body: Option<Value>,
    session: Option<&str>,
) -> Result<Value, String> {
    let id = server.request(method, path, body)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        while let Some(event) = server.next_event() {
            match event {
                Event::Reply(reply, value) if reply == id => return value,
                Event::Closed(error) => return Err(error),
                Event::Data(value)
                    if session.is_some_and(|session| belongs_to(&value, session)) =>
                {
                    check_input(&value)?
                }
                _ => {}
            }
        }
        if Instant::now() >= deadline {
            return Err(
                "OpenCode request timed out; inspect the retained session before retrying".into(),
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
pub(crate) fn recovery_status(
    mut server: Server,
    session: Option<String>,
) -> Result<focus_addon_sdk::AgentRecoveryStatus, String> {
    use focus_addon_sdk::AgentRecoveryStatus;
    let states = request(&mut server, "GET", "/session/status".into(), None, None)?;
    let states = states
        .as_object()
        .ok_or("Invalid OpenCode session status")?;
    let status = session.as_deref().and_then(|id| states.get(id));
    Ok(if status.is_none_or(|status| status["type"] == "idle") {
        AgentRecoveryStatus::Ready
    } else {
        AgentRecoveryStatus::SessionBusy
    })
}

fn belongs_to(event: &Value, id: &str) -> bool {
    let properties = event
        .get("properties")
        .or_else(|| event.get("data"))
        .unwrap_or(event);
    properties["sessionID"]
        .as_str()
        .or_else(|| properties["sessionId"].as_str())
        .or_else(|| properties["form"]["sessionID"].as_str())
        .or_else(|| properties["form"]["sessionId"].as_str())
        == Some(id)
}

pub(crate) fn error_message(value: &Value) -> Option<&str> {
    [
        value["data"]["message"].as_str(),
        value["message"].as_str(),
        value.as_str(),
        value["name"].as_str(),
    ]
    .into_iter()
    .flatten()
    .find(|message| !message.trim().is_empty())
}

fn session_error(error: &Value, fallback: &str) -> String {
    let message = error_message(error).unwrap_or(fallback);
    if error.pointer("/data/statusCode").and_then(Value::as_u64) == Some(429)
        || error["status"] == 429
    {
        format!("HTTP 429: {message}")
    } else {
        message.into()
    }
}

fn check_input(event: &Value) -> Result<(), String> {
    let properties = event
        .get("properties")
        .or_else(|| event.get("data"))
        .unwrap_or(&Value::Null);
    match event["type"].as_str().unwrap_or_default() {
        "permission.asked" | "permission.v2.asked" => Err("OpenCode requires permission; unattended work stopped without changing global permissions".into()),
        "question.asked" | "question.v2.asked" => {
            let mut lines = Vec::new();
            for question in properties["questions"].as_array().into_iter().flatten() {
                if let Some(text) = question["question"].as_str() {
                    lines.push(format!("- {text}"));
                    append_choices(&mut lines, question);
                }
            }
            Err(needs_input(lines))
        }
        "form.created" => {
            let form = &properties["form"];
            let mut lines = Vec::new();
            if let Some(title) = form["title"].as_str() {
                lines.push(title.into());
            }
            for field in form["fields"].as_array().into_iter().flatten() {
                if let Some(title) = field["title"].as_str().or_else(|| field["key"].as_str()) {
                    lines.push(format!("- {title}"));
                    if let Some(description) = field["description"].as_str() {
                        lines.push(format!("  {description}"));
                    }
                    if field["type"] == "boolean" {
                        lines.push("  - Yes".into());
                        lines.push("  - No".into());
                    }
                    append_choices(&mut lines, field);
                }
            }
            Err(needs_input(lines))
        }
        "session.error" | "session.execution.failed" => Err(session_error(&properties["error"], "OpenCode session failed; inspect the retained session")),
        "session.execution.interrupted" => Err("OpenCode session interrupted".into()),
        _ => Ok(()),
    }
}
fn append_choices(lines: &mut Vec<String>, prompt: &Value) {
    for option in prompt["options"].as_array().into_iter().flatten() {
        if let Some(label) = option["label"]
            .as_str()
            .or_else(|| option["value"].as_str())
        {
            let line = match option["description"]
                .as_str()
                .filter(|text| !text.is_empty())
            {
                Some(description) => format!("  - {label} ({description})"),
                None => format!("  - {label}"),
            };
            lines.push(line);
        }
    }
}

fn needs_input(lines: Vec<String>) -> String {
    let detail = if lines.is_empty() {
        "OpenCode requires user input; inspect the retained session and retry with instructions"
            .into()
    } else {
        lines.join("\n")
    };
    format!("needs_input: {detail}")
}

fn prompt_body(input: &AgentWorkerInput) -> Result<Value, String> {
    let mut body = json!({"agent":"build", "parts":[{"type":"text","text":prompt(input)}], "format":{"type":"json_schema","schema":schema()}});
    if !input.session.selection.model.is_empty() {
        let model: Vec<String> = serde_json::from_str(&input.session.selection.model)
            .map_err(|_| "Invalid OpenCode provider/model selection")?;
        if model.len() != 2 {
            return Err("Invalid OpenCode provider/model selection".into());
        }
        body["model"] = json!({"providerID":model[0],"modelID":model[1]});
    }
    if let Some(reasoning) = &input.session.selection.reasoning {
        body["variant"] = json!(reasoning);
    }
    if input.session.selection.mode == "plan" {
        body["format"]["schema"] = plan_schema();
    }
    if !input.session.selection.mode.is_empty() {
        body["agent"] = json!(input.session.selection.mode);
    }
    Ok(body)
}
pub(crate) fn message_usage(info: &Value) -> Option<AgentTokenUsage> {
    if info.get("role").unwrap_or(&info["type"]) != "assistant"
        || info["time"]["completed"].is_null()
    {
        return None;
    }
    let tokens = &info["tokens"];
    // OpenCode itemizes cached input and reasoning separately.
    Some(AgentTokenUsage {
        input_tokens: tokens["input"].as_u64().map(|n| {
            n.saturating_add(tokens["cache"]["read"].as_u64().unwrap_or(0))
                .saturating_add(tokens["cache"]["write"].as_u64().unwrap_or(0))
        }),
        output_tokens: tokens["output"]
            .as_u64()
            .map(|n| n.saturating_add(tokens["reasoning"].as_u64().unwrap_or(0))),
    })
}

fn prompt_messages(
    messages: &Value,
    previous: &std::collections::BTreeSet<String>,
) -> Result<Value, String> {
    let fresh: Vec<_> = messages
        .as_array()
        .ok_or("Unsupported OpenCode message response")?
        .iter()
        .filter(|m| {
            m["info"]["id"]
                .as_str()
                .is_some_and(|id| !previous.contains(id))
        })
        .collect();
    let prompt = fresh
        .iter()
        .find(|m| m["info"]["role"] == "user")
        .and_then(|m| m["info"]["id"].as_str());
    Ok(Value::Array(
        fresh
            .into_iter()
            .filter(|m| {
                let parent = m["info"]["parentID"].as_str();
                m["info"]["role"] == "assistant"
                    && match parent {
                        Some(parent) => prompt == Some(parent),
                        None => true, // Older message responses may omit the parent ID.
                    }
            })
            .cloned()
            .collect(),
    ))
}

fn result(messages: &Value) -> Result<Option<AgentResult>, String> {
    let Some(messages) = messages.as_array() else {
        return Err("Unsupported OpenCode message response".into());
    };
    for message in messages.iter().rev() {
        let info = &message["info"];
        if info["role"] != "assistant" {
            continue;
        }
        if !info["error"].is_null() {
            return Err(session_error(
                &info["error"],
                "OpenCode returned a session error",
            ));
        }
        if let Some(value) = info
            .get("structured")
            .filter(|v| !v.is_null())
            .or_else(|| info.get("structured_output").filter(|v| !v.is_null()))
        {
            if info["time"]["completed"].is_null() {
                return Ok(None);
            }
            let parsed = serde_json::from_value(value.clone())
                .map_err(|e| format!("Invalid OpenCode structured result: {e}"))?;
            return validate(parsed).map(Some);
        }
        if !info["time"]["completed"].is_null() && info["finish"] == "stop" {
            return Err(
                "OpenCode finished without a structured result; update the harness and retry"
                    .into(),
            );
        }
    }
    Ok(None)
}
fn session_options(input: &AgentWorkerInput, cwd: &std::path::Path) -> Value {
    // Session-local permissions: no user or global configuration is rewritten.
    let mut permission = vec![
        json!({"permission":"*","pattern":"*","action":"allow"}),
        json!({"permission":"external_directory","pattern":"*","action":"deny"}),
    ];
    for path in std::iter::once(cwd).chain(input.writable_roots.iter().map(|p| p.as_path())) {
        permission.push(json!({"permission":"external_directory","pattern":format!("{}/*", path.display()),"action":"allow"}));
    }
    if input.session.selection.mode == "plan" {
        for tool in ["edit", "write", "bash", "task"] {
            permission.push(json!({"permission":tool,"pattern":"*","action":"deny"}));
        }
    }
    json!({"title":input.session_name.as_deref().unwrap_or("Focus background agent"),"permission":permission})
}
pub fn run() -> Result<(), String> {
    match run_inner() {
        Err(error) if error.starts_with("needs_input: ") => emit(AgentWorkerEvent {
            result: Some(AgentResult {
                status: "needs_input".into(),
                selection: None,
                summary: error[13..].into(),
                tests: vec![],
                title: String::new(),
                body: String::new(),
            }),
            ..Default::default()
        }),
        result => result,
    }
}
fn start_server(cwd: &std::path::Path, settings: &Value) -> Result<Server, String> {
    let binary = settings["binary_path"].as_str().unwrap_or_default().into();
    let server = Server::spawn(cwd, binary, egui::Context::default());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut ready = false;
        for event in server.drain() {
            match event {
                Event::Ready(_) => ready = true,
                Event::Closed(error) => return Err(error),
                _ => {}
            }
        }
        if ready {
            return Ok(server);
        }
        if Instant::now() >= deadline {
            return Err("OpenCode startup timed out".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn validate_session_id(id: &str) -> Result<(), String> {
    if !id.starts_with("ses_")
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err("Invalid OpenCode session ID".into());
    }
    Ok(())
}

pub fn delete_sessions(input: AgentSessionDeletion) -> Result<(), String> {
    for id in &input.sessions {
        validate_session_id(id)?;
    }
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut server = start_server(&cwd, &input.settings)?;
    for session in input.sessions {
        let path = format!("/session/{session}");
        match request(&mut server, "DELETE", path, None, None) {
            Ok(Value::Bool(true) | Value::Null) => (),
            Err(error) => {
                return Err(format!(
                    "OpenCode could not delete session {session}. {error}"
                ));
            }
            Ok(_) => {
                return Err(format!(
                    "OpenCode did not confirm deletion of session {session}"
                ));
            }
        }
    }
    Ok(())
}

fn run_inner() -> Result<(), String> {
    let input: AgentWorkerInput =
        serde_json::from_reader(std::io::stdin().lock()).map_err(|e| e.to_string())?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut server = start_server(&cwd, &input.settings)?;
    run_session(&mut server, &cwd, &input, &Default::default(), emit)
}

fn run_session(
    server: &mut Server,
    cwd: &std::path::Path,
    input: &AgentWorkerInput,
    cancel: &std::sync::atomic::AtomicBool,
    mut emit: impl FnMut(AgentWorkerEvent) -> Result<(), String>,
) -> Result<(), String> {
    if server.protocol() == Protocol::V2 {
        return v2::run_session(server, cwd, input, cancel, emit);
    }
    check_cancel(cancel)?;
    let body = prompt_body(input)?;
    let session = if let Some(id) = &input.resume {
        request(server, "GET", format!("/session/{id}"), None, None)?;
        id.clone()
    } else {
        let session = request(
            server,
            "POST",
            "/session".into(),
            Some(session_options(input, cwd)),
            None,
        )?;
        session["id"]
            .as_str()
            .ok_or("OpenCode did not return a session ID")?
            .into()
    };
    emit(AgentWorkerEvent {
        session_id: Some(session.clone()),
        message: Some("OpenCode is implementing and validating the issue".into()),
        ..Default::default()
    })?;
    let result = run_turn(server, &session, body, cancel, &mut emit);
    if result.is_err() {
        let _ = request(
            server,
            "POST",
            format!("/session/{session}/abort"),
            None,
            None,
        );
    }
    result
}

fn check_cancel(cancel: &std::sync::atomic::AtomicBool) -> Result<(), String> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("OpenCode session cancelled".into());
    }
    Ok(())
}

fn run_turn(
    server: &mut Server,
    session: &str,
    body: Value,
    cancel: &std::sync::atomic::AtomicBool,
    emit: &mut impl FnMut(AgentWorkerEvent) -> Result<(), String>,
) -> Result<(), String> {
    check_cancel(cancel)?;
    // Record existing messages so a resumed session cannot reuse an earlier ready result.
    let previous = request(
        server,
        "GET",
        format!("/session/{session}/message"),
        None,
        Some(session),
    )?;
    let previous: std::collections::BTreeSet<String> = previous
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["info"]["id"].as_str().map(str::to_owned))
        .collect();
    check_cancel(cancel)?;
    request(
        server,
        "POST",
        format!("/session/{session}/prompt_async"),
        Some(body),
        Some(session),
    )?;
    let mut usage = std::collections::BTreeMap::new();
    loop {
        check_cancel(cancel)?;
        for (path, kind) in [
            ("/permission", "permission.asked"),
            ("/question", "question.asked"),
        ] {
            match request(server, "GET", path.into(), None, Some(session)) {
                Ok(list) => {
                    if let Some(pending) = list
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|item| belongs_to(item, session))
                    {
                        check_input(&json!({"type":kind, "properties":pending}))?;
                    }
                }
                Err(error) if error.starts_with("OpenCode HTTP 404") => (),
                Err(error) => return Err(error),
            }
        }
        let messages = request(
            server,
            "GET",
            format!("/session/{session}/message"),
            None,
            Some(session),
        )?;
        let fresh = prompt_messages(&messages, &previous)?;
        for message in fresh.as_array().into_iter().flatten() {
            let info = &message["info"];
            if let (Some(id), Some(tokens)) = (info["id"].as_str(), message_usage(info)) {
                emit_usage(&mut usage, id, tokens, emit)?;
            }
        }
        if let Some(result) = result(&fresh)? {
            let detail = if result.status == "blocked" {
                fresh
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                    .flat_map(|message| message["parts"].as_array().into_iter().flatten().rev())
                    .filter(|part| part["type"] == "tool" && part["state"]["status"] == "error")
                    .find_map(|part| error_message(&part["state"]["error"]).and_then(diagnostic))
            } else {
                None
            };
            emit(AgentWorkerEvent {
                diagnostic: detail,
                result: Some(result),
                ..Default::default()
            })?;
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
fn emit_usage(
    usage: &mut std::collections::BTreeMap<String, AgentTokenUsage>,
    id: &str,
    tokens: AgentTokenUsage,
    emit: &mut impl FnMut(AgentWorkerEvent) -> Result<(), String>,
) -> Result<(), String> {
    if usage.get(id) != Some(&tokens) {
        usage.insert(id.to_owned(), tokens);
        emit(AgentWorkerEvent {
            usage: Some(AgentUsageSnapshot {
                id: Some(id.into()),
                tokens,
            }),
            ..Default::default()
        })?;
    }
    Ok(())
}

pub(crate) struct SharedJob {
    events: std::sync::mpsc::Receiver<focus_addon_sdk::AgentSessionUpdate>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    session: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl SharedJob {
    pub(crate) fn start(
        mut server: Server,
        cwd: std::path::PathBuf,
        input: AgentWorkerInput,
    ) -> Self {
        let (send, events) = std::sync::mpsc::channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let session = std::sync::Arc::new(std::sync::Mutex::new(input.resume.clone()));
        let current_session = session.clone();
        std::thread::spawn(move || {
            use focus_addon_sdk::AgentSessionUpdate;
            let emit = |event: AgentWorkerEvent| {
                if let Some(id) = &event.session_id {
                    *current_session.lock().unwrap() = Some(id.clone());
                }
                send.send(AgentSessionUpdate {
                    events: vec![event],
                    finished: None,
                    ..Default::default()
                })
                .map_err(|error| error.to_string())
            };
            let result = run_session(&mut server, &cwd, &input, &worker_cancel, emit);
            let result = match result {
                Err(error) if error.starts_with("needs_input: ") => emit(AgentWorkerEvent {
                    result: Some(AgentResult {
                        status: "needs_input".into(),
                        selection: None,
                        summary: error[13..].into(),
                        tests: vec![],
                        title: String::new(),
                        body: String::new(),
                    }),
                    ..Default::default()
                }),
                other => other,
            };
            let _ = send.send(AgentSessionUpdate {
                events: vec![],
                finished: Some(result),
                ..Default::default()
            });
        });
        Self {
            events,
            cancel,
            session,
        }
    }

    pub(crate) fn cancel(&self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn session(&self) -> Option<String> {
        self.session.lock().unwrap().clone()
    }

    pub(crate) fn poll(&self) -> focus_addon_sdk::AgentSessionUpdate {
        let mut update = focus_addon_sdk::AgentSessionUpdate::default();
        loop {
            match self.events.try_recv() {
                Ok(event) => {
                    update.events.extend(event.events);
                    if event.finished.is_some() {
                        update.finished = event.finished;
                        break;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    update.finished = Some(Err("OpenCode session closed".into()));
                    break;
                }
            }
        }
        update
    }
}

impl Drop for SharedJob {
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod planning_tests;
