//! Addon-owned background jobs. Providers implement the worker protocol in their addon.
use egui;
use focus_addon_sdk::{
    AgentCheckpoint, AgentFailure, AgentRecord, AgentRequest, AgentSessionCommand,
    AgentSessionUpdate, AgentWorkerEvent, AgentWorkerInput, GitOperation, Manifest, Service,
    ServiceReply,
};
use focus_addon_support::agent::{self as services, Lease, Worker, worktree_fingerprint};
use focus_addon_support::{host::Host, runtime::Runtime};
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
fn command(directory: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(directory)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}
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

struct Running {
    cancel: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
#[derive(Default)]
pub(crate) struct Manager {
    pub root: Option<PathBuf>,
    pub host: Option<Host>,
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
    pub fn load(&mut self) -> Result<PathBuf, String> {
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
        for entry in fs::read_dir(root.join("jobs"))
            .map_err(|e| e.to_string())?
            .flatten()
        {
            let Ok(bytes) = fs::read(entry.path().join("job.json")) else {
                continue;
            };
            let Ok(mut record) = serde_json::from_slice::<AgentRecord>(&bytes) else {
                continue;
            };
            if entry.file_name().to_str() != Some(&record.id) {
                continue;
            }
            if active(&record.status)
                && ensure_issue_available(&root, &record.owner, &record.request.key).is_ok()
                && let Ok(_lease) = Lease::acquire(&root, &record.id, false)
            {
                // Re-read after the lease check in case a worker just finished.
                if let Ok(bytes) = fs::read(entry.path().join("job.json")) {
                    if let Ok(fresh) = serde_json::from_slice::<AgentRecord>(&bytes) {
                        record = fresh;
                    }
                }
                if !active(&record.status) {
                    self.records.insert(record.id.clone(), record);
                    continue;
                }
                record.status = "interrupted".into();
                record.message =
                    "The previous editor stopped. Worktree retained; retry explicitly.".into();
                save(&root, &record)?;
            }
            self.records.insert(record.id.clone(), record);
        }
        self.load_deletions(&root);
        self.startup_issues = self
            .records
            .values()
            .filter(|record| focus_addon_sdk::ISSUE_PROVIDERS.contains(&record.owner.as_str()))
            .map(|record| (issue_group(record), record.id.clone()))
            .collect();
        let (sender, events) = mpsc::channel();
        self.sender = Some(sender);
        self.events = Some(events);
        self.root = Some(root.clone());
        Ok(root)
    }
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
            self.records.retain(|id, record| {
                if self.running.contains_key(id)
                    || self.publishing.contains_key(id)
                    || self.removing.contains_key(&issue_group(record))
                {
                    return true;
                }
                match fs::read(root.join("jobs").join(id).join("job.json")) {
                    Ok(bytes) => {
                        if let Ok(fresh) = serde_json::from_slice::<AgentRecord>(&bytes) {
                            if fresh.id == record.id {
                                *record = fresh;
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
                    Err(_) => (),
                }
                true
            });
            self.load_deletions(&root);
            self.refreshed = Some(Instant::now());
        }
        if let Some(events) = &self.events {
            for record in events.try_iter() {
                if root.join("jobs").join(&record.id).join("job.json").exists()
                    && ensure_issue_available(&root, &record.owner, &record.request.key).is_ok()
                {
                    self.records.insert(record.id.clone(), record);
                }
            }
        }
        self.running.retain(|_, running| {
            if running.thread.as_ref().is_some_and(|t| t.is_finished()) {
                if let Some(thread) = running.thread.take() {
                    let _ = thread.join();
                }
                false
            } else {
                true
            }
        });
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
        let job_file = root.join("jobs").join(&id).join("job.json");
        if !job_file.try_exists().map_err(|error| error.to_string())? {
            self.records.remove(&id);
        }
        if let Some(record) = self.records.get(&id) {
            if !request.retry
                || active(&record.status)
                || (matches!(record.status.as_str(), "planned" | "merged")
                    || (record.status == "published"
                        && request.metadata["repair"].as_bool() != Some(true)))
            {
                return Ok(record.clone());
            }
        }
        let lease = Lease::acquire(&root, &id, false)?;
        ensure_issue_available(&root, &owner, &request.key)?;
        match fs::read(&job_file) {
            Ok(bytes) => {
                let fresh: AgentRecord =
                    serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                if matches!(fresh.status.as_str(), "planned" | "merged")
                    || (fresh.status == "published"
                        && request.metadata["repair"].as_bool() != Some(true))
                    || active(&fresh.status)
                    || !request.retry
                {
                    self.records.insert(id.clone(), fresh.clone());
                    return Ok(fresh);
                }
                if fresh.request.assistant != request.assistant
                    || fresh.request.remote != request.remote
                    || fresh.request.branch != request.branch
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
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.records.remove(&id);
                if request.retry {
                    return Err("The job no longer exists".into());
                }
                if root.join("worktrees").join(&id).exists() {
                    return Err("An untracked worktree already exists for this issue; inspect it before starting again".into());
                }
            }
            Err(error) => return Err(error.to_string()),
        }
        let limit = self.environment.max_parallel_tasks.map_or(1, |n| n.get());
        let worker_slot = reserve_worker(&root, limit)?;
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
        let rebase_repair = request.metadata["rebase_repair_pending"] == true;
        let record = AgentRecord {
            id: id.clone(),
            owner,
            workspace,
            worktree: if planning {
                PathBuf::new()
            } else {
                previous_worktree.unwrap_or_else(|| root.join("worktrees").join(&id))
            },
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
            pr_url: previous_pr,
            tree_fingerprint: None,
        };
        save(&root, &record)?;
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
        let thread = thread::Builder::new().spawn(move || {
            let root = job_root;
            let update = |record: &AgentRecord| {
                let _ = save(&root, record);
                let _ = sender.send(record.clone());
                ctx.request_repaint();
            };
            let result = run(
                &root,
                &mut job,
                &manifest,
                &executable,
                &cancelled,
                &update,
                host.as_ref(),
                settings,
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
            let _ = save(&root, &job);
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
                save(&root, &record)?;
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
    pub fn remove(&mut self, id: String) -> Result<(), String> {
        let record = self.records.get(&id).ok_or("Unknown agent job")?;
        if !self.can_delete(record) {
            return Err("Another operation is using this job".into());
        }
        let host = self.host.as_ref().ok_or("Host service is unavailable")?;
        let group = issue_group(record);
        let receiver = host.request(Service::DeleteAgentIssue {
            id,
            group: group.clone(),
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
        let bytes = fs::read(root.join("jobs").join(id).join("job.json"))
            .map_err(|error| format!("Cannot read agent job: {error}"))?;
        let mut record: AgentRecord = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if record.status != existing.status
            || active(&record.status)
            || matches!(record.status.as_str(), "planned" | "merged")
        {
            return Err("Another editor has already claimed or published this job".into());
        }
        match checkpoint {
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
        save(&root, &record)?;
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
                    && record.request.metadata["repair"] != true =>
            {
                ()
            }
            GitOperation::PushRepair {
                remote,
                branch,
                expected,
                ..
            } if record.status == "publishing"
                && remote == &record.request.remote
                && branch == &record.request.branch
                && record.request.metadata["repair"] == true
                && record.request.metadata["expected_head"].as_str() == Some(expected) =>
            {
                ()
            }
            GitOperation::PublishRebased {
                remote,
                branch,
                base,
            } if record.status == "publishing"
                && remote == &record.request.remote
                && branch == &record.request.branch
                && record.request.metadata["base"].as_str() == Some(base.as_str())
                && record.request.metadata["repair"].as_bool() != Some(true) =>
            {
                ()
            }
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
        let reply = self.host.request(self.service(command));
        loop {
            check_session_deadline(cancel, started)?;
            match reply.recv_timeout(Duration::from_millis(100)) {
                Ok(reply) if reply.ok => return Ok(reply.output),
                Ok(reply) => return Err(reply.output),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Shared harness connection closed".into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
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
    update: &impl Fn(&AgentRecord),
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
                update(record);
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
    if let Some(result) = event.result {
        record.result = Some(scrub_result(services::validate(result)?));
    }
    Ok(())
}

fn finish_job(
    record: &mut AgentRecord,
    planning: bool,
    git: &impl Fn(&Path, &[&str]) -> Result<String, String>,
) -> Result<(), String> {
    let result = record
        .result
        .as_ref()
        .ok_or("Assistant did not return a structured result")?;
    if result.status == "ready" && record.request.metadata["rebase_repair_pending"] == true {
        let conflict = rebase_conflict(record)?;
        let git = |args: &[&str]| git(&record.worktree, args);
        check_rebase_worktree(&record.worktree, &record.request.branch, &git)?;
        git(&["merge-base", "--is-ancestor", &conflict.base_commit, "HEAD"])
            .map_err(|_| "The resolved branch must contain the fetched PR base")?;
        record.tree_fingerprint = Some(worktree_fingerprint(&record.worktree)?);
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
        record.tree_fingerprint = Some(worktree_fingerprint(&record.worktree)?);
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

fn check_rebase_worktree(
    worktree: &Path,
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
        let path = worktree.join(git(&["rev-parse", "--git-path", marker])?);
        match fs::symlink_metadata(path) {
            Ok(_) => {
                return Err(format!(
                    "Git operation still in progress ({marker}); worktree retained"
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.to_string()),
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

fn container_worktree(
    runtime: &Runtime,
    record: &AgentRecord,
    host_common: &Path,
) -> Result<PathBuf, String> {
    let container_common = runtime.container_path(host_common)?;
    let parent = host_common.join("focus-agent-worktrees");
    if parent.is_symlink() {
        return Err("Agent worktree parent cannot be a symbolic link".into());
    }
    let path = parent.join(&record.id);
    if path.is_symlink() {
        return Err("Agent worktree cannot be a symbolic link".into());
    }
    let translated = container_common
        .join("focus-agent-worktrees")
        .join(&record.id);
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
    if !path.exists() {
        for mut command in [Command::new("git"), runtime.command("git")] {
            let help = command
                .current_dir(&record.workspace)
                .args(["worktree", "add", "-h"])
                .output()
                .map_err(|error| error.to_string())?;
            if !String::from_utf8_lossy(&help.stdout).contains("--relative-paths")
                && !String::from_utf8_lossy(&help.stderr).contains("--relative-paths")
            {
                return Err("Container worktrees require Git with relative worktree support on the host and in the Dev Container".into());
            }
        }
    }
    if runtime.host_path(&translated)? != path {
        return Err("The container worktree cannot be mapped back to the host repository".into());
    }
    Ok(path)
}

fn prepare_publication_rebase(
    root: &Path,
    record: &mut AgentRecord,
    git: &impl Fn(&Path, &[&str]) -> Result<String, String>,
) -> Result<(), String> {
    let conflict = rebase_conflict(record)?;
    let worktree_git = |args: &[&str]| git(&record.worktree, args);
    check_rebase_worktree(&record.worktree, &record.request.branch, &worktree_git)?;
    let head = worktree_git(&["rev-parse", "HEAD"])?;
    if head == conflict.original_head {
        let expected = record.request.metadata["rebase_repair_fingerprint"]
            .as_str()
            .ok_or("Missing fingerprint for rebase recovery")?;
        if worktree_fingerprint(&record.worktree)? != expected {
            return Err("The worktree changed before conflict resolution".into());
        }
        record.request.metadata["rebase_repair_started"] = serde_json::json!(true);
        save(root, record)?;
        if let Err(error) = worktree_git(&[
            "-c",
            "rebase.updateRefs=false",
            "rebase",
            "--no-autostash",
            &conflict.base_commit,
        ]) {
            if worktree_git(&["ls-files", "--unmerged"])?.is_empty() {
                return Err(format!("Could not prepare conflict resolution: {error}"));
            }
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
    manifest: &Manifest,
    executable: &Path,
    cancel: &AtomicBool,
    update: &impl Fn(&AgentRecord),
    host: Option<&Host>,
    settings: serde_json::Value,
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
    let runtime_file = root
        .join("jobs")
        .join(&record.id)
        .join("session-runtime.json");
    if shared.is_some() && record.session_ids().next().is_some() {
        let saved: Option<Runtime> = match fs::read(&runtime_file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        if saved != runtime {
            return Err("Reconnect the original host workspace or Dev Container to resume the retained session".into());
        }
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
        if let Some(runtime) = &runtime {
            let common = git(
                &record.workspace,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let target = container_worktree(runtime, record, Path::new(&common))?;
            if record.worktree != target {
                if record.worktree.exists() {
                    return Err("The retained worktree is outside this Dev Container; reopen its original runtime before retrying".into());
                }
                if target.exists() {
                    return Err("An untracked container worktree already exists for this issue; inspect it before retrying".into());
                }
                record.worktree = target;
                save(root, record)?;
                update(record);
            }
        }
        if rebase_repair {
            if runtime.is_some() || !record.worktree.is_dir() {
                return Err(
                    "Reconnect the original worktree to resolve the rebase conflicts".into(),
                );
            }
            prepare_publication_rebase(root, record, &git)?;
            break 'prepare;
        }
        if let Some(base) = record.request.metadata["base"].as_str() {
            fetch(host, manifest, record, base, cancel)?;
        }
        fetch(host, manifest, record, &branch, cancel)?;
        if !record.worktree.exists() {
            let reference = format!("{}/{}", record.request.remote, branch);
            let branch_exists = git(
                &record.workspace,
                &["show-ref", "--verify", &format!("refs/heads/{branch}")],
            )
            .is_ok();
            let mut args = vec!["worktree", "add"];
            let container_path;
            let path = if let Some(runtime) = &runtime {
                let relative = record
                    .worktree
                    .strip_prefix(&runtime.host_workspace)
                    .map_err(|_| "Worktree is outside the Dev Container workspace")?;
                container_path = runtime.workspace_folder.join(relative);
                args.push("--relative-paths");
                &container_path
            } else {
                fs::create_dir_all(record.worktree.parent().unwrap())
                    .map_err(|error| error.to_string())?;
                &record.worktree
            };
            let path = path.to_str().ok_or("Unsupported worktree path")?;
            if branch_exists {
                args.extend([path, &branch]);
            } else {
                args.extend(["--track", "-b", &branch, path, &reference]);
            }
            if let Some(runtime) = &runtime {
                let mut command = runtime.command("git");
                command.args(args);
                services::run_cancelled(command, None, None, Some(cancel)).result()?;
                runtime.container_path(&record.worktree)?;
                git(&record.worktree, &["rev-parse", "--show-toplevel"])?;
            } else {
                git(&record.workspace, &args)?;
            }
        } else if git(&record.worktree, &["branch", "--show-current"])? != branch {
            return Err("Existing worktree has a different branch".into());
        }
        if record.request.metadata["repair"].as_bool() == Some(true)
            && record.request.metadata["repair_prepared"].as_bool() != Some(true)
        {
            let expected = record.request.metadata["expected_head"]
                .as_str()
                .ok_or("Missing repair head")?;
            let remote_head = format!("refs/remotes/{}/{branch}", record.request.remote);
            if git(&record.worktree, &["rev-parse", "--verify", &remote_head])? != expected {
                return Err(
                    "Repair stopped: the remote PR branch changed before preparation".into(),
                );
            }
            if git(&record.worktree, &["rev-parse", "HEAD"])? != expected
                || !git(&record.worktree, &["status", "--porcelain"])?.is_empty()
            {
                return Err("Repair stopped: worktree changed since publication".into());
            }
            let base = record.request.metadata["base"]
                .as_str()
                .ok_or("Missing repair base")?;
            let reference = format!("{}/{base}", record.request.remote);
            if let Err(error) = git(
                &record.worktree,
                &["merge", "--no-commit", "--no-ff", &reference],
            ) {
                if git(
                    &record.worktree,
                    &["diff", "--name-only", "--diff-filter=U"],
                )?
                .is_empty()
                {
                    return Err(error);
                }
            }
            record.request.metadata["repair_prepared"] = serde_json::json!(true);
            update(record);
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
        working_directory,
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
    if let Some(session) = shared.as_mut() {
        let (cwd, skill_text) = if let Some(runtime) = &runtime {
            input.writable_roots = input
                .writable_roots
                .iter()
                .filter_map(|path| runtime.container_path(path).ok())
                .collect();
            (runtime.container_path(working_directory)?, Some(skill_text))
        } else {
            (working_directory.clone(), None)
        };
        let mut runtime_state = tempfile::NamedTempFile::new_in(runtime_file.parent().unwrap())
            .map_err(|error| error.to_string())?;
        serde_json::to_writer(&mut runtime_state, &runtime).map_err(|error| error.to_string())?;
        runtime_state
            .persist(&runtime_file)
            .map_err(|error| error.to_string())?;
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
        update(record);
        let result = (|| {
            loop {
                let reply: AgentSessionUpdate = serde_json::from_str(&session.call(
                    AgentSessionCommand::Poll,
                    cancel,
                    started,
                )?)
                .map_err(|error| error.to_string())?;
                for event in reply.events {
                    apply_worker_event(record, event)?;
                    update(record);
                }
                if let Some(result) = reply.finished {
                    session.finished = true;
                    result?;
                    return finish_job(record, planning, &git);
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
            if let Ok(event) = serde_json::from_str::<AgentWorkerEvent>(&line) {
                if sender.send(event).is_err() {
                    break;
                }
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
    update(record);
    let started = Instant::now();
    loop {
        for event in events.try_iter() {
            apply_worker_event(record, event)?;
            update(record);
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
            return finish_job(record, planning, &git);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        Manager,
        Manifest,
        AgentRequest,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let origin = root.join("origin.git");
        command(&root, &["init", "--bare", origin.to_str().unwrap()]).unwrap();
        command(&repo, &["init", "-b", "main"]).unwrap();
        command(&repo, &["config", "user.name", "Agent test"]).unwrap();
        command(&repo, &["config", "user.email", "agent@example.test"]).unwrap();
        fs::write(repo.join("file"), "base").unwrap();
        command(&repo, &["add", "."]).unwrap();
        command(&repo, &["commit", "-m", "initial"]).unwrap();
        command(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .unwrap();
        command(&repo, &["push", "origin", "main:refs/heads/ai/issue-1"]).unwrap();
        let worker = root.join("worker");
        fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"session_id\":\"session-1\"}' '{\"result\":{\"status\":\"ready\",\"summary\":\"fixture complete\",\"tests\":[\"fixture check\"],\"title\":\"Fix\",\"body\":\"Done\"}}'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
        let mut manager = Manager::default();
        manager.load_from(root.join("agents")).unwrap();
        let manifest = Manifest {
            id: "github".into(),
            ..Default::default()
        };
        let request = AgentRequest {
            key: "owner/repo#1".into(),
            assistant: "fixture".into(),
            remote: "origin".into(),
            branch: "ai/issue-1".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "fix".into(),
            },
            skill: "fixture skill".into(),
            metadata: serde_json::json!({"title":"Issue 1"}),
            retry: false,
        };
        (temp, repo, worker, manager, manifest, request)
    }
    fn wait(manager: &mut Manager, id: &str) -> AgentRecord {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            manager.poll();
            let record = manager.records.get(id).unwrap();
            if !active(&record.status) {
                return record.clone();
            }
            assert!(
                Instant::now() < until,
                "Agent did not finish: {}",
                record.message
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn publication_rebase_checkpoint_resumes_the_original_session() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
        let root = manager.root.clone().unwrap();
        let ctx = egui::Context::default();
        for file in ["first", "second"] {
            fs::write(repo.join(file), "original").unwrap();
        }
        command(&repo, &["add", "."]).unwrap();
        command(&repo, &["commit", "-m", "original files"]).unwrap();
        command(&repo, &["push", "origin", "main:refs/heads/ai/issue-1"]).unwrap();
        let job = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request,
                ctx.clone(),
            )
            .unwrap();
        let mut job = wait(&mut manager, &job.id);
        assert_eq!(job.status, "completed");
        for file in ["first", "second"] {
            fs::write(job.worktree.join(file), "agent").unwrap();
            command(&job.worktree, &["add", file]).unwrap();
            command(&job.worktree, &["commit", "-m", file]).unwrap();
            fs::write(repo.join(file), "base").unwrap();
        }
        command(&repo, &["add", "."]).unwrap();
        command(&repo, &["commit", "-m", "advance base"]).unwrap();
        let conflict = focus_addon_sdk::AgentRebaseConflict {
            original_head: command(&job.worktree, &["rev-parse", "HEAD"]).unwrap(),
            base_commit: command(&repo, &["rev-parse", "HEAD"]).unwrap(),
        };
        job.tree_fingerprint = Some(worktree_fingerprint(&job.worktree).unwrap());
        save(&root, &job).unwrap();
        manager.records.insert(job.id.clone(), job.clone());
        manager
            .update(
                "github",
                &job.id,
                "publishing".into(),
                "Publishing".into(),
                None,
                None,
            )
            .unwrap();
        manager
            .update(
                "github",
                &job.id,
                "completed".into(),
                "Waiting for Agents to resolve rebase conflicts".into(),
                None,
                Some(AgentCheckpoint::RebaseConflict {
                    attempt: job.request.metadata["workflow_attempt"].as_u64().unwrap(),
                    conflict: conflict.clone(),
                }),
            )
            .unwrap();
        let mut pending = manager.records[&job.id].clone();
        assert!(!manager.publishing.contains_key(&job.id));
        assert_eq!(pending.request.metadata["rebase_repair_attempts"], 1);
        drop(manager);
        let mut manager = Manager::default();
        manager.load_from(root).unwrap();
        fs::write(
            &worker,
            r#"#!/bin/sh
set -eu
case "$(cat)" in
    *session-1*) ;;
    *) exit 1 ;;
esac
test "$(git diff --name-only --diff-filter=U)" = first
printf 'base and agent' >first
git add first
GIT_EDITOR=true git rebase --continue || test "$(git diff --name-only --diff-filter=U)" = second
printf 'base and agent' >second
git add second
GIT_EDITOR=true git rebase --continue
printf '%s\n' '{"result":{"status":"ready","summary":"Resolved and validated","tests":[],"title":"Fix","body":"Done"}}'
"#,
        ).unwrap();
        pending.request.retry = true;
        manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                pending.request.clone(),
                ctx.clone(),
            )
            .unwrap();
        let done = wait(&mut manager, &job.id);
        assert_eq!(done.status, "completed", "{}", done.message);
        assert!(done.request.metadata["rebase_repair_pending"].is_null());
        assert_eq!(
            done.tree_fingerprint,
            Some(worktree_fingerprint(&done.worktree).unwrap())
        );
        for file in ["first", "second"] {
            assert_eq!(
                fs::read_to_string(done.worktree.join(file)).unwrap(),
                "base and agent"
            );
        }
        assert_eq!(
            command(&done.worktree, &["rev-parse", "HEAD~2"]).unwrap(),
            conflict.base_commit
        );
        let stale = manager
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                pending.request,
                ctx,
            )
            .unwrap();
        assert_eq!(stale.status, "completed");
    }

    #[test]
    fn blocked_planning_retains_sanitized_diagnostic_and_retry_clears_it() {
        let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
        request.session.selection.mode = "plan".into();
        fs::write(&worker, r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"diagnostic":"fatal: read-only file system (api_key=fixture-secret)"}' '{"result":{"status":"blocked","summary":"Repository inspection failed","tests":[],"title":"","body":""}}'
"#).unwrap();
        let ctx = egui::Context::default();
        let record = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                ctx.clone(),
            )
            .unwrap();
        let blocked = wait(&mut manager, &record.id);
        assert_eq!(blocked.status, "blocked");
        assert_eq!(blocked.message, "Repository inspection failed");
        let job_file = manager
            .root
            .as_ref()
            .unwrap()
            .join("jobs")
            .join(&record.id)
            .join("job.json");
        let saved: AgentRecord = serde_json::from_slice(&fs::read(job_file).unwrap()).unwrap();
        assert_eq!(
            saved.diagnostic.as_deref(),
            Some("fatal: read-only file system (api_key=[redacted]")
        );
        fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nexit 1\n").unwrap();
        request.retry = true;
        manager
            .start("github".into(), repo, manifest, worker, request, ctx)
            .unwrap();
        let failed = wait(&mut manager, &record.id);
        assert_eq!(failed.status, "blocked");
        assert!(failed.message.contains("worker exited"));
        assert!(failed.diagnostic.is_none());
    }

    #[test]
    fn deletion_replies_keep_both_jobs_on_failure_and_clear_both_on_success() {
        let (_temp, repo, _worker, mut manager, _manifest, request) = fixture();
        let root = manager.root.clone().unwrap();
        let id = "a".repeat(64);
        let record = AgentRecord {
            id: id.clone(),
            owner: "github".into(),
            workspace: repo,
            worktree: root.join("worktrees").join(&id),
            request,
            status: "published".into(),
            message: "Published".into(),
            session_id: None,
            session_history: vec![],
            diagnostic: None,
            failure: None,
            result: None,
            pr_url: None,
            tree_fingerprint: None,
        };
        save(&root, &record).unwrap();
        let mut plan = record.clone();
        plan.request.key.push_str(":plan");
        plan.id = services::job_id(&plan.owner, &plan.request.key);
        plan.worktree.clear();
        plan.status = "planned".into();
        save(&root, &plan).unwrap();
        let plan_id = plan.id.clone();
        manager.records.insert(plan_id.clone(), plan);
        manager.records.insert(id.clone(), record);
        let (sender, receiver) = mpsc::channel();
        manager
            .removing
            .insert(issue_group(&manager.records[&id]), receiver);
        sender
            .send(focus_addon_sdk::ServiceReply::error(
                "agent",
                "Worktree has local changes",
            ))
            .unwrap();
        manager.poll();
        assert!(manager.records.contains_key(&id));
        assert!(manager.records.contains_key(&plan_id));
        assert!(manager.error.as_ref().unwrap().contains("local changes"));
        let (sender, receiver) = mpsc::channel();
        manager
            .removing
            .insert(issue_group(&manager.records[&id]), receiver);
        sender
            .send(focus_addon_sdk::ServiceReply::success("Issue deleted"))
            .unwrap();
        manager.poll();
        assert!(!manager.records.contains_key(&id));
        assert!(!manager.records.contains_key(&plan_id));
        assert!(!manager.is_removing(&id));
        assert!(manager.error.is_none());
    }

    #[test]
    fn startup_prune_snapshots_github_groups_and_refreshes_deleted_jobs() {
        let (_temp, repo, _worker, manager, _manifest, request) = fixture();
        let root = manager.root.clone().unwrap();
        let implementation = AgentRecord {
            id: services::job_id("github", &request.key),
            owner: "github".into(),
            workspace: repo,
            worktree: PathBuf::new(),
            request,
            status: "merged".into(),
            message: String::new(),
            session_id: None,
            session_history: vec![],
            diagnostic: None,
            failure: None,
            result: None,
            pr_url: None,
            tree_fingerprint: None,
        };
        let mut plan = implementation.clone();
        plan.request.key.push_str(":plan");
        plan.id = services::job_id(&plan.owner, &plan.request.key);
        plan.status = "planned".into();
        let mut other = implementation.clone();
        other.owner = "other".into();
        other.id = services::job_id(&other.owner, &other.request.key);
        for record in [&implementation, &plan, &other] {
            save(&root, record).unwrap();
        }

        let mut restored = Manager::default();
        restored.load_from(root.clone()).unwrap();
        let (group, id) = restored.startup_issues.pop_first().unwrap();
        assert_eq!(group, implementation.id);
        assert!(id == implementation.id || id == plan.id);
        assert!(restored.startup_issues.is_empty());
        restored.poll();

        // A host reply can arrive after another editor has already requeued the issue.
        fs::remove_dir_all(root.join("jobs").join(&plan.id)).unwrap();
        let mut requeued = implementation.clone();
        requeued.status = "blocked".into();
        save(&root, &requeued).unwrap();
        let (sender, receiver) = mpsc::channel();
        restored.pruning = Some((implementation.request.key, receiver));
        sender.send(ServiceReply::success("Issue deleted")).unwrap();
        restored.poll();
        restored.poll();
        assert!(!restored.records.contains_key(&plan.id));
        assert_eq!(restored.records[&implementation.id].status, "blocked");
        assert!(restored.records.contains_key(&other.id));
        assert!(restored.startup_issues.is_empty());
    }

    #[test]
    fn refresh_removes_jobs_deleted_by_another_editor() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
        let record = manager
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &record.id);
        while manager.owns(&done.id) {
            manager.poll();
            thread::sleep(Duration::from_millis(10));
        }
        let root = manager.root.clone().unwrap();
        let mut other = Manager::default();
        other.load_from(root.clone()).unwrap();
        fs::remove_dir_all(root.join("jobs").join(&done.id)).unwrap();
        other.poll();
        assert!(!other.records.contains_key(&done.id));
    }
    #[test]
    fn isolated_jobs_preserve_checkout_and_deduplicate_and_resume() {
        let (temp, repo, worker, mut manager, manifest, mut request) = fixture();
        command(&repo, &["push", "origin", "main"]).unwrap();
        request.metadata["base"] = serde_json::json!("main");
        request.metadata["state"] = serde_json::json!("open");
        let capture = temp.path().join("input.json");
        let script = fs::read_to_string(&worker)
            .unwrap()
            .replace("cat >/dev/null", &format!("cat > '{}'", capture.display()));
        fs::write(&worker, script).unwrap();
        fs::write(repo.join("file"), "unsaved local work").unwrap();
        let record = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        let duplicate = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(record.id, duplicate.id);
        let done = wait(&mut manager, &record.id);
        assert_eq!(done.status, "completed", "{}", done.message);
        assert_eq!(done.session_id.as_deref(), Some("session-1"));
        let input: AgentWorkerInput = serde_json::from_slice(&fs::read(&capture).unwrap()).unwrap();
        assert_eq!(input.session_name.as_deref(), Some("#1 [open] Issue 1"));
        assert_eq!(
            command(&repo, &["branch", "--show-current"]).unwrap(),
            "main"
        );
        assert_eq!(
            fs::read_to_string(repo.join("file")).unwrap(),
            "unsaved local work"
        );
        assert_eq!(
            command(&done.worktree, &["branch", "--show-current"]).unwrap(),
            "ai/issue-1"
        );
        let fingerprint = done.tree_fingerprint.clone();
        fs::write(done.worktree.join("file"), "edited after validation").unwrap();
        assert_ne!(
            Some(worktree_fingerprint(&done.worktree).unwrap()),
            fingerprint
        );
        assert!(
            manager
                .git_workspace("other", &done.id, &GitOperation::Read { args: vec![] })
                .is_err()
        );
        assert!(
            manager
                .git_workspace(
                    "github",
                    &done.id,
                    &GitOperation::Push {
                        remote: "other".into(),
                        branch: done.request.branch.clone()
                    }
                )
                .is_err()
        );
        let publish = |remote: &str, branch: &str, base: &str| GitOperation::PublishRebased {
            remote: remote.into(),
            branch: branch.into(),
            base: base.into(),
        };
        let matching = publish("origin", &done.request.branch, "main");
        assert!(
            manager
                .git_workspace("github", &done.id, &matching)
                .is_err()
        );
        manager
            .update(
                "github",
                &done.id,
                "publishing".into(),
                "claimed".into(),
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            manager
                .git_workspace("github", &done.id, &matching)
                .unwrap(),
            done.worktree
        );
        for mismatch in [
            publish("other", &done.request.branch, "main"),
            publish("origin", "other", "main"),
            publish("origin", &done.request.branch, "other"),
        ] {
            assert!(
                manager
                    .git_workspace("github", &done.id, &mismatch)
                    .is_err()
            );
        }
        manager
            .update(
                "github",
                &done.id,
                "blocked".into(),
                "retry".into(),
                None,
                None,
            )
            .unwrap();
        request.metadata["state"] = serde_json::json!("closed");
        request.retry = true;
        let resumed = manager
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(resumed.session_id, done.session_id);
        assert_eq!(wait(&mut manager, &resumed.id).status, "completed");
        let input: AgentWorkerInput = serde_json::from_slice(&fs::read(&capture).unwrap()).unwrap();
        assert_eq!(input.resume.as_deref(), Some("session-1"));
        assert_eq!(input.session_name, None);
    }
    #[test]
    fn stop_terminates_the_process_group_and_retains_the_worktree() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
        fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nsleep 60\n").unwrap();
        let record = manager
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while manager.records[&record.id].status != "running" {
            manager.poll();
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(10));
        }
        manager.cancel(&record.id);
        let stopped = wait(&mut manager, &record.id);
        assert_eq!(stopped.status, "cancelled");
        assert!(stopped.worktree.is_dir());
    }
    #[test]
    fn interrupted_jobs_are_recovered_and_publication_is_exclusively_claimed() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
        let record = manager
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &record.id);
        while manager.running.contains_key(&done.id) {
            manager.poll();
            thread::sleep(Duration::from_millis(10));
        }
        let root = manager.root.clone().unwrap();
        let mut stale = done.clone();
        stale.status = "running".into();
        save(&root, &stale).unwrap();
        let mut restored = Manager::default();
        restored.load_from(root.clone()).unwrap();
        assert_eq!(restored.records[&done.id].status, "interrupted");
        save(&root, &done).unwrap();
        manager
            .update(
                "github",
                &done.id,
                "publishing".into(),
                "publishing".into(),
                None,
                None,
            )
            .unwrap();
        assert!(
            restored
                .update(
                    "github",
                    &done.id,
                    "publishing".into(),
                    "duplicate".into(),
                    None,
                    None,
                )
                .is_err()
        );
        manager
            .update(
                "github",
                &done.id,
                "published".into(),
                "published".into(),
                Some("https://github.com/owner/repo/pull/2".into()),
                None,
            )
            .unwrap();
        assert!(
            restored
                .update(
                    "github",
                    &done.id,
                    "blocked".into(),
                    "stale".into(),
                    None,
                    None
                )
                .is_err()
        );
    }
    #[test]
    fn automatic_recovery_resumes_the_recorded_plan_once() {
        let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
        request.session.selection.mode = "plan".into();
        fs::write(&worker, r#"#!/bin/sh
cat >/dev/null
printf '%s
' '{"session_id":"session-1"}' '{"result":{"status":"blocked","summary":"Usage limit exceeded","tests":[],"title":"","body":""}}'
exit 1
"#).unwrap();
        let initial = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request,
                egui::Context::default(),
            )
            .unwrap();
        let blocked = wait(&mut manager, &initial.id);
        assert_eq!(blocked.failure, Some(AgentFailure::Quota));
        let root = manager.root.clone().unwrap();
        drop(manager);
        let mut manager = Manager::default();
        manager.load_from(root.clone()).unwrap();
        fs::write(
            &worker,
            r#"#!/bin/sh
cat >recovery-input
printf '%s
' '{"result":{"status":"ready","summary":"Recovered","tests":[],"title":"Fix","body":"Plan"}}'
"#,
        )
        .unwrap();
        let mut request = blocked.request.clone();
        request.retry = true;
        request.metadata["auto_resume_attempt"] =
            serde_json::json!(crate::recovery::attempt(&blocked));
        let resumed = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &resumed.id);
        assert_eq!(done.status, "completed");
        assert_eq!(done.failure, None);
        let input: AgentWorkerInput =
            serde_json::from_slice(&fs::read(repo.join("recovery-input")).unwrap()).unwrap();
        assert_eq!(input.resume.as_deref(), Some("session-1"));
        let mut restarted = Manager::default();
        restarted.load_from(root).unwrap();
        let stale = restarted
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(stale.status, "completed");
        assert_eq!(
            crate::recovery::attempt(&stale),
            crate::recovery::attempt(&resumed)
        );
    }

    #[test]
    fn github_reply_resumes_the_recorded_plan_once_after_restart() {
        let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
        request.session.selection.mode = "plan".into();
        let initial = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request,
                egui::Context::default(),
            )
            .unwrap();
        let mut waiting = wait(&mut manager, &initial.id);
        let attempt = waiting.request.metadata["workflow_attempt"]
            .as_u64()
            .unwrap();
        waiting.status = "needs_input".into();
        waiting.result.as_mut().unwrap().status = "needs_input".into();
        let root = manager.root.clone().unwrap();
        save(&root, &waiting).unwrap();
        manager.records.insert(waiting.id.clone(), waiting.clone());
        let update = |manager: &mut Manager, status: &str, checkpoint| {
            manager.update(
                "github",
                &waiting.id,
                status.into(),
                status.into(),
                None,
                Some(checkpoint),
            )
        };
        update(
            &mut manager,
            "publishing",
            AgentCheckpoint::ClaimQuestion { attempt },
        )
        .unwrap();
        update(
            &mut manager,
            "needs_input",
            AgentCheckpoint::Question { attempt, id: 20 },
        )
        .unwrap();
        update(
            &mut manager,
            "needs_input",
            AgentCheckpoint::Reply {
                attempt,
                question_id: 20,
                id: 23,
                body: "Support Linux".into(),
            },
        )
        .unwrap();
        assert!(
            update(
                &mut manager,
                "needs_input",
                AgentCheckpoint::Reply {
                    attempt,
                    question_id: 20,
                    id: 24,
                    body: "Do something else".into(),
                }
            )
            .is_err()
        );

        let mut manager = Manager::default();
        manager.load_from(root.clone()).unwrap();
        let mut request = manager.records[&waiting.id].request.clone();
        request.retry = true;
        request.metadata["resume_reply_id"] = serde_json::json!(23);
        let resumed = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(resumed.id, waiting.id);
        assert_eq!(resumed.session_id, waiting.session_id);
        assert!(resumed.request.session.prompt.ends_with("Support Linux"));
        assert!(resumed.request.metadata["workflow_reply"].is_null());
        assert_eq!(resumed.request.metadata["workflow_resumed_from"], 23);
        let done = wait(&mut manager, &resumed.id);
        assert_eq!(done.status, "completed");

        let mut restarted = Manager::default();
        restarted.load_from(root).unwrap();
        let duplicate = restarted
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(duplicate.status, "completed");
        assert_eq!(
            duplicate.request.metadata["workflow_attempt"],
            resumed.request.metadata["workflow_attempt"]
        );
        assert!(
            duplicate.request.metadata["workflow_attempt"]
                .as_u64()
                .unwrap()
                > attempt
        );
    }

    #[test]
    fn planning_uses_existing_checkout_without_creating_or_fetching_a_branch() {
        let (temp, repo, worker, mut manager, manifest, mut request) = fixture();
        fs::write(repo.join("file"), "user edits").unwrap();
        request.session.selection.mode = "plan".into();
        request.branch.clear();
        request.remote = "nonexistent".into();
        request.key.push_str(":plan");
        request.metadata =
            serde_json::json!({"state": "open", "title": format!("  {}  ", "é".repeat(49))});
        let capture = temp.path().join("input.json");
        let script = fs::read_to_string(&worker)
            .unwrap()
            .replace("cat >/dev/null", &format!("cat > '{}'", capture.display()));
        fs::write(&worker, script).unwrap();
        let record = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &record.id);
        assert_eq!(done.status, "completed", "{}", done.message);
        assert!(done.worktree.as_os_str().is_empty());
        assert!(!temp.path().join("agents/worktrees").exists());
        assert!(done.tree_fingerprint.is_none());
        let input: AgentWorkerInput = serde_json::from_slice(&fs::read(capture).unwrap()).unwrap();
        assert_eq!(input.session.selection.mode, "plan");
        assert_eq!(
            input.session_name,
            Some(format!("#1 [open] {}…", "é".repeat(47)))
        );
        assert_eq!(
            command(&repo, &["branch", "--show-current"]).unwrap(),
            "main"
        );
        assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "user edits");
    }
    #[test]
    fn queue_lease_serializes_different_issues_across_editor_instances() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
        let mut second = Manager::default();
        second.load_from(manager.root.clone().unwrap()).unwrap();
        fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nsleep 60\n").unwrap();
        let running = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        let mut another = request;
        another.key.push_str("-other");
        another.session.selection.mode = "plan".into();
        assert!(
            second
                .start(
                    "github".into(),
                    repo,
                    manifest,
                    worker,
                    another,
                    egui::Context::default()
                )
                .is_err()
        );
        assert!(second.records.is_empty());
        manager.cancel(&running.id);
        assert_eq!(wait(&mut manager, &running.id).status, "cancelled");
    }
    #[test]
    fn live_limit_changes_preserve_active_jobs_and_release_their_own_slots() {
        let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
        request.session.selection.mode = "plan".into();
        fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nsleep 60\n").unwrap();
        let mut start = |manager: &mut Manager, key: &str| {
            request.key = key.into();
            manager.start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
        };
        let first = start(&mut manager, "first").unwrap();
        assert!(start(&mut manager, "second").is_err());
        manager.environment.max_parallel_tasks = std::num::NonZeroUsize::new(2);
        let second = start(&mut manager, "second").unwrap();
        assert!(start(&mut manager, "third").is_err());

        manager.environment.max_parallel_tasks = std::num::NonZeroUsize::new(1);
        assert!(start(&mut manager, "third").is_err());
        manager.cancel(&second.id);
        assert_eq!(wait(&mut manager, &second.id).status, "cancelled");
        assert!(active(&manager.records[&first.id].status));
        assert!(start(&mut manager, "third").is_err());

        manager.cancel(&first.id);
        assert_eq!(wait(&mut manager, &first.id).status, "cancelled");
        let third = start(&mut manager, "third").unwrap();
        manager.cancel(&third.id);
        assert_eq!(wait(&mut manager, &third.id).status, "cancelled");
    }

    #[test]
    fn worker_slots_are_shared_across_editors_after_decreasing_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let first = reserve_worker(root.path(), 2).unwrap();
        let second = reserve_worker(root.path(), 2).unwrap();
        drop(first);
        assert!(reserve_worker(root.path(), 1).is_err());
        drop(second);
        assert!(reserve_worker(root.path(), 1).is_ok());
    }

    #[test]
    fn failed_worker_launch_returns_its_slot() {
        let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
        request.session.selection.mode = "plan".into();
        let failed = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.with_extension("missing"),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(wait(&mut manager, &failed.id).status, "blocked");
        request.key.push_str("-next");
        let next = manager
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(wait(&mut manager, &next.id).status, "completed");
    }

    #[test]
    fn cleanup_requires_the_publication_claim() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
        let record = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &record.id);
        let expected = command(&done.worktree, &["rev-parse", "HEAD"]).unwrap();
        let operation = GitOperation::RemoveWorktree {
            expected: expected.clone(),
        };
        assert!(
            manager
                .git_workspace("github", &done.id, &operation)
                .is_err()
        );
        assert!(done.worktree.exists());
        assert_eq!(
            command(&repo, &["branch", "--show-current"]).unwrap(),
            "main"
        );
    }

    #[test]
    fn repair_keeps_the_original_workspace_and_pr_after_workspace_switch() {
        let (temp, repo, worker, mut manager, manifest, request) = fixture();
        let record = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &record.id);
        while manager.running.contains_key(&done.id) {
            manager.poll();
            thread::sleep(Duration::from_millis(10));
        }
        manager
            .update(
                "github",
                &record.id,
                "published".into(),
                "published".into(),
                Some("pr-url".into()),
                None,
            )
            .unwrap();
        let mut request = request;
        request.retry = true;
        request.metadata["repair"] = serde_json::json!(true);
        request.metadata["repair_prepared"] = serde_json::json!(true);
        let unrelated = temp.path().join("other-workspace");
        fs::create_dir(&unrelated).unwrap();
        let repair = manager
            .start(
                "github".into(),
                unrelated,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        assert_eq!(repair.workspace, repo);
        assert_eq!(repair.pr_url.as_deref(), Some("pr-url"));
        assert_eq!(wait(&mut manager, &repair.id).status, "completed");
    }
    #[test]
    fn adopted_repair_prepares_the_pr_branches_and_retains_its_link() {
        let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
        let head = command(&repo, &["rev-parse", "HEAD"]).unwrap();
        command(
            &repo,
            &["push", "origin", "HEAD:refs/heads/contributor-fix"],
        )
        .unwrap();
        fs::write(repo.join("release.txt"), "base update").unwrap();
        command(&repo, &["add", "release.txt"]).unwrap();
        command(&repo, &["commit", "-m", "release update"]).unwrap();
        command(&repo, &["push", "origin", "HEAD:refs/heads/release"]).unwrap();
        let base = command(&repo, &["rev-parse", "HEAD"]).unwrap();
        request.branch = "contributor-fix".into();
        request.metadata = serde_json::json!({
            "base":"release","repair":true,"expected_head":head,
            "pr_url":"https://github.com/owner/repo/pull/42"
        });
        let started = manager
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &started.id);
        assert_eq!(done.status, "completed", "{}", done.message);
        assert_eq!(
            done.pr_url.as_deref(),
            Some("https://github.com/owner/repo/pull/42")
        );
        assert_eq!(
            command(&done.worktree, &["rev-parse", "HEAD"]).unwrap(),
            head
        );
        assert_eq!(
            command(&done.worktree, &["rev-parse", "MERGE_HEAD"]).unwrap(),
            base
        );
    }

    #[test]
    fn repair_merges_the_latest_base_and_publishes_a_resolved_merge_commit() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
        let record = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker.clone(),
                request.clone(),
                egui::Context::default(),
            )
            .unwrap();
        let done = wait(&mut manager, &record.id);
        while manager.running.contains_key(&done.id) {
            manager.poll();
            thread::sleep(Duration::from_millis(10));
        }
        fs::write(done.worktree.join("file"), "issue change\n").unwrap();
        command(&done.worktree, &["add", "file"]).unwrap();
        command(&done.worktree, &["commit", "-m", "issue change"]).unwrap();
        command(&done.worktree, &["push", "origin", "HEAD"]).unwrap();
        let head = command(&done.worktree, &["rev-parse", "HEAD"]).unwrap();
        fs::write(repo.join("file"), "base change\n").unwrap();
        command(&repo, &["add", "file"]).unwrap();
        command(&repo, &["commit", "-m", "base change"]).unwrap();
        command(&repo, &["push", "origin", "main"]).unwrap();
        manager
            .update(
                "github",
                &record.id,
                "published".into(),
                "published".into(),
                Some("pr-url".into()),
                None,
            )
            .unwrap();
        let script = fs::read_to_string(&worker).unwrap().replace(
            "cat >/dev/null",
            "cat >/dev/null\ntest -n \"$(git ls-files -u)\" || exit 7\nprintf 'issue change\\n' > file",
        );
        fs::write(&worker, script).unwrap();
        let mut request = request;
        request.retry = true;
        request.metadata["base"] = serde_json::json!("main");
        request.metadata["repair"] = serde_json::json!(true);
        request.metadata["expected_head"] = serde_json::json!(head);
        let repair = manager
            .start(
                "github".into(),
                repo.clone(),
                manifest.clone(),
                worker,
                request,
                egui::Context::default(),
            )
            .unwrap();
        let repaired = wait(&mut manager, &repair.id);
        assert_eq!(repaired.status, "completed", "{}", repaired.message);
        assert_eq!(repaired.request.metadata["repair_prepared"], true);
        assert_eq!(
            fs::read_to_string(repaired.worktree.join("file")).unwrap(),
            "issue change\n"
        );
        assert_eq!(
            Some(worktree_fingerprint(&repaired.worktree).unwrap()),
            repaired.tree_fingerprint
        );
        command(&repaired.worktree, &["add", "--all"]).unwrap();
        command(&repaired.worktree, &["commit", "-m", "Resolve conflict"]).unwrap();
        assert_eq!(
            command(
                &repaired.worktree,
                &["rev-list", "--parents", "-n", "1", "HEAD"]
            )
            .unwrap()
            .split_whitespace()
            .count(),
            3
        );
        assert_eq!(
            fs::read_to_string(repo.join("file")).unwrap(),
            "base change\n"
        );
        assert_eq!(
            command(&repo, &["branch", "--show-current"]).unwrap(),
            "main"
        );
    }
}

fn fetch(
    host: Option<&Host>,
    manifest: &Manifest,
    job: &AgentRecord,
    branch: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Cancelled".into());
    }
    if let Some(host) = host {
        let reply = host.request(Service::AgentFetch {
            owner: manifest.id.clone(),
            workspace: job.workspace.clone(),
            remote: job.request.remote.clone(),
            branch: branch.into(),
            job_id: Some(job.id.clone()),
        });
        let mut cancelling = false;
        loop {
            if !cancelling && cancel.load(Ordering::SeqCst) {
                host.request(Service::CancelAgentFetch {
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
