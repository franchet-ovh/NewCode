use crate::{jobs, queue::receive};
use focus_addon_sdk::{
    AgentFailure, AgentRecord, AgentRecoveryStatus, AgentRequest, AgentSessionCommand,
    AgentSessionUpdate, Context, Service, ServiceReply,
};
use focus_addon_support::{agent, host::Host, runtime::Runtime};
use std::{
    collections::BTreeMap,
    sync::mpsc::Receiver,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
pub(crate) struct Recovery {
    checks: BTreeMap<String, Check>,
}

struct Check {
    record: AgentRecord,
    check: u64,
    deadline: Instant,
    next_admission: Option<Instant>,
    failure: AgentFailure,
    phase: Phase,
}

enum Phase {
    Pending,
    Github(Receiver<ServiceReply>),
    Harness(Receiver<ServiceReply>),
    Waiting(Instant),
    Deferred(String),
    Ready,
}

impl Recovery {
    pub fn refresh(&mut self, jobs: &jobs::Manager, context: &Context) {
        self.checks.clear();
        let Some(workspace) = context
            .workspace
            .as_deref()
            .and_then(|path| path.canonicalize().ok())
        else {
            return;
        };
        for record in jobs.records.values().filter(|record| {
            focus_addon_sdk::ISSUE_PROVIDERS.contains(&record.owner.as_str())
                && jobs
                    .environment
                    .sources
                    .iter()
                    .any(|source| source.id == record.owner)
                && record.workspace == workspace
                && !jobs.owns(&record.id)
                && !jobs.is_removing(&record.id)
        }) {
            let Some(failure) = jobs::record_failure(record) else {
                continue;
            };
            self.checks.insert(
                record.id.clone(),
                Check {
                    record: record.clone(),
                    check: timestamp(),
                    deadline: Instant::now() + Duration::from_secs(150),
                    next_admission: None,
                    failure,
                    phase: Phase::Pending,
                },
            );
        }
    }

    pub fn poll(&mut self, jobs: &jobs::Manager, context: &Context, host: &Host) {
        self.checks.retain(|id, check| {
            jobs.records
                .get(id)
                .is_some_and(|record| same_attempt(&check.record, record) && !jobs.is_removing(id))
        });
        // GitHub services are serialized by its addon. Keep a small number
        // outstanding so a backlog of failed jobs cannot flood the connection.
        let mut available = 4usize.saturating_sub(
            self.checks
                .values()
                .filter(|check| matches!(check.phase, Phase::Github(_)))
                .count(),
        );
        for check in self.checks.values_mut() {
            let phase = match &check.phase {
                Phase::Pending if available > 0 => {
                    available -= 1;
                    Phase::Github(
                        host.request(
                            Service::PrepareGithubIssue {
                                request: check.record.request.clone(),
                                recovery: Some(check.failure),
                            }
                            .with_issue_provider(&check.record.owner),
                        ),
                    )
                }
                Phase::Github(reply) => match receive(reply, |text| {
                    serde_json::from_str::<Option<AgentRequest>>(text)
                }) {
                    Some(Ok(Some(_))) if check.workflow_only() => Phase::Ready,
                    Some(Ok(Some(_))) => {
                        check.deadline = Instant::now() + Duration::from_secs(150);
                        check.harness(jobs, context, host)
                    }
                    Some(Ok(None)) => {
                        Phase::Deferred("Issue is no longer eligible for automatic recovery".into())
                    }
                    Some(Err(error)) => Phase::Deferred(agent::scrub(&error, None)),
                    None => continue,
                },
                Phase::Harness(reply) => match receive(reply, |text| {
                    serde_json::from_str::<AgentSessionUpdate>(text)
                }) {
                    Some(Ok(update)) => match update.recovery {
                        Some(AgentRecoveryStatus::Ready) => Phase::Ready,
                        Some(AgentRecoveryStatus::Checking) => {
                            Phase::Waiting(Instant::now() + Duration::from_secs(1))
                        }
                        Some(AgentRecoveryStatus::SessionBusy) => Phase::Deferred(
                            "The recorded harness is still using this session".into(),
                        ),
                        Some(AgentRecoveryStatus::SessionUnknown) => Phase::Deferred(
                            "The harness could not verify the retained session is idle".into(),
                        ),
                        Some(AgentRecoveryStatus::QuotaDepleted) => {
                            Phase::Deferred("Harness quota is still depleted".into())
                        }
                        Some(AgentRecoveryStatus::QuotaUnknown) | None => {
                            Phase::Deferred("The harness could not confirm available quota".into())
                        }
                    },
                    Some(Err(error)) => Phase::Deferred(agent::scrub(&error, None)),
                    None => continue,
                },
                Phase::Waiting(due) if Instant::now() >= *due => {
                    if Instant::now() >= check.deadline {
                        Phase::Deferred("Harness status check timed out".into())
                    } else {
                        check.harness(jobs, context, host)
                    }
                }
                _ => continue,
            };
            check.phase = phase;
        }
    }

    pub fn ready(&self, worker_available: bool) -> Option<(AgentRecord, AgentFailure)> {
        self.checks
            .values()
            .find(|check| {
                matches!(check.phase, Phase::Ready)
                    && (worker_available || check.workflow_only())
                    && check.next_admission.is_none_or(|due| Instant::now() >= due)
            })
            .map(|check| (check.record.clone(), check.failure))
    }

    pub fn attempted(&mut self, id: &str, error: Option<String>) {
        if let Some(error) = error {
            if let Some(check) = self.checks.get_mut(id) {
                check.phase = Phase::Deferred(agent::scrub(&error, None));
            }
        } else {
            self.checks.remove(id);
        }
    }

    pub fn defer_admission(&mut self, id: &str) {
        if let Some(check) = self.checks.get_mut(id) {
            check.next_admission = Some(Instant::now() + Duration::from_secs(1));
        }
    }

    pub fn status(&self, id: &str) -> Option<&str> {
        self.checks.get(id).map(|check| match &check.phase {
            Phase::Pending => "Waiting to check GitHub issue state",
            Phase::Github(_) => "Checking GitHub issue state",
            Phase::Harness(_) | Phase::Waiting(_) => "Checking the recorded harness",
            Phase::Deferred(reason) => reason,
            Phase::Ready => "Ready to resume",
        })
    }

    pub fn clear(&mut self) {
        self.checks.clear();
    }
}

pub(crate) fn same_attempt(expected: &AgentRecord, actual: &AgentRecord) -> bool {
    expected.status == actual.status
        && expected.message == actual.message
        && attempt(expected) == attempt(actual)
}

pub(crate) fn attempt(record: &AgentRecord) -> u64 {
    record.request.metadata["workflow_attempt"]
        .as_u64()
        .unwrap_or(0)
}

impl Check {
    fn workflow_only(&self) -> bool {
        matches!(
            self.failure,
            AgentFailure::GithubMerge | AgentFailure::GithubPublication
        )
    }

    fn harness(&self, jobs: &jobs::Manager, context: &Context, host: &Host) -> Phase {
        // Use the time at which this refresh began, including while polling a pending check.
        let result = (|| {
            let root = jobs
                .root
                .as_deref()
                .ok_or("Agents storage is unavailable")?;
            let runtime_file = root
                .join("jobs")
                .join(&self.record.id)
                .join("session-runtime.json");
            let runtime = match std::fs::read(runtime_file) {
                Ok(data) => serde_json::from_slice::<Option<Runtime>>(&data)
                    .map_err(|error| error.to_string())?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.to_string()),
            };
            let current = context.runtime.clone().map(Runtime::from);
            if self.record.session_id.is_some() && current != runtime {
                return Err("Reconnect the original workspace or Dev Container".into());
            }
            let cwd = if let Some(saved) = &self.record.worktree_runtime {
                if context.runtime.as_ref() != Some(saved) {
                    return Err("Reconnect the original Dev Container".into());
                }
                if self.record.worktree.as_os_str().is_empty() {
                    saved.workspace_folder.clone()
                } else {
                    self.record.worktree.clone()
                }
            } else {
                let cwd = if self.record.worktree.is_dir() {
                    &self.record.worktree
                } else {
                    &self.record.workspace
                };
                current.as_ref().map_or_else(
                    || Ok(cwd.to_path_buf()),
                    |runtime| runtime.container_path(cwd),
                )?
            };
            Ok(Service::AgentSession {
                assistant: self.record.request.assistant.clone(),
                workspace: self.record.workspace.clone(),
                job: agent::job_id(&self.record.owner, &self.record.request.key),
                command: AgentSessionCommand::CheckRecovery {
                    check: self.check,
                    session: self.record.session_id.clone(),
                    cwd,
                    quota: self.failure == AgentFailure::Quota,
                },
            })
        })();
        match result {
            Ok(service) => Phase::Harness(host.request(service)),
            Err(error) => Phase::Deferred(agent::scrub(&error, None)),
        }
    }
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .try_into()
        .unwrap_or(u64::MAX)
}
