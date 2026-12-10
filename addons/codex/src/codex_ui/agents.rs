//! Background turns on the foreground addon's initialized App Server.
use super::{AppServer, CodexUi, LaunchSecurity};
use crate::agent_worker::{naming_diagnostic, request_session_name};
use focus_addon_sdk::{
    AgentResult, AgentSessionCommand, AgentSessionUpdate, AgentWorkerEvent, AgentWorkerInput,
};
use focus_addon_support::agent::{diagnostic, prompt, schema, validate};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) struct Job {
    input: AgentWorkerInput,
    cwd: PathBuf,
    request: Option<u64>,
    checking_sandbox: bool,
    naming_thread: bool,
    thread: Option<String>,
    turn: Option<String>,
    text: String,
    update: AgentSessionUpdate,
    cancelled: bool,
    released: bool,
}

impl CodexUi {
    pub(crate) fn agent_session(
        &mut self,
        job: String,
        command: AgentSessionCommand,
        storage: &Path,
        cwd: Option<&Path>,
        ctx: &egui::Context,
    ) -> Result<AgentSessionUpdate, String> {
        match command {
            AgentSessionCommand::Start {
                cwd: directory,
                mut input,
                skill_text,
            } => {
                if self.agent_jobs.contains_key(&job) {
                    return Err("Codex already has this background job".into());
                }
                if input.resume.is_some() && self.thread_id == input.resume {
                    return Err(
                        "Open another foreground Codex thread before resuming this job".into(),
                    );
                }
                focus_addon_support::agent::materialize_remote_skill(
                    storage, &job, &mut input, skill_text,
                )?;
                self.start(cwd, ctx.clone());
                if self.server.is_none() {
                    return Err(self.status.clone());
                }
                self.agent_jobs.insert(
                    job,
                    Job {
                        input: *input,
                        cwd: directory,
                        request: None,
                        checking_sandbox: false,
                        naming_thread: false,
                        thread: None,
                        turn: None,
                        text: String::new(),
                        update: Default::default(),
                        cancelled: false,
                        released: false,
                    },
                );
                self.progress_agent_jobs();
            }
            AgentSessionCommand::Poll => {
                let state = self
                    .agent_jobs
                    .get_mut(&job)
                    .ok_or("Unknown Codex background job")?;
                let update = std::mem::take(&mut state.update);
                if update.finished.is_some() {
                    self.agent_jobs.remove(&job);
                }
                return Ok(update);
            }
            AgentSessionCommand::Cancel | AgentSessionCommand::Release => {
                if let Some(state) = self.agent_jobs.get_mut(&job) {
                    state.released |= matches!(command, AgentSessionCommand::Release);
                    if !state.cancelled {
                        state.cancelled = true;
                        if let Some(server) = self.server.as_mut() {
                            state.interrupt(server);
                        }
                        if state.request.is_none() {
                            state.update.finished = Some(Err("Codex session cancelled".into()));
                        }
                    }
                } else {
                    return Ok(AgentSessionUpdate {
                        finished: Some(Err("Codex session cancelled".into())),
                        ..Default::default()
                    });
                }
            }
            AgentSessionCommand::Reserve => (),
        }
        Ok(AgentSessionUpdate::default())
    }

    pub(super) fn progress_agent_jobs(&mut self) {
        for job in self.agent_jobs.values_mut() {
            if job.update.finished.is_some() {
                continue;
            }
            match self.server.as_mut() {
                None => job.update.finished = Some(Err(self.status.clone())),
                Some(server)
                    if !job.cancelled
                        && self.initializing_id.is_none()
                        && job.request.is_none() =>
                {
                    match job.prepare(server, self.launch_security) {
                        Ok(id) => job.request = Some(id),
                        Err(error) => job.update.finished = Some(Err(error)),
                    }
                }
                _ => (),
            }
        }
        self.agent_jobs
            .retain(|_, job| !job.released || job.update.finished.is_none());
    }

    pub(super) fn handle_agent_event(&mut self, event: &Value) -> bool {
        let reply = event
            .get("method")
            .is_none()
            .then(|| event["id"].as_u64())
            .flatten();
        let thread = event["params"]["threadId"].as_str();
        let Some((_, job)) = self.agent_jobs.iter_mut().find(|(_, job)| {
            (reply.is_some() && job.request == reply)
                || (thread.is_some() && job.thread.as_deref() == thread)
        }) else {
            return false;
        };
        if let Some(server) = self.server.as_mut()
            && let Err(error) = job.event(server, self.launch_security, event, reply.is_some())
        {
            job.update.finished = Some(Err(error));
        }
        true
    }
}

