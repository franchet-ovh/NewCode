//! Routing only. Agent state, orchestration, and publication leases belong to the addon.
mod removal;
pub(super) mod store;
use super::*;
use focus_addon_sdk::{
    AgentCall, AgentEnvironment, AgentGitContext, AgentHarness, AgentTaskSummary,
};
pub(super) use removal::{delete_workspace_issue, remove_workspace_job};
use std::time::Instant;

const TASK_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Broker {
    next: u64,
    job_scopes: BTreeMap<(u64, u64), (PathBuf, Option<focus_addon_sdk::Runtime>)>,
    session_next: u64,
    sessions: BTreeMap<(u64, PathBuf, String), (String, u64)>,
    session_pending: BTreeMap<u64, SessionCall>,
    parked: BTreeMap<u64, (String, Process)>,
    pending: BTreeMap<u64, Pending>,
    pub(super) published: String,
    local_environment: Option<((u64, u64), String)>,
    issue_pending: BTreeMap<u64, Pending>,
    issue_parallelism: BTreeMap<String, (u64, u64, usize)>,
    pub open: Option<PathBuf>,
    pub open_container_worktree: Option<(PathBuf, focus_addon_sdk::Runtime)>,
    pub(super) fetches: BTreeMap<(u64, u64), AgentFetch>,
    task_poll: Option<TaskPoll>,
}
struct TaskPoll {
    // Workspace generation and Agents process incarnation.
    scope: (u64, u64),
    request: Option<u64>,
    next_poll: Instant,
    summary: Option<AgentTaskSummary>,
}
pub(super) struct AgentFetch {
    pub workspace: PathBuf,
    pub job_id: Option<String>,
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
}
struct Pending {
    task: Task,
    incarnation: u64,
    started: Instant,
}
struct SessionCall {
    pending: Pending,
    reservation: Option<String>,
}
impl Broker {
    pub(super) fn has_sessions(&self, incarnation: u64) -> bool {
        self.sessions
            .values()
            .any(|(_, target)| *target == incarnation)
    }
    pub(super) fn park(&mut self, id: String, incarnation: u64, process: Process) {
        self.parked.insert(incarnation, (id, process));
    }

    pub(super) fn reattach(&mut self, id: &str, context: &Context) -> Option<(u64, Process)> {
        let (&incarnation, (_, process)) =
            self.parked.iter_mut().find(|(_, (addon, process))| {
                addon == id
                    && process.context.workspace == context.workspace
                    && process.context.runtime == context.runtime
                    && process.context.storage == context.storage
                    && process.context.state == context.state
            })?;
        process.reactivate(context.generation).ok()?;
        self.parked
            .remove(&incarnation)
            .map(|(_, process)| (incarnation, process))
    }
}
impl Addons {
    pub(super) fn route_issue_queue(&mut self, task: Task, ctx: &egui::Context) {
        let provider = task.call.service.issue_provider().unwrap();
        if let Service::PrepareGithubDraft { workspace, .. } = &task.call.service
            && self.context.workspace.as_ref() != Some(workspace)
        {
            self.respond(
                task,
                ServiceReply::error("context", "Open the job workspace to prepare the draft"),
            );
            return;
        }
        let result = (|| {
            if task.addon != "agents"
                || !self.entries.iter().any(|entry| {
                    entry.manifest.id == "agents"
                        && entry.enabled
                        && entry.incarnation == task.process_generation
                        && entry.process.is_some()
                })
            {
                return Err("Issue queue requests are restricted to Agents".to_owned());
            }
            if self.context.workspace.is_none() {
                return Err("Open a workspace first".into());
            }
            let source = self
                .entries
                .iter()
                .find(|entry| {
                    entry.manifest.id == provider && entry.enabled && entry.error.is_none()
                })
                .ok_or("Issue provider is unavailable")?;
            if source.process.is_none() {
                let active = self.active.clone();
                let detail = self.detail;
                self.activate(provider.into(), ctx);
                self.active = active;
                self.detail = detail;
            }
            let source = self
                .entries
                .iter()
                .find(|entry| entry.manifest.id == provider)
                .unwrap();
            let process = source
                .process
                .as_ref()
                .ok_or("Issue provider could not start")?;
            if matches!(
                task.call.service,
                Service::SyncGithubWorkflow | Service::SyncGitlabWorkflow
            ) {
                process.send(Message::notification(
                    "tick",
                    serde_json::json!({"visible": false}),
                ))?;
                return Ok(None);
            }
            self.agent_broker.session_next = self.agent_broker.session_next.wrapping_add(1);
            let id = (1 << 63) | self.agent_broker.session_next;
            if provider == "local-issues" {
                process.send(Message::request(
                    id,
                    "agents.call",
                    AgentCall {
                        owner: "agents".into(),
                        workspace: self.context.workspace.clone(),
                        service: task.call.service.clone(),
                        environment: self.agent_environment()?,
                    },
                ))?;
            } else {
                process.send(Message::request(
                    id,
                    &format!("{provider}.agents"),
                    &task.call,
                ))?;
            }
            Ok(Some((id, source.incarnation)))
        })();
        match result {
            Ok(Some((id, incarnation))) => {
                self.agent_broker.issue_pending.insert(
                    id,
                    Pending {
                        task,
                        incarnation,
                        started: Instant::now(),
                    },
                );
            }
            Ok(None) => self.respond(task, ServiceReply::success("Workflow sync requested")),
            Err(error) => self.respond(task, ServiceReply::error("github_queue", error)),
        }
    }

