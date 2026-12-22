mod jobs;
mod queue;
mod recovery;
use focus_addon_sdk::{
    AgentCall, AgentEnvironment, AgentGitContext, AgentRecord, AgentTaskSummary, Service,
    ServiceReply,
};
use focus_addon_support::{
    agent::Lease,
    host::Host,
    runner::{self, Panel},
};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Default)]
struct App {
    jobs: jobs::Manager,
    other_jobs: BTreeMap<std::path::PathBuf, jobs::Manager>,
    queue: queue::Queue,
    gitlab_queue: queue::Queue,
    local_queue: queue::Queue,
    local_results: BTreeMap<String, std::sync::mpsc::Receiver<ServiceReply>>,
    local_delivered: BTreeMap<String, u64>,
    review_sync: Option<std::time::Instant>,
    local_recovery: Option<std::time::Instant>,
    recovery: recovery::Recovery,
    context: focus_addon_sdk::Context,
    host: Option<Host>,
    error: Option<String>,
    notes: BTreeMap<String, String>,
    show_finished: bool,
    pending_remove: Option<String>,
}
fn job_title(record: &AgentRecord) -> &str {
    record.request.metadata["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(&record.request.key)
}

fn job_issue_number(record: &AgentRecord) -> Option<u64> {
    record.request.metadata["number"].as_u64().or_else(|| {
        let (_, suffix) = record.request.key.rsplit_once('#')?;
        suffix.split(':').next()?.parse().ok()
    })
}

fn job_title_preview(title: &str) -> String {
    let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let mut preview: String = chars.by_ref().take(24).collect();
    if chars.next().is_some() {
        preview.pop();
        preview.push('…');
    }
    preview
}

fn job_row(
    ui: &mut egui::Ui,
    group: &str,
    record: &AgentRecord,
    deleting: bool,
    details: impl FnOnce(&mut egui::Ui),
) {
    let theme = focus_addon_support::ui_theme::colors(ui);
    let (state, color) = match if deleting {
        "deleting-now"
    } else {
        record.status.as_str()
    } {
        "preparing" => ("Preparing", theme.accent),
        "running" => ("Running", theme.accent),
        "completed" => ("Completed", theme.success),
        "publishing" => ("Publishing", theme.accent),
        "planned" => ("Planned", theme.success),
        "published" => ("Published", theme.success),
        "merging" => ("Merging", theme.accent),
        "merged" => ("Merged", theme.success),
        "blocked" => ("Error", theme.error),
        "needs_input" => ("Needs input", theme.warning),
        "interrupted" => ("Interrupted", theme.warning),
        "cancelled" => ("Cancelled", theme.muted),
        "deleting-now" => ("Deleting…", theme.warning),
        "deleting" => ("Deletion pending", theme.warning),
        other => (other, theme.muted),
    };
    let id = ui.make_persistent_id(("agent-job", group));
    let state = egui::RichText::new(state).color(color);
    let title = egui::RichText::new(job_title_preview(job_title(record))).strong();
    let mut clicked = false;
    let mut header =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
            .show_header(ui, |ui| {
                let row = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(state).extend().selectable(false));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        if let Some(number) = job_issue_number(record) {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!("#{number}:")).strong(),
                                )
                                .extend()
                                .selectable(false),
                            );
                        }
                        ui.add(egui::Label::new(title).truncate().selectable(false));
                    });
                });
                clicked = ui
                    .interact(row.response.rect, id.with("summary"), egui::Sense::click())
                    .clicked();
            });
    if clicked {
        header.toggle();
    }
    header.body(details);
}