impl Job {
    pub(super) fn owns_thread(&self, thread: &str) -> bool {
        self.thread.as_deref().or(self.input.resume.as_deref()) == Some(thread)
    }

    fn planning(&self) -> bool {
        self.input.session.selection.mode == "plan"
    }

    fn prepare(&mut self, server: &mut AppServer, security: LaunchSecurity) -> Result<u64, String> {
        security.validate()?;
        if cfg!(target_os = "linux")
            && (self.planning() || !matches!(security, LaunchSecurity::FullAccess))
        {
            self.checking_sandbox = true;
            return server.request(
                "command/exec",
                json!({
                    "command": ["/bin/true"],
                    "cwd": self.cwd,
                    "sandboxPolicy": self.sandbox_policy(security),
                    "timeoutMs": 3000,
                    "outputBytesCap": 4096,
                }),
            );
        }
        self.open(server, security)
    }

    fn sandbox_policy(&self, security: LaunchSecurity) -> Value {
        if self.planning() {
            json!({"type":"readOnly"})
        } else if matches!(security, LaunchSecurity::FullAccess) {
            json!({"type":"dangerFullAccess"})
        } else {
            json!({"type":"workspaceWrite","writableRoots":self.input.writable_roots,"networkAccess":true})
        }
    }

    fn open(&self, server: &mut AppServer, security: LaunchSecurity) -> Result<u64, String> {
        let sandbox = if self.planning() {
            "read-only"
        } else {
            security.sandbox_mode().unwrap_or("workspace-write")
        };
        let mut params = json!({"cwd":self.cwd, "approvalPolicy":"never", "sandbox":sandbox});
        if !self.input.session.selection.model.is_empty() {
            params["model"] = json!(self.input.session.selection.model);
        }
        if let Some(thread) = &self.input.resume {
            params["threadId"] = json!(thread);
            server.request("thread/resume", params)
        } else {
            server.request("thread/start", params)
        }
    }

    fn turn_params(&self, thread: &str, security: LaunchSecurity) -> Value {
        if self.planning() {
            return crate::agent_worker::plan_turn(&self.input, thread);
        }
        let mut params = json!({"threadId":thread,"cwd":self.cwd,"approvalPolicy":"never",
            "sandboxPolicy":self.sandbox_policy(security),"outputSchema":schema(),"input":[{"type":"text","text":prompt(&self.input)}]});
        if !self.input.session.selection.model.is_empty() {
            params["model"] = json!(self.input.session.selection.model);
        }
        if let Some(effort) = &self.input.session.selection.reasoning {
            params["effort"] = json!(effort);
        }
        params
    }

    fn interrupt(&self, server: &mut AppServer) {
        if self.update.finished.is_none()
            && let (Some(thread), Some(turn)) = (&self.thread, &self.turn)
        {
            let _ = server.request("turn/interrupt", json!({"threadId":thread,"turnId":turn}));
        }
    }

