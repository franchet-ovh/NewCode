//! Routing only. Agent state, orchestration, and publication leases belong to the addon.
mod removal;
use super::*;
use focus_addon_sdk::{
    AgentCall, AgentEnvironment, AgentGitContext, AgentHarness, AgentTaskSummary,
};
pub(super) use removal::{delete_issue, remove_published};
use std::time::Instant;

const TASK_POLL_INTERVAL: Duration = Duration::from_secs(5);
static EMPTY_TASKS: AgentTaskSummary = AgentTaskSummary::EMPTY;

#[derive(Default)]
pub(super) struct Broker {
    next: u64,
    pending: BTreeMap<u64, Pending>,
    pub(super) published: String,
    github_parallelism: Option<(u64, u64, usize)>,
    pub open: Option<PathBuf>,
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
    pub job_id: Option<String>,
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
}
struct Pending {
    task: Task,
    incarnation: u64,
    started: Instant,
}
impl Addons {
    pub(super) fn max_parallel_agent_tasks(&self) -> Option<std::num::NonZeroUsize> {
        self.entries
            .iter()
            .find(|a| a.manifest.id == "agents")
            .and_then(|a| a.seed["max_parallel_tasks"].as_str())
            .and_then(|value| value.parse().ok())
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

    pub(crate) fn task_summary(&self) -> Option<&AgentTaskSummary> {
        self.context.workspace.as_ref()?;
        if !self
            .entries
            .iter()
            .any(|addon| addon.manifest.id == "agents")
        {
            return Some(&EMPTY_TASKS);
        }
        let poll = self.agent_broker.task_poll.as_ref()?;
        if self.task_scope() == Some(poll.scope) {
            poll.summary.as_ref()
        } else {
            None
        }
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

    fn agent_environment(&self) -> Result<AgentEnvironment, String> {
        Ok(AgentEnvironment {
            root: crate::app_paths::agents().map_err(|e| e.to_string())?,
            max_parallel_tasks: self.max_parallel_agent_tasks(),
            selected: self
                .entries
                .iter()
                .find(|a| a.manifest.id == "agents")
                .and_then(|a| a.seed["harness"].as_str())
                .unwrap_or_default()
                .into(),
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
                .filter(|a| a.enabled)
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
        if let Service::AgentGit { operation, .. } = &pending.task.call.service {
            if reply.ok {
                match serde_json::from_str::<AgentGitContext>(&reply.output) {
                    Ok(scope) => {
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
        }
        self.respond(pending.task, reply);
        true
    }
    pub(super) fn poll_agents(&mut self) {
        self.poll_workspace_tasks();
        let limit = self.max_parallel_agent_tasks().map_or(1, |n| n.get());
        if let Some(addon) = self.entries.iter().find(|a| a.manifest.id == "github")
            && let Some(process) = &addon.process
            && process.ready
        {
            let configuration = (addon.incarnation, self.context.generation, limit);
            if self.agent_broker.github_parallelism != Some(configuration)
                && process
                    .send(Message::notification(
                        "agents.parallelism",
                        serde_json::json!({"generation": self.context.generation, "limit": limit}),
                    ))
                    .is_ok()
            {
                self.agent_broker.github_parallelism = Some(configuration);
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
            if published != self.agent_broker.published {
                if let Some(process) = self
                    .entries
                    .iter()
                    .find(|a| a.manifest.id == "agents" && a.enabled)
                    .and_then(|a| a.process.as_ref())
                {
                    if process
                        .send(Message::notification("agents.environment", &environment))
                        .is_ok()
                    {
                        self.agent_broker.published = published;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn addon(id: &str, category: &str, enabled: bool) -> Addon {
        Addon {
            manifest: Manifest {
                id: id.into(),
                name: id.into(),
                category: category.into(),
                background_agents: true,
                agent_session_deletion: false,
                executable: "worker".into(),
                ..Default::default()
            },
            directory: "/installed".into(),
            storage: "/storage".into(),
            enabled,
            process: None,
            error: None,
            view: Default::default(),
            values: Default::default(),
            icon: None,
            working: false,
            incarnation: 2,
            surface: Default::default(),
            seed: Default::default(),
            status: String::new(),
        }
    }
    #[test]
    fn only_explicit_background_preparation_survives_workspace_generations() {
        let mut task = Task {
            addon: "agents".into(),
            process_generation: 1,
            request: 1,
            call: ServiceCall {
                generation: 1,
                service: Service::AgentFetch {
                    owner: "github".into(),
                    workspace: "/original/workspace".into(),
                    remote: "origin".into(),
                    branch: "job".into(),
                    job_id: None,
                },
            },
        };
        assert!(task.background());
        task.addon = "github".into();
        assert!(!task.background());
        task.addon = "agents".into();
        task.call.service = Service::OpenWorkspace {
            path: "/new".into(),
        };
        assert!(!task.background());
    }
    #[test]
    fn discovery_uses_category_and_preserves_disabled_harnesses_and_selection() {
        let mut host = Addons::default();
        let mut agents = addon("agents", "IA Tools", true);
        agents.seed = serde_json::json!({"harness":"custom-harness"});
        host.entries = vec![
            agents,
            addon("custom-harness", "IA Harness", false),
            addon("other", "Other", true),
        ];
        let env = host.agent_environment().unwrap();
        assert_eq!(env.selected, "custom-harness");
        assert_eq!(env.harnesses.len(), 1);
        assert!(!env.harnesses[0].enabled);
        assert_eq!(
            env.harnesses[0].executable,
            PathBuf::from("/installed/worker")
        );
        assert!(!env.sources.iter().any(|m| m.id == "custom-harness"));
    }
    #[test]
    fn replies_from_old_processes_are_ignored_and_stale_workspaces_cannot_publish() {
        let mut host = Addons::default();
        host.context.generation = 8;
        let task = Task {
            addon: "github".into(),
            process_generation: 1,
            request: 42,
            call: ServiceCall {
                generation: 7,
                service: Service::AgentGit {
                    id: "job".into(),
                    operation: focus_addon_sdk::GitOperation::Commit {
                        message: "publish".into(),
                    },
                },
            },
        };
        host.agent_broker.pending.insert(
            1,
            Pending {
                task,
                incarnation: 2,
                started: Instant::now(),
            },
        );
        let reply = Message::response(1, ServiceReply::success("invalid publication scope"));
        let ctx = egui::Context::default();
        assert!(!host.agent_event("agents", 1, &reply, &ctx));
        assert_eq!(host.agent_broker.pending.len(), 1);
        assert!(host.agent_event("agents", 2, &reply, &ctx));
        assert!(host.agent_broker.pending.is_empty());
        assert!(host.host_tasks.is_empty());
    }
}
