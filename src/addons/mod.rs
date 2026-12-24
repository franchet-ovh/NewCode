//! Installed executable addons. Native UI and credential handling stay in the host.
mod agent_broker;
mod assistant;
mod catalog;
mod container;
pub(crate) use container::import_for_install as import_container_addon;
mod credentials;
mod installation;
mod language;
mod manager;
mod packages;
mod persistence;
mod process;
mod ui;
pub(crate) fn inspect_addon_directory(directory: &Path) -> Result<Manifest, String> {
    installation::load_package_manifest(&packages::active_payload(directory)?, None)
}

pub(crate) fn install_addon_directory(root: &Path, directory: &Path) -> Result<(), String> {
    let directory = packages::active_payload(directory)?;
    let manifest = installation::load_package_manifest(&directory, packages::target())?;
    let prepared = packages::prepare_directory(root, &directory, manifest)?;
    packages::commit(root, prepared).map(|_| ())
}
mod services;
mod settings;
mod surface;
#[cfg(test)]
pub(crate) mod tests;
mod widgets;

use crate::dev_container::Runtime;
use eframe::egui;
use focus_addon_sdk::{
    Action, Context, Manifest, Message, Service, ServiceCall, ServiceReply, View,
};
use process::Process;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

pub(crate) struct Addon {
    pub manifest: Manifest,
    directory: PathBuf,
    binding: Option<Arc<packages::Binding>>,
    storage: PathBuf,
    enabled: bool,
    process: Option<Process>,
    error: Option<String>,
    view: View,
    values: BTreeMap<String, serde_json::Value>,
    icon: Option<egui::TextureHandle>,
    working: bool,
    incarnation: u64,
    surface: surface::Surface,
    seed: serde_json::Value,
    status: String,
}
impl Addon {
    fn use_binding(&mut self, binding: Arc<packages::Binding>) {
        if self
            .binding
            .as_ref()
            .is_none_or(|old| old.payload != binding.payload)
        {
            self.icon = None;
            self.view = View::default();
            self.values.clear();
            self.status.clear();
        }
        self.manifest = binding.manifest.clone();
        self.binding = Some(binding);
    }
}

struct Task {
    addon: String,
    process_generation: u64,
    request: u64,
    call: ServiceCall,
}
impl Task {
    fn background(&self) -> bool {
        self.addon == "agents"
            && matches!(
                self.call.service,
                Service::AgentFetch { .. }
                    | Service::AgentSession {
                        command: focus_addon_sdk::AgentSessionCommand::Reserve
                            | focus_addon_sdk::AgentSessionCommand::Start { .. }
                            | focus_addon_sdk::AgentSessionCommand::Poll
                            | focus_addon_sdk::AgentSessionCommand::Cancel
                            | focus_addon_sdk::AgentSessionCommand::Release,
                        ..
                    }
                    | Service::AgentJobs {
                        operation: focus_addon_sdk::AgentJobOperation::Save {
                            worker_generation: Some(_),
                            ..
                        }
                    }
                    | Service::CancelAgentFetch { .. }
            )
    }
}
struct Completion {
    task: Task,
    reply: ServiceReply,
    changed: bool,
}
struct Credentials {
    addon: String,
    secret: String,
    result: String,
    pending: Option<mpsc::Receiver<Result<(), String>>>,
}