    fn issue_queue_event(&mut self, provider: &str, incarnation: u64, message: &Message) -> bool {
        if message.method.as_deref() == Some(&format!("{provider}.queue_changed")) {
            if let Some(params) = &message.params
                && params["generation"].as_u64() == Some(self.context.generation)
                && self.entries.iter().any(|entry| {
                    entry.manifest.id == provider
                        && entry.enabled
                        && entry.incarnation == incarnation
                        && entry.process.is_some()
                })
                && let Some(process) = self
                    .entries
                    .iter()
                    .find(|entry| entry.manifest.id == "agents" && entry.enabled)
                    .and_then(|entry| entry.process.as_ref())
            {
                let _ = process.send(Message::notification("agents.queue_changed", {
                    let mut params = params.clone();
                    params["provider"] = provider.into();
                    params
                }));
            }
            return true;
        }
        let Some(id) = message.id else { return false };
        if !self
            .agent_broker
            .issue_pending
            .get(&id)
            .is_some_and(|pending| pending.incarnation == incarnation)
        {
            return false;
        }
        let pending = self.agent_broker.issue_pending.remove(&id).unwrap();
        let reply = if pending.task.call.generation == self.context.generation {
            message
                .result
                .clone()
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_else(|| {
                    ServiceReply::error("github_queue", "Invalid issue queue response")
                })
        } else {
            ServiceReply::error("context", "Workspace changed")
        };
        self.respond(pending.task, reply);
        true
    }

