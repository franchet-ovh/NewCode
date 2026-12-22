//! Addon-owned background jobs. Providers implement the worker protocol in their addon.
use focus_addon_sdk::{
    AgentCheckpoint, AgentFailure, AgentRecord, AgentRequest, AgentSessionCommand,
    AgentSessionUpdate, AgentWorkerEvent, AgentWorkerInput, GitOperation, Manifest, Service,
    ServiceReply,
};
use focus_addon_support::agent::{self as services, Lease, Worker};
use focus_addon_support::{host::Host, runtime::Runtime};
#[cfg(test)]
use services::worktree_fingerprint;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn active(status: &str) -> bool {
    matches!(status, "preparing" | "running")
}

pub(crate) fn admission_busy(error: &str) -> bool {
    error.starts_with("Maximum parallel tasks reached") || error.starts_with("This addon is in use")
}

fn operational_failure(message: &str) -> Option<AgentFailure> {
    let message = message.to_ascii_lowercase();
    if [
        "usage limit reached",
        "usage limit exceeded",
        "hit your usage limit",
        "insufficient_quota",
        "quota exceeded",
        "quota depleted",
        "exceeded your current quota",
        "usage_limit_exceeded",
        "usage_limit_reached",
        "rate_limit_exceeded",
        "http 429",
        "rate limit reached",
    ]
    .iter()
    .any(|text| message.contains(text))
    {
        Some(AgentFailure::Quota)
    } else if [
        "harness stopped",
        "harness session has closed",
        "harness could not connect",
        "opencode could not connect",
        "codex app server stopped",
        "could not start codex app-server",
        "codex is offline",
        "selected harness in addons",
        "requires the original",
        "reconnect the original",
    ]
    .iter()
    .any(|text| message.contains(text))
    {
        Some(AgentFailure::HarnessUnavailable)
    } else if communication_failure(&message) {
        Some(AgentFailure::Communication)
    } else {
        None
    }
}

fn communication_failure(message: &str) -> bool {
    [
        "timed out",
        "connection reset",
        "connection refused",
        "connection closed",
        "broken pipe",
        "could not resolve host",
        "failed to connect",
        "https request failed",
        "cannot read https response",
        "unexpected eof",
        "socket hang up",
        "server disconnected",
        "network is unreachable",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "http 429",
        "rate limit exceeded",
        "rate limit reached",
        "rate limit ·",
    ]
    .iter()
    .any(|text| message.contains(text))
}

pub(crate) fn record_failure(record: &AgentRecord) -> Option<AgentFailure> {
    if record.status != "blocked" {
        return None;
    }
    record.failure.or_else(|| {
        if record
            .result
            .as_ref()
            .is_some_and(|result| result.status == "ready")
        {
            let retryable = communication_failure(&record.message.to_ascii_lowercase());
            if retryable && record.message.starts_with("Publication stopped:") {
                Some(AgentFailure::GithubPublication)
            } else if retryable && record.message.starts_with("Merge monitoring stopped:") {
                Some(AgentFailure::GithubMerge)
            } else {
                None
            }
        } else if record.result.is_none() {
            operational_failure(&record.message)
        } else {
            None
        }
    })
}

fn reserve_worker(root: &Path, limit: usize) -> Result<(Lease, Lease), String> {
    let _admission = Lease::acquire(root, "issue-admission", false)?;
    // Older Agents instances hold this lease exclusively.
    let queue = Lease::acquire(root, "issue-queue", true)?;
    let mut available = None;
    let mut occupied = 0;
    let mut index = 0;
    loop {
        let slot = format!("issue-worker-{index}");
        let exists = root
            .join(".locks")
            .join(format!("{slot}.lock"))
            .try_exists()
            .map_err(|error| error.to_string())?;
        if !exists {
            return Ok((
                queue,
                match available {
                    Some(lease) => lease,
                    None => Lease::acquire(root, &slot, false)?,
                },
            ));
        }
        match Lease::try_acquire(root, &slot, false)? {
            Some(lease) => {
                available.get_or_insert(lease);
            }
            None => {
                occupied += 1;
                if occupied >= limit {
                    return Err("Maximum parallel tasks reached; waiting for a worker slot".into());
                }
            }
        }
        index += 1;
    }
}

fn issue_session_name(record: &AgentRecord) -> Option<String> {
    let number = crate::job_issue_number(record)?;
    let metadata = &record.request.metadata;
    let state = metadata["state"].as_str()?.trim();
    if state.is_empty() {
        return None;
    }
    let title = metadata["title"].as_str().unwrap_or_default().trim();
    let mut chars = title.chars();
    let mut excerpt: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() {
        excerpt.pop();
        excerpt.push('…');
    }
    let prefix = format!("#{number} [{state}]");
    Some(if excerpt.is_empty() {
        prefix
    } else {
        format!("{prefix} {excerpt}")
    })
}

pub(crate) fn issue_group(record: &AgentRecord) -> String {
    services::job_id(
        &record.owner,
        services::issue_key(&record.owner, &record.request.key),
    )
}

pub fn ensure_issue_available(root: &Path, owner: &str, key: &str) -> Result<(), String> {
    if services::issue_deletion(root, owner, key)
        .try_exists()
        .map_err(|error| error.to_string())?
    {
        return Err("Finish deleting this issue in Agents first".into());
    }
    Ok(())
}
#[cfg(test)]
pub fn save(root: &Path, record: &AgentRecord) -> Result<(), String> {
    let directory = root.join("jobs").join(&record.id);
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let mut temporary = tempfile::NamedTempFile::new_in(&directory).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut temporary, record).map_err(|e| e.to_string())?;
    temporary.flush().map_err(|e| e.to_string())?;
    temporary
        .persist(directory.join("job.json"))
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Clone)]
struct JobStore {
    host: Option<Host>,
    worker_generation: Option<u64>,
}

impl JobStore {
    fn list(&self, _root: &Path) -> Result<Vec<AgentRecord>, String> {
        if let Some(host) = &self.host {
            let reply = host.call(Service::AgentJobs {
                operation: focus_addon_sdk::AgentJobOperation::List,
            })?;
            return serde_json::from_str(&reply.result()?).map_err(|error| error.to_string());
        }
        #[cfg(test)]
        return Ok(fs::read_dir(_root.join("jobs"))
            .map_err(|error| error.to_string())?
            .flatten()
            .filter_map(|entry| {
                let bytes = fs::read(entry.path().join("job.json")).ok()?;
                let record: AgentRecord = serde_json::from_slice(&bytes).ok()?;
                (entry.file_name().to_str() == Some(&record.id)).then_some(record)
            })
            .collect());
        #[cfg(not(test))]
        Err("Workspace job storage requires an updated editor host".into())
    }

    fn save(&self, _root: &Path, record: &AgentRecord) -> Result<(), String> {
        if let Some(host) = &self.host {
            host.call(Service::AgentJobs {
                operation: focus_addon_sdk::AgentJobOperation::Save {
                    record: Box::new(record.clone()),
                    worker_generation: self.worker_generation,
                },
            })?
            .result()?;
            return Ok(());
        }
        #[cfg(test)]
        return save(_root, record);
        #[cfg(not(test))]
        Err("Workspace job storage requires an updated editor host".into())
    }
}

struct Running {
    cancel: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
#[derive(Default)]
pub(crate) struct Manager {
    pub root: Option<PathBuf>,
    pub host: Option<Host>,
    pub runtime: Option<focus_addon_sdk::Runtime>,
    pub environment: focus_addon_sdk::AgentEnvironment,
    pub records: BTreeMap<String, AgentRecord>,
    running: BTreeMap<String, Running>,
    events: Option<mpsc::Receiver<AgentRecord>>,
    sender: Option<mpsc::Sender<AgentRecord>>,
    publishing: BTreeMap<String, Lease>,
    refreshed: Option<Instant>,
    pub error: Option<String>,
    removing: BTreeMap<String, mpsc::Receiver<ServiceReply>>,
    startup_issues: BTreeMap<String, String>,
    pruning: Option<(String, mpsc::Receiver<ServiceReply>)>,
}
impl Manager {
    fn store(&self) -> JobStore {
        JobStore {
            host: self.host.clone(),
            worker_generation: None,
        }
    }

