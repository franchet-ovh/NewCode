//! Noninteractive Codex worker. The editor owns process lifetime and GitHub publication.
use focus_addon_sdk::{
    AgentResult, AgentTokenUsage, AgentUsageSnapshot, AgentWorkerEvent, AgentWorkerInput,
};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    time::Duration,
};

use crate::app_server::{AppServer, LaunchSecurity};
use focus_addon_support::agent::{diagnostic, emit, plan_schema, prompt, schema, validate};

/// Thread totals include prior turns. Start with the first update's increment,
/// then use changes in the cumulative counters to ignore repeated snapshots.
#[derive(Default)]
pub(crate) struct TurnUsage {
    turn: Option<String>,
    previous: AgentTokenUsage,
    latest: AgentTokenUsage,
}

impl TurnUsage {
    pub(crate) fn update(
        &mut self,
        params: &Value,
        active: Option<&str>,
    ) -> Option<AgentUsageSnapshot> {
        let id = params["turnId"].as_str()?;
        if active != Some(id) {
            return None;
        }
        let counts = |key| {
            let usage = &params["tokenUsage"][key];
            AgentTokenUsage::from_counts(&usage["inputTokens"], &usage["outputTokens"])
        };
        let total = counts("total");
        let delta = counts("last");
        let new_turn = self.turn.as_deref() != Some(id);
        let previous_snapshot = self.latest;
        if new_turn {
            self.turn = Some(id.into());
            self.previous = AgentTokenUsage::default();
            self.latest = AgentTokenUsage::default();
        }
        let accumulate =
            |previous: &mut Option<u64>, accumulated: &mut Option<u64>, total, delta| {
                if let Some(total) = total {
                    let old = previous.replace(total);
                    if let Some(increment) = old.map(|old| total.saturating_sub(old)).or(delta) {
                        // Compaction can reset the counters. Retain the usage recorded before it.
                        *accumulated = Some(accumulated.unwrap_or(0).saturating_add(increment));
                    }
                }
            };
        accumulate(
            &mut self.previous.input_tokens,
            &mut self.latest.input_tokens,
            total.input_tokens,
            delta.input_tokens,
        );
        accumulate(
            &mut self.previous.output_tokens,
            &mut self.latest.output_tokens,
            total.output_tokens,
            delta.output_tokens,
        );
        (new_turn || previous_snapshot != self.latest).then(|| AgentUsageSnapshot {
            id: Some(id.into()),
            tokens: self.latest,
        })
    }

    pub(crate) fn latest_for(&self, id: &str) -> Option<AgentTokenUsage> {
        (self.turn.as_deref() == Some(id)).then_some(self.latest)
    }
}

pub fn delete_sessions(input: focus_addon_sdk::AgentSessionDeletion) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut server = AppServer::spawn(
        Some(&cwd),
        egui::Context::default(),
        LaunchSecurity::UseConfig,
    )?;
    delete_session_threads(&mut server, input.sessions)
}

fn delete_session_threads(server: &mut AppServer, sessions: Vec<String>) -> Result<(), String> {
    let initialize = server.request(
        "initialize",
        json!({
            "clientInfo": {"name": "focus-agent-cleanup", "version": env!("CARGO_PKG_VERSION")}
        }),
    )?;
    server.wait_for_response(initialize, Duration::from_secs(20))?;
    server.notify("initialized", json!({}))?;
    for session in sessions {
        let id = server.request("thread/delete", json!({"threadId": session}))?;
        server.wait_for_response(id, Duration::from_secs(20))
            .map_err(|error| format!("Codex could not delete session {session}. Check that your Codex CLI supports thread/delete. {error}"))?;
    }
    Ok(())
}

fn diagnostic_event(text: &str) -> Option<AgentWorkerEvent> {
    diagnostic(text).map(|detail| AgentWorkerEvent {
        diagnostic: Some(detail),
        ..Default::default()
    })
}

fn capture_stderr(mut stream: impl Read) -> String {
    let mut tail = Vec::new();
    let mut chunk = [0; 4096];
    while let Ok(size) = stream.read(&mut chunk) {
        if size == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..size]);
        let excess = tail.len().saturating_sub(8192);
        tail.drain(..excess);
    }
    String::from_utf8_lossy(&tail).into_owned()
}