    pub(super) fn route_agent_session(&mut self, task: Task, ctx: &egui::Context) {
        use focus_addon_sdk::AgentSessionCommand::{CheckRecovery, Release, Reserve};
        if let Service::AgentSession {
            workspace,
            command: Reserve,
            ..
        } = &task.call.service
            && self.context.workspace.as_ref() != Some(workspace)
        {
            self.respond(
                task,
                ServiceReply::error("context", "Open the job workspace to reserve its harness"),
            );
            return;
        }
        let result = (|| {
            let Service::AgentSession {
                assistant,
                workspace,
                job,
                command,
            } = &task.call.service
            else {
                unreachable!()
            };
            if task.addon != "agents"
                || !self.entries.iter().any(|entry| {
                    entry.manifest.id == "agents"
                        && entry.incarnation == task.process_generation
                        && (entry.enabled || !matches!(command, Reserve | CheckRecovery { .. }))
                        && entry.process.is_some()
                })
            {
                return Err("Shared harness sessions are restricted to Agents".to_owned());
            }
            let key = (task.process_generation, workspace.clone(), job.clone());
            let mut reservation = None;
            let (incarnation, process) = if matches!(command, CheckRecovery { .. }) {
                if self
                    .context
                    .workspace
                    .as_deref()
                    .and_then(|path| path.canonicalize().ok())
                    .as_ref()
                    != Some(workspace)
                {
                    return Err(
                        "Open the job's original workspace before automatic recovery".into(),
                    );
                }
                if self.agent_broker.sessions.contains_key(&key) {
                    return Err("Waiting for the previous harness session to close".into());
                }
                let entry = self
                    .entries
                    .iter()
                    .find(|entry| {
                        entry.manifest.id == *assistant
                            && entry.enabled
                            && entry.manifest.background_agents
                            && entry.error.is_none()
                    })
                    .ok_or("Enable the recorded harness in Addons first")?;
                (entry.incarnation, entry.process.as_ref())
            } else if matches!(command, Reserve) {
                if self.agent_broker.sessions.contains_key(&key) {
                    return Err("The job already owns a harness session".into());
                }
                if !self.entries.iter().any(|entry| {
                    entry.manifest.id == *assistant
                        && entry.enabled
                        && entry.manifest.background_agents
                }) || self.installation_pending(assistant)
                {
                    return Err("Enable the selected harness in Addons first".into());
                }
                self.activate(assistant.clone(), ctx);
                let entry = self
                    .entries
                    .iter()
                    .find(|entry| entry.manifest.id == *assistant)
                    .unwrap();
                reservation = Some(
                    serde_json::to_string(&self.context.runtime)
                        .map_err(|error| error.to_string())?,
                );
                (entry.incarnation, entry.process.as_ref())
            } else {
                let (target, incarnation) = self
                    .agent_broker
                    .sessions
                    .get(&key)
                    .ok_or("The job's harness session has closed")?;
                if target != assistant {
                    return Err("The job's selected harness changed".into());
                }
                let process = self
                    .entries
                    .iter()
                    .find(|entry| {
                        entry.manifest.id == *target
                            && entry.enabled
                            && entry.incarnation == *incarnation
                    })
                    .and_then(|entry| entry.process.as_ref())
                    .or_else(|| {
                        self.agent_broker
                            .parked
                            .get(incarnation)
                            .map(|(_, process)| process)
                    });
                (*incarnation, process)
            };
            if matches!(command, Release) {
                self.agent_broker.sessions.remove(&key);
                if let Some(process) = process {
                    process.send(Message::notification("assistant.agent.cancel", job))?;
                }
                return Ok(None);
            }
            let process =
                process.ok_or("The job's harness stopped; reconnect it before retrying")?;
            self.agent_broker.session_next = self.agent_broker.session_next.wrapping_add(1);
            let id = (1 << 63) | self.agent_broker.session_next;
            process.send(Message::request(id, "assistant.agent", (job, command)))?;
            if reservation.is_some() {
                self.agent_broker
                    .sessions
                    .insert(key, (assistant.clone(), incarnation));
            }
            Ok(Some((id, incarnation, reservation)))
        })();
        match result {
            Ok(Some((id, incarnation, reservation))) => {
                self.agent_broker.session_pending.insert(
                    id,
                    SessionCall {
                        pending: Pending {
                            task,
                            incarnation,
                            started: Instant::now(),
                        },
                        reservation,
                    },
                );
            }
            Ok(None) => self.respond(task, ServiceReply::success("Released")),
            Err(error) => self.respond(task, ServiceReply::error("agent", error)),
        }
    }

    fn session_reply(&mut self, incarnation: u64, message: &Message) -> bool {
        let Some(id) = message.id else { return false };
        if !self
            .agent_broker
            .session_pending
            .get(&id)
            .is_some_and(|call| call.pending.incarnation == incarnation)
        {
            return false;
        }
        let call = self.agent_broker.session_pending.remove(&id).unwrap();
        let mut reply = message
            .result
            .clone()
            .and_then(|value| serde_json::from_value::<ServiceReply>(value).ok())
            .unwrap_or_else(|| ServiceReply::error("agent", "Invalid harness response"));
        if let Service::AgentSession { workspace, job, .. } = &call.pending.task.call.service {
            if reply.ok {
                if let Some(runtime) = call.reservation {
                    reply = ServiceReply::success(runtime);
                } else if serde_json::from_str::<focus_addon_sdk::AgentSessionUpdate>(&reply.output)
                    .is_ok_and(|update| update.finished.is_some())
                {
                    self.agent_broker.sessions.remove(&(
                        call.pending.task.process_generation,
                        workspace.clone(),
                        job.clone(),
                    ));
                }
            } else if call.reservation.is_some() {
                self.agent_broker.sessions.remove(&(
                    call.pending.task.process_generation,
                    workspace.clone(),
                    job.clone(),
                ));
            }
        }
        if matches!(
            call.pending.task.call.service,
            Service::AgentSession {
                command: focus_addon_sdk::AgentSessionCommand::CheckRecovery { .. },
                ..
            }
        ) && call.pending.task.call.generation != self.context.generation
        {
            reply = ServiceReply::error("context", "Workspace changed");
        }
        self.respond(call.pending.task, reply);
        true
    }