impl App {
    fn environment(&mut self, environment: AgentEnvironment) -> Result<(), String> {
        let root = environment.workspace_root.clone();
        #[cfg(test)]
        let root = root.or_else(|| self.host.is_none().then(|| environment.root.clone()));
        if self.jobs.root != root {
            if let Some(previous) = self.jobs.root.clone() {
                self.other_jobs
                    .insert(previous, std::mem::take(&mut self.jobs));
            }
            if let Some(root) = root {
                self.jobs = self.other_jobs.remove(&root).unwrap_or_default();
                self.jobs.host = self.host.clone();
                if self.jobs.root.is_none() {
                    self.jobs.load_from(root)?;
                } else {
                    self.jobs.invalidate();
                }
                eprintln!("INFO Loaded {} agent jobs", self.jobs.records.len());
            }
        }
        if self.jobs.root.is_none() && self.context.workspace.is_some() {
            return Err("Workspace job storage requires an updated editor host".into());
        }
        if self.jobs.environment.selected != environment.selected {
            eprintln!("INFO Configured harness: {}", environment.selected);
        }
        let sources = |env: &AgentEnvironment| {
            focus_addon_sdk::ISSUE_PROVIDERS
                .map(|owner| env.sources.iter().any(|source| source.id == owner))
        };
        let harness_ready = |env: &AgentEnvironment| {
            env.harnesses.iter().any(|harness| {
                harness.manifest.id == env.selected
                    && harness.enabled
                    && harness
                        .capabilities
                        .as_ref()
                        .is_some_and(|caps| !caps.models.is_empty())
            })
        };
        if self.jobs.environment.selected != environment.selected
            || self.jobs.environment.issue_manager != environment.issue_manager
            || self.jobs.environment.review_manager != environment.review_manager
            || sources(&self.jobs.environment) != sources(&environment)
            || harness_ready(&self.jobs.environment) != harness_ready(&environment)
        {
            self.queue.refresh(true);
            self.gitlab_queue.refresh(true);
            self.local_queue.refresh(true);
            self.local_recovery = None;
            self.recovery.clear();
        }
        self.jobs.runtime = self.context.runtime.clone();
        self.jobs.environment = environment;
        Ok(())
    }
    fn start(
        &mut self,
        owner: String,
        workspace: PathBuf,
        mut request: focus_addon_sdk::AgentRequest,
        ctx: &egui::Context,
    ) -> Result<AgentRecord, String> {
        if !request.retry && request.assistant != self.jobs.environment.selected {
            return Err(
                "The configured Agents harness changed; reload AI options and retry".into(),
            );
        }
        if !request.retry && matches!(owner.as_str(), "github" | "gitlab") {
            if !self.jobs.environment.issue_source_enabled(&owner) {
                return Err("Select this Issue manager in Addons → Agents first".into());
            }
            let destination = self.jobs.environment.review_destination(&owner);
            if destination != "none"
                && !self
                    .jobs
                    .environment
                    .sources
                    .iter()
                    .any(|source| source.id == destination)
            {
                return Err(format!("PR/MR manager {destination} is unavailable"));
            }
            if destination != owner && destination != "none" {
                return Err(
                    "This issue's repository does not support the selected PR/MR manager".into(),
                );
            }
            request.metadata["review_manager"] = serde_json::json!(destination);
            if destination == "none" {
                request.metadata["open_draft"] = serde_json::json!(false);
            }
        }
        let provider = self
            .jobs
            .environment
            .harnesses
            .iter()
            .find(|h| {
                h.manifest.id == request.assistant && h.enabled && h.manifest.background_agents
            })
            .ok_or("Select and enable an IA Harness in Addons → Agents first")?;
        let source = self
            .jobs
            .environment
            .sources
            .iter()
            .find(|m| m.id == owner)
            .ok_or("Enable the job's source addon first")?;
        self.jobs.start(
            owner,
            workspace,
            source.clone(),
            provider.executable.clone(),
            request,
            ctx.clone(),
        )
    }
    fn retry(
        &mut self,
        mut record: AgentRecord,
        recode: bool,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        if !recode && record.result.as_ref().is_some_and(|r| r.status == "ready") {
            self.retry_saved_result(&record, false)?;
        } else {
            if recode {
                record.request.session.prompt.push_str("\n\nRevalidate the current worktree and rerun relevant checks before returning ready.");
            }
            if let Some(note) = self.notes.get(&record.id).filter(|n| !n.trim().is_empty()) {
                record.request.session.prompt.push_str(&format!(
                    "\n\nUser instructions for this retry:\n{}",
                    note.trim()
                ));
                if let Some(prompt) = record.request.metadata["implementation_prompt"].as_str() {
                    record.request.metadata["implementation_prompt"] = serde_json::json!(format!(
                        "{prompt}\n\nUser instructions for this retry:\n{}",
                        note.trim()
                    ));
                }
            }
            record.request.retry = true;
            self.start(record.owner, record.workspace, record.request, ctx)?;
        }
        Ok(())
    }

