//! Noninteractive Codex worker. The editor owns process lifetime and GitHub publication.
use focus_addon_sdk::{AgentResult, AgentWorkerEvent, AgentWorkerInput};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    time::Duration,
};

use crate::app_server::{AppServer, LaunchSecurity};
use focus_addon_support::agent::{diagnostic, emit, plan_schema, prompt, schema, validate};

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
                server.request("turn/start", plan_turn(input, id))?;
            } else if event["params"]["threadId"].as_str() == thread_id.as_deref()
                && thread_id.is_some()
            {
                if event["method"] == "item/completed" {
                    let item = &event["params"]["item"];
                    if item["type"] == "commandExecution"
                        && (item["status"] == "failed"
                            || item["exitCode"].as_i64().is_some_and(|code| code != 0))
                    {
                        if let Some(detail) =
                            item["aggregatedOutput"].as_str().and_then(diagnostic_event)
                        {
                            emit(detail)?;
                        }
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
mod tests {
    use super::*;
    #[test]
    fn deletion_initializes_and_targets_only_the_recorded_thread() {
        let (mut server, requests) = AppServer::capture_requests();
        let replies = server.reply_channel();
        let transport = std::thread::spawn(move || {
            let request = || {
                requests
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
            };
            let initialize = request();
            assert_eq!(initialize["method"], "initialize");
            replies
                .send(json!({"id": initialize["id"], "result": {}}))
                .unwrap();
            assert_eq!(request()["method"], "initialized");
            let deletion = request();
            assert_eq!(deletion["method"], "thread/delete");
            assert_eq!(deletion["params"], json!({"threadId": "thread-42"}));
            replies
                .send(json!({"id": deletion["id"], "result": {}}))
                .unwrap();
        });
        delete_session_threads(&mut server, vec!["thread-42".into()]).unwrap();
        transport.join().unwrap();
    }

    #[test]
    fn session_naming_sends_the_literal_name_to_codex() {
        let (mut server, requests) = AppServer::capture_requests();
        server.scripted_events(vec![json!({"id":1,"result":{}})]);
        set_session_name(&mut server, "thread-42", "#164 [open] Édition…").unwrap();
        let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(request["method"], "thread/name/set");
        assert_eq!(
            request["params"],
            json!({"threadId":"thread-42","name":"#164 [open] Édition…"})
        );
    }

    #[test]
    fn unattended_permissions_are_scoped_to_the_worker_invocation() {
        let input = AgentWorkerInput {
            session_name: None,
            settings: Value::Null,
            resume: None,
            directory: "/tmp/job".into(),
            skill: "/tmp/job/skills/solve-issue/SKILL.md".into(),
            writable_roots: vec!["/tmp/repo/.git".into()],
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "issue".into(),
            },
        };
        for (settings, sandbox) in [
            (Value::Null, "workspace-write"),
            (json!({"launch_security": ""}), "workspace-write"),
            (
                json!({"launch_security": "no-approvals"}),
                "workspace-write",
            ),
            (
                json!({"launch_security": "workspace-write"}),
                "workspace-write",
            ),
            (
                json!({"launch_security": "full-access"}),
                "danger-full-access",
            ),
        ] {
            let mut input = AgentWorkerInput {
                settings,
                ..input.clone()
            };
            for resume in [None, Some("session-42".into())] {
                input.resume = resume;
                let command = implementation_command(&input).unwrap();
                let args: Vec<_> = command
                    .get_args()
                    .map(|arg| arg.to_str().unwrap())
                    .collect();
                assert_eq!(
                    &args[..6],
                    &[
                        "exec",
                        "--json",
                        "--sandbox",
                        sandbox,
                        "-c",
                        "approval_policy=\"never\""
                    ]
                );
                let scoped = sandbox == "workspace-write";
                assert_eq!(
                    args.contains(&"sandbox_workspace_write.network_access=true"),
                    scoped
                );
                assert_eq!(
                    args.iter().any(|arg| arg.contains("/tmp/repo/.git")),
                    scoped
                );
                if input.resume.is_some() {
                    assert_eq!(&args[args.len() - 3..], &["resume", "session-42", "-"]);
                }
            }
        }
        let invalid = AgentWorkerInput {
            settings: json!({"launch_security": "invalid"}),
            ..input
        };
        assert!(implementation_command(&invalid).is_err());
        assert_eq!(schema()["additionalProperties"], false);
    }
    #[test]
    fn planner_uses_native_plan_mode_and_read_only_policy() {
        let input = AgentWorkerInput {
            session_name: None,
            settings: json!({"launch_security": "full-access"}),
            resume: None,
            directory: "/tmp/job".into(),
            skill: "/tmp/job/skills/solve-issue/SKILL.md".into(),
            writable_roots: vec!["/repo/.git".into()],
            session: focus_addon_sdk::AssistantSession {
                selection: focus_addon_sdk::AssistantSelection {
                    model: "model".into(),
                    mode: "plan".into(),
                    reasoning: Some("low".into()),
                },
                prompt: "Issue data".into(),
            },
        };
        let turn = plan_turn(&input, "plan-thread");
        assert_eq!(turn["collaborationMode"]["mode"], "plan");
        assert_eq!(turn["collaborationMode"]["settings"]["model"], "model");
        assert_eq!(
            turn["collaborationMode"]["settings"]["reasoning_effort"],
            "low"
        );
        assert!(turn["collaborationMode"]["settings"]["developer_instructions"].is_null());
        assert_eq!(turn["sandboxPolicy"], json!({"type":"readOnly"}));
        assert_eq!(turn["approvalPolicy"], "never");
        assert!(
            turn["outputSchema"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("selection"))
        );
        assert!(
            turn["input"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Do not edit files")
        );
    }
    #[test]
    fn planning_transport_initializes_a_read_only_thread_and_collects_the_result() {
        for resume in [None, Some("plan-thread".to_owned())] {
            let input = AgentWorkerInput {
                session_name: resume.as_ref().map(|_| "#164 [closed] New title".into()),
                settings: Value::Null,
                resume,
                directory: "/tmp/job".into(),
                skill: "/tmp/skill".into(),
                writable_roots: vec![],
                session: focus_addon_sdk::AssistantSession {
                    selection: Default::default(),
                    prompt: "issue".into(),
                },
            };
            let (mut server, captured) = crate::app_server::AppServer::capture_requests();
            let result = json!({"status":"ready","summary":"Analyzed","tests":[],"title":"Plan","body":"Implement and test","selection":{"model":"model","mode":"default","reasoning":"low"}});
            server.scripted_events(vec![json!({"id":1,"result":{}}), json!({"id":2,"result":{"thread":{"id":"plan-thread"}}}), json!({"method":"item/completed","params":{"threadId":"plan-thread","item":{"type":"commandExecution","status":"failed","aggregatedOutput":"sandbox: read-only file system"}}}), json!({"method":"item/completed","params":{"threadId":"plan-thread","item":{"type":"agentMessage","text":result.to_string()}}}), json!({"method":"turn/completed","params":{"threadId":"plan-thread","turn":{"status":"completed"}}})]);
            let mut events = Vec::new();
            plan_session(
                &input,
                &mut server,
                std::path::Path::new("/repo"),
                &mut |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(events[0].session_id.as_deref(), Some("plan-thread"));
            assert_eq!(
                events[1].diagnostic.as_deref(),
                Some("sandbox: read-only file system")
            );
            assert_eq!(
                events[2]
                    .result
                    .as_ref()
                    .unwrap()
                    .selection
                    .as_ref()
                    .unwrap()
                    .model,
                "model"
            );
            let requests: Vec<_> = (0..4)
                .map(|_| {
                    captured
                        .recv_timeout(std::time::Duration::from_secs(2))
                        .unwrap()
                })
                .collect();
            assert_eq!(requests[0]["method"], "initialize");
            assert_eq!(requests[1]["method"], "initialized");
            if input.resume.is_some() {
                assert_eq!(requests[2]["method"], "thread/resume");
                assert_eq!(requests[2]["params"]["threadId"], "plan-thread");
            } else {
                assert_eq!(requests[2]["method"], "thread/start");
            }
            assert_eq!(requests[2]["params"]["sandbox"], "read-only");
            assert_eq!(requests[3]["params"]["collaborationMode"]["mode"], "plan");
        }
    }
    #[test]
    fn unattended_planning_turns_questions_into_a_needs_input_result() {
        let input = AgentWorkerInput {
            session_name: None,
            settings: Value::Null,
            resume: None,
            directory: "/tmp/job".into(),
            skill: "/tmp/skill".into(),
            writable_roots: vec![],
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "issue".into(),
            },
        };
        let (mut server, _) = crate::app_server::AppServer::capture_requests();
        server.scripted_events(vec![json!({"id":90,"method":"item/tool/requestUserInput","params":{"questions":[{"question":"Which platform?"}]}})]);
        let mut events = Vec::new();
        plan_session(
            &input,
            &mut server,
            std::path::Path::new("/repo"),
            &mut |event| {
                events.push(event);
                Ok(())
            },
        )
        .unwrap();
        let result = events[0].result.as_ref().unwrap();
        assert_eq!(result.status, "needs_input");
        assert!(result.summary.contains("Which platform?"));
    }
}
