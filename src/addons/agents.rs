//! Editor-owned background jobs. Providers implement the worker protocol in their addon.
use super::{Addons, Task, packages::Lease, services};
use eframe::egui;
use focus_addon_sdk::{
    AgentRecord, AgentRequest, AgentWorkerEvent, AgentWorkerInput, GitOperation, Manifest, Service,
    ServiceReply,
};
use sha2::{Digest, Sha256};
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
    time::{Duration, Instant},
};

/// Hash the files Git would publish, without following symlinks or staging changes.
pub(in crate::addons) fn worktree_fingerprint(workspace: &Path) -> Result<String, String> {
    use std::{
        io::Read,
        os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    };
    let output = Command::new("git")
        .current_dir(workspace)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("Cannot inspect files before publication".into());
    }
    let mut names: Vec<_> = output
        .stdout
        .split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    let mut hash = Sha256::new();
    for name in names {
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        let path = workspace.join(std::ffi::OsStr::from_bytes(name));
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                hash.update(metadata.permissions().mode().to_le_bytes());
                if metadata.file_type().is_symlink() {
                    hash.update(b"link");
                    hash.update(
                        fs::read_link(path)
                            .map_err(|e| e.to_string())?
                            .as_os_str()
                            .as_bytes(),
                    );
                } else if metadata.is_file() {
                    hash.update(b"file");
                    hash.update(metadata.len().to_le_bytes());
                    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
                    let mut buffer = [0; 65536];
                    loop {
                        let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
                        if count == 0 {
                            break;
                        }
                        hash.update(&buffer[..count]);
                    }
                } else {
                    return Err(
                        "Agent worktree contains an unsupported directory/submodule entry".into(),
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => hash.update(b"deleted"),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn active(status: &str) -> bool {
    matches!(status, "preparing" | "running")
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
fn save(root: &Path, record: &AgentRecord) -> Result<(), String> {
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

fn remove_published(root: &Path, id: &str, workspace: Option<&Path>) -> Result<(), String> {
    let _lease = Lease::acquire(root, id, false)?;
    let directory = root.join("jobs").join(id);
    let record: AgentRecord =
        serde_json::from_slice(&fs::read(directory.join("job.json")).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if record.id != id || record.status != "published" {
        return Err("Only published jobs can be removed".into());
    }
    if id.len() != 64
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || record.worktree != root.join("worktrees").join(id)
        || record
            .worktree
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        || root
            .join("worktrees")
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("Invalid agent worktree path".into());
    }
    // Git and the editor registry use canonical paths (notably /private/var on macOS).
    // Resolve the root rather than the worktree so retries also work after removal.
    let worktree = root
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join("worktrees")
        .join(id);
    if workspace.is_some_and(|path| path.starts_with(&worktree))
        || crate::browser::registry::records()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|editor| {
                editor
                    .workspace
                    .as_ref()
                    .is_some_and(|path| path.starts_with(&worktree))
            })
    {
        return Err("Close editors using this worktree before removing the job; save any unsaved changes first".into());
    }
    let _repository = crate::repository_jobs::acquire(&record.workspace)?;
    let _worktree = if worktree.exists() {
        Some(crate::repository_jobs::acquire(&worktree)?)
    } else {
        None
    };
    let git = |args: &[&str]| -> Result<String, String> {
        let mut command = Command::new("git");
        command.current_dir(&record.workspace).args(args);
        services::run_cancelled(command, None, None, None).result()
    };
    let path = worktree.to_str().ok_or("Unsupported worktree path")?;
    let registered = git(&["worktree", "list", "--porcelain", "-z"])?
        .split('\0')
        .any(|field| field.strip_prefix("worktree ") == Some(path));
    if registered {
        // Never force removal: Git protects local changes and locked worktrees.
        git(&["worktree", "remove", "--", path])?;
    } else if worktree.exists() {
        return Err("The job path is no longer a registered Git worktree; inspect it before removing this job".into());
    }
    crate::workspaces::forget(&worktree).map_err(|e| e.to_string())?;
    fs::remove_dir_all(directory).map_err(|e| e.to_string())?;
    Ok(())
}

struct Running {
    cancel: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
#[derive(Default)]
pub(super) struct Manager {
    root: Option<PathBuf>,
    pub records: BTreeMap<String, AgentRecord>,
    running: BTreeMap<String, Running>,
    events: Option<mpsc::Receiver<AgentRecord>>,
    sender: Option<mpsc::Sender<AgentRecord>>,
    error: Option<String>,
    publishing: BTreeMap<String, Lease>,
    refreshed: Option<Instant>,
    notes: BTreeMap<String, String>,
    show_finished: bool,
    pending_remove: Option<String>,
    removing: BTreeMap<String, mpsc::Receiver<Result<(), String>>>,
}
impl Manager {
    fn load(&mut self) -> Result<PathBuf, String> {
        if let Some(root) = &self.root {
            return Ok(root.clone());
        }
        self.load_from(crate::app_paths::agents().map_err(|e| e.to_string())?)
    }
    fn load_from(&mut self, root: PathBuf) -> Result<PathBuf, String> {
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
        let (sender, events) = mpsc::channel();
        self.sender = Some(sender);
        self.events = Some(events);
        self.root = Some(root.clone());
        Ok(root)
    }
    pub fn poll(&mut self) {
        if self.root.is_none() {
            return;
        }
        self.removing
            .retain(|id, receiver| match receiver.try_recv() {
                Ok(Ok(())) => {
                    self.records.remove(id);
                    self.notes.remove(id);
                    self.error = None;
                    false
                }
                Ok(Err(error)) => {
                    self.error = Some(services::scrub(&error, None));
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
            if let Some(root) = &self.root {
                self.records.retain(|id, record| {
                    if self.running.contains_key(id)
                        || self.publishing.contains_key(id)
                        || self.removing.contains_key(id)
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
            }
            self.refreshed = Some(Instant::now());
        }
        if let Some(events) = &self.events {
            for record in events.try_iter() {
                self.records.insert(record.id.clone(), record);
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
    }
    fn start(
        &mut self,
        owner: String,
        workspace: PathBuf,
        manifest: Manifest,
        executable: PathBuf,
        request: AgentRequest,
        ctx: egui::Context,
    ) -> Result<AgentRecord, String> {
        let root = self.load()?;
        let mut workspace = workspace;
        let id: String = Sha256::digest(format!("{owner}:{}", request.key))
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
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
        if self.records.values().any(|r| active(&r.status)) {
            return Err(
                "Another background issue agent is running; waiting for its completion".into(),
            );
        }
        // Serialize planning and implementation across editor instances, not just per issue.
        let queue_lease = Lease::acquire(&root, "issue-queue", false)?;
        if !self.records.contains_key(&id) && root.join("worktrees").join(&id).exists() {
            return Err("An untracked worktree already exists for this issue; inspect it before starting again".into());
        }
        let lease = Lease::acquire(&root, &id, false)?;
        if let Ok(bytes) = fs::read(root.join("jobs").join(&id).join("job.json")) {
            let fresh: AgentRecord = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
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
            workspace = fresh.workspace.clone();
            self.records.insert(id.clone(), fresh);
        }
        let workspace = workspace.canonicalize().map_err(|e| e.to_string())?;
        let previous_session = self.records.get(&id).and_then(|r| r.session_id.clone());
        let previous_pr = self.records.get(&id).and_then(|r| r.pr_url.clone());
        let planning = request.session.selection.mode == "plan";
        let record = AgentRecord {
            id: id.clone(),
            owner,
            workspace,
            worktree: if planning {
                PathBuf::new()
            } else {
                root.join("worktrees").join(&id)
            },
            request,
            status: "preparing".into(),
            message: if planning {
                "Preparing read-only plan"
            } else {
                "Preparing isolated worktree"
            }
            .into(),
            session_id: previous_session,
            result: None,
            pr_url: previous_pr,
            tree_fingerprint: None,
        };
        save(&root, &record)?;
        self.records.insert(id.clone(), record.clone());
        let mut job = record.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let sender = self.sender.as_ref().unwrap().clone();
        let thread = thread::spawn(move || {
            let _lease = lease;
            let _queue_lease = queue_lease;
            let update = |record: &AgentRecord| {
                let _ = save(&root, record);
                let _ = sender.send(record.clone());
                ctx.request_repaint();
            };
            let result = run(&root, &mut job, &manifest, &executable, &cancelled, &update);
            if let Err(error) = result {
                job.status = if cancelled.load(Ordering::SeqCst) {
                    "cancelled"
                } else {
                    "blocked"
                }
                .into();
                job.message = services::scrub(&error, None);
            }
            update(&job);
        });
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
    fn remove(
        &mut self,
        id: String,
        workspace: Option<PathBuf>,
        ctx: egui::Context,
    ) -> Result<(), String> {
        if self.removing.contains_key(&id)
            || self.running.contains_key(&id)
            || self.publishing.contains_key(&id)
        {
            return Err("Another operation is using this job".into());
        }
        let root = self.load()?;
        let (sender, receiver) = mpsc::channel();
        self.removing.insert(id.clone(), receiver);
        thread::spawn(move || {
            let result = remove_published(&root, &id, workspace.as_deref());
            let _ = sender.send(result);
            ctx.request_repaint();
        });
        Ok(())
    }
    pub fn update(
        &mut self,
        owner: &str,
        id: &str,
        status: String,
        message: String,
        pr_url: Option<String>,
    ) -> Result<(), String> {
        let root = self.load()?;
        let existing = self
            .records
            .get(id)
            .filter(|r| r.owner == owner)
            .ok_or("Unknown agent job")?;
        if active(&existing.status) || matches!(existing.status.as_str(), "planned" | "merged") {
            return Err("This agent is active or already published".into());
        }
        if !self.publishing.contains_key(id) {
            let lease = Lease::acquire(&root, id, false)?;
            if let Ok(bytes) = fs::read(root.join("jobs").join(id).join("job.json")) {
                let fresh: AgentRecord =
                    serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                if fresh.status != existing.status
                    || matches!(fresh.status.as_str(), "planned" | "merged")
                    || active(&fresh.status)
                {
                    return Err("Another editor has already claimed or published this job".into());
                }
            }
            self.publishing.insert(id.into(), lease);
        }
        let record = self
            .records
            .get_mut(id)
            .filter(|r| r.owner == owner)
            .ok_or("Unknown agent job")?;
        if active(&record.status)
            || !matches!(
                status.as_str(),
                "publishing" | "published" | "planned" | "merging" | "merged" | "blocked"
            )
        {
            return Err("Invalid agent state transition".into());
        }
        record.status = status;
        record.message = message;
        record.pr_url = pr_url;
        save(&root, record)?;
        if !matches!(record.status.as_str(), "publishing" | "merging") {
            self.publishing.remove(id);
        }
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
                if remote == &record.request.remote && branch == &record.request.branch =>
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

/// Always reap the worker and any children inheriting its process group, including on early errors.
struct Worker(std::process::Child);
impl std::ops::Deref for Worker {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for Worker {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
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

fn run(
    root: &Path,
    record: &mut AgentRecord,
    manifest: &Manifest,
    executable: &Path,
    cancel: &AtomicBool,
    update: &impl Fn(&AgentRecord),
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
    let planning = record.request.session.selection.mode == "plan";
    let branch = &record.request.branch;
    if !planning {
        git(&record.workspace, &["check-ref-format", "--branch", branch])?;
        if let Some(base) = record.request.metadata["base"].as_str() {
            services::git::fetch_agent(
                manifest,
                &record.workspace,
                &record.request.remote,
                base,
                cancel,
            )?;
        }
        services::git::fetch_agent(
            manifest,
            &record.workspace,
            &record.request.remote,
            branch,
            cancel,
        )?;
        if !record.worktree.exists() {
            fs::create_dir_all(record.worktree.parent().unwrap()).map_err(|e| e.to_string())?;
            let _repository = crate::repository_jobs::acquire(&record.workspace)?;
            let reference = format!("{}/{}", record.request.remote, branch);
            let path = record
                .worktree
                .to_str()
                .ok_or("Unsupported worktree path")?;
            if git(
                &record.workspace,
                &["show-ref", "--verify", &format!("refs/heads/{branch}")],
            )
            .is_ok()
            {
                git(&record.workspace, &["worktree", "add", path, branch])?;
            } else {
                git(
                    &record.workspace,
                    &["worktree", "add", "--track", "-b", branch, path, &reference],
                )?;
            }
        } else if git(&record.worktree, &["branch", "--show-current"])? != *branch {
            return Err("Existing worktree has a different branch".into());
        }
        if record.request.metadata["repair"].as_bool() == Some(true)
            && record.request.metadata["repair_prepared"].as_bool() != Some(true)
        {
            let _repository = crate::repository_jobs::acquire(&record.worktree)?;
            let expected = record.request.metadata["expected_head"]
                .as_str()
                .ok_or("Missing repair head")?;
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
    fs::write(&skill, &record.request.skill).map_err(|e| e.to_string())?;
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
    let input = AgentWorkerInput {
        resume: record.session_id.clone(),
        directory: directory.clone(),
        writable_roots: roots,
        skill,
        session: record.request.session.clone(),
    };
    let mut command = Command::new(executable);
    command
        .arg("--agent-worker")
        .current_dir(working_directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = Worker(
        command
            .spawn()
            .map_err(|e| format!("Cannot start assistant worker: {e}"))?,
    );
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
    record.message = if planning {
        "Planning issue in read-only mode"
    } else {
        "Coding and testing in isolated worktree"
    }
    .into();
    update(record);
    let started = Instant::now();
    loop {
        for event in events.try_iter() {
            if let Some(message) = event.message {
                record.message = services::scrub(&message, None).chars().take(8192).collect();
            }
            if let Some(session) = event.session_id {
                record.session_id = Some(session);
            }
            if let Some(result) = event.result {
                record.result = Some(scrub_result(result));
            }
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
                if let Some(session) = event.session_id {
                    record.session_id = Some(session);
                }
                if let Some(result) = event.result {
                    record.result = Some(scrub_result(result));
                }
            }
            if !status.success() {
                if let Some(result) = &record.result {
                    return Err(result.summary.clone());
                }
                return Err(format!(
                    "Assistant worker exited with {status}; inspect the retained worktree and session"
                ));
            }
            let result = record
                .result
                .as_ref()
                .ok_or("Assistant did not return a structured result")?;
            record.status = match result.status.as_str() {
                "ready" => "completed",
                "needs_input" => "needs_input",
                _ => "blocked",
            }
            .into();
            record.message = services::scrub(&result.summary, None);
            if record.status == "completed" && !planning {
                record.tree_fingerprint = Some(worktree_fingerprint(&record.worktree)?);
            }
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

impl Addons {
    pub(super) fn agent_service(&mut self, task: Task, ctx: &egui::Context) {
        let result = (|| -> Result<String, String> {
            let source = self
                .entries
                .iter()
                .find(|a| a.manifest.id == task.addon && a.incarnation == task.process_generation)
                .ok_or("Addon is no longer available")?;
            match task.call.service.clone() {
                Service::Agents => {
                    self.agents.load()?;
                    self.agents.poll();
                    serde_json::to_string(&self.agents.records.values().collect::<Vec<_>>())
                        .map_err(|e| e.to_string())
                }
                Service::StartAgent { request } => {
                    let provider = self
                        .entries
                        .iter()
                        .find(|a| {
                            a.manifest.id == request.assistant
                                && a.enabled
                                && a.manifest.background_agents
                        })
                        .ok_or(
                            "Enable an assistant addon with background worker support (Codex)",
                        )?;
                    let executable = provider.directory.join(&provider.manifest.executable);
                    let workspace = self
                        .context
                        .workspace
                        .clone()
                        .ok_or("Open a workspace first")?;
                    serde_json::to_string(&self.agents.start(
                        task.addon.clone(),
                        workspace,
                        source.manifest.clone(),
                        executable,
                        request,
                        ctx.clone(),
                    )?)
                    .map_err(|e| e.to_string())
                }
                Service::AgentUpdate {
                    id,
                    status,
                    message,
                    pr_url,
                } => {
                    self.agents
                        .update(&task.addon, &id, status, message, pr_url)?;
                    Ok("Updated".into())
                }
                _ => Err("Unsupported agent service".into()),
            }
        })();
        self.respond(
            task,
            result
                .map(ServiceReply::success)
                .unwrap_or_else(|e| ServiceReply::error("agent", e)),
        );
    }
    /// All jobs launched by this editor plus retained jobs, across workspace changes.
    pub fn agents_ui(&mut self, ui: &mut egui::Ui) -> Option<PathBuf> {
        if let Err(error) = self.agents.load() {
            self.agents.error = Some(error);
        }
        self.agents.poll();
        ui.heading("Agents");
        if let Some(error) = &self.agents.error {
            ui.label(error);
        }
        ui.label("Host worktree agents · one at a time");
        ui.checkbox(&mut self.agents.show_finished, "Show finished jobs");
        let mut open = None;
        let mut cancel = None;
        let mut retry = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut records:Vec<_>=self.agents.records.values().filter(|r| self.agents.show_finished || !matches!(r.status.as_str(), "published" | "merged")).collect();
            records.sort_by_key(|r| !active(&r.status));
            for record in records {
                ui.separator();
                ui.strong(record.request.metadata["title"].as_str().unwrap_or(&record.request.key));
                ui.label(format!("{} · {}", record.request.assistant, record.status));
                ui.label(&record.message);
                ui.label(format!("Branch: {}", record.request.branch));
                if record.request.session.selection.mode == "plan" { ui.label("Planning · no worktree"); } else { ui.label("Worktree:"); ui.monospace(record.worktree.display().to_string()); }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Copy path").clicked() { ui.ctx().copy_text(record.worktree.display().to_string()); }
                    if ui.add_enabled(!self.agents.removing.contains_key(&record.id) && record.worktree.is_dir(), egui::Button::new("Open worktree")).clicked() { open = Some(record.worktree.clone()); }
                    if active(&record.status) && self.agents.running.contains_key(&record.id) && ui.button("Stop").clicked() { cancel = Some(record.id.clone()); }
                    if record.status == "published" {
                        if self.agents.removing.contains_key(&record.id) {
                            ui.spinner(); ui.label("Removing job…");
                        } else if ui.button("Remove job").clicked() {
                            self.agents.pending_remove = Some(record.id.clone());
                        }
                    }
                });
                if active(&record.status) && !self.agents.running.contains_key(&record.id) { ui.label("Running in another editor instance"); }
                if matches!(record.status.as_str(), "blocked" | "needs_input" | "interrupted" | "cancelled") {
                    if record.result.as_ref().is_none_or(|r| r.status != "ready") {
                        ui.label("Additional instructions for retry (optional)");
                        ui.text_edit_multiline(self.agents.notes.entry(record.id.clone()).or_default());
                    }
                    if ui.button("Retry / resume").clicked() { retry = Some(record.clone()); }
                    if record.result.as_ref().is_some_and(|r|r.status=="ready") && ui.button("Re-run coding and checks").clicked() {
                        let mut record=record.clone();record.result=None;record.request.session.prompt.push_str("\n\nRevalidate the current worktree and rerun relevant checks before returning ready.");retry=Some(record);
                    }
                }
                if let Some(session) = &record.session_id { ui.label(format!("Session: {session}")); }
                if let Some(url) = &record.pr_url { ui.hyperlink_to("Open pull request", url); }
                if let Some(result) = &record.result { ui.collapsing("Result and validation", |ui| { ui.label(&result.summary); for test in &result.tests { ui.label(test); } }); }
            }
            ui.separator(); ui.strong("Foreground assistants");
            for addon in &self.entries {
                if let Some((_, _, caps)) = self.assistants.capabilities.get(&addon.manifest.id) {
                    ui.label(format!("{} · {}", addon.manifest.name, caps.status));
                }
            }
            if self.agents.records.is_empty() { ui.label("Label an issue ai:ready in an enabled GitHub queue, or start an isolated issue agent from its details."); }
        });
        if let Some(id) = cancel {
            self.agents.cancel(&id);
        }
        if let Some(id) = self.agents.pending_remove.clone() {
            let mut confirm = false;
            let mut dismiss = false;
            egui::Modal::new(egui::Id::new("remove_agent_job")).show(ui.ctx(), |ui| {
                ui.heading("Remove published job?");
                if let Some(record) = self.agents.records.get(&id) {
                    ui.label(record.request.metadata["title"].as_str().unwrap_or(&record.request.key));
                    ui.monospace(record.worktree.display().to_string());
                }
                ui.label("Remove the local job history, worktree, and saved workspace entry. The pull request and branch are kept. Close editors using the worktree first; local changes must be saved elsewhere or committed before removal.");
                ui.horizontal(|ui| {
                    confirm = ui.button("Remove job and worktree").clicked();
                    dismiss = ui.button("Cancel").clicked();
                });
            });
            if confirm || dismiss {
                self.agents.pending_remove = None;
            }
            if confirm {
                if let Err(error) =
                    self.agents
                        .remove(id, self.context.workspace.clone(), ui.ctx().clone())
                {
                    self.agents.error = Some(error);
                }
                ui.ctx().request_repaint();
            }
        }
        if let Some(record) = retry {
            let result = (|| -> Result<(), String> {
                if record.result.as_ref().is_some_and(|r| r.status == "ready") {
                    let root = self.agents.load()?;
                    let lease = Lease::acquire(&root, &record.id, false)?;
                    let mut record: AgentRecord = serde_json::from_slice(
                        &fs::read(root.join("jobs").join(&record.id).join("job.json"))
                            .map_err(|e| e.to_string())?,
                    )
                    .map_err(|e| e.to_string())?;
                    if matches!(
                        record.status.as_str(),
                        "published"
                            | "publishing"
                            | "running"
                            | "preparing"
                            | "planned"
                            | "merged"
                            | "merging"
                    ) {
                        return Err("This job was claimed or published by another editor".into());
                    }
                    if record.message.starts_with("Merge monitoring stopped:") {
                        record.status = "published".into();
                        record.request.metadata["repair_attempts"] = serde_json::json!(0);
                        record.message = "Merge monitoring retry requested".into();
                    } else {
                        record.status = "completed".into();
                        record.message =
                            "Publication retry requested; waiting for GitHub addon".into();
                    }
                    save(&root, &record)?;
                    self.agents.records.insert(record.id.clone(), record);
                    drop(lease);
                } else {
                    let source = self
                        .entries
                        .iter()
                        .find(|a| a.manifest.id == record.owner)
                        .ok_or("Enable the job's source addon first")?;
                    let provider = self
                        .entries
                        .iter()
                        .find(|a| {
                            a.manifest.id == record.request.assistant
                                && a.enabled
                                && a.manifest.background_agents
                        })
                        .ok_or("Enable the assistant worker first")?;
                    let mut request = record.request;
                    if let Some(note) = self
                        .agents
                        .notes
                        .get(&record.id)
                        .filter(|n| !n.trim().is_empty())
                    {
                        request.session.prompt.push_str(&format!(
                            "\n\nUser instructions for this retry:\n{}",
                            note.trim()
                        ));
                        if let Some(prompt) = request.metadata["implementation_prompt"].as_str() {
                            request.metadata["implementation_prompt"] = serde_json::json!(format!(
                                "{prompt}\n\nUser instructions for this retry:\n{}",
                                note.trim()
                            ));
                        }
                    }
                    request.retry = true;
                    self.agents.start(
                        record.owner,
                        record.workspace,
                        source.manifest.clone(),
                        provider.directory.join(&provider.manifest.executable),
                        request,
                        ui.ctx().clone(),
                    )?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.agents.error = Some(error);
            }
        }
        open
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
        let repo = temp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let origin = temp.path().join("origin.git");
        command(temp.path(), &["init", "--bare", origin.to_str().unwrap()]).unwrap();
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
        let worker = temp.path().join("worker");
        fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"session_id\":\"session-1\"}' '{\"result\":{\"status\":\"ready\",\"summary\":\"fixture complete\",\"tests\":[\"fixture check\"],\"title\":\"Fix\",\"body\":\"Done\"}}'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
        let mut manager = Manager::default();
        manager
            .load_from(temp.path().canonicalize().unwrap().join("agents"))
            .unwrap();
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
    fn isolated_removal_test(name: &str) -> bool {
        if std::env::var_os("FOCUS_REMOVAL_TEST").is_some() {
            return false;
        }
        let root = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("addons::agents::tests::{name}"),
                "--nocapture",
            ])
            .env("FOCUS_REMOVAL_TEST", "1")
            .env("FOCUS_TEST_DATA_HOME", root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }
    fn publish_fixture(manager: &mut Manager, id: &str) -> AgentRecord {
        let record = wait(manager, id);
        assert_eq!(record.status, "completed", "{}", record.message);
        let until = Instant::now() + Duration::from_secs(5);
        while manager.running.contains_key(id) {
            assert!(Instant::now() < until);
            manager.poll();
            thread::sleep(Duration::from_millis(10));
        }
        manager
            .update(
                "github",
                id,
                "published".into(),
                "Published".into(),
                Some("https://example.test/pr/1".into()),
            )
            .unwrap();
        manager.records[id].clone()
    }
    fn wait_for_removal(manager: &mut Manager, id: &str) {
        let until = Instant::now() + Duration::from_secs(10);
        while manager.removing.contains_key(id) {
            assert!(Instant::now() < until, "Removal did not finish");
            manager.poll();
            thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    fn published_job_removal_cleans_worktree_and_saved_workspace() {
        if isolated_removal_test("published_job_removal_cleans_worktree_and_saved_workspace") {
            return;
        }
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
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
        let record = publish_fixture(&mut manager, &record.id);
        let root = manager.root.clone().unwrap();
        let other_workspace = crate::workspaces::remember(&repo).unwrap();
        let workspace = crate::workspaces::remember(&record.worktree).unwrap();
        let storage = crate::app_paths::workspace_dir(&record.worktree).unwrap();
        let settings = crate::settings::Settings {
            workspace: Some(workspace.path.clone()),
            addon_state: [("github".into(), serde_json::json!({"keep": true}))].into(),
            ..Default::default()
        };
        crate::settings::write_workspace(&storage.join("settings.toml"), &settings).unwrap();
        let saved_settings = fs::read(storage.join("settings.toml")).unwrap();
        // Legacy entries must not be reimported from settings after removal.
        fs::remove_file(storage.join("workspace.json")).unwrap();
        assert!(crate::workspaces::list().unwrap().contains(&workspace));
        fs::write(repo.join("file"), "keep foreground changes").unwrap();
        let mut other_editor = Manager::default();
        other_editor.load_from(root.clone()).unwrap();
        manager
            .notes
            .insert(record.id.clone(), "old instructions".into());
        manager
            .remove(
                record.id.clone(),
                Some(repo.clone()),
                egui::Context::default(),
            )
            .unwrap();
        wait_for_removal(&mut manager, &record.id);
        assert!(manager.error.is_none(), "{:?}", manager.error);
        assert!(!manager.records.contains_key(&record.id));
        assert!(!manager.notes.contains_key(&record.id));
        assert!(!root.join("jobs").join(&record.id).exists());
        assert!(!record.worktree.exists());
        assert!(
            !command(&repo, &["worktree", "list", "--porcelain"])
                .unwrap()
                .contains(record.worktree.to_str().unwrap())
        );
        assert!(
            command(
                &repo,
                &[
                    "show-ref",
                    "--verify",
                    &format!("refs/heads/{}", record.request.branch)
                ]
            )
            .is_ok()
        );
        assert_eq!(
            fs::read_to_string(repo.join("file")).unwrap(),
            "keep foreground changes"
        );
        assert_eq!(crate::workspaces::list().unwrap(), vec![other_workspace]);
        assert_eq!(
            fs::read(storage.join("settings.toml")).unwrap(),
            saved_settings
        );
        other_editor.refreshed = None;
        other_editor.poll();
        assert!(!other_editor.records.contains_key(&record.id));
        let mut restarted = Manager::default();
        restarted.load_from(root).unwrap();
        assert!(restarted.records.is_empty());
        assert!(!crate::workspaces::list().unwrap().contains(&workspace));
        // Explicitly opening the same path again restores its saved preferences.
        fs::create_dir(&record.worktree).unwrap();
        assert_eq!(
            crate::workspaces::remember(&record.worktree).unwrap(),
            workspace
        );
        assert!(crate::workspaces::list().unwrap().contains(&workspace));
    }
    #[test]
    fn published_job_removal_preserves_busy_open_and_modified_worktrees() {
        if isolated_removal_test("published_job_removal_preserves_busy_open_and_modified_worktrees")
        {
            return;
        }
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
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
        let record = publish_fixture(&mut manager, &record.id);
        let root = manager.root.clone().unwrap();
        let job = root.join("jobs").join(&record.id).join("job.json");
        let lease = Lease::acquire(&root, &record.id, false).unwrap();
        assert!(remove_published(&root, &record.id, None).is_err());
        drop(lease);
        let mut fresh = record.clone();
        fresh.status = "publishing".into();
        save(&root, &fresh).unwrap();
        assert!(
            remove_published(&root, &record.id, None)
                .unwrap_err()
                .contains("Only published")
        );
        fresh.status = "published".into();
        fresh.worktree = repo.clone();
        save(&root, &fresh).unwrap();
        assert!(
            remove_published(&root, &record.id, None)
                .unwrap_err()
                .contains("Invalid agent worktree")
        );
        save(&root, &record).unwrap();
        let moved = root.join("retained-worktree");
        fs::rename(&record.worktree, &moved).unwrap();
        std::os::unix::fs::symlink(&repo, &record.worktree).unwrap();
        assert!(
            remove_published(&root, &record.id, None)
                .unwrap_err()
                .contains("Invalid agent worktree")
        );
        assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "base");
        fs::remove_file(&record.worktree).unwrap();
        fs::rename(moved, &record.worktree).unwrap();
        assert!(
            remove_published(&root, &record.id, Some(&record.worktree))
                .unwrap_err()
                .contains("Close editors")
        );
        let registration = crate::browser::registry::Registration::new(
            "http://127.0.0.1:12345".into(),
            "fixture-token".into(),
            "native",
            Some(record.worktree.clone()),
        )
        .unwrap();
        assert!(
            remove_published(&root, &record.id, None)
                .unwrap_err()
                .contains("Close editors")
        );
        drop(registration);
        let git_lease = crate::repository_jobs::acquire(&record.worktree).unwrap();
        assert!(remove_published(&root, &record.id, None).is_err());
        drop(git_lease);
        fs::write(record.worktree.join("file"), "keep edits").unwrap();
        manager
            .remove(record.id.clone(), None, egui::Context::default())
            .unwrap();
        wait_for_removal(&mut manager, &record.id);
        assert!(manager.error.is_some());
        assert!(manager.records.contains_key(&record.id));
        assert!(job.exists());
        assert_eq!(
            fs::read_to_string(record.worktree.join("file")).unwrap(),
            "keep edits"
        );
        fs::write(record.worktree.join("file"), "base").unwrap();
        fs::write(record.worktree.join("untracked"), "keep untracked").unwrap();
        assert!(remove_published(&root, &record.id, None).is_err());
        assert!(record.worktree.join("untracked").exists());
        fs::remove_file(record.worktree.join("untracked")).unwrap();
        command(
            &repo,
            &["worktree", "lock", record.worktree.to_str().unwrap()],
        )
        .unwrap();
        assert!(remove_published(&root, &record.id, None).is_err());
        assert!(job.exists());
        command(
            &repo,
            &["worktree", "unlock", record.worktree.to_str().unwrap()],
        )
        .unwrap();
        // Cleanup can be retried if the worktree was already removed externally.
        command(
            &repo,
            &["worktree", "remove", record.worktree.to_str().unwrap()],
        )
        .unwrap();
        fs::create_dir(&record.worktree).unwrap();
        fs::write(record.worktree.join("keep"), "unrelated directory").unwrap();
        assert!(
            remove_published(&root, &record.id, None)
                .unwrap_err()
                .contains("no longer a registered")
        );
        assert_eq!(
            fs::read_to_string(record.worktree.join("keep")).unwrap(),
            "unrelated directory"
        );
        fs::remove_file(record.worktree.join("keep")).unwrap();
        fs::remove_dir(&record.worktree).unwrap();
        manager
            .remove(record.id.clone(), None, egui::Context::default())
            .unwrap();
        wait_for_removal(&mut manager, &record.id);
        assert!(manager.error.is_none(), "{:?}", manager.error);
        assert!(!job.exists());
        assert!(!manager.records.contains_key(&record.id));
    }
    #[test]
    fn isolated_jobs_preserve_checkout_and_deduplicate_and_resume() {
        let (_temp, repo, worker, mut manager, manifest, request) = fixture();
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
        let reply = services::git::execute_for_branch(
            &manifest,
            &repo,
            None,
            GitOperation::Commit {
                message: "wrong branch".into(),
            },
            Some(&done.request.branch),
            None,
        );
        assert!(!reply.ok);
        assert!(reply.output.contains("branch changed"));
        fs::write(done.worktree.join("file"), "edited after validation").unwrap();
        let stale = services::git::execute_for_branch(
            &manifest,
            &done.worktree,
            None,
            GitOperation::Commit {
                message: "stale".into(),
            },
            Some(&done.request.branch),
            done.tree_fingerprint.as_deref(),
        );
        assert!(!stale.ok);
        assert!(stale.output.contains("changed after validation"));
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
        manager
            .update("github", &done.id, "blocked".into(), "retry".into(), None)
            .unwrap();
        let mut request = request;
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
            )
            .unwrap();
        assert!(
            restored
                .update(
                    "github",
                    &done.id,
                    "publishing".into(),
                    "duplicate".into(),
                    None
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
            )
            .unwrap();
        assert!(
            restored
                .update("github", &done.id, "blocked".into(), "stale".into(), None)
                .is_err()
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
    fn cleanup_preserves_edits_and_head_changes_then_removes_only_the_owned_worktree() {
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
        let remove = |operation| {
            services::git::execute_for_branch(
                &manifest,
                &done.worktree,
                None,
                operation,
                Some(&done.request.branch),
                done.tree_fingerprint.as_deref(),
            )
        };
        fs::write(done.worktree.join("file"), "keep these edits").unwrap();
        assert!(!remove(operation.clone()).ok);
        fs::write(done.worktree.join("file"), "base").unwrap();
        assert!(
            !remove(GitOperation::RemoveWorktree {
                expected: "changed-head".into()
            })
            .ok
        );
        assert!(done.worktree.exists());
        let reply = remove(operation);
        assert!(reply.ok, "{}", reply.output);
        assert!(!done.worktree.exists());
        assert_eq!(
            command(&repo, &["branch", "--show-current"]).unwrap(),
            "main"
        );
        assert!(repo.join("file").exists());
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
        let committed = services::git::execute_for_branch(
            &manifest,
            &repaired.worktree,
            None,
            GitOperation::Commit {
                message: "Resolve conflict".into(),
            },
            Some(&repaired.request.branch),
            repaired.tree_fingerprint.as_deref(),
        );
        assert!(committed.ok, "{}", committed.output);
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