    pub fn read(&self, id: &str) -> Result<Option<AgentRecord>, String> {
        Ok(self
            .store()
            .list(&self.load()?)?
            .into_iter()
            .find(|record| record.id == id))
    }

    pub fn save(&self, record: &AgentRecord) -> Result<(), String> {
        self.store().save(&self.load()?, record)
    }

    pub fn has_workers(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn drain_workers(&mut self) {
        self.running.retain(|_, running| {
            if running
                .thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
            {
                if let Some(thread) = running.thread.take() {
                    let _ = thread.join();
                }
                false
            } else {
                true
            }
        });
    }

    pub fn invalidate(&mut self) {
        self.refreshed = None;
    }

    pub fn has_worker_capacity(&self) -> bool {
        self.records
            .values()
            .filter(|record| active(&record.status))
            .count()
            < self
                .environment
                .max_parallel_tasks
                .map_or(1, |limit| limit.get())
    }

    pub fn owns(&self, id: &str) -> bool {
        self.running.contains_key(id)
    }
    pub fn load(&self) -> Result<PathBuf, String> {
        if let Some(root) = &self.root {
            return Ok(root.clone());
        }
        Err("Agents storage is not configured by the host".into())
    }
    pub fn load_from(&mut self, root: PathBuf) -> Result<PathBuf, String> {
        fs::create_dir_all(root.join("jobs")).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let store = self.store();
        for mut record in store.list(&root)? {
            if store.host.is_none()
                && active(&record.status)
                && ensure_issue_available(&root, &record.owner, &record.request.key).is_ok()
                && let Some(_lease) = Lease::try_acquire(&root, &record.id, false)?
            {
                let Some(fresh) = store
                    .list(&root)?
                    .into_iter()
                    .find(|fresh| fresh.id == record.id)
                else {
                    continue;
                };
                record = fresh;
                if active(&record.status) {
                    record.status = "interrupted".into();
                    record.message =
                        "The previous editor stopped. Worktree retained; retry explicitly.".into();
                    store.save(&root, &record)?;
                }
            }
            self.records.insert(record.id.clone(), record);
        }
        #[cfg(test)]
        self.load_deletions(&root);
        self.startup_issues = self
            .records
            .values()
            .filter(|record| matches!(record.owner.as_str(), "github" | "gitlab"))
            .map(|record| (issue_group(record), record.id.clone()))
            .collect();
        let (sender, events) = mpsc::channel();
        self.sender = Some(sender);
        self.events = Some(events);
        self.root = Some(root.clone());
        Ok(root)
    }
    #[cfg(test)]
    fn load_deletions(&mut self, root: &Path) {
        let Ok(entries) = fs::read_dir(root.join("deletions")) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let Ok(bytes) = fs::read(entry.path()) else {
                continue;
            };
            let Ok(records) = serde_json::from_slice::<Vec<AgentRecord>>(&bytes) else {
                continue;
            };
            for mut record in records {
                if entry.file_name().to_str() == Some(&issue_group(&record))
                    && record.id == services::job_id(&record.owner, &record.request.key)
                {
                    record.status = "deleting".into();
                    record.message = "Issue deletion pending".into();
                    self.records.insert(record.id.clone(), record);
                }
            }
        }
    }
    pub fn poll(&mut self) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.removing
            .retain(|group, receiver| match receiver.try_recv() {
                Ok(reply) if reply.ok => {
                    self.records
                        .retain(|_, record| issue_group(record) != *group);
                    self.error = None;
                    false
                }
                Ok(reply) => {
                    self.error = Some(services::scrub(&reply.output, None));
                    self.refreshed = None;
                    false
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("Job removal stopped unexpectedly; retry removal".into());
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
            });
        if self
            .refreshed
            .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
        {
            match self.store().list(&root) {
                Ok(fresh) => {
                    let mut records: BTreeMap<_, _> = fresh
                        .into_iter()
                        .map(|record| (record.id.clone(), record))
                        .collect();
                    for (id, record) in &self.records {
                        if self.publishing.contains_key(id)
                            || self.removing.contains_key(&issue_group(record))
                        {
                            records.insert(id.clone(), record.clone());
                        }
                    }
                    self.records = records;
                    #[cfg(test)]
                    self.load_deletions(&root);
                }
                Err(error) => self.error = Some(error),
            }
            self.refreshed = Some(Instant::now());
        }
        if let Some(events) = &self.events {
            for mut record in events.try_iter() {
                if record.container_worktree {
                    record.worktree_runtime = self.runtime.clone();
                }
                if self.records.contains_key(&record.id)
                    && ensure_issue_available(&root, &record.owner, &record.request.key).is_ok()
                {
                    self.records.insert(record.id.clone(), record);
                }
            }
        }
        self.drain_workers();
        self.poll_startup_prune();
    }
    fn poll_startup_prune(&mut self) {
        if let Some((key, receiver)) = &self.pruning {
            let failure = match receiver.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(reply) if reply.ok => {
                    if reply.output == "Issue deleted" {
                        self.refreshed = None;
                    }
                    None
                }
                Ok(reply) if reply.code == "invalid_request" => {
                    // This editor predates the guarded startup service.
                    self.startup_issues.clear();
                    None
                }
                Ok(reply) => {
                    self.refreshed = None;
                    Some(services::scrub(&reply.output, None))
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some("Host service closed unexpectedly".into())
                }
            };
            if let Some(reason) = failure {
                let error = format!("Could not clean up {key} at startup. {reason}");
                eprintln!("WARN {error}");
                self.error = Some(error);
            }
            self.pruning = None;
        }
        if self.startup_issues.is_empty() {
            return;
        }
        let Some(host) = &self.host else {
            return;
        };
        while let Some((group, id)) = self.startup_issues.pop_first() {
            if let Some(record) = self.records.get(&id)
                && self
                    .environment
                    .sources
                    .iter()
                    .any(|source| source.id == record.owner)
                && self.can_delete(record)
            {
                let key = services::issue_key(&record.owner, &record.request.key).to_owned();
                self.pruning = Some((
                    key,
                    host.request(Service::PruneClosedAgentIssue { id, group }),
                ));
                break;
            }
        }
    }
    pub fn start(
        &mut self,
        owner: String,
        workspace: PathBuf,
        manifest: Manifest,
        executable: PathBuf,
        mut request: AgentRequest,
        ctx: egui::Context,
    ) -> Result<AgentRecord, String> {
        let root = self.load()?;
        let mut workspace = workspace;
        let reply_id =
            if focus_addon_sdk::ISSUE_PROVIDERS.contains(&owner.as_str()) && request.retry {
                request.metadata["resume_reply_id"].as_u64()
            } else {
                None
            };
        let id = services::job_id(&owner, &request.key);
        ensure_issue_available(&root, &owner, &request.key)?;
        if let Some(record) = self.read(&id)? {
            self.records.insert(id.clone(), record);
        } else {
            self.records.remove(&id);
        }
        if let Some(record) = self.records.get(&id)
            && (!request.retry
                || active(&record.status)
                || record.status == "deleting"
                || (matches!(record.status.as_str(), "planned" | "merged")
                    || (record.status == "published"
                        && request.metadata["repair"].as_bool() != Some(true))))
        {
            return Ok(record.clone());
        }
        let lease = Lease::acquire(&root, &id, false)?;
        ensure_issue_available(&root, &owner, &request.key)?;
        match self.read(&id)? {
            Some(fresh) => {
                if matches!(fresh.status.as_str(), "planned" | "merged")
                    || (fresh.status == "published"
                        && request.metadata["repair"].as_bool() != Some(true))
                    || active(&fresh.status)
                    || fresh.status == "deleting"
                    || !request.retry
                {
                    self.records.insert(id.clone(), fresh.clone());
                    return Ok(fresh);
                }
                if fresh.request.assistant != request.assistant
                    || fresh.request.remote != request.remote
                    || fresh.request.branch != request.branch
                    || fresh.request.metadata["review_manager"]
                        != request.metadata["review_manager"]
                {
                    return Err("Retry cannot change the job's assistant, remote or branch".into());
                }
                if request.metadata["rebase_repair_pending"] == true {
                    if fresh.request.metadata["rebase_repair_pending"] != true
                        || fresh.request.metadata["workflow_attempt"]
                            != request.metadata["workflow_attempt"]
                        || fresh.request.metadata["rebase_conflict"]
                            != request.metadata["rebase_conflict"]
                    {
                        return Ok(fresh);
                    }
                } else if fresh.request.metadata["rebase_repair_pending"] == true {
                    return Ok(fresh);
                }
                if let Some(attempt) = request.metadata["auto_resume_attempt"].as_u64() {
                    let current_attempt = fresh.request.metadata["workflow_attempt"]
                        .as_u64()
                        .unwrap_or(0);
                    if current_attempt != attempt || record_failure(&fresh).is_none() {
                        return Ok(fresh);
                    }
                }
                if let Some(reply_id) = reply_id {
                    let reply = &fresh.request.metadata["workflow_reply"];
                    if fresh.status != "needs_input" || reply["id"].as_u64() != Some(reply_id) {
                        // A newer attempt has already consumed or superseded this reply.
                        self.records.insert(id.clone(), fresh.clone());
                        return Ok(fresh);
                    }
                    let body = reply["body"].as_str().ok_or("Missing GitHub reply text")?;
                    request = fresh.request.clone();
                    request.retry = true;
                    request.session.prompt.push_str(&format!(
                        "\n\nReply to the agent's question (GitHub issue comment {reply_id}):\n{body}"
                    ));
                }
                workspace = fresh.workspace.clone();
                self.records.insert(id.clone(), fresh);
            }
            None => {
                self.records.remove(&id);
                if request.retry {
                    return Err("The job no longer exists".into());
                }
                if fs::symlink_metadata(root.join("worktrees").join(&id)).is_ok() {
                    return Err("An untracked worktree already exists for this issue; inspect it before starting again".into());
                }
            }
        }
        let limit = self.environment.max_parallel_tasks.map_or(1, |n| n.get());
        let worker_slot = reserve_worker(
            if self.environment.root.as_os_str().is_empty() {
                &root
            } else {
                &self.environment.root
            },
            limit,
        )?;
        let workspace = workspace.canonicalize().map_err(|e| e.to_string())?;
        let previous_session = self.records.get(&id).and_then(|r| r.session_id.clone());
        let session_history = self
            .records
            .get(&id)
            .map(|r| r.session_history.clone())
            .unwrap_or_default();
        let previous_worktree = self
            .records
            .get(&id)
            .map(|record| record.worktree.clone())
            .filter(|path| !path.as_os_str().is_empty());
        let previous_pr = self
            .records
            .get(&id)
            .and_then(|r| r.pr_url.clone())
            .or_else(|| request.metadata["pr_url"].as_str().map(str::to_owned));
        if focus_addon_sdk::ISSUE_PROVIDERS.contains(&owner.as_str()) {
            let attempt = self
                .records
                .get(&id)
                .and_then(|job| job.request.metadata["workflow_attempt"].as_u64())
                .unwrap_or(0);
            let metadata = request
                .metadata
                .as_object_mut()
                .ok_or("Invalid GitHub job metadata")?;
            // The marker must also change if the user deletes and later re-queues this issue.
            let started = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let next_attempt = u64::try_from(started.as_nanos())
                .map_err(|error| error.to_string())?
                .max(attempt.saturating_add(1));
            metadata.insert("workflow_attempt".into(), serde_json::json!(next_attempt));
            for key in ["workflow_question_id", "workflow_reply", "resume_reply_id"] {
                metadata.remove(key);
            }
            if !metadata.contains_key("auto_resume_attempt") {
                metadata.insert("workflow_resumed_from".into(), serde_json::json!(reply_id));
            }
        }
        let planning = request.session.selection.mode == "plan";
        if owner == "github"
            && !planning
            && !request.retry
            && request.metadata["repair"] != true
            && request.metadata["open_draft"] == true
        {
            request.metadata["draft_marker"] = serde_json::json!(format!(
                "Focus Agent draft {id}/{}",
                request.metadata["workflow_attempt"]
            ));
        }
        if owner == "local-issues"
            && let Some(metadata) = request.metadata.as_object_mut()
        {
            metadata.remove("prepared_review_head");
        }
        let rebase_repair = request.metadata["rebase_repair_pending"] == true;
        let record = AgentRecord {
            id: id.clone(),
            owner,
            workspace,
            worktree: if planning {
                PathBuf::new()
            } else {
                previous_worktree.unwrap_or_default()
            },
            worktree_runtime: self
                .records
                .get(&id)
                .and_then(|r| r.worktree_runtime.clone()),
            container_worktree: self
                .records
                .get(&id)
                .is_some_and(|record| record.container_worktree),
            session_in_container: self
                .records
                .get(&id)
                .and_then(|record| record.session_in_container),
            request,
            status: "preparing".into(),
            message: if planning {
                "Preparing read-only plan"
            } else if rebase_repair {
                "Preparing publication conflict resolution"
            } else {
                "Preparing isolated worktree"
            }
            .into(),
            session_id: previous_session,
            session_history,
            diagnostic: None,
            failure: None,
            result: None,
            usage_attempts: self.records.get(&id).map_or_else(Vec::new, |previous| {
                if previous.usage_attempts.is_empty() {
                    // Retain the gap when retrying a record written before usage tracking.
                    vec![Default::default()]
                } else {
                    previous.usage_attempts.clone()
                }
            }),
            pr_url: previous_pr,
            tree_fingerprint: None,
        };
        self.save(&record)?;
        eprintln!(
            "INFO Job {} preparing {} with {}",
            record.request.key,
            if planning {
                "planning"
            } else {
                "implementation"
            },
            record.request.assistant
        );
        self.records.insert(id.clone(), record.clone());
        let mut job = record.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let sender = self.sender.as_ref().unwrap().clone();
        let host = self.host.clone();
        let settings = self
            .environment
            .harnesses
            .iter()
            .find(|h| h.manifest.id == job.request.assistant)
            .map(|h| h.state.clone())
            .unwrap_or_default();
        let job_root = root.clone();
        let store = JobStore {
            host: host.clone(),
            worker_generation: host.as_ref().map(Host::generation),
        };
        let thread = thread::Builder::new().spawn(move || {
            let root = job_root;
            let update = |record: &AgentRecord| {
                store
                    .save(&root, record)
                    .map_err(|error| format!("Could not save job {}: {error}", record.id))?;
                let _ = sender.send(record.clone());
                ctx.request_repaint();
                Ok(())
            };
            let result = run(
                &root,
                &mut job,
                (&manifest, &executable),
                &cancelled,
                &update,
                host.as_ref(),
                (settings, &store),
            );
            if let Err(error) = result {
                if job.request.metadata["rebase_repair_pending"] == true
                    && job
                        .result
                        .as_ref()
                        .is_some_and(|result| result.status == "ready")
                {
                    job.result = None;
                }
                job.status = if cancelled.load(Ordering::SeqCst) {
                    "cancelled"
                } else {
                    "blocked"
                }
                .into();
                job.message = services::scrub(&error, None);
                if job.status == "blocked"
                    && job
                        .result
                        .as_ref()
                        .is_none_or(|result| result.status == "blocked")
                {
                    job.failure = operational_failure(&job.message);
                }
            }
            job.failure = record_failure(&job);
            if let Some(metadata) = job.request.metadata.as_object_mut() {
                metadata.remove("auto_resume_attempt");
            }
            if job.status != "blocked" {
                job.diagnostic = None;
            }
            match job.status.as_str() {
                "blocked" => {
                    let detail = job
                        .diagnostic
                        .as_deref()
                        .filter(|detail| *detail != job.message);
                    let detail = detail
                        .map(|detail| format!(" | {}", detail.replace('\n', " ")))
                        .unwrap_or_default();
                    eprintln!(
                        "ERROR Job {} blocked: {}{detail}",
                        job.request.key,
                        job.message.replace('\n', " ")
                    );
                }
                "cancelled" => eprintln!("WARN Job {} cancelled: {}", job.request.key, job.message),
                _ => eprintln!(
                    "INFO Job {} finished with status {}",
                    job.request.key, job.status
                ),
            }
            if let Err(error) = store.save(&root, &job) {
                eprintln!("ERROR Cannot save job {}: {error}", job.id);
                job.status = "blocked".into();
                job.message = format!("Could not save final job state: {error}");
            }
            drop(lease);
            drop(worker_slot);
            let _ = sender.send(job);
            ctx.request_repaint();
        });
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => {
                let mut record = record;
                record.status = "blocked".into();
                record.message = format!("Cannot start worker thread: {error}");
                self.save(&record)?;
                self.records.insert(id, record.clone());
                return Ok(record);
            }
        };
        self.running.insert(
            id,
            Running {
                cancel,
                thread: Some(thread),
            },
        );
        Ok(record)
    }
    pub fn cancel(&mut self, id: &str) {
        if let Some(running) = self.running.get(id) {
            running.cancel.store(true, Ordering::SeqCst);
        }
    }
    pub fn is_removing(&self, id: &str) -> bool {
        self.records
            .get(id)
            .is_some_and(|record| self.removing.contains_key(&issue_group(record)))
    }
    pub fn can_delete(&self, record: &AgentRecord) -> bool {
        !self.is_removing(&record.id)
            && !self.issue_records(record).any(|job| {
                matches!(
                    job.status.as_str(),
                    "preparing" | "running" | "publishing" | "merging"
                ) || self.running.contains_key(&job.id)
                    || self.publishing.contains_key(&job.id)
            })
    }
    pub fn remove(&mut self, id: String, force: bool) -> Result<(), String> {
        let record = self.records.get(&id).ok_or("Unknown agent job")?;
        if !self.can_delete(record) {
            return Err("Another operation is using this job".into());
        }
        let host = self.host.as_ref().ok_or("Host service is unavailable")?;
        let group = issue_group(record);
        let receiver = host.request(Service::DeleteAgentIssue {
            id,
            group: group.clone(),
            force,
        });
        self.removing.insert(group, receiver);
        Ok(())
    }
    pub fn issue_records<'a>(
        &'a self,
        record: &'a AgentRecord,
    ) -> impl Iterator<Item = &'a AgentRecord> {
        let owner = &record.owner;
        let key = services::issue_key(owner, &record.request.key);
        self.records.values().filter(move |r| {
            &r.owner == owner && services::issue_key(&r.owner, &r.request.key) == key
        })
    }
    pub fn update(
        &mut self,
        owner: &str,
        id: &str,
        status: String,
        message: String,
        pr_url: Option<String>,
        checkpoint: Option<AgentCheckpoint>,
    ) -> Result<(), String> {
        let root = self.load()?;
        let existing = self
            .records
            .get(id)
            .filter(|r| r.owner == owner)
            .ok_or("Unknown agent job")?;
        let lease = if self.publishing.contains_key(id) {
            None
        } else {
            Some(Lease::acquire(&root, id, false)?)
        };
        ensure_issue_available(&root, owner, &existing.request.key)?;
        let mut record = self.read(id)?.ok_or("Unknown agent job")?;
        if record.container_worktree && record.worktree_runtime.is_none() {
            return Err("Attach a Dev Container to use the retained container worktree".into());
        }
        if record.status != existing.status
            || active(&record.status)
            || matches!(record.status.as_str(), "planned" | "merged" | "deleting")
        {
            return Err("Another editor has already claimed or published this job".into());
        }
        match checkpoint {
            Some(AgentCheckpoint::LeasedPush { head })
                if matches!(owner, "github" | "local-issues")
                    && self.publishing.contains_key(id)
                    && record.status == status
                    && matches!(status.as_str(), "publishing" | "merging") =>
            {
                let git = |args: &[&str]| {
                    let runtime = record.worktree_runtime.clone().map(Runtime::from);
                    let mut command =
                        services::worktree_git_command(&record.worktree, runtime.as_ref());
                    command.args(args);
                    services::run_cancelled(command, None, None, None).result()
                };
                if git(&["rev-parse", "HEAD"])?.trim() != head
                    || !git(&["status", "--porcelain", "--untracked-files=all"])?
                        .trim()
                        .is_empty()
                {
                    return Err("Worktree changed after the leased push".into());
                }
                record.tree_fingerprint = Some(record_fingerprint(&record)?);
                if status == "publishing" {
                    let key = if owner == "local-issues" {
                        "prepared_review_head"
                    } else {
                        "published_head"
                    };
                    record.request.metadata[key] = serde_json::json!(head);
                }
            }

            Some(AgentCheckpoint::RebaseConflict { attempt, conflict })
                if focus_addon_sdk::ISSUE_PROVIDERS.contains(&owner)
                    && self.publishing.contains_key(id)
                    && record.status == "publishing"
                    && status == "completed"
                    && record.request.metadata["repair"] != true
                    && record.request.metadata["rebase_repair_pending"] != true
                    && record.request.metadata["workflow_attempt"]
                        .as_u64()
                        .unwrap_or(0)
                        == attempt
                    && record
                        .result
                        .as_ref()
                        .is_some_and(|result| result.status == "ready") =>
            {
                let fingerprint = record
                    .tree_fingerprint
                    .as_ref()
                    .ok_or("Conflict recovery requires a validated worktree")?;
                let metadata = &mut record.request.metadata;
                let attempts = metadata["rebase_repair_attempts"].as_u64().unwrap_or(0);
                if attempts >= 3 {
                    return Err("Automatic rebase recovery attempts exhausted".into());
                }
                metadata["rebase_repair_attempts"] = serde_json::json!(attempts + 1);
                metadata["rebase_repair_pending"] = serde_json::json!(true);
                metadata["rebase_conflict"] = serde_json::json!(conflict);
                metadata["rebase_repair_fingerprint"] = serde_json::json!(fingerprint);
            }
            Some(checkpoint)
                if focus_addon_sdk::ISSUE_PROVIDERS.contains(&owner)
                    && record
                        .result
                        .as_ref()
                        .is_some_and(|r| r.status == "needs_input") =>
            {
                let metadata = &mut record.request.metadata;
                let attempt = metadata["workflow_attempt"].as_u64().unwrap_or(0);
                let question = metadata["workflow_question_id"].as_u64();
                match checkpoint {
                    AgentCheckpoint::ClaimQuestion { attempt: expected }
                        if attempt == expected
                            && question.is_none()
                            && status == "publishing"
                            && (matches!(record.status.as_str(), "needs_input" | "publishing")
                                || (record.status == "blocked" && attempt == 0)) => {}
                    AgentCheckpoint::ReleaseQuestion { attempt: expected }
                        if attempt == expected
                            && question.is_none()
                            && self.publishing.contains_key(id)
                            && record.status == "publishing"
                            && status == "needs_input" => {}
                    AgentCheckpoint::Question {
                        attempt: expected,
                        id: comment_id,
                    } if attempt == expected
                        && question.is_none()
                        && self.publishing.contains_key(id)
                        && record.status == "publishing"
                        && status == "needs_input" =>
                    {
                        metadata["workflow_question_id"] = serde_json::json!(comment_id);
                    }
                    AgentCheckpoint::Reply {
                        attempt: expected,
                        question_id,
                        id,
                        body,
                    } if attempt == expected
                        && question == Some(question_id)
                        && metadata["workflow_reply"].is_null()
                        && record.status == "needs_input"
                        && status == "needs_input" =>
                    {
                        metadata["workflow_reply"] = serde_json::json!({"id": id, "body": body});
                    }
                    _ => return Err("The job's clarification has changed".into()),
                }
            }
            None if matches!(
                status.as_str(),
                "publishing" | "published" | "planned" | "merging" | "merged" | "blocked"
            ) => {}
            _ => return Err("Invalid agent state transition".into()),
        }
        record.status = status;
        record.message = services::scrub(&message, None);
        record.pr_url = pr_url;
        record.failure = None;
        record.failure = record_failure(&record);
        self.save(&record)?;
        eprintln!("INFO Job {} status: {}", record.request.key, record.status);
        if matches!(record.status.as_str(), "publishing" | "merging") {
            if let Some(lease) = lease {
                self.publishing.insert(id.into(), lease);
            }
        } else {
            self.publishing.remove(id);
        }
        self.records.insert(id.into(), record);
        Ok(())
    }
    pub fn git_workspace(
        &self,
        owner: &str,
        id: &str,
        operation: &GitOperation,
    ) -> Result<PathBuf, String> {
        let record = self
            .records
            .get(id)
            .filter(|r| r.owner == owner)
            .ok_or("Unknown agent job")?;
        if record.container_worktree && record.worktree_runtime.is_none() {
            return Err("Attach a Dev Container to use the retained container worktree".into());
        }
        if !matches!(
            record.status.as_str(),
            "completed" | "publishing" | "merging"
        ) {
            return Err("Agent is not ready to publish".into());
        }
        if operation.mutation() && !self.publishing.contains_key(id) {
            return Err("Claim publication before mutating an agent worktree".into());
        }
        match operation {
            GitOperation::Read { .. } | GitOperation::Commit { .. } => (),
            GitOperation::RemoveWorktree { .. } if record.status == "merging" => (),
            GitOperation::Push { remote, branch }
                if remote == &record.request.remote
                    && branch == &record.request.branch
                    && record.request.metadata["repair"] != true => {}
            GitOperation::PushRepair {
                remote,
                branch,
                expected,
                ..
            } if record.status == "publishing"
                && remote == &record.request.remote
                && branch == &record.request.branch
                && record.request.metadata["repair"] == true
                && record.request.metadata["expected_head"].as_str() == Some(expected) => {}
            GitOperation::PublishLeased {
                remote,
                branch,
                base,
                expected,
                before_merge,
                ..
            } if owner == "github"
                && remote == &record.request.remote
                && branch == &record.request.branch
                && record.request.metadata["base"].as_str() == Some(base.as_str())
                && if *before_merge {
                    record.status == "merging"
                } else {
                    record.status == "publishing"
                        && record.request.metadata["repair"] != true
                        && record.request.metadata["starter_sha"].is_string()
                        && record.request.metadata["published_head"]
                            .as_str()
                            .or_else(|| record.request.metadata["starter_sha"].as_str())
                            == Some(expected)
                } => {}
            GitOperation::PublishLocalReview {
                remote,
                branch,
                base,
                url,
                expected,
            } if owner == "local-issues"
                && record.status == "publishing"
                && remote == &record.request.remote
                && branch == &record.request.branch
                && record.request.metadata["base"].as_str() == Some(base.as_str())
                && record.request.metadata["push_url"].as_str() == Some(url.as_str())
                && record.request.metadata["prepared_review_head"].as_str()
                    == expected.as_deref() => {}
            GitOperation::PublishRebased {
                remote,
                branch,
                base,
            } if record.status == "publishing"
                && remote == &record.request.remote
                && branch == &record.request.branch
                && record.request.metadata["base"].as_str() == Some(base.as_str())
                && record.request.metadata["repair"].as_bool() != Some(true) => {}
            _ => return Err("This operation is not allowed for an agent worktree".into()),
        }
        Ok(record.worktree.clone())
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        for running in self.running.values() {
            running.cancel.store(true, Ordering::SeqCst);
        }
        for running in self.running.values_mut() {
            if let Some(thread) = running.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

fn scrub_result(mut result: focus_addon_sdk::AgentResult) -> focus_addon_sdk::AgentResult {
    result.summary = services::scrub(&result.summary, None);
    result.title = services::scrub(&result.title, None);
    result.body = services::scrub(&result.body, None);
    result.tests = result
        .tests
        .iter()
        .map(|t| services::scrub(t, None))
        .collect();
    result
}

struct SharedSession<'a> {
    host: &'a Host,
    assistant: String,
    workspace: PathBuf,
    job: String,
    finished: bool,
}

impl SharedSession<'_> {
    fn service(&self, command: AgentSessionCommand) -> Service {
        Service::AgentSession {
            assistant: self.assistant.clone(),
            workspace: self.workspace.clone(),
            job: self.job.clone(),
            command,
        }
    }

    fn call(
        &self,
        command: AgentSessionCommand,
        cancel: &AtomicBool,
        started: Instant,
    ) -> Result<String, String> {
        let retry_context = matches!(command, AgentSessionCommand::Reserve);
        wait_for_host(
            self.host,
            self.service(command),
            cancel,
            started,
            retry_context,
        )
    }
}