pub(crate) struct Addons {
    pub language: Option<crate::lsp::Provider>,
    language_session: u64,
    language_idle: Option<(PathBuf, String, usize)>,
    language_retiring: Option<language::Retiring>,
    language_paths: BTreeMap<PathBuf, PathBuf>,
    pub entries: Vec<Addon>,
    pub active: Option<String>,
    pub detail: bool,
    pub suppressed: Vec<String>,
    storage_root: Option<PathBuf>,
    empty_storage: Option<tempfile::TempDir>,
    context: Context,
    runtime: Option<Runtime>,
    generation: Arc<AtomicU64>,
    process_generation: u64,
    retiring: BTreeMap<String, mpsc::Receiver<()>>,
    restarting: std::collections::BTreeSet<String>,
    discovery_retry: Option<std::time::Instant>,
    tx: mpsc::Sender<Completion>,
    rx: mpsc::Receiver<Completion>,
    confirm: Option<Task>,
    worktree_jobs: usize,
    host_tasks: BTreeMap<String, usize>,
    credentials: Option<Credentials>,
    pub notice: Option<String>,
    cache: crate::assistant_ui::content::CommonMarkCache,
    manager: manager::Manager,
    log_levels: BTreeMap<String, crate::logging::Level>,
    assistants: assistant::Broker,
    agent_broker: agent_broker::Broker,
}
impl Default for Addons {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let empty_storage = tempfile::tempdir().ok();
        let storage_root = empty_storage
            .as_ref()
            .map(|directory| directory.path().to_path_buf());
        Self {
            language: None,
            language_session: 0,
            language_idle: None,
            language_retiring: None,
            language_paths: BTreeMap::new(),
            entries: vec![],
            active: None,
            detail: false,
            suppressed: vec![],
            storage_root,
            empty_storage,
            context: Context::default(),
            runtime: None,
            generation: Arc::new(AtomicU64::new(0)),
            process_generation: 0,
            retiring: BTreeMap::new(),
            restarting: Default::default(),
            discovery_retry: None,
            tx,
            rx,
            confirm: None,
            worktree_jobs: 0,
            host_tasks: BTreeMap::new(),
            credentials: None,
            notice: None,
            cache: Default::default(),
            manager: Default::default(),
            log_levels: Default::default(),
            assistants: Default::default(),
            agent_broker: Default::default(),
        }
    }
}
impl Drop for Addons {
    fn drop(&mut self) {
        for fetch in self.agent_broker.fetches.values() {
            fetch.cancel.store(true, Ordering::SeqCst);
        }
        for addon in &mut self.entries {
            if let Some(process) = addon.process.take() {
                process.stop_now();
            }
        }
        for (_, done) in std::mem::take(&mut self.retiring) {
            let _ = done.recv_timeout(Duration::from_secs(10));
        }
    }
}

impl Addons {
    pub(crate) fn image_viewer_enabled(&self) -> bool {
        self.entries
            .iter()
            .any(|addon| addon.enabled && addon.manifest.image_viewer)
    }

    pub fn set_workspace_storage(&mut self, workspace: Option<&Path>) {
        self.empty_storage = None;
        self.storage_root = None;
        let result = match workspace {
            Some(path) => crate::app_paths::workspace_dir(path),
            None => tempfile::tempdir().map(|directory| {
                let path = directory.path().to_path_buf();
                self.empty_storage = Some(directory);
                path
            }),
        };
        match result {
            Ok(path) => self.storage_root = Some(path),
            Err(error) => self.notice = Some(format!("Cannot configure add-on storage: {error}")),
        }
    }

    fn addon_storage(&self, id: &str) -> Result<PathBuf, String> {
        self.storage_root
            .as_ref()
            .map(|root| root.join("addon-data").join(id))
            .ok_or_else(|| "Workspace add-on storage is unavailable".into())
    }

    pub fn set_log_levels(&mut self, levels: &BTreeMap<String, crate::logging::Level>) {
        self.log_levels = levels.clone();
    }

    pub fn apply_settings(
        &mut self,
        enabled: &BTreeMap<String, bool>,
        state: &BTreeMap<String, serde_json::Value>,
    ) {
        for addon in &mut self.entries {
            addon.enabled = !self.suppressed.contains(&addon.manifest.id)
                && enabled
                    .get(&addon.manifest.id)
                    .copied()
                    .unwrap_or(addon.manifest.enabled_by_default);
            addon.seed = state.get(&addon.manifest.id).cloned().unwrap_or_default();
        }
    }