    fn retry_saved_result(
        &mut self,
        expected: &AgentRecord,
        automatic: bool,
    ) -> Result<(), String> {
        let root = self.jobs.load()?;
        let _lease = Lease::acquire(&root, &expected.id, false)?;
        jobs::ensure_issue_available(&root, &expected.owner, &expected.request.key)?;
        let mut record = self.jobs.read(&expected.id)?.ok_or("Unknown agent job")?;
        if !recovery::same_attempt(expected, &record)
            || !matches!(
                record.status.as_str(),
                "blocked" | "interrupted" | "needs_input" | "cancelled"
            )
            || record
                .result
                .as_ref()
                .is_none_or(|result| result.status != "ready")
        {
            return Err("The job changed before recovery could start".into());
        }
        if record.message.starts_with("Merge monitoring stopped:") {
            record.status = "published".into();
            if !automatic {
                record.request.metadata["repair_attempts"] = serde_json::json!(0);
            }
            record.message = "Waiting to resume merge monitoring".into();
        } else {
            record.status = "completed".into();
            record.message = "Waiting to retry publication".into();
            if !automatic && record.request.metadata["rebase_repair_attempts"].is_u64() {
                record.request.metadata["rebase_repair_attempts"] = serde_json::json!(0);
            }
        }
        record.diagnostic = None;
        record.failure = None;
        self.jobs.save(&record)?;
        self.jobs.records.insert(record.id.clone(), record);
        Ok(())
    }

    fn publication_owner(
        &self,
        caller: &str,
        workspace: Option<&std::path::Path>,
        id: &str,
    ) -> Result<String, String> {
        let record = self.jobs.records.get(id).ok_or("Unknown agent job")?;
        if caller == record.owner {
            return Ok(caller.into());
        }
        if record.owner == "local-issues"
            && record.request.metadata["phase"] == "implementation"
            && matches!(caller, "github" | "gitlab")
            && record.request.metadata["review_manager"] == caller
            && workspace.and_then(|path| path.canonicalize().ok()).as_ref()
                == Some(&record.workspace)
            && self
                .jobs
                .environment
                .sources
                .iter()
                .any(|source| source.id == caller)
            && self
                .jobs
                .environment
                .sources
                .iter()
                .any(|source| source.id == "local-issues")
        {
            return Ok(record.owner.clone());
        }
        Err("Unknown agent job".into())
    }