    fn event(
        &mut self,
        server: &mut AppServer,
        security: LaunchSecurity,
        event: &Value,
        reply: bool,
    ) -> Result<(), String> {
        if self.update.finished.is_some() {
            return Ok(());
        }
        if reply {
            if self.checking_sandbox {
                self.checking_sandbox = false;
                if self.cancelled {
                    return Err("Codex session cancelled".into());
                }
                // Older App Servers can still run turns even if they lack the probe RPC.
                if event["error"]["code"] != -32601 && event["result"]["exitCode"] != 0 {
                    let detail = event["error"]["message"]
                        .as_str()
                        .or_else(|| event["result"]["stderr"].as_str())
                        .and_then(diagnostic);
                    if let Some(detail) = detail {
                        self.add_diagnostic(Some(&detail));
                        return Err(format!("Codex sandbox check failed: {detail}"));
                    }
                    return Err(
                        "Codex sandbox check failed before the background session could start"
                            .into(),
                    );
                }
                self.request = Some(self.open(server, security)?);
                return Ok(());
            }
            if self.naming_thread {
                self.naming_thread = false;
                if event.get("result").is_none() {
                    self.update.events.push(naming_diagnostic());
                }
                if self.cancelled {
                    return Err("Codex session cancelled".into());
                }
                let thread = self.thread.as_deref().ok_or("Missing Codex thread ID")?;
                self.request =
                    Some(server.request("turn/start", self.turn_params(thread, security))?);
                return Ok(());
            }
            if let Some(error) = event["error"]["message"].as_str() {
                return Err(error.into());
            }
            if self.thread.is_none() {
                if self.cancelled {
                    return Err("Codex session cancelled".into());
                }
                let thread = event["result"]["thread"]["id"]
                    .as_str()
                    .ok_or("Codex did not return a thread ID")?;
                self.thread = Some(thread.into());
                self.update.events.push(AgentWorkerEvent {
                    session_id: Some(thread.into()),
                    ..Default::default()
                });
                if self.input.resume.is_none()
                    && let Some(name) = &self.input.session_name
                {
                    self.request = Some(request_session_name(server, thread, name)?);
                    self.naming_thread = true;
                    return Ok(());
                }
                self.request =
                    Some(server.request("turn/start", self.turn_params(thread, security))?);
            } else if let Some(turn) = event["result"]["turn"]["id"].as_str() {
                self.turn = Some(turn.into());
                if self.cancelled {
                    self.interrupt(server);
                }
            }
            return Ok(());
        }
        let params = &event["params"];
        let method = event["method"].as_str().unwrap_or_default();
        if let Some(turn) = params["turnId"]
            .as_str()
            .or_else(|| params["turn"]["id"].as_str())
            && self.turn.as_ref().is_some_and(|active| active != turn)
        {
            return Ok(());
        }
        if event.get("id").is_some() {
            self.interrupt(server);
            if method == "item/tool/requestUserInput" {
                self.finish(AgentResult {
                    status: "needs_input".into(),
                    summary: format!("Codex needs clarification: {}", params["questions"]),
                    body: params["questions"].to_string(),
                    tests: vec![],
                    title: String::new(),
                    selection: None,
                });
                return Ok(());
            }
            return Err(format!(
                "Codex requires input for {method}; retry explicitly"
            ));
        }
        match method {
            "turn/started" => {
                self.turn = params["turn"]["id"].as_str().map(str::to_owned);
                if self.cancelled {
                    self.interrupt(server);
                }
            }
            "item/completed" => {
                let item = &params["item"];
                match item["type"].as_str() {
                    Some("agentMessage" | "plan") => {
                        self.text = item["text"].as_str().unwrap_or_default().into()
                    }
                    Some("commandExecution")
                        if item["status"] == "failed"
                            || item["exitCode"].as_i64().is_some_and(|code| code != 0) =>
                    {
                        self.add_diagnostic(item["aggregatedOutput"].as_str());
                    }
                    _ => (),
                }
            }
            "error" => self.add_diagnostic(params["error"]["message"].as_str()),
            "turn/completed" => {
                if self.cancelled {
                    return Err("Codex session cancelled".into());
                }
                if params["turn"]["status"] != "completed" {
                    return Err(params["turn"]["error"]["message"]
                        .as_str()
                        .unwrap_or("Codex turn did not complete")
                        .into());
                }
                let result = serde_json::from_str(
                    self.text
                        .trim()
                        .trim_start_matches("<proposed_plan>")
                        .trim_end_matches("</proposed_plan>")
                        .trim(),
                )
                .map_err(|error| format!("Invalid Codex structured result: {error}"))?;
                self.finish(validate(result)?);
            }
            _ => (),
        }
        Ok(())
    }

    fn add_diagnostic(&mut self, message: Option<&str>) {
        if let Some(detail) = message.and_then(diagnostic) {
            self.update.events.push(AgentWorkerEvent {
                diagnostic: Some(detail),
                ..Default::default()
            });
        }
    }

