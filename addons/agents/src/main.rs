mod jobs;
mod queue;
mod recovery;
use egui;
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
    queue: queue::Queue,
    gitlab_queue: queue::Queue,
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
        if self.jobs.root.as_ref() != Some(&environment.root) {
            self.jobs.load_from(environment.root.clone())?;
            eprintln!("INFO Loaded {} agent jobs", self.jobs.records.len());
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
            || sources(&self.jobs.environment) != sources(&environment)
            || harness_ready(&self.jobs.environment) != harness_ready(&environment)
        {
            self.queue.refresh(true);
            self.gitlab_queue.refresh(true);
            self.recovery.clear();
        }
        self.jobs.environment = environment;
        Ok(())
    }
    fn start(
        &mut self,
        owner: String,
        workspace: PathBuf,
        request: focus_addon_sdk::AgentRequest,
        ctx: &egui::Context,
    ) -> Result<AgentRecord, String> {
        if !request.retry && request.assistant != self.jobs.environment.selected {
            return Err(
                "The configured Agents harness changed; reload AI options and retry".into(),
            );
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
        let mut record: AgentRecord = serde_json::from_slice(
            &std::fs::read(root.join("jobs").join(&expected.id).join("job.json"))
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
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
        jobs::save(&root, &record)?;
        self.jobs.records.insert(record.id.clone(), record);
        Ok(())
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
        self.context = context;
        self.queue.refresh(true);
        self.gitlab_queue.refresh(true);
        self.recovery.clear();
    }
    fn notification(&mut self, method: &str, params: serde_json::Value, _ctx: &egui::Context) {
        if method == "agents.queue_changed"
            && params["generation"].as_u64() == Some(self.context.generation)
        {
            let invalidate = params["invalidate"].as_bool().unwrap_or(true);
            let queue = if params["provider"] == "gitlab" {
                &mut self.gitlab_queue
            } else {
                &mut self.queue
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
                    self.jobs
                        .update(&call.owner, &id, status, message, pr_url, checkpoint)?;
                    Ok("Updated".into())
                }
                Service::AgentGit { id, operation } => {
                    let workspace = self.jobs.git_workspace(&call.owner, &id, &operation)?;
                    let record = &self.jobs.records[&id];
                    serde_json::to_string(&AgentGitContext {
                        workspace,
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
        self.jobs.poll();
        if let Some(workspace) = self.context.workspace.clone()
            && let Some(host) = self.host.clone()
            && self.jobs.root.is_some()
        {
            let enabled = |owner: &str| {
                self.jobs
                    .environment
                    .sources
                    .iter()
                    .any(|source| source.id == owner)
            };
            let github = enabled("github") && self.queue.poll(|service| host.request(service));
            let gitlab = enabled("gitlab")
                && self
                    .gitlab_queue
                    .poll(|service| host.request(service.with_issue_provider("gitlab")));
            if github || gitlab {
                self.recovery.refresh(&self.jobs, &self.context);
            }
            self.recovery.poll(&self.jobs, &self.context, &host);
            if !self.resume_automatically(ctx) {
                for owner in focus_addon_sdk::ISSUE_PROVIDERS {
                    if !self
                        .jobs
                        .environment
                        .sources
                        .iter()
                        .any(|source| source.id == owner)
                    {
                        continue;
                    }
                    let queue = if owner == "gitlab" {
                        &mut self.gitlab_queue
                    } else {
                        &mut self.queue
                    };
                    let Some(request) = queue.candidate(
                        owner,
                        |service| host.request(service.with_issue_provider(owner)),
                        &self.jobs,
                    ) else {
                        continue;
                    };
                    let result = self.start(owner.into(), workspace.clone(), request, ctx);
                    let queue = if owner == "gitlab" {
                        &mut self.gitlab_queue
                    } else {
                        &mut self.queue
                    };
                    match result {
                        Ok(_) => {
                            queue.dispatched();
                            host.request(Service::SyncGithubWorkflow.with_issue_provider(owner));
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
        if ui.button("Configure Agents…").clicked() {
            if let Some(host) = &self.host {
                host.request(Service::ManageAddons);
            }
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
            let queued: Vec<_> = self.queue.pending().iter().chain(self.gitlab_queue.pending()).collect();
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
                        if ui.add_enabled(!deleting && record.status != "deleting" && record.worktree.is_dir(), egui::Button::new("Open worktree")).clicked() { if let Some(host) = &self.host { host.request(Service::OpenWorkspace { path: record.worktree.clone() }); } }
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
                    if let Some(url) = &record.pr_url { ui.hyperlink_to("Open pull request", url); }
                    if let Some(result) = &record.result { ui.collapsing("Result and validation", |ui| { ui.label(&result.summary); for test in &result.tests { ui.label(test); } }); }
                });
            }
            ui.separator(); ui.strong("Foreground assistants");
            for harness in &self.jobs.environment.harnesses { if let Some(caps) = &harness.capabilities { ui.label(format!("{} · {}", harness.manifest.name, caps.status)); } }
            if self.jobs.records.is_empty() { ui.label("Label an issue ai:ready in an enabled GitHub or GitLab queue, or start an isolated issue agent from its details."); }
        });
        if let Some(id) = cancel {
            self.jobs.cancel(&id);
        }
        if let Some(id) = self.pending_remove.clone() {
            let mut confirm = false;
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
                ui.label("Delete the local jobs for this issue, their saved sessions, and any clean worktree. The remote issue, review request, and branches are kept. If the issue is still eligible, the queue can pick it up again.");
                ui.horizontal(|ui| {
                    let available = self.jobs.records.get(&id).is_some_and(|job| self.jobs.can_delete(job));
                    confirm = ui.add_enabled(available, egui::Button::new("Delete issue")).clicked();
                    dismiss = ui.button("Cancel").clicked();
                });
            });
            if confirm || dismiss {
                self.pending_remove = None;
            }
            if confirm {
                self.error = None;
                if let Err(error) = self.jobs.remove(id) {
                    self.error = Some(error);
                }
                ctx.request_repaint();
            }
        }
        if let Some((record, recode)) = retry {
            if let Err(error) = self.retry(record, recode, ctx) {
                self.error = Some(error);
            }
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
mod tests {
    use super::*;
    #[test]
    fn unconfigured_or_changed_harness_never_creates_a_job() {
        let root = tempfile::tempdir().unwrap();
        let mut app = App::default();
        app.environment(AgentEnvironment {
            root: root.path().join("agents"),
            ..Default::default()
        })
        .unwrap();
        let request = focus_addon_sdk::AgentRequest {
            key: "issue".into(),
            assistant: "codex".into(),
            remote: "origin".into(),
            branch: "job".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "Fix issue".into(),
            },
            skill: String::new(),
            metadata: serde_json::Value::Null,
            retry: false,
        };
        assert!(
            app.start(
                "github".into(),
                root.path().into(),
                request.clone(),
                &egui::Context::default()
            )
            .is_err()
        );
        app.jobs.environment.selected = "opencode".into();
        assert!(
            app.start(
                "github".into(),
                root.path().into(),
                request,
                &egui::Context::default()
            )
            .is_err()
        );
        assert!(app.jobs.records.is_empty());
    }
    fn job(id: &str, status: &str, message: &str) -> AgentRecord {
        AgentRecord {
            id: id.into(),
            owner: "github".into(),
            workspace: PathBuf::new(),
            worktree: PathBuf::new(),
            request: focus_addon_sdk::AgentRequest {
                key: "owner/repo#42:plan".into(),
                assistant: "codex".into(),
                remote: "origin".into(),
                branch: String::new(),
                session: focus_addon_sdk::AssistantSession {
                    selection: Default::default(),
                    prompt: String::new(),
                },
                skill: String::new(),
                metadata: serde_json::json!({"title":"A long issue title that must stay on one row"}),
                retry: false,
            },
            status: status.into(),
            message: message.into(),
            session_id: None,
            session_history: vec![],
            diagnostic: None,
            failure: None,
            result: None,
            pr_url: None,
            tree_fingerprint: None,
        }
    }

    #[test]
    fn job_row_preview_uses_issue_metadata_and_supports_older_records() {
        let mut record = job("plan", "blocked", "Needs clarification");
        assert_eq!(job_issue_number(&record), Some(42));
        record.request.metadata["number"] = 17.into();
        assert_eq!(job_issue_number(&record), Some(17));
        record.request.metadata = serde_json::Value::Null;
        assert_eq!(job_title(&record), "owner/repo#42:plan");
        record.request.key = "legacy job".into();
        assert_eq!(job_issue_number(&record), None);
        assert_eq!(
            job_title_preview(
                "short
  title"
            ),
            "short title"
        );
        assert_eq!(
            job_title_preview(&"é".repeat(25)),
            format!("{}…", "é".repeat(23))
        );
    }

    #[test]
    fn job_rows_are_compact_expand_independently_and_filter_finished_jobs() {
        let label_position = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|clipped| {
                let egui::Shape::Text(text) = &clipped.shape else {
                    return None;
                };
                let pos = text.visual_bounding_rect().center();
                (text.galley.job.text == label && clipped.clip_rect.contains(pos)).then_some(pos)
            })
        };
        for width in [180.0, 360.0] {
            let ctx = egui::Context::default();
            let mut app = App::default();
            for record in [
                job("a-plan", "blocked", "Planning details"),
                job("b-implementation", "running", "Implementation details"),
                job("c-previous", "published", "Previous job details"),
            ] {
                let mut record = record;
                record.request.key = match record.id.as_str() {
                    "a-plan" => "other/repo#42:plan",
                    "b-implementation" => "owner/repo#42",
                    _ => "owner/repo#41",
                }
                .into();
                app.jobs.records.insert(record.id.clone(), record);
            }
            let mut plan = job("b-plan", "planned", "Earlier plan details");
            plan.request.key = "owner/repo#42:plan".into();
            app.jobs.records.insert(plan.id.clone(), plan);
            let frame = |app: &mut App, events| {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 560.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| app.show(ui, &ctx),
                );
                output.textures_delta.clear();
                output
            };
            let output = frame(&mut app, vec![]);
            let running = label_position(&output, "Running").unwrap();
            assert!(label_position(&output, "Planned").is_none());
            let blocked = label_position(&output, "Error").unwrap();
            let number = label_position(&output, "#42:").unwrap();
            assert!(
                number.x < running.x && running.x < width,
                "width {width}, issue number {number:?}, state {running:?}"
            );
            assert!(running.y < blocked.y);
            assert!(label_position(&output, "Published").is_none());
            assert!(label_position(&output, "Planning details").is_none());
            assert!(label_position(&output, "Implementation details").is_none());

            frame(&mut app, vec![egui::Event::PointerMoved(running)]);
            for pressed in [true, false] {
                frame(
                    &mut app,
                    vec![egui::Event::PointerButton {
                        pos: running,
                        pressed,
                        button: egui::PointerButton::Primary,
                        modifiers: Default::default(),
                    }],
                );
            }
            let mut output = frame(&mut app, vec![]);
            for _ in 0..15 {
                output = frame(&mut app, vec![]);
            }
            assert!(label_position(&output, "Implementation details").is_some());
            assert!(label_position(&output, "Planning details").is_none());

            let implementation = app.jobs.records.remove("b-implementation").unwrap();
            let output = frame(&mut app, vec![]);
            assert!(label_position(&output, "Earlier plan details").is_some());

            let mut implementation = implementation;
            implementation.status = "merged".into();
            app.jobs
                .records
                .insert(implementation.id.clone(), implementation);
            let output = frame(&mut app, vec![]);
            assert!(label_position(&output, "Planned").is_none());
            assert!(label_position(&output, "Merged").is_none());

            app.show_finished = true;
            let output = frame(&mut app, vec![]);
            assert!(label_position(&output, "Published").is_some());
            assert!(label_position(&output, "Previous job details").is_none());
        }
    }

    #[test]
    fn listing_retained_jobs_does_not_require_a_configured_harness() {
        let root = tempfile::tempdir().unwrap();
        let mut app = App::default();
        let reply = app.service(
            AgentCall {
                owner: "github".into(),
                workspace: None,
                service: Service::Agents,
                environment: AgentEnvironment {
                    root: root.path().join("agents"),
                    ..Default::default()
                },
            },
            &egui::Context::default(),
        );
        assert!(reply.ok);
        assert_eq!(reply.output, "[]");
    }

    #[test]
    fn task_summary_counts_only_records_from_the_requested_workspace() {
        let root = tempfile::tempdir().unwrap();
        let environment = AgentEnvironment {
            root: root.path().join("agents"),
            ..Default::default()
        };
        let mut app = App::default();
        app.environment(environment.clone()).unwrap();
        for (id, status, workspace) in [
            ("a", "running", "/one"),
            ("b", "preparing", "/one"),
            ("c", "completed", "/one"),
            ("d", "completed", "/one"),
            ("e", "unrecognized private status", "/one"),
            ("f", "running", "/two"),
        ] {
            let mut record = job(id, status, "private task description");
            record.workspace = workspace.into();
            jobs::save(&environment.root, &record).unwrap();
            app.jobs.records.insert(record.id.clone(), record);
        }
        let mut summary = |workspace: &str| {
            let reply = app.service(
                AgentCall {
                    owner: "focus-editor".into(),
                    workspace: Some(workspace.into()),
                    service: Service::AgentTaskSummary,
                    environment: environment.clone(),
                },
                &egui::Context::default(),
            );
            assert!(reply.ok);
            serde_json::from_str::<serde_json::Value>(&reply.output).unwrap()
        };
        assert_eq!(
            summary("/one"),
            serde_json::json!({"total": 5, "running": 1, "by_status": {
                "running": 1, "preparing": 1, "completed": 2, "other": 1
            }})
        );
        assert_eq!(
            summary("/empty"),
            serde_json::json!({"total": 0, "running": 0, "by_status": {}})
        );
    }
}
