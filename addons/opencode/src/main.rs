use egui;
use focus_addon_sdk::{
    AgentRecoveryStatus, AgentSessionCommand, AgentSessionUpdate, AgentWorkerInput, Context,
};
use focus_addon_support::{assistant_ui, runner::Panel, ui_theme};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};
mod agent_worker;
mod logging;
mod opencode_server;
mod opencode_ui;
#[cfg(test)]
fn test_frame(
    ctx: &egui::Context,
    input: egui::RawInput,
    render: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let mut output = ctx.run_ui(input, render);
    output.textures_delta.clear();
    output
}
enum AgentJob {
    Connecting {
        cwd: PathBuf,
        input: AgentWorkerInput,
        started: std::time::Instant,
    },
    Running(agent_worker::SharedJob),
}

struct RecoveryCheck {
    check: u64,
    result: std::sync::mpsc::Receiver<Result<AgentRecoveryStatus, String>>,
}

#[derive(Default)]
struct App {
    current: opencode_ui::OpenCodeUi,
    agent_jobs: HashMap<String, AgentJob>,
    recovery_checks: HashMap<String, RecoveryCheck>,
    cache: HashMap<PathBuf, opencode_ui::OpenCodeUi>,
    context: Context,
    sessions: BTreeMap<PathBuf, String>,
}
impl Panel for App {
    fn persistent_state(&self) -> Option<serde_json::Value> {
        self.context
            .workspace
            .as_ref()
            .map(|_| self.current.snapshot())
    }