    fn deliver_local_results(&mut self, workspace: &std::path::Path, host: &Host) {
        let Ok(workspace) = workspace.canonicalize() else {
            return;
        };
        let now = std::time::Instant::now();
        let sync = self.review_sync.is_none_or(|due| now >= due);
        if sync {
            self.review_sync = Some(now + std::time::Duration::from_secs(5));
        }
        let records = self
            .jobs
            .records
            .values()
            .filter(|record| {
                record.owner == "local-issues"
                    && record.workspace == workspace
                    && matches!(
                        record.status.as_str(),
                        "completed" | "publishing" | "published"
                    )
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut destinations = std::collections::BTreeSet::new();
        for record in records {
            let planning = record.request.metadata["phase"] == "plan";
            let destination = record.request.metadata["review_manager"]
                .as_str()
                .unwrap_or("none");
            let attempt = recovery::attempt(&record);
            if self.local_delivered.get(&record.id) == Some(&attempt) {
                continue;
            }
            if !planning && destination != "none" && record.pr_url.is_none() {
                if sync
                    && self
                        .jobs
                        .environment
                        .sources
                        .iter()
                        .any(|source| source.id == destination)
                {
                    destinations.insert(destination.to_owned());
                } else if sync {
                    self.error = Some(format!(
                        "Recorded PR/MR manager {destination} is unavailable"
                    ));
                }
                continue;
            }
            if let Some(receiver) = self.local_results.get(&record.id) {
                let Some(result) = queue::receive(receiver, |_| Ok(())) else {
                    continue;
                };
                self.local_results.remove(&record.id);
                if let Err(error) = result {
                    if record.status == "published" {
                        self.error = Some(format!("Could not link the local issue: {error}"));
                    } else if let Err(update_error) = self.jobs.update(
                        "local-issues",
                        &record.id,
                        "blocked".into(),
                        format!("Publication stopped: {error}"),
                        None,
                        None,
                    ) {
                        self.error = Some(update_error);
                    }
                    continue;
                }
                let update = if record.status == "published" {
                    Ok(())
                } else {
                    let (status, message) = if planning {
                        ("planned", "Plan saved to the local issue")
                    } else {
                        (
                            "published",
                            "Verified changes retained in the agent worktree",
                        )
                    };
                    self.jobs.update(
                        "local-issues",
                        &record.id,
                        status.into(),
                        message.into(),
                        None,
                        None,
                    )
                };
                match update {
                    Ok(()) => {
                        self.local_delivered.insert(record.id, attempt);
                    }
                    Err(error) => self.error = Some(error),
                }
            } else if sync {
                self.local_results.insert(
                    record.id.clone(),
                    host.request(Service::SaveLocalIssueResult {
                        record: Box::new(record),
                    }),
                );
            }
        }
        for destination in destinations {
            host.request(Service::SyncGithubWorkflow.with_issue_provider(&destination));
        }
    }

    fn resume_automatically(&mut self, ctx: &egui::Context) -> bool {
        use focus_addon_sdk::AgentFailure;
        let Some((record, failure)) = self.recovery.ready(self.jobs.has_worker_capacity()) else {
            return false;
        };
        let result = if matches!(
            failure,
            AgentFailure::GithubMerge | AgentFailure::GithubPublication
        ) {
            self.retry_saved_result(&record, true)
        } else {
            let mut request = record.request.clone();
            request.retry = true;
            request.metadata["auto_resume_attempt"] = serde_json::json!(recovery::attempt(&record));
            self.start(record.owner.clone(), record.workspace.clone(), request, ctx)
                .map(|_| ())
        };
        match result {
            Err(error) if jobs::admission_busy(&error) => {
                self.recovery.defer_admission(&record.id);
            }
            other => {
                if other.is_ok()
                    && record.owner != "local-issues"
                    && let Some(host) = &self.host
                {
                    host.request(Service::SyncGithubWorkflow.with_issue_provider(&record.owner));
                }
                self.recovery.attempted(&record.id, other.err());
            }
        }
        true
    }
}
impl Panel for App {
    fn host(&mut self, host: Host) {
        self.jobs.host = Some(host.clone());
        self.host = Some(host);
    }
    fn context(&mut self, context: focus_addon_sdk::Context, _ctx: &egui::Context) {
        if let Some(root) = self.jobs.root.clone() {
            self.other_jobs.insert(root, std::mem::take(&mut self.jobs));
        }
        self.context = context;
        self.error = None;
        self.pending_remove = None;
        self.notes.clear();
        self.local_delivered.clear();
        self.local_results.clear();
        self.review_sync = None;
        self.local_recovery = None;
        self.queue.refresh(true);
        self.gitlab_queue.refresh(true);
        self.local_queue.refresh(true);
        self.recovery.clear();
    }
    fn notification(&mut self, method: &str, params: serde_json::Value, _ctx: &egui::Context) {
        if method == "agents.queue_changed"
            && params["generation"].as_u64() == Some(self.context.generation)
        {
            let invalidate = params["invalidate"].as_bool().unwrap_or(true);
            let queue = match params["provider"].as_str() {
                Some("gitlab") => &mut self.gitlab_queue,
                Some("local-issues") => &mut self.local_queue,
                _ => &mut self.queue,
            };
            queue.refresh(invalidate);
            if invalidate {
                self.recovery.clear();
            }
        }
        if method == "agents.environment" {
            match serde_json::from_value(params)
                .map_err(|e| e.to_string())
                .and_then(|env| self.environment(env))
            {
                Ok(()) => {}
                Err(error) => self.error = Some(error),
            }
        }
    }
    fn service(&mut self, call: AgentCall, ctx: &egui::Context) -> ServiceReply {
        let result = (|| -> Result<String, String> {
            self.environment(call.environment)?;
            self.jobs.poll();
            match call.service {
                Service::AgentHarness => {
                    let selected = &self.jobs.environment.selected;
                    if selected.is_empty() {
                        Err("Configure an IA Harness in Addons → Agents first".into())
                    } else if !self.jobs.environment.harnesses.iter().any(|h| {
                        h.manifest.id == *selected && h.enabled && h.manifest.background_agents
                    }) {
                        Err(
                            "Enable or update the configured IA Harness in Addons → Agents first"
                                .into(),
                        )
                    } else {
                        Ok(selected.clone())
                    }
                }
                Service::Agents => {
                    serde_json::to_string(&self.jobs.records.values().collect::<Vec<_>>())
                        .map_err(|e| e.to_string())
                }
                Service::AgentTaskSummary => {
                    let workspace = call.workspace.as_deref().ok_or("Open a workspace first")?;
                    let summary =
                        AgentTaskSummary::for_workspace(self.jobs.records.values(), workspace);
                    serde_json::to_string(&summary).map_err(|e| e.to_string())
                }
                Service::StartAgent { request } => {
                    if call.owner == "local-issues" {
                        return Err(
                            "Local issue jobs must be prepared through the issue queue".into()
                        );
                    }
                    let workspace = if request.retry {
                        let id = focus_addon_support::agent::job_id(&call.owner, &request.key);
                        self.jobs.records.get(&id).map(|job| job.workspace.clone())
                    } else {
                        call.workspace
                    }
                    .ok_or("Open a workspace first")?;
                    serde_json::to_string(&self.start(call.owner, workspace, request, ctx)?)
                        .map_err(|e| e.to_string())
                }
                Service::AgentUpdate {
                    id,
                    status,
                    message,
                    pr_url,
                    checkpoint,
                } => {
                    let owner =
                        self.publication_owner(&call.owner, call.workspace.as_deref(), &id)?;
                    if owner != call.owner
                        && (!matches!(status.as_str(), "publishing" | "published" | "blocked")
                            || !matches!(
                                checkpoint,
                                None | Some(focus_addon_sdk::AgentCheckpoint::LeasedPush { .. })
                            ))
                    {
                        return Err(
                            "The review addon can only update local issue publication".into()
                        );
                    }
                    self.jobs
                        .update(&owner, &id, status, message, pr_url, checkpoint)?;
                    Ok("Updated".into())
                }
                Service::AgentGit { id, operation } => {
                    let owner =
                        self.publication_owner(&call.owner, call.workspace.as_deref(), &id)?;
                    if owner != call.owner
                        && !matches!(
                            operation,
                            focus_addon_sdk::GitOperation::Read { .. }
                                | focus_addon_sdk::GitOperation::Commit { .. }
                                | focus_addon_sdk::GitOperation::PublishLocalReview { .. }
                        )
                    {
                        return Err(
                            "The review addon can only publish the verified local issue branch"
                                .into(),
                        );
                    }
                    let workspace = self.jobs.git_workspace(&owner, &id, &operation)?;
                    let record = &self.jobs.records[&id];
                    serde_json::to_string(&AgentGitContext {
                        workspace,
                        runtime: record.worktree_runtime.clone(),
                        branch: record.request.branch.clone(),
                        fingerprint: record.tree_fingerprint.clone(),
                    })
                    .map_err(|e| e.to_string())
                }
                _ => Err("Unsupported agent service".into()),
            }
        })();
        result
            .map(ServiceReply::success)
            .unwrap_or_else(|e| ServiceReply::error("agent", e))
    }
    fn tick(&mut self, ctx: &egui::Context) {
        self.other_jobs.retain(|_, jobs| {
            jobs.drain_workers();
            jobs.has_workers()
        });
        self.jobs.poll();
        if let Some(workspace) = self.context.workspace.clone()
            && let Some(host) = self.host.clone()
            && self.jobs.root.is_some()
        {
            let environment = &self.jobs.environment;
            let github = environment.issue_source_enabled("github")
                && self.queue.poll(|service| host.request(service));
            let gitlab = environment.issue_source_enabled("gitlab")
                && self
                    .gitlab_queue
                    .poll(|service| host.request(service.with_issue_provider("gitlab")));
            let local = environment.issue_source_enabled("local-issues")
                && self
                    .local_queue
                    .poll_with_interval(std::time::Duration::from_secs(5), |service| {
                        host.request(service.with_issue_provider("local-issues"))
                    });
            let now = std::time::Instant::now();
            let local_recovery = local && self.local_recovery.is_none_or(|due| now >= due);
            if github || gitlab || local_recovery {
                self.recovery.refresh(&self.jobs, &self.context);
                self.local_recovery = Some(now + std::time::Duration::from_secs(300));
            }
            self.recovery.poll(&self.jobs, &self.context, &host);
            self.deliver_local_results(&workspace, &host);
            if !self.resume_automatically(ctx) {
                for owner in focus_addon_sdk::ISSUE_PROVIDERS {
                    if !self.jobs.environment.issue_source_enabled(owner) {
                        continue;
                    }
                    let queue = match owner {
                        "gitlab" => &mut self.gitlab_queue,
                        "local-issues" => &mut self.local_queue,
                        _ => &mut self.queue,
                    };
                    let Some(request) = queue.candidate(
                        owner,
                        |service| host.request(service.with_issue_provider(owner)),
                        &self.jobs,
                    ) else {
                        continue;
                    };
                    let result = self.start(owner.into(), workspace.clone(), request, ctx);
                    let queue = match owner {
                        "gitlab" => &mut self.gitlab_queue,
                        "local-issues" => &mut self.local_queue,
                        _ => &mut self.queue,
                    };
                    match result {
                        Ok(_) => {
                            queue.dispatched();
                            if owner != "local-issues" {
                                host.request(
                                    Service::SyncGithubWorkflow.with_issue_provider(owner),
                                );
                            }
                        }
                        Err(error) if jobs::admission_busy(&error) => queue.defer_admission(),
                        Err(error) => queue.dispatch_failed(error),
                    }
                }
            }
        }
        self.notes
            .retain(|id, _| self.jobs.records.contains_key(id));
        if let Some(error) = self.jobs.error.take() {
            self.error = Some(error);
        }
    }
    fn state(&self) -> String {
        if self
            .jobs
            .records
            .values()
            .any(|r| matches!(r.status.as_str(), "running" | "preparing"))
        {
            "busy"
        } else {
            "ready"
        }
        .into()
    }
    fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Agents");
        if let Some(error) = &self.error {
            ui.label(error);
        }
        let selected = &self.jobs.environment.selected;
        ui.label(if selected.is_empty() {
            "Choose an IA Harness to start jobs".into()
        } else {
            format!("IA Harness: {selected}")
        });
        if ui.button("Configure Agents…").clicked()
            && let Some(host) = &self.host
        {
            host.request(Service::ManageAddons);
        }
        if let Some(error) = &self.local_queue.error {
            ui.label(format!("Local Issues queue: {error}"));
        }
        if let Some(error) = &self.gitlab_queue.error {
            ui.label(format!("GitLab issue queue: {error}"));
        }
        if let Some(error) = &self.queue.error {
            ui.label(format!("GitHub issue queue: {error}"));
        }
        ui.checkbox(&mut self.show_finished, "Show finished jobs");
        let mut cancel = None;
        let mut retry = None;
        let mut issues = BTreeMap::new();
        let priority = |record: &AgentRecord| {
            (
                record.status == "deleting",
                record.request.key
                    == focus_addon_support::agent::issue_key(&record.owner, &record.request.key),
            )
        };
        for record in self.jobs.records.values() {
            let current = issues.entry(jobs::issue_group(record)).or_insert(record);
            if priority(record) > priority(current) {
                *current = record;
            }
        }
        let mut records: Vec<_> = issues
            .into_iter()
            .filter(|(_, record)| {
                self.show_finished
                    || self.jobs.is_removing(&record.id)
                    || !matches!(record.status.as_str(), "published" | "merged")
            })
            .map(|(group, record)| (group, record.clone()))
            .collect();
        records
            .sort_by_key(|(_, record)| !matches!(record.status.as_str(), "running" | "preparing"));
        egui::ScrollArea::vertical().show(ui, |ui| {
            let queued: Vec<_> = self.queue.pending().iter().chain(self.gitlab_queue.pending()).chain(self.local_queue.pending()).collect();
            if !queued.is_empty() {
                ui.collapsing(format!("{} queued", queued.len()), |ui| {
                    for request in queued {
                        let title = request.metadata["title"].as_str().unwrap_or(&request.key);
                        ui.label(format!("#{} {title}", request.metadata["number"]));
                    }
                });
            }
            for (group, record) in records {
                ui.separator();
                let deleting = self.jobs.is_removing(&record.id);
                job_row(ui, &group, &record, deleting, |ui| {
                    ui.strong(job_title(&record));
                    ui.label(&record.request.assistant);
                    ui.label(&record.message);
                    if jobs::record_failure(&record).is_some() {
                        ui.label(self.recovery.status(&record.id).unwrap_or("Waiting for the next recovery check"));
                    }
                    if record.status == "blocked" && let Some(detail) = &record.diagnostic
                        && detail != &record.message
                    {
                        ui.collapsing("Harness error", |ui| { ui.monospace(detail); });
                    }
                    ui.label(format!("Branch: {}", record.request.branch));
                    if record.request.session.selection.mode == "plan" { ui.label("Planning · no worktree"); } else { ui.label("Worktree:"); ui.monospace(record.worktree.display().to_string()); }
                    ui.horizontal_wrapped(|ui| {
                        if !record.worktree.as_os_str().is_empty() && ui.button("Copy path").clicked() { ctx.copy_text(record.worktree.display().to_string()); }
                        let can_open = if let Some(runtime) = &record.worktree_runtime {
                            self.context.runtime.as_ref() == Some(runtime)
                                && !record.worktree.as_os_str().is_empty()
                        } else {
                            !record.container_worktree && record.worktree.is_dir()
                        };
                        if ui.add_enabled(!deleting && record.status != "deleting" && can_open, egui::Button::new("Open worktree")).clicked()
                            && let Some(host) = &self.host
                        {
                            let path = record.worktree.clone();
                            host.request(match &record.worktree_runtime {
                                Some(runtime) => Service::OpenAgentWorktree { path, runtime: runtime.clone() },
                                None => Service::OpenWorkspace { path },
                            });
                        }
                        if deleting {
                            ui.spinner();
                        } else if self.jobs.can_delete(&record) {
                            let label = if record.status == "deleting" { "Retry deletion…" } else { "Delete issue…" };
                            if ui.button(label).clicked() { self.pending_remove = Some(record.id.clone()); }
                        }
                        if matches!(record.status.as_str(), "running" | "preparing") {
                            if self.jobs.owns(&record.id) { if ui.button("Stop").clicked() { cancel = Some(record.id.clone()); } }
                            else { ui.label("Running in another editor instance"); }
                        }
                    });
                    if !deleting && matches!(record.status.as_str(), "blocked" | "needs_input" | "interrupted" | "cancelled") {
                        if record.result.as_ref().is_none_or(|r| r.status != "ready") { ui.label("Additional instructions for retry (optional)"); ui.text_edit_multiline(self.notes.entry(record.id.clone()).or_default()); }
                        if ui.button("Retry / resume").clicked() { retry = Some((record.clone(), false)); }
                        if record.result.as_ref().is_some_and(|r| r.status == "ready") && ui.button("Re-run coding and checks").clicked() { retry = Some((record.clone(), true)); }
                    }
                    if let Some(session) = &record.session_id { ui.label(format!("Session: {session}")); }
                    if let Some(url) = &record.pr_url { ui.hyperlink_to("Open review request", url); }
                    if let Some(result) = &record.result { ui.collapsing("Result and validation", |ui| { ui.label(&result.summary); for test in &result.tests { ui.label(test); } }); }
                });
            }
            ui.separator(); ui.strong("Foreground assistants");
            for harness in &self.jobs.environment.harnesses { if let Some(caps) = &harness.capabilities { ui.label(format!("{} · {}", harness.manifest.name, caps.status)); } }
            if self.jobs.records.is_empty() { ui.label("Label an issue ai:ready in the selected issue manager, or start an isolated agent from an issue’s details."); }
        });
        if let Some(id) = cancel {
            self.jobs.cancel(&id);
        }
        if let Some(id) = self.pending_remove.clone() {
            let mut confirm = None;
            let mut dismiss = false;
            egui::Modal::new(egui::Id::new("remove_agent_job")).show(ctx, |ui| {
                ui.heading("Delete issue from Agents?");
                if let Some(record) = self.jobs.records.get(&id) {
                    ui.label(job_title(record));
                    for job in self.jobs.issue_records(record) {
                        for session in job.session_ids() {
                            ui.label(format!("{} session {session}", job.request.assistant));
                        }
                        if !job.worktree.as_os_str().is_empty() {
                            ui.monospace(job.worktree.display().to_string());
                        }
                    }
                }
                ui.label("Delete the local jobs for this issue, their saved sessions, and the local worktree. The issue, any review request, and branches are kept. If the issue is still eligible, the queue can pick it up again.");
                ui.label("Regular deletion requires a clean worktree. Force deletion discards tracked edits, untracked files, and ignored files in the local worktree.");
                ui.horizontal_wrapped(|ui| {
                    let available = self.jobs.records.get(&id).is_some_and(|job| self.jobs.can_delete(job));
                    if ui.add_enabled(available, egui::Button::new("Delete issue")).clicked() {
                        confirm = Some(false);
                    }
                    if ui.add_enabled(available, egui::Button::new("Force delete issue")).clicked() {
                        confirm = Some(true);
                    }
                    dismiss = ui.button("Cancel").clicked();
                });
            });
            if confirm.is_some() || dismiss {
                self.pending_remove = None;
            }
            if let Some(force) = confirm {
                self.error = None;
                if let Err(error) = self.jobs.remove(id, force) {
                    self.error = Some(error);
                }
                ctx.request_repaint();
            }
        }
        if let Some((record, recode)) = retry
            && let Err(error) = self.retry(record, recode, ctx)
        {
            self.error = Some(error);
        }
    }
}
include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

fn main() {
    if print_addon_info() {
        return;
    }
    if std::env::args().any(|arg| arg == "--version") {
        println!("focus-addon-agents {}", ADDON_BUILD_VERSION);
        return;
    }
    if let Err(error) = runner::run(App::default()) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