pub(crate) fn request_session_name(
    server: &mut AppServer,
    thread_id: &str,
    name: &str,
) -> Result<u64, String> {
    server.request("thread/name/set", json!({"threadId":thread_id,"name":name}))
}

fn set_session_name(server: &mut AppServer, thread_id: &str, name: &str) -> Result<(), String> {
    let request = request_session_name(server, thread_id, name)?;
    server.wait_for_response(request, Duration::from_secs(5))
}

fn name_implementation_session(thread_id: &str, name: &str) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut server = AppServer::spawn(
        Some(&cwd),
        egui::Context::default(),
        LaunchSecurity::UseConfig,
    )?;
    let initialize = server.request(
        "initialize",
        json!({"clientInfo":{"name":"focus-issue-worker","version":env!("CARGO_PKG_VERSION")}}),
    )?;
    server.wait_for_response(initialize, Duration::from_secs(5))?;
    server.notify("initialized", json!({}))?;
    set_session_name(&mut server, thread_id, name)
}

pub(crate) fn naming_diagnostic() -> AgentWorkerEvent {
    AgentWorkerEvent {
        diagnostic: Some("Codex could not set the issue session name".into()),
        ..Default::default()
    }
}

pub(crate) fn plan_turn(input: &AgentWorkerInput, thread: &str) -> Value {
    json!({"threadId":thread,"approvalPolicy":"never","sandboxPolicy":{"type":"readOnly"},
        "collaborationMode":{"mode":"plan","settings":{"model":input.session.selection.model,
            "reasoning_effort":input.session.selection.reasoning,"developer_instructions":null}},
        "outputSchema":plan_schema(),"input":[{"type":"text","text":prompt(input)}]})
}
fn run_plan(input: &AgentWorkerInput) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut server = crate::app_server::AppServer::spawn(
        Some(&cwd),
        egui::Context::default(),
        LaunchSecurity::UseConfig,
    )?;
    plan_session(input, &mut server, &cwd, &mut emit)
}
fn plan_session(
    input: &AgentWorkerInput,
    server: &mut crate::app_server::AppServer,
    cwd: &std::path::Path,
    emit: &mut impl FnMut(AgentWorkerEvent) -> Result<(), String>,
) -> Result<(), String> {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let initialize = server.request("initialize", json!({"clientInfo":{"name":"focus-issue-planner","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}))?;
    let mut start = None;
    let mut thread_id = None;
    let mut final_text = String::new();
    let mut turn_request = None;
    let mut turn = None;
    let mut usage = TurnUsage::default();
    let until = Instant::now() + Duration::from_secs(3600);
    loop {
        for event in server.drain() {
            if event.get("error").is_some()
                || event.get("_error").is_some()
                || event.get("_closed").is_some()
            {
                return Err(format!(
                    "Codex planning transport failed: {}",
                    event["error"]["message"]
                        .as_str()
                        .or_else(|| event["_error"].as_str())
                        .unwrap_or("connection closed")
                ));
            }
            if event["id"].as_u64() == Some(initialize) {
                server.notify("initialized", json!({}))?;
                let mut params = json!({"cwd":cwd,"model":input.session.selection.model,"approvalPolicy":"never","sandbox":"read-only"});
                let method = if let Some(id) = &input.resume {
                    params["threadId"] = json!(id);
                    "thread/resume"
                } else {
                    "thread/start"
                };
                start = Some(server.request(method, params)?);
            } else if start.is_some() && event["id"].as_u64() == start {
                let id = event["result"]["thread"]["id"]
                    .as_str()
                    .ok_or("Missing planning thread")?;
                thread_id = Some(id.to_owned());
                emit(AgentWorkerEvent {
                    session_id: Some(id.to_owned()),
                    ..Default::default()
                })?;
                if input.resume.is_none()
                    && let Some(name) = &input.session_name
                    && set_session_name(server, id, name).is_err()
                {
                    emit(naming_diagnostic())?;
                }
                turn_request = Some(server.request("turn/start", plan_turn(input, id))?);
            } else if turn_request.is_some() && event["id"].as_u64() == turn_request {
                turn = event["result"]["turn"]["id"].as_str().map(str::to_owned);
            } else if event["params"]["threadId"].as_str() == thread_id.as_deref()
                && thread_id.is_some()
            {
                let params = &event["params"];
                if params["turnId"]
                    .as_str()
                    .or_else(|| params["turn"]["id"].as_str())
                    .is_some_and(|id| turn.as_deref().is_some_and(|active| active != id))
                {
                    continue;
                }
                if event["method"] == "turn/started" {
                    turn = params["turn"]["id"].as_str().map(str::to_owned);
                } else if event["method"] == "thread/tokenUsage/updated" {
                    if let Some(snapshot) = usage.update(params, turn.as_deref()) {
                        emit(AgentWorkerEvent {
                            usage: Some(snapshot),
                            ..Default::default()
                        })?;
                    }
                } else if event["method"] == "item/completed" {
                    let item = &event["params"]["item"];
                    if item["type"] == "commandExecution"
                        && (item["status"] == "failed"
                            || item["exitCode"].as_i64().is_some_and(|code| code != 0))
                        && let Some(detail) =
                            item["aggregatedOutput"].as_str().and_then(diagnostic_event)
                    {
                        emit(detail)?;
                    }
                    if matches!(item["type"].as_str(), Some("agentMessage" | "plan")) {
                        final_text = item["text"].as_str().unwrap_or_default().into();
                    }
                } else if event["method"] == "error" {
                    if let Some(detail) = event["params"]["error"]["message"]
                        .as_str()
                        .and_then(diagnostic_event)
                    {
                        emit(detail)?;
                    }
                } else if event["method"] == "turn/completed" {
                    if event["params"]["turn"]["status"] != "completed" {
                        return Err(event["params"]["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex planning did not complete")
                            .into());
                    }
                    let result: AgentResult = serde_json::from_str(
                        final_text
                            .trim()
                            .trim_start_matches("<proposed_plan>")
                            .trim_end_matches("</proposed_plan>")
                            .trim(),
                    )
                    .map_err(|e| format!("Invalid planning result: {e}"))?;
                    return emit(AgentWorkerEvent {
                        result: Some(validate(result)?),
                        ..Default::default()
                    });
                }
            }
            // No interactive approvals or user-input requests are accepted by unattended planning.
            if event.get("id").is_some() && event.get("method").is_some() {
                if event["method"] == "item/tool/requestUserInput" {
                    return emit(AgentWorkerEvent {
                        result: Some(AgentResult {
                            status: "needs_input".into(),
                            summary: format!(
                                "Planning needs clarification: {}",
                                event["params"]["questions"]
                            ),
                            body: event["params"]["questions"].to_string(),
                            title: String::new(),
                            tests: vec![],
                            selection: None,
                        }),
                        ..Default::default()
                    });
                }
                return Err(format!(
                    "Planning requires permission for {}; retry explicitly",
                    event["method"].as_str().unwrap_or("unknown request")
                ));
            }
        }
        if Instant::now() >= until {
            return Err("Planning exceeded its one-hour limit".into());
        }
        thread::sleep(Duration::from_millis(25));
    }
}
fn implementation_command(input: &AgentWorkerInput) -> Result<Command, String> {
    let security = LaunchSecurity::from_state(&input.settings);
    security.validate()?;
    let sandbox = security.sandbox_mode().unwrap_or("workspace-write");
    let mut command = Command::new("codex");
    command.args([
        "exec",
        "--json",
        "--sandbox",
        sandbox,
        "-c",
        "approval_policy=\"never\"",
    ]);
    if sandbox == "workspace-write" {
        command.args(["-c", "sandbox_workspace_write.network_access=true"]);
        command.arg("-c").arg(format!(
            "sandbox_workspace_write.writable_roots={}",
            serde_json::to_string(&input.writable_roots).unwrap()
        ));
    }
    command
        .arg("--output-schema")
        .arg(input.directory.join("result-schema.json"));
    command
        .arg("--output-last-message")
        .arg(input.directory.join("result.json"));
    if !input.session.selection.model.is_empty() {
        command.arg("--model").arg(&input.session.selection.model);
    }
    if let Some(reasoning) = &input.session.selection.reasoning {
        command.arg("-c").arg(format!(
            "model_reasoning_effort={}",
            serde_json::to_string(reasoning).unwrap()
        ));
    }
    if let Some(session) = &input.resume {
        command.arg("resume").arg(session);
    }
    command
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}
pub fn run() -> Result<(), String> {
    let input: AgentWorkerInput =
        serde_json::from_reader(io::stdin().lock()).map_err(|e| e.to_string())?;
    if input.session.selection.mode == "plan" {
        return run_plan(&input);
    }
    let mut command = implementation_command(&input)?;
    std::fs::write(
        input.directory.join("result-schema.json"),
        schema().to_string(),
    )
    .map_err(|e| e.to_string())?;
    match std::fs::remove_file(input.directory.join("result.json")) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(format!("Cannot clear previous agent result: {error}")),
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot start codex exec: {e}"))?;
    let stderr = child.stderr.take().ok_or("Codex stderr unavailable")?;
    let (send_stderr, captured_stderr) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send_stderr.send(capture_stderr(stderr));
    });
    let prompt = prompt(&input);
    let mut stdin = child.stdin.take().ok_or("Codex input unavailable")?;
    let prompt_write = stdin.write_all(prompt.as_bytes());
    drop(stdin);
    let stdout = child.stdout.take().ok_or("Codex output unavailable")?;
    let mut pending_name = None;
    let new_name = if input.resume.is_none() {
        input.session_name.as_deref()
    } else {
        None
    };
    let mut reported_error = None;
    let mut command_error = None;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = value["type"].as_str().unwrap_or("");
        let event = match kind {
            "thread.started" => {
                let session_id = value["thread_id"].as_str();
                if let (Some(id), Some(name)) = (session_id, new_name)
                    && name_implementation_session(id, name).is_err()
                {
                    pending_name = Some((id.to_owned(), name));
                }
                AgentWorkerEvent {
                    session_id: session_id.map(str::to_owned),
                    ..Default::default()
                }
            }
            "turn.started" => AgentWorkerEvent {
                message: Some("Codex is implementing and validating the issue".into()),
                ..Default::default()
            },
            // Older exec versions only expose thread totals. A resumed process has
            // no baseline in that event stream, so its counts are unavailable.
            "turn.completed" if input.resume.is_none() && value["usage"].is_object() => {
                let usage = &value["usage"];
                AgentWorkerEvent {
                    usage: Some(AgentUsageSnapshot {
                        id: None,
                        tokens: AgentTokenUsage::from_counts(
                            &usage["input_tokens"],
                            &usage["output_tokens"],
                        ),
                    }),
                    ..Default::default()
                }
            }
            "turn.failed" | "error" => {
                let message = value["error"]["message"]
                    .as_str()
                    .or_else(|| value["message"].as_str());
                if let Some(detail) = message.and_then(diagnostic) {
                    reported_error = Some(detail);
                }
                continue;
            }
            "item.completed"
                if value["item"]["type"] == "command_execution"
                    && value["item"]["exit_code"]
                        .as_i64()
                        .is_some_and(|code| code != 0) =>
            {
                command_error = value["item"]["aggregated_output"]
                    .as_str()
                    .and_then(diagnostic);
                continue;
            }
            _ => continue,
        };
        emit(event)?;
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    // Retry once after exec flushes its saved thread.
    if let Some((id, name)) = pending_name
        && name_implementation_session(&id, name).is_err()
    {
        emit(naming_diagnostic())?;
    }
    let stderr = captured_stderr
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap_or_default();
    let detail = reported_error.or(command_error);
    if let Some(event) = diagnostic_event(detail.as_deref().unwrap_or(&stderr)) {
        emit(event)?;
    }
    if !status.success() {
        return Err(format!("Codex exited with {status}"));
    }
    prompt_write.map_err(|error| error.to_string())?;
    let result: AgentResult = serde_json::from_slice(
        &std::fs::read(input.directory.join("result.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    emit(AgentWorkerEvent {
        result: Some(validate(result)?),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests;