    fn assistant_capabilities(&self) -> Option<focus_addon_sdk::AssistantCapabilities> {
        Some(self.current.assistant_capabilities())
    }
    fn start_assistant(
        &mut self,
        session: focus_addon_sdk::AssistantSession,
        _ctx: &egui::Context,
    ) -> Result<(), String> {
        if self.context.workspace.is_none() {
            return Err("Open a workspace first".into());
        }
        self.current.start_issue(session)
    }
    fn agent_session(
        &mut self,
        job: String,
        command: AgentSessionCommand,
        ctx: &egui::Context,
    ) -> Result<AgentSessionUpdate, String> {
        self.tick(ctx);
        match command {
            AgentSessionCommand::Start {
                cwd,
                mut input,
                skill_text,
            } => {
                if self.agent_jobs.contains_key(&job) {
                    return Err("OpenCode already has this background job".into());
                }
                if input
                    .resume
                    .as_deref()
                    .is_some_and(|id| self.current.session_id() == Some(id))
                {
                    return Err(
                        "Open another foreground OpenCode session before resuming this job".into(),
                    );
                }
                focus_addon_support::agent::materialize_remote_skill(
                    &self.context.storage,
                    &job,
                    &mut input,
                    skill_text,
                )?;
                self.current
                    .start(self.context.workspace.as_deref(), ctx.clone());
                self.agent_jobs.insert(
                    job,
                    AgentJob::Connecting {
                        cwd,
                        input: *input,
                        started: std::time::Instant::now(),
                    },
                );
            }
            AgentSessionCommand::Poll => {
                let state = self
                    .agent_jobs
                    .remove(&job)
                    .ok_or("Unknown OpenCode background job")?;
                match state {
                    AgentJob::Connecting {
                        cwd,
                        input,
                        started,
                    } => {
                        if let Some(server) = self.current.agent_connection(&cwd) {
                            self.agent_jobs.insert(
                                job,
                                AgentJob::Running(agent_worker::SharedJob::start(
                                    server, cwd, input,
                                )),
                            );
                        } else if started.elapsed() > std::time::Duration::from_secs(20) {
                            return Err(
                                "OpenCode could not connect; check the harness panel".into()
                            );
                        } else {
                            self.agent_jobs.insert(
                                job,
                                AgentJob::Connecting {
                                    cwd,
                                    input,
                                    started,
                                },
                            );
                        }
                    }
                    AgentJob::Running(state) => {
                        let update = state.poll();
                        if update.finished.is_none() {
                            self.agent_jobs.insert(job, AgentJob::Running(state));
                        }
                        return Ok(update);
                    }
                }
            }
            AgentSessionCommand::Cancel => match self.agent_jobs.get(&job) {
                Some(AgentJob::Running(job)) => job.cancel(),
                _ => {
                    self.agent_jobs.remove(&job);
                    return Ok(AgentSessionUpdate {
                        finished: Some(Err("OpenCode session cancelled".into())),
                        ..Default::default()
                    });
                }
            },
            AgentSessionCommand::Release => {
                self.agent_jobs.remove(&job);
            }
            AgentSessionCommand::CheckRecovery {
                check,
                session,
                cwd,
                quota,
            } => {
                let status = if quota {
                    AgentRecoveryStatus::QuotaUnknown
                } else if self.agent_jobs.contains_key(&job)
                    || session
                        .as_deref()
                        .is_some_and(|id| self.current.session_id() == Some(id))
                {
                    AgentRecoveryStatus::SessionBusy
                } else {
                    self.current
                        .start(self.context.workspace.as_deref(), ctx.clone());
                    if self
                        .recovery_checks
                        .get(&job)
                        .is_none_or(|probe| probe.check != check)
                        && let Some(server) = self.current.agent_connection(&cwd)
                    {
                        let (tx, result) = std::sync::mpsc::channel();
                        std::thread::spawn(move || {
                            let _ = tx.send(agent_worker::recovery_status(server, session));
                        });
                        self.recovery_checks
                            .insert(job.clone(), RecoveryCheck { check, result });
                    }
                    match self
                        .recovery_checks
                        .get(&job)
                        .filter(|probe| probe.check == check)
                        .map(|probe| probe.result.try_recv())
                    {
                        Some(Ok(result)) => {
                            self.recovery_checks.remove(&job);
                            result?
                        }
                        Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                            self.recovery_checks.remove(&job);
                            return Err("OpenCode status check stopped".into());
                        }
                        _ => AgentRecoveryStatus::Checking,
                    }
                };
                return Ok(AgentSessionUpdate {
                    recovery: Some(status),
                    ..Default::default()
                });
            }
            AgentSessionCommand::Reserve => (),
        }
        Ok(AgentSessionUpdate::default())
    }

    fn context(&mut self, context: Context, ctx: &egui::Context) {
        self.recovery_checks.clear();
        self.current.cancel_issue_start();
        self.tick(ctx);
        self.current.stop();
        if let Some(old) = self.context.workspace.take() {
            self.cache.insert(old, std::mem::take(&mut self.current));
        }
        self.context = context;
        if let Some(root) = &self.context.workspace {
            self.current = self.cache.remove(root).unwrap_or_default();
        }
        self.sessions = std::fs::read(self.context.storage.join("sessions.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .or_else(|| serde_json::from_value(self.context.state["sessions"].clone()).ok())
            .unwrap_or_default();
        if let Some(root) = &self.context.workspace {
            self.current.set_directory(root);
        }
        self.current.set_binary_path(
            self.context.state["binary_path"]
                .as_str()
                .unwrap_or_default(),
        );
        if let Some(id) = self
            .context
            .workspace
            .as_ref()
            .and_then(|p| self.sessions.get(p))
            .cloned()
        {
            self.current.remember_session(id);
        }
        if !self.context.persistent_state.is_null() {
            self.current
                .restore_snapshot(&self.context.persistent_state);
        }
        if self.context.workspace.is_some()
            && self.context.state["autostart"].as_bool() != Some(false)
        {
            self.current
                .start(self.context.workspace.as_deref(), ctx.clone());
        }
    }
    fn tick(&mut self, ctx: &egui::Context) {
        self.current.set_agent_sessions(
            self.agent_jobs
                .values()
                .filter_map(|job| match job {
                    AgentJob::Connecting { input, .. } => input.resume.clone(),
                    AgentJob::Running(job) => job.session(),
                })
                .collect(),
        );
        self.current.tick(ctx);
        if let (Some(root), Some(id)) = (
            &self.context.workspace,
            self.current.session_id().map(str::to_owned),
        ) {
            if self.sessions.get(root) != Some(&id) {
                self.sessions.insert(root.clone(), id);
            }
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.context.workspace.is_none() {
            ui.heading("Open a workspace");
            ui.label("Choose a workspace before starting this addon.");
            return;
        }
        self.current.show(ui, ctx);
    }
    fn state(&self) -> String {
        self.current.state().into()
    }
}
include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

fn main() {
    if print_addon_info() {
        return;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let mut paths: Vec<_> =
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
        paths.push(PathBuf::from(home).join(".opencode/bin"));
        if let Ok(path) = std::env::join_paths(paths) {
            /* Before any addon workers exist. */
            unsafe {
                std::env::set_var("PATH", path);
            }
        }
    }
    let command = std::env::args().nth(1);
    if matches!(
        command.as_deref(),
        Some("--agent-worker" | "--agent-delete-sessions")
    ) {
        // Startup only: keep the server in the outer worker's process group.
        unsafe {
            std::env::set_var("FOCUS_AGENT_WORKER", "1");
        }
        if command.as_deref() == Some("--agent-worker") {
            focus_addon_support::agent::entrypoint(agent_worker::run);
        } else {
            focus_addon_support::agent::session_deletion_entrypoint(agent_worker::delete_sessions);
        }
        return;
    }
    if std::env::args().any(|arg| arg == "--version") {
        println!("focus-addon-opencode {}", ADDON_BUILD_VERSION);
        return;
    }
    if let Some(result) = focus_addon_support::container::entry() {
        match result {
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("ERROR {error}");
                std::process::exit(1);
            }
        }
    }
    if let Err(error) = focus_addon_support::runner::run(App::default()) {
        eprintln!("ERROR Addon stopped: {error}");
        std::process::exit(1)
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;
    #[test]
    fn workspace_context_applies_binary_path_to_cached_ui_instances() {
        let ctx = egui::Context::default();
        let mut app = App::default();
        let context = |name: &str, binary: serde_json::Value| Context {
            workspace: Some(PathBuf::from(name)),
            state: serde_json::json!({"autostart":false,"binary_path":binary}),
            ..Default::default()
        };
        app.context(context("first", serde_json::json!("/first/opencode")), &ctx);
        assert_eq!(app.current.test_binary_path(), "/first/opencode");
        app.context(
            context("second", serde_json::json!("/container/opencode")),
            &ctx,
        );
        assert_eq!(app.current.test_binary_path(), "/container/opencode");
        app.context(
            context("first", serde_json::json!("/updated/opencode")),
            &ctx,
        );
        assert_eq!(app.current.test_binary_path(), "/updated/opencode");
        app.context(context("second", serde_json::Value::Null), &ctx);
        assert_eq!(app.current.test_binary_path(), "");
    }

    #[test]
    fn workspace_changes_preserve_drafts_and_hidden_events_update_status() {
        let root = std::env::temp_dir().join(format!(
            "focus-opencode-addon-workspace-{}",
            std::process::id()
        ));
        let ctx = egui::Context::default();
        let mut app = App::default();
        let context = |name: &str| Context {
            workspace: Some(root.join(name)),
            storage: root.join("data"),
            state: serde_json::json!({"autostart":false}),
            ..Default::default()
        };
        app.context(context("first"), &ctx);
        let (ui, _requests, events) = opencode_ui::OpenCodeUi::test_connection();
        app.current = ui;
        events.send(opencode_server::Event::Data(serde_json::json!({"type":"permission.asked","properties":{"id":"permission","sessionID":"session1","permission":"edit"}}))).unwrap();
        app.tick(&ctx);
        assert_eq!(app.state(), "Waiting for you");
        app.context(context("second"), &ctx);
        assert_eq!(app.current.test_draft(), "");
        app.context(context("first"), &ctx);
        assert_eq!(app.current.test_draft(), "OpenCode draft");
        let _ = std::fs::remove_dir_all(root);
    }
}
