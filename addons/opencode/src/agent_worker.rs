//! OpenCode adapter for the shared, noninteractive agent-worker protocol.
use crate::opencode_server::{Event, Server};
use focus_addon_sdk::{AgentResult, AgentSessionDeletion, AgentWorkerEvent, AgentWorkerInput};
use focus_addon_support::agent::{diagnostic, emit, plan_schema, prompt, schema, validate};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn request(
    server: &mut Server,
    method: &str,
    path: String,
    body: Option<Value>,
) -> Result<Value, String> {
    let id = server.request(method, path, body)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        for event in server.drain() {
            match event {
                Event::Reply(reply, value) if reply == id => return value,
                Event::Closed(error) => return Err(error),
                Event::Data(value) => check_input(&value)?,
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
fn error_message(value: &Value) -> Option<&str> {
    value["data"]["message"]
        .as_str()
        .or_else(|| value["message"].as_str())
        .or_else(|| value.as_str())
        .or_else(|| value["name"].as_str())
}

fn check_input(event: &Value) -> Result<(), String> {
    match event["type"].as_str().unwrap_or_default() {
        "permission.asked" | "permission.v2.asked" => Err("OpenCode requires permission; unattended work stopped without changing global permissions".into()),
        "question.asked" | "question.v2.asked" => {
            let questions = event["properties"]["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|question| question["question"].as_str())
                .map(|question| format!("- {question}"))
                .collect::<Vec<_>>()
                .join("\n");
            let detail = if questions.is_empty() {
                "OpenCode requires user input; inspect the retained session and retry with instructions"
            } else {
                &questions
            };
            Err(format!("needs_input: {detail}"))
        }
        "session.error" => Err(error_message(&event["properties"]["error"]).unwrap_or("OpenCode session failed; inspect the retained session").into()),
        _ => Ok(()),
    }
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
            return Err(error_message(&info["error"])
                .unwrap_or("OpenCode returned a session error")
                .into());
        }
        if let Some(value) = info
            .get("structured")
            .filter(|v| !v.is_null())
            .or_else(|| info.get("structured_output").filter(|v| !v.is_null()))
        {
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
        json!({"permission":"question","pattern":"*","action":"deny"}),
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

pub fn delete_sessions(input: AgentSessionDeletion) -> Result<(), String> {
    if input.sessions.iter().any(|id| {
        !id.starts_with("ses_")
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    }) {
        return Err("Invalid OpenCode session ID".into());
    }
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut server = start_server(&cwd, &input.settings)?;
    for session in input.sessions {
        let path = format!("/session/{session}");
        match request(&mut server, "DELETE", path, None) {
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
    let body = prompt_body(&input)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut server = start_server(&cwd, &input.settings)?;
    let session = if let Some(id) = &input.resume {
        request(&mut server, "GET", format!("/session/{id}"), None)?;
        id.clone()
    } else {
        let session = request(
            &mut server,
            "POST",
            "/session".into(),
            Some(session_options(&input, &cwd)),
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
    // Record existing messages so a resumed session cannot reuse an earlier ready result.
    let previous = request(
        &mut server,
        "GET",
        format!("/session/{session}/message"),
        None,
    )?;
    let previous: std::collections::BTreeSet<String> = previous
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["info"]["id"].as_str().map(str::to_owned))
        .collect();
    request(
        &mut server,
        "POST",
        format!("/session/{session}/prompt_async"),
        Some(body),
    )?;
    loop {
        let messages = request(
            &mut server,
            "GET",
            format!("/session/{session}/message"),
            None,
        )?;
        let fresh = Value::Array(
            messages
                .as_array()
                .ok_or("Unsupported OpenCode message response")?
                .iter()
                .filter(|m| {
                    m["info"]["id"]
                        .as_str()
                        .is_some_and(|id| !previous.contains(id))
                })
                .cloned()
                .collect(),
        );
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
        std::thread::sleep(Duration::from_millis(250));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_failure_reports_provider_message() {
        let error =
            json!({"name":"APIError","data":{"message":"Provider rejected the credentials"}});
        let event = json!({"type":"session.error","properties":{"error":error}});
        assert_eq!(
            check_input(&event).unwrap_err(),
            "Provider rejected the credentials"
        );
        let messages = json!([{"info":{"role":"assistant","error":error}}]);
        assert_eq!(
            result(&messages).unwrap_err(),
            "Provider rejected the credentials"
        );
    }

    #[test]
    fn adapter_uses_shared_schema_and_maps_provider_choices() {
        let input = AgentWorkerInput {
            session_name: None,
            settings: Value::Null,
            resume: None,
            directory: "/tmp/job".into(),
            writable_roots: vec![],
            skill: "/tmp/skill".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: focus_addon_sdk::AssistantSelection {
                    model: json!(["provider", "model"]).to_string(),
                    mode: "build".into(),
                    reasoning: Some("high".into()),
                },
                prompt: "Fix issue".into(),
            },
        };
        let body = prompt_body(&input).unwrap();
        assert_eq!(
            body["model"],
            json!({"providerID":"provider","modelID":"model"})
        );
        assert_eq!(body["format"]["schema"], schema());
        assert_eq!(body["variant"], "high");
    }
    #[test]
    fn malformed_results_and_unattended_questions_do_not_publish() {
        assert!(
            result(&json!([{"info":{"role":"assistant","structured":{"status":"ready"}}}]))
                .is_err()
        );
        assert!(check_input(&json!({"type":"permission.asked"})).is_err());
        for kind in ["question.asked", "question.v2.asked"] {
            let event =
                json!({"type":kind,"properties":{"questions":[{"question":"Which platform?"}]}});
            assert_eq!(
                check_input(&event).unwrap_err(),
                "needs_input: - Which platform?"
            );
        }
        assert!(result(&json!([{"info":{"role":"assistant","structured":{"status":"ready","summary":"Done","tests":[],"title":"Fix","body":"Done"}}}])).unwrap().is_some());
    }
}

#[cfg(test)]
mod planning_tests {
    use super::*;
    #[test]
    fn planning_uses_the_shared_schema_and_denies_writing_tools() {
        let input = AgentWorkerInput {
            session_name: Some("#164 [open] Agents addon".into()),
            settings: Value::Null,
            resume: None,
            directory: "/tmp/job".into(),
            writable_roots: vec![],
            skill: "/tmp/skill".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: focus_addon_sdk::AssistantSelection {
                    mode: "plan".into(),
                    ..Default::default()
                },
                prompt: "Plan issue".into(),
            },
        };
        let body = prompt_body(&input).unwrap();
        assert_eq!(body["agent"], "plan");
        assert_eq!(body["format"]["schema"], plan_schema());
        assert!(
            body["parts"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Do not edit files")
        );
        let options = session_options(&input, std::path::Path::new("/repo"));
        assert_eq!(options["title"], "#164 [open] Agents addon");
        for tool in ["edit", "write", "bash", "task"] {
            assert!(
                options["permission"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|rule| rule["permission"] == tool && rule["action"] == "deny")
            );
        }
    }
}