// A worker can keep using a reservation after a switch. Context-dependent
// preparation waits for the source workspace when it has not obtained one yet.
fn wait_for_host(
    host: &Host,
    service: Service,
    cancel: &AtomicBool,
    started: Instant,
    retry_context: bool,
) -> Result<String, String> {
    let mut reply = host.request(service.clone());
    loop {
        check_session_deadline(cancel, started)?;
        match reply.recv_timeout(Duration::from_millis(100)) {
            Ok(response) if retry_context && response.code == "context" => {
                thread::sleep(Duration::from_millis(250));
                reply = host.request(service.clone());
            }
            Ok(response) => return response.result(),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("Host service closed".into()),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
}

impl Drop for SharedSession<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.host
                .request(self.service(AgentSessionCommand::Release));
        }
    }
}

fn cancel_shared(
    session: &mut SharedSession<'_>,
    record: &mut AgentRecord,
    update: &impl Fn(&AgentRecord) -> Result<(), String>,
) {
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut command = AgentSessionCommand::Cancel;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let reply = session
            .host
            .request(session.service(command))
            .recv_timeout(remaining);
        let Ok(reply) = reply else { break };
        let Ok(reply) = serde_json::from_str::<AgentSessionUpdate>(&reply.output) else {
            break;
        };
        for event in reply.events {
            if let Some(thread) = event.session_id {
                record.remember_session(thread);
                let _ = update(record);
            }
        }
        if reply.finished.is_some() {
            session.finished = true;
            break;
        }
        command = AgentSessionCommand::Poll;
        thread::sleep(Duration::from_millis(100));
    }
}