    pub fn switch_workspace(
        &mut self,
        workspace: Option<&Path>,
        runtime: Option<&Runtime>,
        enabled: &BTreeMap<String, bool>,
        state: &BTreeMap<String, serde_json::Value>,
    ) {
        self.retain_background_processes();
        self.entries.retain(|addon| addon.manifest.id == "agents");
        self.restarting.clear();
        self.active = None;
        self.credentials = None;
        self.manager = Default::default();
        self.enable_update_checks();
        self.set_workspace_storage(workspace);
        self.discover(enabled);
        if let Some(root) = &self.storage_root {
            for addon in &mut self.entries {
                addon.storage = root.join("addon-data").join(&addon.manifest.id);
            }
        }
        self.apply_settings(enabled, state);
        self.sync(workspace, runtime);
    }

    fn retain_background_processes(&mut self) {
        for addon in &mut self.entries {
            if addon.manifest.id == "agents" {
                continue;
            }
            if let Some(process) = addon.process.take() {
                if self.agent_broker.has_sessions(addon.incarnation) {
                    self.agent_broker
                        .park(addon.manifest.id.clone(), addon.incarnation, process);
                } else {
                    self.retiring
                        .insert(addon.manifest.id.clone(), process.retire());
                }
            }
            addon.error = None;
            addon.working = false;
        }
    }

    pub fn sync(&mut self, workspace: Option<&Path>, runtime: Option<&Runtime>) {
        let workspace = workspace.map(Path::to_path_buf);
        if self.context.workspace == workspace && self.runtime.as_ref() == runtime {
            return;
        }
        for addon in &mut self.entries {
            if let Some(process) = &addon.process {
                addon.surface.flush_input(process, self.context.generation);
            }
        }
        self.context.workspace = workspace;
        self.context.runtime = runtime.map(Into::into);
        self.runtime = runtime.cloned();
        self.context.generation = self.context.generation.wrapping_add(1);
        self.agent_broker.published.clear();
        self.stop_language();
        self.language_idle = None;
        self.language_paths.clear();
        self.cancel_assistant_requests();
        self.generation
            .store(self.context.generation, Ordering::SeqCst);
        self.detail = false;
        if let Some(task) = self.confirm.take() {
            self.respond(task, ServiceReply::error("context", "Workspace changed"));
        }
        for addon in &mut self.entries {
            addon.view = View::default();
            addon.values.clear();
            addon.surface.workspace_changed();
            addon.status.clear();
            if addon.manifest.execution == focus_addon_sdk::Execution::Workspace {
                if let Some(process) = addon.process.take() {
                    if self.agent_broker.has_sessions(addon.incarnation) {
                        self.agent_broker.park(
                            addon.manifest.id.clone(),
                            addon.incarnation,
                            process,
                        );
                    } else {
                        self.retiring
                            .insert(addon.manifest.id.clone(), process.retire());
                    }
                }
                addon.error = None;
                addon.working = false;
                continue;
            }
            if let Some(process) = &addon.process {
                let mut context = self.context.clone();
                context.storage = addon.storage.clone();
                context.state = addon.seed.clone();
                let _ = process.send(Message::notification("context.changed", context));
            }
        }
    }
    pub fn activate(&mut self, id: String, ctx: &egui::Context) {
        if !self.restarting.contains(&id) {
            self.activate_addon(id, ctx, true);
        }
    }