    fn finish(&mut self, result: AgentResult) {
        self.update.events.push(AgentWorkerEvent {
            result: Some(result),
            ..Default::default()
        });
        self.update.finished = Some(Ok(()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn start_command(mode: &str) -> AgentSessionCommand {
        AgentSessionCommand::Start {
            cwd: "/worktree".into(),
            input: Box::new(AgentWorkerInput {
                settings: Value::Null,
                resume: None,
                session_name: Some("#164 [open] Name new sessions".into()),
                directory: "/job".into(),
                writable_roots: vec!["/git".into()],
                skill: "/job/SKILL.md".into(),
                session: focus_addon_sdk::AssistantSession {
                    selection: focus_addon_sdk::AssistantSelection {
                        mode: mode.into(),
                        ..Default::default()
                    },
                    prompt: "Fix issue".into(),
                },
            }),
            skill_text: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn namespace_failure_stops_planning_before_opening_a_thread() {
        let (server, requests) = AppServer::capture_requests();
        let mut ui = CodexUi {
            server: Some(server),
            launch_security: LaunchSecurity::FullAccess,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        ui.agent_session(
            "job".into(),
            start_command("plan"),
            Path::new("/job"),
            None,
            &ctx,
        )
        .unwrap();
        let check = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(check["method"], "command/exec");
        assert_eq!(check["params"]["sandboxPolicy"], json!({"type":"readOnly"}));
        let failure = "bwrap: Creating new namespace failed: Permission denied";
        assert!(ui.handle_agent_event(
            &json!({"id":check["id"], "result":{"exitCode":1,"stderr":failure}})
        ));
        let update = ui
            .agent_session(
                "job".into(),
                AgentSessionCommand::Poll,
                Path::new("/job"),
                None,
                &ctx,
            )
            .unwrap();
        assert_eq!(
            update.finished,
            Some(Err(format!("Codex sandbox check failed: {failure}")))
        );
        assert_eq!(update.events[0].diagnostic.as_deref(), Some(failure));
        assert!(requests.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn background_turn_uses_the_connected_server_and_only_interrupts_its_own_turn() {
        let (server, requests) = AppServer::capture_requests();
        let mut ui = CodexUi {
            server: Some(server),
            thread_id: Some("foreground".into()),
            turn_id: Some("foreground-turn".into()),
            ..Default::default()
        };
        let receive = || requests.recv_timeout(Duration::from_secs(2)).unwrap();
        let command = start_command("build");
        let ctx = egui::Context::default();
        ui.agent_session("job".into(), command, Path::new("/job"), None, &ctx)
            .unwrap();
        if cfg!(target_os = "linux") {
            let check = receive();
            assert_eq!(check["method"], "command/exec");
            assert_eq!(check["params"]["sandboxPolicy"]["type"], "workspaceWrite");
            assert!(ui.handle_agent_event(&json!({"id":check["id"],"result":{"exitCode":0}})));
        }
        let open = receive();
        assert_eq!(open["method"], "thread/start");
        assert_eq!(open["params"]["cwd"], "/worktree");
        assert!(
            ui.handle_agent_event(
                &json!({"id":open["id"],"result":{"thread":{"id":"background"}}})
            )
        );
        let name = receive();
        assert_eq!(name["method"], "thread/name/set");
        assert_eq!(
            name["params"],
            json!({"threadId":"background","name":"#164 [open] Name new sessions"})
        );
        assert!(ui.handle_agent_event(&json!({"id":name["id"],"result":{}})));
        let start = receive();
        assert_eq!(start["method"], "turn/start");
        assert_eq!(start["params"]["threadId"], "background");
        assert_eq!(
            start["params"]["sandboxPolicy"]["writableRoots"],
            json!(["/git"])
        );
        assert_eq!(start["params"]["outputSchema"], schema());
        assert!(!ui.handle_agent_event(
            &json!({"method":"turn/started","params":{"threadId":"foreground"}})
        ));
        assert!(ui.handle_agent_event(
            &json!({"id":start["id"],"result":{"turn":{"id":"background-turn"}}})
        ));
        let update = ui
            .agent_session(
                "job".into(),
                AgentSessionCommand::Poll,
                Path::new("/job"),
                None,
                &ctx,
            )
            .unwrap();
        assert_eq!(update.events[0].session_id.as_deref(), Some("background"));
        ui.agent_session(
            "job".into(),
            AgentSessionCommand::Cancel,
            Path::new("/job"),
            None,
            &ctx,
        )
        .unwrap();
        let interrupt = receive();
        assert_eq!(interrupt["method"], "turn/interrupt");
        assert_eq!(
            interrupt["params"],
            json!({"threadId":"background","turnId":"background-turn"})
        );
        assert_eq!(ui.thread_id.as_deref(), Some("foreground"));
        assert_eq!(ui.turn_id.as_deref(), Some("foreground-turn"));
    }
}