fn check_session_deadline(cancel: &AtomicBool, started: Instant) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Cancelled; worktree retained".into());
    }
    if started.elapsed() > Duration::from_secs(3600) {
        return Err("Agent exceeded its one-hour limit; worktree retained".into());
    }
    Ok(())
}

fn apply_worker_event(record: &mut AgentRecord, event: AgentWorkerEvent) -> Result<(), String> {
    if let Some(detail) = event.diagnostic.as_deref().and_then(services::diagnostic) {
        record.diagnostic = Some(detail);
    }
    if let Some(message) = event.message {
        record.message = services::scrub(&message, None).chars().take(8192).collect();
    }
    if let Some(session) = event.session_id {
        record.remember_session(session);
    }
    if let Some(usage) = event.usage {
        let key = usage.id.map_or_else(String::new, |id| {
            serde_json::json!([record.session_id, id]).to_string()
        });
        if !key.is_empty()
            && let Some(previous) = record
                .usage_attempts
                .iter_mut()
                .find_map(|a| a.get_mut(&key))
        {
            *previous = usage.tokens;
        } else if let Some(attempt) = record.usage_attempts.last_mut() {
            attempt.insert(key, usage.tokens);
        }
    }
    if let Some(result) = event.result {
        record.result = Some(scrub_result(services::validate(result)?));
    }
    Ok(())
}