    fn activate_addon(&mut self, id: String, ctx: &egui::Context, reattach: bool) {
        if self.installation_pending(&id) || self.retiring.contains_key(&id) {
            return;
        }
        let log_level = self
            .log_levels
            .get(&id)
            .copied()
            .unwrap_or_else(crate::logging::editor_level);
        if self
            .entries
            .iter()
            .any(|a| a.manifest.id == id && a.manifest.panel == focus_addon_sdk::Panel::Left)
        {
            self.active = Some(id.clone());
            self.detail = false;
        }
        let Some(addon) = self
            .entries
            .iter_mut()
            .find(|a| a.manifest.id == id && a.enabled)
        else {
            return;
        };
        if addon.process.is_none() {
            self.agent_broker.published.clear();
            if let Err(error) = std::fs::create_dir_all(&addon.storage) {
                addon.error = Some(format!("Cannot create workspace add-on storage: {error}"));
                return;
            }
            let mut context = self.context.clone();
            context.storage = addon.storage.clone();
            context.state = addon.seed.clone();
            addon.surface = Default::default();
            if reattach
                && let Some((incarnation, process)) = self.agent_broker.reattach(&id, &context)
            {
                addon.use_binding(process.binding.clone());
                addon.incarnation = incarnation;
                addon.process = Some(process);
                addon.error = None;
            } else {
                let binding = match &addon.binding {
                    Some(binding) => binding.clone(),
                    None => match packages::try_bind(&addon.directory) {
                        Ok(Some(binding)) => Arc::new(binding),
                        Ok(None) => {
                            if !reattach {
                                self.restarting.insert(id);
                            }
                            ctx.request_repaint_after(Duration::from_millis(100));
                            return;
                        }
                        Err(error) => {
                            addon.error = Some(error);
                            return;
                        }
                    },
                };
                addon.use_binding(binding.clone());
                match Process::start_bound(binding, &context, ctx, log_level) {
                    Ok(process) => {
                        addon.process = Some(process);
                        addon.error = None;
                        self.process_generation += 1;
                        addon.incarnation = self.process_generation;
                    }
                    Err(error) => addon.error = Some(error),
                }
            }
        }
        if let Some(process) = &addon.process {
            let _ = process.send(Message::notification(
                "view.activated",
                serde_json::json!({"generation":self.context.generation}),
            ));
        }
    }
    fn respond(&mut self, task: Task, reply: ServiceReply) {
        if let Some(addon) = self
            .entries
            .iter_mut()
            .find(|a| a.manifest.id == task.addon)
        {
            if task.process_generation != addon.incarnation {
                return;
            }
            if let Some(process) = &addon.process {
                let _ = process.send(Message::response(task.request, reply));
            }
        }
    }
    fn spawn(&mut self, task: Task, ctx: &egui::Context) {
        if task.call.generation != self.context.generation && !task.background() {
            self.respond(task, ServiceReply::error("context", "Workspace changed"));
            return;
        }
        if matches!(task.call.service, Service::AgentJobs { .. }) {
            self.workspace_agent_jobs(task, ctx);
            return;
        }
        if task.call.service.issue_provider().is_some() {
            self.route_issue_queue(task, ctx);
            return;
        }
        if matches!(task.call.service, Service::AgentSession { .. }) {
            self.route_agent_session(task, ctx);
            return;
        }
        if matches!(
            &task.call.service,
            Service::AgentHarness
                | Service::Agents
                | Service::StartAgent { .. }
                | Service::AgentUpdate { .. }
                | Service::AgentGit { .. }
        ) {
            self.agent_service(task, ctx);
            return;
        }
        if matches!(
            &task.call.service,
            Service::CancelAgentFetch { .. }
                | Service::ManageAddons
                | Service::OpenWorkspace { .. }
                | Service::OpenAgentWorktree { .. }
        ) {
            if task.addon != "agents"
                || !self.entries.iter().any(|a| {
                    a.manifest.id == task.addon
                        && a.incarnation == task.process_generation
                        && a.process.is_some()
                })
            {
                self.respond(
                    task,
                    ServiceReply::error("scope", "This service is restricted to Agents"),
                );
                return;
            }
            match &task.call.service {
                Service::CancelAgentFetch { workspace, job_id } => {
                    for ((incarnation, _), fetch) in &self.agent_broker.fetches {
                        if *incarnation == task.process_generation
                            && &fetch.job_id == job_id
                            && workspace.as_ref().or(self.context.workspace.as_ref())
                                == Some(&fetch.workspace)
                        {
                            fetch.cancel.store(true, Ordering::SeqCst);
                        }
                    }
                }
                Service::ManageAddons => {
                    self.open_manager();
                    self.manager.selected = Some("agents".into());
                }
                Service::OpenAgentWorktree { path, runtime } => {
                    if self.context.runtime.as_ref() != Some(runtime) {
                        self.respond(
                            task,
                            ServiceReply::error("context", "Reconnect the original Dev Container"),
                        );
                        return;
                    }
                    self.agent_broker.open_container_worktree =
                        Some((path.clone(), runtime.clone()));
                }
                Service::OpenWorkspace { path } => {
                    self.agent_broker.open = Some(path.clone());
                }
                _ => {}
            }
            self.respond(task, ServiceReply::success("Requested"));
            return;
        }
        let Some(addon) = self
            .entries
            .iter_mut()
            .find(|a| a.manifest.id == task.addon)
        else {
            return;
        };
        if addon.process.is_none() || addon.incarnation != task.process_generation {
            return;
        }
        if matches!(
            &task.call.service,
            Service::Assistants | Service::StartAssistant { .. }
        ) {
            self.assistant_service(task, ctx);
            return;
        }
        if matches!(
            task.call.service,
            Service::RemoveAgentJob { .. }
                | Service::DeleteAgentIssue { .. }
                | Service::PruneClosedAgentIssue { .. }
        ) && task.addon != "agents"
        {
            self.respond(
                task,
                ServiceReply::error("scope", "Job removal is restricted to Agents"),
            );
            return;
        }
        let manifest = addon.manifest.clone();
        let mut workspace = self.context.workspace.clone();
        let mut runtime = self.runtime.clone();
        let execution_service = task.call.service.clone();
        let pruning_sources = matches!(execution_service, Service::PruneClosedAgentIssue { .. })
            .then(|| {
                self.entries
                    .iter()
                    .filter(|a| a.enabled && matches!(a.manifest.id.as_str(), "github" | "gitlab"))
                    .map(|a| a.manifest.clone())
                    .collect::<Vec<_>>()
            });
        let deletion_harnesses = if matches!(
            execution_service,
            Service::DeleteAgentIssue { .. } | Service::PruneClosedAgentIssue { .. }
        ) {
            self.entries
                .iter()
                .filter(|addon| {
                    addon.manifest.background_agents
                        && addon.manifest.agent_session_deletion
                        && addon.manifest.category == "IA Harness"
                        && !self.installation_pending(&addon.manifest.id)
                })
                .map(|addon| {
                    (
                        addon.manifest.id.clone(),
                        (
                            addon.directory.clone(),
                            addon.binding.clone(),
                            addon.seed.clone(),
                        ),
                    )
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        let mut manifest = manifest;
        if let Service::AgentFetch {
            owner,
            workspace: source,
            ..
        } = &task.call.service
        {
            if task.addon != "agents" {
                self.respond(
                    task,
                    ServiceReply::error("scope", "Fetch delegation is restricted to Agents"),
                );
                return;
            }
            let Some(source_addon) = self.entries.iter().find(|a| a.manifest.id == *owner) else {
                self.respond(
                    task,
                    ServiceReply::error("scope", "Source addon is unavailable"),
                );
                return;
            };
            manifest = source_addon.manifest.clone();
            workspace = Some(source.clone());
            runtime = None;
        }
        if let Some(addon) = self
            .entries
            .iter_mut()
            .find(|a| a.manifest.id == task.addon)
        {
            addon.working = true;
        }
        *self.host_tasks.entry(task.addon.clone()).or_default() += 1;
        let fetch_cancel = if let Service::AgentFetch {
            workspace, job_id, ..
        } = &task.call.service
        {
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.agent_broker.fetches.insert(
                (task.process_generation, task.request),
                agent_broker::AgentFetch {
                    workspace: workspace.clone(),
                    job_id: job_id.clone(),
                    cancel: cancel.clone(),
                },
            );
            Some(cancel)
        } else {
            None
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let generation = self.generation.clone();
        let changing = matches!(&task.call.service, Service::Git { operation } if operation.changes_worktree());
        if changing {
            self.worktree_jobs += 1;
        }
        std::thread::spawn(move || {
            let reply = if generation.load(Ordering::SeqCst) != task.call.generation
                && !task.background()
            {
                ServiceReply::error("context", "Workspace changed")
            } else if let Service::DeleteAgentIssue { id, group, .. }
            | Service::PruneClosedAgentIssue { id, group } = &execution_service
            {
                workspace
                    .as_deref()
                    .ok_or_else(|| "Open the job workspace first".to_owned())
                    .and_then(|workspace| {
                        let store = agent_broker::store::Store::new(
                            workspace,
                            runtime.as_ref().map(Into::into),
                        )?;
                        agent_broker::delete_workspace_issue(
                            &store,
                            runtime.as_ref(),
                            id,
                            group,
                            &deletion_harnesses,
                            pruning_sources.as_deref(),
                            matches!(
                                &execution_service,
                                Service::DeleteAgentIssue { force: true, .. }
                            ),
                        )
                    })
                    .map(|deleted| {
                        ServiceReply::success(if deleted {
                            "Issue deleted"
                        } else {
                            "Issue open"
                        })
                    })
                    .unwrap_or_else(|error| ServiceReply::error("agent", error))
            } else if let Service::RemoveAgentJob { id } = &execution_service {
                workspace
                    .as_deref()
                    .ok_or_else(|| "Open the job workspace first".to_owned())
                    .and_then(|workspace| {
                        let store = agent_broker::store::Store::new(
                            workspace,
                            runtime.as_ref().map(Into::into),
                        )?;
                        agent_broker::remove_workspace_job(&store, id)
                    })
                    .map(|_| ServiceReply::success("Job removed"))
                    .unwrap_or_else(|e| ServiceReply::error("agent", e))
            } else if let (
                Service::AgentFetch {
                    workspace,
                    remote,
                    branch,
                    ..
                },
                Some(cancel),
            ) = (&execution_service, fetch_cancel.as_ref())
            {
                services::git::fetch_agent(&manifest, workspace, remote, branch, cancel)
                    .map(|_| ServiceReply::success("Fetched"))
                    .unwrap_or_else(|e| ServiceReply::error("git", e))
            } else {
                services::execute(
                    &manifest,
                    workspace.as_deref(),
                    runtime.as_ref(),
                    execution_service,
                )
            };
            let changed =
                matches!(&task.call.service, Service::Git { operation } if operation.mutation());
            let _ = tx.send(Completion {
                task,
                reply,
                changed,
            });
            ctx.request_repaint();
        });
    }
    /// Return true after any Git mutation, including partially completed failures.
    pub fn tick(&mut self, ctx: &egui::Context, dirty: bool, visible: bool) -> bool {
        self.retiring.retain(|_, completion| {
            matches!(completion.try_recv(), Err(mpsc::TryRecvError::Empty))
        });
        if !self.retiring.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(25));
        }
        for id in std::mem::take(&mut self.restarting) {
            if self.retiring.contains_key(&id) || self.installation_pending(&id) {
                self.restarting.insert(id);
                continue;
            }
            let active = self.active.clone();
            let detail = self.detail;
            self.activate_addon(id, ctx, false);
            self.active = active;
            self.detail = detail;
        }
        let starters: Vec<_> = self
            .entries
            .iter()
            .filter(|a| {
                a.enabled
                    && (a.manifest.panel == focus_addon_sdk::Panel::Right
                        || a.manifest.id == "agents")
                    && a.process.is_none()
                    && a.error.is_none()
            })
            .map(|a| a.manifest.id.clone())
            .collect();
        for id in starters {
            let active = self.active.clone();
            let detail = self.detail;
            self.activate(id, ctx);
            self.active = active;
            self.detail = detail;
        }
        let mut changed = false;
        while let Ok(completion) = self.rx.try_recv() {
            if matches!(completion.task.call.service, Service::AgentFetch { .. }) {
                self.agent_broker
                    .fetches
                    .remove(&(completion.task.process_generation, completion.task.request));
            }
            if matches!(completion.task.call.service, Service::AgentGit { .. })
                && let Some(count) = self.host_tasks.get_mut("agents")
            {
                *count = count.saturating_sub(1);
            }
            if let Some(count) = self.host_tasks.get_mut(&completion.task.addon) {
                *count = count.saturating_sub(1);
            }
            if matches!(&completion.task.call.service, Service::Git { operation } if operation.changes_worktree())
            {
                self.worktree_jobs = self.worktree_jobs.saturating_sub(1);
            }
            changed |=
                completion.changed && completion.task.call.generation == self.context.generation;
            if self
                .host_tasks
                .get(&completion.task.addon)
                .copied()
                .unwrap_or(0)
                == 0
                && let Some(addon) = self.entries.iter_mut().find(|a| {
                    a.manifest.id == completion.task.addon
                        && a.manifest.ui == focus_addon_sdk::Presentation::Surface
                })
            {
                addon.working = false;
            }
            let reply = if matches!(completion.task.call.service, Service::AgentJobs { .. })
                && !completion.task.background()
                && completion.task.call.generation != self.context.generation
            {
                ServiceReply::error("context", "Workspace changed")
            } else {
                completion.reply
            };
            self.respond(completion.task, reply);
        }
        let mut tasks = Vec::new();
        let mut assistant_events = Vec::new();
        let mut language_events = Vec::new();
        for addon in &mut self.entries {
            let mut failure = None;
            if let Some(process) = &mut addon.process {
                if process.ready && process.last_tick.elapsed() > Duration::from_secs(30) {
                    let _ = process.send(Message::notification("tick", serde_json::json!({"visible": visible && self.active.as_ref() == Some(&addon.manifest.id)})));
                    process.last_tick = std::time::Instant::now();
                }
                for _ in 0..64 {
                    let event = match process.receiver.try_recv() {
                        Ok(event) => event,
                        Err(_) => break,
                    };
                    let message = match event {
                        Ok(message) => message,
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    };
                    match message.method.as_deref() {
                        None if message.id == Some(0) => {
                            if message
                                .result
                                .as_ref()
                                .and_then(|v| v.get("protocol"))
                                .and_then(|v| v.as_u64())
                                == Some(focus_addon_sdk::PROTOCOL_VERSION as u64)
                            {
                                if addon.manifest.ui == focus_addon_sdk::Presentation::Surface
                                    && message
                                        .result
                                        .as_ref()
                                        .and_then(|v| v.get("surface"))
                                        .and_then(|v| v.as_u64())
                                        != Some(1)
                                {
                                    failure = Some("Unsupported addon UI surface version".into());
                                } else {
                                    if !addon.manifest.languages.is_empty()
                                        && message
                                            .result
                                            .as_ref()
                                            .and_then(|v| v["language"].as_u64())
                                            != Some(1)
                                    {
                                        failure = Some(
                                            "Addon does not support language protocol 1".into(),
                                        );
                                    } else {
                                        process.ready = true;
                                    }
                                }
                            } else {
                                failure = Some("Addon protocol handshake failed".into());
                            }
                        }
                        Some(
                            "lsp.started" | "lsp.stopped" | "lsp.status" | "lsp.message"
                            | "lsp.retry",
                        ) => {
                            language_events.push((
                                addon.manifest.id.clone(),
                                addon.incarnation,
                                message,
                            ));
                        }
                        Some(
                            "assistant.capabilities"
                            | "github.queue_changed"
                            | "gitlab.queue_changed",
                        )
                        | None => {
                            assistant_events.push((
                                addon.manifest.id.clone(),
                                addon.incarnation,
                                message,
                            ));
                        }
                        Some("panel.status") => {
                            if let Some(params) = message.params
                                && params["generation"].as_u64() == Some(self.context.generation)
                            {
                                addon.status = params["state"].as_str().unwrap_or_default().into();
                            }
                        }
                        Some("surface.frame") => {
                            match serde_json::from_value::<focus_addon_support::surface::Frame>(
                                message.params.unwrap_or_default(),
                            ) {
                                Ok(frame) if frame.generation == self.context.generation => {
                                    addon.status = frame.state.clone();
                                    if let Err(error) = addon.surface.accept(ctx, frame) {
                                        failure = Some(error);
                                    }
                                }
                                Ok(frame) => {
                                    if let Err(error) = addon.surface.resources(ctx, &frame) {
                                        failure = Some(error);
                                    }
                                }
                                Err(_) => failure = Some("Invalid addon surface frame".into()),
                            }
                        }
                        Some("view.update") => {
                            match serde_json::from_value::<View>(message.params.unwrap_or_default())
                            {
                                Ok(view) if view.generation == self.context.generation => {
                                    if view.reveal_detail
                                        && !view.detail.is_empty()
                                        && self.active.as_ref() == Some(&addon.manifest.id)
                                    {
                                        self.detail = true;
                                    }
                                    if addon.view.form != view.form {
                                        addon.values.clear();
                                        if self.active.as_ref() == Some(&addon.manifest.id) {
                                            self.detail = !view.detail.is_empty();
                                        }
                                    }
                                    widgets::sync_selections(&view.sidebar, &mut addon.values);
                                    widgets::sync_selections(&view.detail, &mut addon.values);
                                    addon.working = view.busy;
                                    addon.view = view;
                                }
                                Ok(_) => (),
                                Err(_) => failure = Some("Addon sent an invalid view".into()),
                            }
                        }
                        Some("host.call") => {
                            if let Some(request) = message.id {
                                match serde_json::from_value::<ServiceCall>(
                                    message.params.unwrap_or_default(),
                                ) {
                                    Ok(call) => tasks.push(Task {
                                        addon: addon.manifest.id.clone(),
                                        process_generation: addon.incarnation,
                                        request,
                                        call,
                                    }),
                                    Err(_) => {
                                        let _ = process.send(Message::response(
                                            request,
                                            ServiceReply::error(
                                                "invalid_request",
                                                "Unsupported host service request",
                                            ),
                                        ));
                                    }
                                }
                            }
                        }
                        _ => (),
                    }
                }
                if process.expired() && failure.is_none() {
                    failure =
                        Some("Addon stopped or initialization timed out. Use Restart.".into());
                }
                if let Some(error) = process.launch_error.take() {
                    failure = Some(error);
                }
            }
            if let Some(error) = failure {
                log::warn!("Addon failed id={}", addon.manifest.id);
                addon.error = Some(error);
                if let Some(process) = addon.process.take() {
                    self.retiring
                        .insert(addon.manifest.id.clone(), process.retire());
                }
                addon.working = false;
            }
        }
        for (addon, incarnation, message) in assistant_events {
            if !self.agent_event(&addon, incarnation, &message, ctx) {
                self.assistant_event(addon, incarnation, message);
            }
        }
        for (addon, incarnation, message) in language_events {
            self.language_event(&addon, incarnation, message);
        }
        self.poll_language();
        if self.language_retiring.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        for task in tasks {
            if task.call.generation != self.context.generation && !task.background() {
                self.respond(task, ServiceReply::error("context", "Workspace changed"));
            } else if dirty
                && matches!(&task.call.service, Service::Git { operation } if operation.changes_worktree())
            {
                if self.confirm.is_none() {
                    self.confirm = Some(task);
                } else {
                    self.respond(
                        task,
                        ServiceReply::error(
                            "busy",
                            "Another checkout is waiting for unsaved files",
                        ),
                    );
                }
            } else {
                self.spawn(task, ctx);
            }
        }
        if self.entries.iter().any(|a| a.process.is_some()) {
            let interval = if self
                .entries
                .iter()
                .any(|a| a.process.is_some() && a.manifest.languages.is_empty())
            {
                100
            } else {
                30_000
            };
            ctx.request_repaint_after(Duration::from_millis(interval));
        }
        self.poll_assistants();
        self.poll_agents();
        changed
    }
    pub fn checkout_waiting(&self) -> bool {
        self.confirm.is_some()
    }
    pub fn worktree_busy(&self) -> bool {
        self.worktree_jobs > 0
    }
    pub fn confirm_checkout(&mut self, allow: bool, ctx: &egui::Context) {
        if let Some(task) = self.confirm.take() {
            if allow {
                self.spawn(task, ctx);
            } else {
                self.respond(
                    task,
                    ServiceReply::error("cancelled", "Checkout cancelled; unsaved files were kept"),
                );
            }
        }
    }
}