    fn poll_agent_sessions(&mut self) {
        let owner = self
            .entries
            .iter()
            .find(|entry| entry.manifest.id == "agents" && entry.process.is_some())
            .map(|entry| entry.incarnation);
        self.agent_broker
            .sessions
            .retain(|(source, _, job), (target, incarnation)| {
                if Some(*source) == owner {
                    return true;
                }
                let process = self
                    .entries
                    .iter()
                    .find(|entry| entry.manifest.id == *target && entry.incarnation == *incarnation)
                    .and_then(|entry| entry.process.as_ref())
                    .or_else(|| {
                        self.agent_broker
                            .parked
                            .get(incarnation)
                            .map(|(_, process)| process)
                    });
                if let Some(process) = process {
                    let _ = process.send(Message::notification("assistant.agent.cancel", job));
                }
                false
            });
        let mut messages = Vec::new();
        let mut stopped = Vec::new();
        for (incarnation, (_, process)) in &mut self.agent_broker.parked {
            if process.expired() || process.launch_error.is_some() {
                stopped.push(*incarnation);
                continue;
            }
            for _ in 0..64 {
                match process.receiver.try_recv() {
                    Ok(Ok(message)) => {
                        if message.id == Some(0) && message.method.is_none() {
                            process.ready = message.result.as_ref().is_some_and(|result| {
                                result["protocol"].as_u64()
                                    == Some(focus_addon_sdk::PROTOCOL_VERSION as u64)
                            });
                        } else {
                            messages.push((*incarnation, message));
                        }
                    }
                    Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        stopped.push(*incarnation);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        for (incarnation, message) in messages {
            self.session_reply(incarnation, &message);
        }
        stopped.extend(
            self.agent_broker
                .parked
                .keys()
                .copied()
                .filter(|incarnation| {
                    !self.agent_broker.has_sessions(*incarnation)
                        && !self
                            .agent_broker
                            .session_pending
                            .values()
                            .any(|call| call.pending.incarnation == *incarnation)
                }),
        );
        for incarnation in stopped {
            if let Some((_, process)) = self.agent_broker.parked.remove(&incarnation) {
                process.retire();
            }
        }
        let failed: Vec<_> = self
            .agent_broker
            .session_pending
            .iter()
            .filter(|(_, call)| {
                let pending = &call.pending;
                let process = self
                    .agent_broker
                    .parked
                    .get(&pending.incarnation)
                    .map(|(_, process)| process)
                    .or_else(|| {
                        self.entries
                            .iter()
                            .find(|entry| entry.incarnation == pending.incarnation)
                            .and_then(|entry| entry.process.as_ref())
                    });
                process.is_none_or(|process| {
                    let seconds = if call.reservation.is_some() && !process.ready {
                        310
                    } else {
                        30
                    };
                    pending.started.elapsed() > Duration::from_secs(seconds)
                })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in failed {
            let call = self.agent_broker.session_pending.remove(&id).unwrap();
            let pending = call.pending;
            if call.reservation.is_some()
                && let Service::AgentSession { workspace, job, .. } = &pending.task.call.service
            {
                self.agent_broker.sessions.remove(&(
                    pending.task.process_generation,
                    workspace.clone(),
                    job.clone(),
                ));
            }
            self.respond(
                pending.task,
                ServiceReply::error(
                    "agent",
                    "Harness stopped or did not respond; reconnect or update it in Addons",
                ),
            );
        }
    }

    pub(super) fn max_parallel_agent_tasks(&self) -> Option<std::num::NonZeroUsize> {
        self.entries
            .iter()
            .find(|a| a.manifest.id == "agents")
            .and_then(|a| a.seed["max_parallel_tasks"].as_str())
            .and_then(|value| value.parse().ok())
    }

    pub fn take_open_container_worktree(&mut self) -> Option<(PathBuf, focus_addon_sdk::Runtime)> {
        self.agent_broker.open_container_worktree.take()
    }
    pub fn take_open_workspace(&mut self) -> Option<PathBuf> {
        self.agent_broker.open.take()
    }

    fn task_scope(&self) -> Option<(u64, u64)> {
        self.context.workspace.as_ref()?;
        let addon = self.entries.iter().find(|addon| {
            addon.manifest.id == "agents"
                && addon.enabled
                && addon.error.is_none()
                && addon.process.as_ref().is_some_and(|process| process.ready)
        })?;
        Some((self.context.generation, addon.incarnation))
    }

    pub(crate) fn task_summary(&self) -> Option<AgentTaskSummary> {
        self.context.workspace.as_ref()?;
        let mut summary = if self
            .entries
            .iter()
            .any(|addon| addon.manifest.id == "agents")
        {
            let poll = self.agent_broker.task_poll.as_ref()?;
            if self.task_scope() != Some(poll.scope) {
                return None;
            }
            poll.summary.clone()?
        } else {
            AgentTaskSummary::EMPTY
        };
        summary.max_parallel_tasks = Some(
            self.max_parallel_agent_tasks()
                .unwrap_or(std::num::NonZeroUsize::MIN),
        );
        Some(summary)
    }

    fn poll_workspace_tasks(&mut self) {
        let Some(scope) = self.task_scope() else {
            self.agent_broker.task_poll = None;
            return;
        };
        let now = Instant::now();
        let poll = self.agent_broker.task_poll.as_mut();
        if poll
            .as_ref()
            .is_some_and(|poll| poll.scope == scope && now < poll.next_poll)
        {
            return;
        }
        let summary = poll
            .filter(|poll| poll.scope == scope && poll.request.is_none())
            .and_then(|poll| poll.summary.take());
        self.agent_broker.next += 1;
        let id = self.agent_broker.next;
        let request = self.agent_environment().ok().and_then(|environment| {
            let process = self
                .entries
                .iter()
                .find(|addon| addon.manifest.id == "agents" && addon.incarnation == scope.1)?
                .process
                .as_ref()?;
            process
                .send(Message::request(
                    id,
                    "agents.call",
                    AgentCall {
                        owner: "focus-editor".into(),
                        workspace: self.context.workspace.clone(),
                        service: Service::AgentTaskSummary,
                        environment,
                    },
                ))
                .ok()?;
            Some(id)
        });
        self.agent_broker.task_poll = Some(TaskPoll {
            scope,
            request,
            next_poll: now + TASK_POLL_INTERVAL,
            summary: request.and(summary),
        });
    }

    fn agent_manager_setting(&self, key: &str) -> String {
        self.entries
            .iter()
            .find(|a| a.manifest.id == "agents")
            .and_then(|a| a.seed[key].as_str())
            .unwrap_or_default()
            .into()
    }

    fn agent_environment(&self) -> Result<AgentEnvironment, String> {
        Ok(AgentEnvironment {
            root: crate::app_paths::agents().map_err(|error| error.to_string())?,
            workspace_root: self.context.workspace.as_ref().and_then(|_| {
                self.storage_root
                    .as_ref()
                    .filter(|_| self.empty_storage.is_none())
                    .map(|directory| directory.join("agents"))
            }),
            max_parallel_tasks: self.max_parallel_agent_tasks(),
            selected: self
                .entries
                .iter()
                .find(|a| a.manifest.id == "agents")
                .and_then(|a| a.seed["harness"].as_str())
                .unwrap_or_default()
                .into(),
            issue_manager: self.agent_manager_setting("issue_manager"),
            review_manager: self.agent_manager_setting("review_manager"),
            harnesses: self
                .entries
                .iter()
                .filter(|a| a.manifest.category == "IA Harness")
                .map(|a| AgentHarness {
                    manifest: a.manifest.clone(),
                    executable: a.directory.join(&a.manifest.executable),
                    enabled: a.enabled
                        && a.error.is_none()
                        && !self.installation_pending(&a.manifest.id),
                    state: a.seed.clone(),
                    capabilities: self
                        .assistants
                        .capabilities
                        .get(&a.manifest.id)
                        .filter(|(incarnation, generation, _)| {
                            *incarnation == a.incarnation
                                && *generation == self.context.generation
                                && a.process.is_some()
                        })
                        .map(|(_, _, caps)| caps.clone()),
                })
                .collect(),
            sources: self
                .entries
                .iter()
                .filter(|a| {
                    a.enabled && a.error.is_none() && !self.installation_pending(&a.manifest.id)
                })
                .map(|a| a.manifest.clone())
                .collect(),
        })
    }
    pub(super) fn agent_service(&mut self, task: Task, ctx: &egui::Context) {
        let result = (|| -> Result<(), String> {
            if !self.entries.iter().any(|a| {
                a.manifest.id == task.addon
                    && a.incarnation == task.process_generation
                    && a.process.is_some()
            }) {
                return Err("Source addon is no longer available".into());
            }
            if !self
                .entries
                .iter()
                .any(|a| a.manifest.id == "agents" && a.enabled && a.error.is_none())
                || self.installation_pending("agents")
            {
                return Err("Install and enable Agents in Addons first".into());
            }
            if self
                .entries
                .iter()
                .any(|a| a.manifest.id == "agents" && a.process.is_none())
            {
                let active = self.active.clone();
                let detail = self.detail;
                self.activate("agents".into(), ctx);
                self.active = active;
                self.detail = detail;
            }
            let environment = self.agent_environment()?;
            let target = self
                .entries
                .iter()
                .find(|a| a.manifest.id == "agents")
                .unwrap();
            let process = target
                .process
                .as_ref()
                .ok_or("Agents could not start; restart it in Addons")?;
            self.agent_broker.next += 1;
            let id = self.agent_broker.next;
            process.send(Message::request(
                id,
                "agents.call",
                AgentCall {
                    owner: task.addon.clone(),
                    workspace: self.context.workspace.clone(),
                    service: task.call.service.clone(),
                    environment,
                },
            ))?;
            self.agent_broker.pending.insert(
                id,
                Pending {
                    task: Task {
                        addon: task.addon.clone(),
                        process_generation: task.process_generation,
                        request: task.request,
                        call: task.call.clone(),
                    },
                    incarnation: target.incarnation,
                    started: Instant::now(),
                },
            );
            Ok(())
        })();
        if let Err(error) = result {
            self.respond(task, ServiceReply::error("agent", error));
        }
    }
    pub(super) fn agent_event(
        &mut self,
        addon: &str,
        incarnation: u64,
        message: &Message,
        ctx: &egui::Context,
    ) -> bool {
        if focus_addon_sdk::ISSUE_PROVIDERS.contains(&addon)
            && self.issue_queue_event(addon, incarnation, message)
        {
            return true;
        }
        if self.session_reply(incarnation, message) {
            return true;
        }
        if addon != "agents" {
            return false;
        }
        let Some(id) = message.id else { return false };
        let scope = self.task_scope();
        if let Some(poll) = &mut self.agent_broker.task_poll
            && poll.request == Some(id)
            && incarnation == poll.scope.1
        {
            poll.request = None;
            if scope == Some(poll.scope) {
                poll.summary = message.result.as_ref().and_then(|result| {
                    if result["ok"].as_bool() != Some(true) {
                        return None;
                    }
                    serde_json::from_str(result["output"].as_str()?).ok()
                });
            }
            return true;
        }
        if !self
            .agent_broker
            .pending
            .get(&id)
            .is_some_and(|p| p.incarnation == incarnation)
        {
            return false;
        }
        let pending = self.agent_broker.pending.remove(&id).unwrap();
        if pending.task.call.generation != self.context.generation {
            self.respond(
                pending.task,
                ServiceReply::error("context", "Workspace changed"),
            );
            return true;
        }
        let reply: ServiceReply = message
            .result
            .clone()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_else(|| ServiceReply::error("agent", "Invalid Agents response"));
        if let Service::AgentGit { operation, .. } = &pending.task.call.service
            && reply.ok
        {
            match serde_json::from_str::<AgentGitContext>(&reply.output) {
                Ok(scope) => {
                    if scope.runtime.is_some() && scope.runtime != self.context.runtime {
                        self.respond(
                            pending.task,
                            ServiceReply::error(
                                "context",
                                "Reconnect the original Dev Container before publishing",
                            ),
                        );
                        return true;
                    }
                    let manifest = self
                        .entries
                        .iter()
                        .find(|a| a.manifest.id == pending.task.addon)
                        .map(|a| a.manifest.clone());
                    if let Some(manifest) = manifest {
                        *self.host_tasks.entry("agents".into()).or_default() += 1;
                        *self
                            .host_tasks
                            .entry(pending.task.addon.clone())
                            .or_default() += 1;
                        let tx = self.tx.clone();
                        let ctx = ctx.clone();
                        let operation = operation.clone();
                        let generation = self.generation.clone();
                        std::thread::spawn(move || {
                            let reply = if generation.load(Ordering::SeqCst)
                                != pending.task.call.generation
                            {
                                ServiceReply::error("context", "Workspace changed")
                            } else if let Some(runtime) = scope.runtime {
                                services::git::execute_container_agent(
                                    &manifest,
                                    &scope.workspace,
                                    &runtime.into(),
                                    operation,
                                    &scope.branch,
                                    scope.fingerprint.as_deref(),
                                )
                            } else {
                                services::git::execute_for_branch(
                                    &manifest,
                                    &scope.workspace,
                                    None,
                                    operation,
                                    Some(&scope.branch),
                                    scope.fingerprint.as_deref(),
                                )
                            };
                            let _ = tx.send(Completion {
                                task: pending.task,
                                reply,
                                changed: false,
                            });
                            ctx.request_repaint();
                        });
                        return true;
                    }
                }
                Err(_) => {
                    self.respond(
                        pending.task,
                        ServiceReply::error("agent", "Invalid publication scope"),
                    );
                    return true;
                }
            }
        }
        self.respond(pending.task, reply);
        true
    }
    pub(super) fn poll_agents(&mut self) {
        self.poll_workspace_tasks();
        self.poll_agent_sessions();
        let expired: Vec<_> = self
            .agent_broker
            .issue_pending
            .iter()
            .filter(|(_, pending)| {
                pending.started.elapsed() > Duration::from_secs(120)
                    || pending.task.call.generation != self.context.generation
                    || !self.entries.iter().any(|entry| {
                        pending.task.call.service.issue_provider()
                            == Some(entry.manifest.id.as_str())
                            && entry.enabled
                            && entry.incarnation == pending.incarnation
                            && entry.process.is_some()
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            let pending = self.agent_broker.issue_pending.remove(&id).unwrap();
            self.respond(
                pending.task,
                ServiceReply::error(
                    "github_queue",
                    "Issue provider stopped or timed out while checking the issue queue",
                ),
            );
        }
        let limit = self.max_parallel_agent_tasks().map_or(1, |n| n.get());
        for addon in self
            .entries
            .iter()
            .filter(|a| focus_addon_sdk::ISSUE_PROVIDERS.contains(&a.manifest.id.as_str()))
        {
            let Some(process) = addon.process.as_ref().filter(|p| p.ready) else {
                continue;
            };
            let configuration = (addon.incarnation, self.context.generation, limit);
            if self.agent_broker.issue_parallelism.get(&addon.manifest.id) != Some(&configuration)
                && process
                    .send(Message::notification(
                        "agents.parallelism",
                        serde_json::json!({"generation": self.context.generation, "limit": limit}),
                    ))
                    .is_ok()
            {
                self.agent_broker
                    .issue_parallelism
                    .insert(addon.manifest.id.clone(), configuration);
            }
        }
        for ((incarnation, _), fetch) in &self.agent_broker.fetches {
            if !self.entries.iter().any(|a| {
                a.manifest.id == "agents" && a.incarnation == *incarnation && a.process.is_some()
            }) {
                fetch.cancel.store(true, Ordering::SeqCst);
            }
        }
        let failed: Vec<_> = self
            .agent_broker
            .pending
            .iter()
            .filter(|(_, p)| {
                p.started.elapsed() > Duration::from_secs(30)
                    || !self.entries.iter().any(|a| {
                        a.manifest.id == "agents"
                            && a.enabled
                            && a.incarnation == p.incarnation
                            && a.process.is_some()
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in failed {
            let p = self.agent_broker.pending.remove(&id).unwrap();
            self.respond(
                p.task,
                ServiceReply::error(
                    "agent",
                    "Agents stopped or timed out; inspect retained jobs before retrying",
                ),
            );
        }
        if let Ok(environment) = self.agent_environment() {
            let published = serde_json::to_string(&environment).unwrap_or_default();
            if let Some(entry) = self.entries.iter().find(|entry| {
                entry.manifest.id == "local-issues" && entry.enabled && entry.process.is_some()
            }) {
                let scope = (self.context.generation, entry.incarnation);
                if self
                    .agent_broker
                    .local_environment
                    .as_ref()
                    .is_none_or(|(old_scope, old_env)| *old_scope != scope || old_env != &published)
                    && entry
                        .process
                        .as_ref()
                        .unwrap()
                        .send(Message::notification("agents.environment", &environment))
                        .is_ok()
                {
                    self.agent_broker.local_environment = Some((scope, published.clone()));
                }
            } else {
                self.agent_broker.local_environment = None;
            }
            if published != self.agent_broker.published
                && let Some(process) = self
                    .entries
                    .iter()
                    .find(|a| a.manifest.id == "agents" && a.enabled)
                    .and_then(|a| a.process.as_ref())
                && process
                    .send(Message::notification("agents.environment", &environment))
                    .is_ok()
            {
                self.agent_broker.published = published;
            }
        }
    }
}

#[cfg(test)]
mod tests;

impl Addons {
    pub(super) fn workspace_agent_jobs(&mut self, task: Task, ctx: &egui::Context) {
        use focus_addon_sdk::AgentJobOperation;
        let Service::AgentJobs { operation } = &task.call.service else {
            return;
        };
        let permitted = task.addon == "agents"
            && self.entries.iter().any(|entry| {
                entry.manifest.id == "agents"
                    && entry.incarnation == task.process_generation
                    && entry.process.is_some()
            });
        if !permitted {
            self.respond(
                task,
                ServiceReply::error("scope", "Workspace jobs are restricted to Agents"),
            );
            return;
        }
        if task.call.generation == self.context.generation
            && let Some(workspace) = &self.context.workspace
        {
            self.agent_broker.job_scopes.insert(
                (task.process_generation, self.context.generation),
                (workspace.clone(), self.context.runtime.clone()),
            );
        }
        let scope = match operation {
            AgentJobOperation::Save {
                worker_generation: Some(origin),
                ..
            } => *origin,
            _ => task.call.generation,
        };
        let Some((workspace, runtime)) = self
            .agent_broker
            .job_scopes
            .get(&(task.process_generation, scope))
            .cloned()
        else {
            self.respond(
                task,
                ServiceReply::error("context", "Open the job workspace first"),
            );
            return;
        };
        *self.host_tasks.entry(task.addon.clone()).or_default() += 1;
        let operation = operation.clone();
        let tx = self.tx.clone();
        let generation = self.generation.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let check_scope = || {
                    if !task.background() && generation.load(Ordering::SeqCst) != scope {
                        return Err("Workspace changed".into());
                    }
                    Ok(())
                };
                check_scope()?;
                let store = store::Store::new(&workspace, runtime)?;
                match operation {
                    AgentJobOperation::List => {
                        serde_json::to_string(&store.refresh()?).map_err(|error| error.to_string())
                    }
                    AgentJobOperation::Save {
                        record,
                        worker_generation,
                    } => {
                        if worker_generation.is_some() {
                            store.save_worker(&record)?;
                        } else {
                            store.save_current(&record, check_scope)?;
                        }
                        Ok("Saved".into())
                    }
                }
            })();
            let reply = result
                .map(ServiceReply::success)
                .unwrap_or_else(|error| ServiceReply::error("agent", error));
            let _ = tx.send(Completion {
                task,
                reply,
                changed: false,
            });
            ctx.request_repaint();
        });
    }
}