fn finish_job(record: &mut AgentRecord, planning: bool) -> Result<(), String> {
    let result = record
        .result
        .as_ref()
        .ok_or("Assistant did not return a structured result")?;
    if result.status == "ready" && record.request.metadata["rebase_repair_pending"] == true {
        let conflict = rebase_conflict(record)?;
        let git = |args: &[&str]| local_git(record, args, None);
        check_rebase_worktree(record, &record.request.branch, &git)?;
        git(&["merge-base", "--is-ancestor", &conflict.base_commit, "HEAD"])
            .map_err(|_| "The resolved branch must contain the fetched PR base")?;
        record.tree_fingerprint = Some(record_fingerprint(record)?);
        let metadata = record.request.metadata.as_object_mut().unwrap();
        for key in [
            "rebase_repair_pending",
            "rebase_conflict",
            "rebase_repair_fingerprint",
            "rebase_repair_started",
        ] {
            metadata.remove(key);
        }
    }
    record.status = match result.status.as_str() {
        "ready" => "completed",
        "needs_input" => "needs_input",
        _ => "blocked",
    }
    .into();
    record.message = services::scrub(&result.summary, None);
    if record.status == "completed" && !planning && record.tree_fingerprint.is_none() {
        record.tree_fingerprint = Some(record_fingerprint(record)?);
    }
    Ok(())
}

