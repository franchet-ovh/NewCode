mod jobs;
use egui;
use focus_addon_sdk::{
    AgentCall, AgentEnvironment, AgentGitContext, AgentRecord, Service, ServiceReply,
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
    host: Option<Host>,
    error: Option<String>,
    notes: BTreeMap<String, String>,
    show_finished: bool,
    pending_remove: Option<String>,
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
            let root = self.jobs.load()?;
            let _lease = Lease::acquire(&root, &record.id, false)?;
            let mut fresh: AgentRecord = serde_json::from_slice(
                &std::fs::read(root.join("jobs").join(&record.id).join("job.json"))
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            if matches!(
                fresh.status.as_str(),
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
            if fresh.message.starts_with("Merge monitoring stopped:") {
                fresh.status = "published".into();
                fresh.request.metadata["repair_attempts"] = serde_json::json!(0);
                fresh.message = "Merge monitoring retry requested".into();
            } else {
                fresh.status = "completed".into();
                fresh.message = "Publication retry requested; waiting for source addon".into();
            }
            jobs::save(&root, &fresh)?;
            self.jobs.records.insert(fresh.id.clone(), fresh);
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
}
impl Panel for App {
    fn host(&mut self, host: Host) {
        self.jobs.host = Some(host.clone());
        self.host = Some(host);
    }
    fn context(&mut self, _context: focus_addon_sdk::Context, _ctx: &egui::Context) {}
    fn notification(&mut self, method: &str, params: serde_json::Value, _ctx: &egui::Context) {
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
                Service::StartAgent { request } => {
                    let workspace = call.workspace.ok_or("Open a workspace first")?;
                    serde_json::to_string(&self.start(call.owner, workspace, request, ctx)?)
                        .map_err(|e| e.to_string())
                }
                Service::AgentUpdate {
                    id,
                    status,
                    message,
                    pr_url,
                } => {
                    self.jobs
                        .update(&call.owner, &id, status, message, pr_url)?;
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
    fn tick(&mut self, _ctx: &egui::Context) {
        self.jobs.poll();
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
        if ui.button("Configure harness…").clicked() {
            if let Some(host) = &self.host {
                host.request(Service::ManageAddons);
            }
        }
        ui.label("Host worktree agents · one at a time");
        ui.checkbox(&mut self.show_finished, "Show finished jobs");
        let mut cancel = None;
        let mut retry = None;
        let mut records: Vec<_> = self
            .jobs
            .records
            .values()
            .filter(|r| self.show_finished || !matches!(r.status.as_str(), "published" | "merged"))
            .cloned()
            .collect();
        records.sort_by_key(|r| !matches!(r.status.as_str(), "running" | "preparing"));
        egui::ScrollArea::vertical().show(ui, |ui| {
            for record in records {
                ui.separator();
                ui.strong(record.request.metadata["title"].as_str().unwrap_or(&record.request.key));
                ui.label(format!("{} · {}", record.request.assistant, record.status));
                ui.label(&record.message);
                ui.label(format!("Branch: {}", record.request.branch));
                if record.request.session.selection.mode == "plan" { ui.label("Planning · no worktree"); } else { ui.label("Worktree:"); ui.monospace(record.worktree.display().to_string()); }
                ui.horizontal_wrapped(|ui| {
                    if !record.worktree.as_os_str().is_empty() && ui.button("Copy path").clicked() { ctx.copy_text(record.worktree.display().to_string()); }
                    if ui.add_enabled(!self.jobs.is_removing(&record.id) && record.worktree.is_dir(), egui::Button::new("Open worktree")).clicked() { if let Some(host) = &self.host { host.request(Service::OpenWorkspace { path: record.worktree.clone() }); } }
                    if record.status == "published" {
                        if self.jobs.is_removing(&record.id) { ui.spinner(); ui.label("Removing job…"); }
                        else if ui.button("Remove job").clicked() { self.pending_remove = Some(record.id.clone()); }
                    }
                    if matches!(record.status.as_str(), "running" | "preparing") {
                        if self.jobs.owns(&record.id) { if ui.button("Stop").clicked() { cancel = Some(record.id.clone()); } }
                        else { ui.label("Running in another editor instance"); }
                    }
                });
                if matches!(record.status.as_str(), "blocked" | "needs_input" | "interrupted" | "cancelled") {
                    if record.result.as_ref().is_none_or(|r| r.status != "ready") { ui.label("Additional instructions for retry (optional)"); ui.text_edit_multiline(self.notes.entry(record.id.clone()).or_default()); }
                    if ui.button("Retry / resume").clicked() { retry = Some((record.clone(), false)); }
                    if record.result.as_ref().is_some_and(|r| r.status == "ready") && ui.button("Re-run coding and checks").clicked() { retry = Some((record.clone(), true)); }
                }
                if let Some(session) = &record.session_id { ui.label(format!("Session: {session}")); }
                if let Some(url) = &record.pr_url { ui.hyperlink_to("Open pull request", url); }
                if let Some(result) = &record.result { ui.collapsing("Result and validation", |ui| { ui.label(&result.summary); for test in &result.tests { ui.label(test); } }); }
            }
            ui.separator(); ui.strong("Foreground assistants");
            for harness in &self.jobs.environment.harnesses { if let Some(caps) = &harness.capabilities { ui.label(format!("{} · {}", harness.manifest.name, caps.status)); } }
            if self.jobs.records.is_empty() { ui.label("Label an issue ai:ready in an enabled GitHub queue, or start an isolated issue agent from its details."); }
        });
        if let Some(id) = cancel {
            self.jobs.cancel(&id);
        }
        if let Some(id) = self.pending_remove.clone() {
            let mut confirm = false;
            let mut dismiss = false;
            egui::Modal::new(egui::Id::new("remove_agent_job")).show(ctx, |ui| {
                ui.heading("Remove published job?");
                if let Some(record) = self.jobs.records.get(&id) {
                    ui.label(record.request.metadata["title"].as_str().unwrap_or(&record.request.key));
                    ui.monospace(record.worktree.display().to_string());
                }
                ui.label("Remove the local job history, worktree, and saved workspace entry. The pull request and branch are kept. Close editors using the worktree first; local changes must be saved elsewhere or committed before removal.");
                ui.horizontal(|ui| { confirm = ui.button("Remove job and worktree").clicked(); dismiss = ui.button("Cancel").clicked(); });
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
        println!("focus-addon-agents {}", env!("CARGO_PKG_VERSION"));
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
}