fn rebase_conflict(record: &AgentRecord) -> Result<focus_addon_sdk::AgentRebaseConflict, String> {
    let conflict: focus_addon_sdk::AgentRebaseConflict =
        serde_json::from_value(record.request.metadata["rebase_conflict"].clone())
            .map_err(|error| error.to_string())?;
    for oid in [&conflict.original_head, &conflict.base_commit] {
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Invalid commit for rebase recovery".into());
        }
    }
    Ok(conflict)
}

fn record_fingerprint(record: &AgentRecord) -> Result<String, String> {
    let runtime = record.worktree_runtime.clone().map(Runtime::from);
    if let Some(runtime) = &runtime
        && !services::container_worktree_exists(runtime, &record.worktree, false)?
    {
        return Err("The Dev Container agent worktree is missing".into());
    }
    services::fingerprint(&record.worktree, runtime.as_ref())
}

fn check_rebase_worktree(
    record: &AgentRecord,
    branch: &str,
    git: &impl Fn(&[&str]) -> Result<String, String>,
) -> Result<(), String> {
    for marker in [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
        "BISECT_START",
    ] {
        let path = git(&["rev-parse", "--git-path", marker])?;
        let runtime = record.worktree_runtime.clone().map(Runtime::from);
        if services::worktree_git_marker(&record.worktree, runtime.as_ref(), Path::new(&path))? {
            return Err(format!(
                "Git operation still in progress ({marker}); worktree retained"
            ));
        }
    }
    if git(&["branch", "--show-current"])? != branch
        || !git(&[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ])?
        .is_empty()
    {
        return Err("Rebase recovery requires the original branch and a clean worktree".into());
    }
    Ok(())
}

fn local_git(
    record: &AgentRecord,
    args: &[&str],
    cancel: Option<&AtomicBool>,
) -> Result<String, String> {
    let runtime = record.worktree_runtime.clone().map(Runtime::from);
    let mut command = services::worktree_git_command(&record.worktree, runtime.as_ref());
    command.args(args);
    services::run_cancelled(command, None, None, cancel)
        .result()
        .map(|output| output.trim().into())
}

fn check_container_registration(
    runtime: &Runtime,
    path: &Path,
    exists: bool,
) -> Result<(), String> {
    let mut command = runtime.command("git");
    command.args(["worktree", "list", "--porcelain", "-z"]);
    let listing = services::run_cancelled(command, None, None, None).result()?;
    if services::registered_worktree(&listing, path).is_some() != exists {
        return Err("The Dev Container agent path and Git worktree registration disagree; inspect the retained checkout".into());
    }
    Ok(())
}

fn check_shared_metadata(runtime: &Runtime, host_common: &Path) -> Result<PathBuf, String> {
    let container_common = runtime.container_path(host_common)?;
    let common = runtime
        .command("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .map_err(|error| error.to_string())?;
    if !common.status.success()
        || Path::new(String::from_utf8_lossy(&common.stdout).trim()) != container_common
    {
        return Err("The Dev Container must mount the repository and its Git metadata at the workspace path".into());
    }
    let probe = tempfile::NamedTempFile::new_in(host_common)
        .map_err(|error| format!("Cannot verify the shared Git metadata mount: {error}"))?;
    let probe_path = runtime.container_path(probe.path())?;
    let visible = runtime
        .command("test")
        .arg("-f")
        .arg(&probe_path)
        .status()
        .map_err(|error| error.to_string())?;
    let writable = runtime
        .command("test")
        .arg("-w")
        .arg(&container_common)
        .status()
        .map_err(|error| error.to_string())?;
    if !visible.success() || !writable.success() {
        return Err("The Dev Container needs a writable mount of the host Git metadata".into());
    }
    Ok(container_common)
}

fn prepare_publication_rebase(
    root: &Path,
    record: &mut AgentRecord,
    store: &JobStore,
) -> Result<(), String> {
    let conflict = rebase_conflict(record)?;
    let worktree = record.worktree.clone();
    let runtime = record.worktree_runtime.clone().map(Runtime::from);
    let worktree_git = |args: &[&str]| {
        let mut command = services::worktree_git_command(&worktree, runtime.as_ref());
        command.args(args);
        services::run_cancelled(command, None, None, None)
            .result()
            .map(|output| output.trim().into())
    };
    check_rebase_worktree(record, &record.request.branch, &worktree_git)?;
    let head = worktree_git(&["rev-parse", "HEAD"])?;
    if head == conflict.original_head {
        let expected = record.request.metadata["rebase_repair_fingerprint"]
            .as_str()
            .ok_or("Missing fingerprint for rebase recovery")?;
        if record_fingerprint(record)? != expected {
            return Err("The worktree changed before conflict resolution".into());
        }
        record.request.metadata["rebase_repair_started"] = serde_json::json!(true);
        store.save(root, record)?;
        let mut args = vec!["-c", "rebase.updateRefs=false", "rebase", "--no-autostash"];
        if record.request.metadata["starter_sha"].is_string() {
            args.extend(["--no-keep-empty", "--force-rebase"]);
        }
        args.push(&conflict.base_commit);
        if let Err(error) = worktree_git(&args)
            && worktree_git(&["ls-files", "--unmerged"])?.is_empty()
        {
            return Err(format!("Could not prepare conflict resolution: {error}"));
        }
    } else if record.request.metadata["rebase_repair_started"] != true
        || worktree_git(&["merge-base", "--is-ancestor", &conflict.base_commit, "HEAD"]).is_err()
    {
        return Err("The branch tip changed before conflict resolution; worktree retained".into());
    }
    Ok(())
}

fn run(
    root: &Path,
    record: &mut AgentRecord,
    (manifest, executable): (&Manifest, &Path),
    cancel: &AtomicBool,
    update: &impl Fn(&AgentRecord) -> Result<(), String>,
    host: Option<&Host>,
    (settings, store): (serde_json::Value, &JobStore),
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Cancelled".into());
    }
    let git = |directory: &Path, args: &[&str]| -> Result<String, String> {
        let mut command = Command::new("git");
        command.current_dir(directory).args(args);
        services::run_cancelled(command, None, None, Some(cancel))
            .result()
            .map(|s| s.trim().into())
    };
    let started = Instant::now();
    let mut shared = if matches!(record.request.assistant.as_str(), "codex" | "opencode") {
        Some(SharedSession {
            host: host.ok_or("Shared harness sessions require an updated editor host")?,
            assistant: record.request.assistant.clone(),
            workspace: record.workspace.clone(),
            job: record.id.clone(),
            finished: false,
        })
    } else {
        None
    };
    let runtime: Option<Runtime> = match &shared {
        Some(session) => {
            serde_json::from_str(&session.call(AgentSessionCommand::Reserve, cancel, started)?)
                .map_err(|error| error.to_string())?
        }
        None => None,
    };
    let planning = record.request.session.selection.mode == "plan";
    let resume = (!planning
        || record.request.metadata["workflow_resumed_from"].is_u64()
        || record.request.metadata["auto_resume_attempt"].is_u64())
    .then(|| record.session_id.clone())
    .flatten();
    if record.session_ids().next().is_some()
        && record
            .session_in_container
            .is_some_and(|container| container != runtime.is_some())
    {
        return Err(
            "Attach the required execution environment to resume the retained session".into(),
        );
    }
    let branch = record.request.branch.clone();
    let rebase_repair = record.request.metadata["rebase_repair_pending"] == true;
    'prepare: {
        if planning {
            break 'prepare;
        }
        // Fetches and worktree setup can update shared Git refs.
        let _repository = loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("Cancelled".into());
            }
            if let Some(lease) = Lease::try_acquire(root, "repository", false)? {
                break lease;
            }
            thread::sleep(Duration::from_millis(25));
        };
        git(
            &record.workspace,
            &["check-ref-format", "--branch", &branch],
        )?;
        if record.container_worktree && runtime.is_none() {
            return Err("Attach a Dev Container to use the retained container worktree".into());
        }
        let saved_runtime = record.container_worktree;
        if saved_runtime
            && let Some(runtime) = &runtime
            && !record.worktree.as_os_str().is_empty()
            && services::container_worktree_path(
                runtime,
                &services::container_checkout_id(root, &record.id)?,
            )? != record.worktree
            && services::container_worktree_path(runtime, &record.id)? != record.worktree
        {
            return Err("The attached Dev Container has a different worktree path".into());
        }
        if saved_runtime {
            record.worktree_runtime = runtime.as_ref().map(Into::into);
        }
        if record.worktree_runtime.is_none()
            && (record.worktree.is_symlink()
                || record.worktree.parent().is_some_and(Path::is_symlink))
        {
            return Err("Agent worktree path cannot be a symbolic link".into());
        }
        let mut exists = false;
        if let Some(runtime) = &runtime {
            if runtime.host_workspace != record.workspace {
                return Err("The Dev Container does not belong to the job repository".into());
            }
            if record.worktree.as_os_str().is_empty() && !saved_runtime {
                record.worktree_runtime = Some(runtime.into());
                record.container_worktree = true;
                update(record)?;
            }
            let common = git(
                &record.workspace,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let container_common = check_shared_metadata(runtime, Path::new(&common))?;
            if record.worktree.as_os_str().is_empty() {
                let checkout = services::container_checkout_id(root, &record.id)?;
                let target = services::container_worktree_path(runtime, &checkout)?;
                if services::container_worktree_exists(runtime, &target, true)? {
                    return Err(
                        "An untracked container worktree already exists for this issue".into(),
                    );
                }
                check_container_registration(runtime, &target, false)?;
                record.worktree = target;
                update(record)?;
            } else if saved_runtime {
                exists = services::container_worktree_exists(runtime, &record.worktree, true)?;
                check_container_registration(runtime, &record.worktree, exists)?;
                if exists {
                    let actual = local_git(
                        record,
                        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                        Some(cancel),
                    )?;
                    let top = local_git(record, &["rev-parse", "--show-toplevel"], Some(cancel))?;
                    if Path::new(&actual) != container_common || Path::new(&top) != record.worktree
                    {
                        return Err("The retained worktree has different Git metadata".into());
                    }
                }
            } else {
                // Older shared-mount jobs keep their host paths and host Git operations.
                runtime.container_path(&record.worktree)?;
                exists = true;
            }
        } else {
            if record.worktree.as_os_str().is_empty() {
                let path = root.join("worktrees").join(&record.id);
                if path.parent().is_some_and(Path::is_symlink)
                    || fs::symlink_metadata(&path).is_ok()
                {
                    return Err("An untracked worktree already exists for this issue".into());
                }
                record.worktree = path;
                update(record)?;
            }
            exists = record
                .worktree
                .try_exists()
                .map_err(|error| error.to_string())?;
        }
        if exists
            && !rebase_repair
            && local_git(record, &["branch", "--show-current"], Some(cancel))? != branch
        {
            return Err("Existing worktree has a different branch".into());
        }
        if rebase_repair {
            if !exists {
                return Err(
                    "Reconnect the original worktree to resolve the rebase conflicts".into(),
                );
            }
            prepare_publication_rebase(root, record, store)?;
            break 'prepare;
        }
        if record.request.metadata["draft_marker"].is_string()
            && record.request.metadata["published_head"].is_null()
            && record.request.metadata["repair"] != true
        {
            let output = wait_for_host(
                host.ok_or("Host service unavailable")?,
                Service::PrepareGithubDraft {
                    workspace: record.workspace.clone(),
                    request: record.request.clone(),
                },
                cancel,
                started,
                true,
            )?;
            let identity: serde_json::Value =
                serde_json::from_str(&output).map_err(|error| error.to_string())?;
            for key in ["starter_sha", "pr_number", "pr_node_id", "pr_url"] {
                record.request.metadata[key] = identity[key].clone();
            }
            record.pr_url = identity["pr_url"].as_str().map(str::to_owned);
            update(record)?;
        }
        if let Some(base) = record.request.metadata["base"].as_str() {
            let owner = if record.owner == "local-issues" {
                record.request.metadata["review_manager"]
                    .as_str()
                    .ok_or("Missing PR/MR manager")?
            } else {
                &manifest.id
            };
            fetch(host, owner, record, base, cancel)?;
        }
        if record.owner != "local-issues" {
            fetch(host, &manifest.id, record, &branch, cancel)?;
        }
        if let Some(starter) = record.request.metadata["starter_sha"].as_str()
            && record.request.metadata["repair"] != true
            && git(
                &record.workspace,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/remotes/{}/{branch}", record.request.remote),
                ],
            )? != record.request.metadata["published_head"]
                .as_str()
                .unwrap_or(starter)
        {
            return Err("The draft branch changed before implementation; worktree retained".into());
        }
        if !exists {
            let reference = if record.owner == "local-issues" {
                if let Some(start) = record.request.metadata["local_start"].as_str() {
                    start.to_owned()
                } else {
                    let base = record.request.metadata["base"]
                        .as_str()
                        .ok_or("Missing local issue base")?;
                    format!("refs/remotes/{}/{base}", record.request.remote)
                }
            } else {
                format!("{}/{}", record.request.remote, branch)
            };
            let branch_exists = git(
                &record.workspace,
                &["show-ref", "--verify", &format!("refs/heads/{branch}")],
            )
            .is_ok();
            let mut args = if record.worktree_runtime.is_some() {
                vec![
                    "-c",
                    "worktree.useRelativePaths=false",
                    "worktree",
                    "add",
                    "--lock",
                    "--reason",
                    services::CONTAINER_WORKTREE_LOCK,
                ]
            } else {
                fs::create_dir_all(record.worktree.parent().unwrap())
                    .map_err(|error| error.to_string())?;
                vec!["worktree", "add"]
            };
            let path = record
                .worktree
                .to_str()
                .ok_or("Unsupported worktree path")?;
            if branch_exists {
                if let Some(starter) = record.request.metadata["starter_sha"].as_str()
                    && record.request.metadata["repair"] != true
                    && git(
                        &record.workspace,
                        &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
                    )? != record.request.metadata["published_head"]
                        .as_str()
                        .unwrap_or(starter)
                {
                    return Err(
                        "An existing local branch has a different tip; inspect it before retrying"
                            .into(),
                    );
                }
                args.extend([path, &branch]);
            } else {
                if record.owner == "local-issues" {
                    args.extend(["--no-track", "-b", &branch, path, &reference]);
                } else {
                    args.extend(["--track", "-b", &branch, path, &reference]);
                }
            }
            if let Some(runtime) = &runtime {
                if services::container_worktree_exists(runtime, &record.worktree, false)? {
                    return Err(
                        "An untracked container worktree already exists for this issue".into(),
                    );
                }
                let mut command = runtime.command("git");
                command.args(args);
                services::run_cancelled(command, None, None, Some(cancel)).result()?;
            } else {
                git(&record.workspace, &args)?;
            }
        }
        if record.request.metadata["repair"].as_bool() == Some(true)
            && record.request.metadata["repair_prepared"].as_bool() != Some(true)
        {
            let worktree_git = |args: &[&str]| local_git(record, args, Some(cancel));
            let expected = record.request.metadata["expected_head"]
                .as_str()
                .ok_or("Missing repair head")?;
            let remote_head = format!("refs/remotes/{}/{branch}", record.request.remote);
            if worktree_git(&["rev-parse", "--verify", &remote_head])? != expected {
                return Err(
                    "Repair stopped: the remote PR branch changed before preparation".into(),
                );
            }
            if worktree_git(&["rev-parse", "HEAD"])? != expected
                || !worktree_git(&["status", "--porcelain"])?.is_empty()
            {
                return Err("Repair stopped: worktree changed since publication".into());
            }
            let base = record.request.metadata["base"]
                .as_str()
                .ok_or("Missing repair base")?;
            let reference = format!("{}/{base}", record.request.remote);
            if let Err(error) = worktree_git(&["merge", "--no-commit", "--no-ff", &reference])
                && worktree_git(&["diff", "--name-only", "--diff-filter=U"])?.is_empty()
            {
                return Err(error);
            }
            record.request.metadata["repair_prepared"] = serde_json::json!(true);
            update(record)?;
        }
    }
    let working_directory = if planning {
        &record.workspace
    } else {
        &record.worktree
    };
    let directory = root.join("jobs").join(&record.id).join("run");
    let skill_dir = directory.join("skills/solve-issue");
    fs::create_dir_all(&skill_dir).map_err(|e| e.to_string())?;
    let skill = skill_dir.join("SKILL.md");
    let skill_text = if rebase_repair {
        format!(
            "{}\n\nDuring publication conflict recovery, staging resolutions and running `git rebase --continue` for the prepared rebase is permitted.\n",
            record.request.skill
        )
    } else {
        record.request.skill.clone()
    };
    fs::write(&skill, &skill_text).map_err(|e| e.to_string())?;
    let common = git(
        &record.workspace,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let mut roots = vec![PathBuf::from(common), directory.clone()];
    // Build tools need their ordinary caches in addition to the issue worktree.
    if let Some(home) = dirs::home_dir() {
        for (variable, fallback) in [
            ("CARGO_HOME", ".cargo"),
            ("RUSTUP_HOME", ".rustup"),
            ("XDG_CACHE_HOME", ".cache"),
        ] {
            let path = std::env::var_os(variable)
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback));
            if path.is_absolute() && path.exists() {
                roots.push(path);
            }
        }
        let mac_cache = home.join("Library/Caches");
        if mac_cache.exists() {
            roots.push(mac_cache);
        }
    }
    let mut input = AgentWorkerInput {
        settings,
        session_name: if resume.is_none() {
            issue_session_name(record)
        } else {
            None
        },
        resume,
        directory: directory.clone(),
        writable_roots: roots,
        skill,
        session: record.request.session.clone(),
    };
    if rebase_repair {
        input.session.prompt.push_str(
            "\n\nResume publication by resolving the prepared rebase in this worktree. Preserve both the base changes and the issue implementation. Inspect Git status, resolve and stage the conflicted paths, then run `GIT_EDITOR=true git -c rebase.updateRefs=false rebase --continue`. Repeat for each conflicting commit. Do not skip commits, abort, push, or create a pull request. Once the original issue branch is checked out again, run relevant validation and return the normal structured result only after the rebase is complete and the worktree is clean. If Git status shows the rebase already finished, validate the current branch.",
        );
    }
    record.usage_attempts.push(Default::default());
    update(record)?;
    if let Some(session) = shared.as_mut() {
        let (cwd, skill_text) = if let Some(runtime) = &runtime {
            input.writable_roots = input
                .writable_roots
                .iter()
                .filter_map(|path| runtime.container_path(path).ok())
                .collect();
            let cwd = if record.worktree_runtime.is_some() && !planning {
                working_directory.clone()
            } else {
                runtime.container_path(working_directory)?
            };
            (cwd, Some(skill_text))
        } else {
            (working_directory.clone(), None)
        };
        record.session_in_container = Some(runtime.is_some());
        store.save(root, record)?;
        if let Err(error) = session.call(
            AgentSessionCommand::Start {
                cwd,
                input: Box::new(input),
                skill_text,
            },
            cancel,
            started,
        ) {
            cancel_shared(session, record, update);
            return Err(error);
        }
        record.status = "running".into();
        eprintln!("INFO Job {} session started", record.request.key);
        record.message = if planning {
            "Planning issue in read-only mode"
        } else if rebase_repair {
            "Resolving and validating publication rebase"
        } else {
            "Coding and testing in isolated worktree"
        }
        .into();
        let result = (|| {
            update(record)?;
            loop {
                let reply: AgentSessionUpdate = serde_json::from_str(&session.call(
                    AgentSessionCommand::Poll,
                    cancel,
                    started,
                )?)
                .map_err(|error| error.to_string())?;
                for event in reply.events {
                    apply_worker_event(record, event)?;
                    update(record)?;
                }
                if let Some(result) = reply.finished {
                    session.finished = true;
                    result?;
                    return finish_job(record, planning);
                }
                thread::sleep(Duration::from_millis(250));
            }
        })();
        if result.is_err() && !session.finished {
            cancel_shared(session, record, update);
        }
        return result;
    }
    let mut command = Command::new(executable);
    command
        .arg("--agent-worker")
        .current_dir(working_directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = Worker::spawn(command)?;
    let mut stdin = child.stdin.take().ok_or("Worker input unavailable")?;
    serde_json::to_writer(&mut stdin, &input).map_err(|e| e.to_string())?;
    stdin.write_all(b"\n").map_err(|e| e.to_string())?;
    drop(stdin);
    let stdout = child.stdout.take().ok_or("Worker output unavailable")?;
    let (sender, events) = mpsc::sync_channel(128);
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.len() > 1024 * 1024 {
                break;
            }
            if let Ok(event) = serde_json::from_str::<AgentWorkerEvent>(&line)
                && sender.send(event).is_err()
            {
                break;
            }
        }
    });
    record.status = "running".into();
    eprintln!("INFO Job {} worker started", record.request.key);
    record.message = if planning {
        "Planning issue in read-only mode"
    } else if rebase_repair {
        "Resolving and validating publication rebase"
    } else {
        "Coding and testing in isolated worktree"
    }
    .into();
    update(record)?;
    let started = Instant::now();
    loop {
        for event in events.try_iter() {
            apply_worker_event(record, event)?;
            update(record)?;
        }
        if cancel.load(Ordering::SeqCst) || started.elapsed() > Duration::from_secs(3600) {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancel.load(Ordering::SeqCst) {
                "Cancelled; worktree retained"
            } else {
                "Agent exceeded its one-hour limit; worktree retained"
            }
            .into());
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            // stdout closes after the worker exits. Drain the final result before deciding success.
            while let Ok(event) = events.recv_timeout(Duration::from_secs(1)) {
                apply_worker_event(record, event)?;
            }
            if !status.success() {
                if let Some(result) = &record.result {
                    return Err(result.summary.clone());
                }
                return Err(format!(
                    "Assistant worker exited with {status}; inspect the retained worktree and session"
                ));
            }
            return finish_job(record, planning);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests;

fn fetch(
    host: Option<&Host>,
    owner: &str,
    job: &AgentRecord,
    branch: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Cancelled".into());
    }
    if let Some(host) = host {
        let reply = host.request(Service::AgentFetch {
            owner: owner.into(),
            workspace: job.workspace.clone(),
            remote: job.request.remote.clone(),
            branch: branch.into(),
            job_id: Some(job.id.clone()),
        });
        let mut cancelling = false;
        loop {
            if !cancelling && cancel.load(Ordering::SeqCst) {
                host.request(Service::CancelAgentFetch {
                    workspace: Some(job.workspace.clone()),
                    job_id: Some(job.id.clone()),
                });
                cancelling = true;
            }
            match reply.recv_timeout(Duration::from_millis(25)) {
                Ok(_) if cancelling => return Err("Cancelled".into()),
                Ok(reply) => return reply.result().map(|_| ()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Host service closed".into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    } else {
        #[cfg(not(test))]
        return Err("Host service unavailable".into());
        #[cfg(test)]
        {
            let remote = &job.request.remote;
            let mut command = Command::new("git");
            command.current_dir(&job.workspace).args([
                "fetch",
                "--",
                remote,
                &format!("refs/heads/{branch}:refs/remotes/{remote}/{branch}"),
            ]);
            services::run_cancelled(command, None, None, Some(cancel))
                .result()
                .map(|_| ())
        }
    }
}
