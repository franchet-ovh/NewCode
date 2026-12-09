use egui;
use focus_addon_sdk::Context;
use focus_addon_support::{assistant_ui, runner::Panel, ui_theme};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};
mod agent_worker;
mod app_server;
mod codex_ui;
mod logging;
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
#[derive(Default)]
struct App {
    current: codex_ui::CodexUi,
    cache: HashMap<PathBuf, codex_ui::CodexUi>,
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
        self.current
            .start_issue(session, self.context.workspace.as_deref())
    }
    fn agent_session(
        &mut self,
        job: String,
        command: focus_addon_sdk::AgentSessionCommand,
        ctx: &egui::Context,
    ) -> Result<focus_addon_sdk::AgentSessionUpdate, String> {
        self.tick(ctx);
        self.current.agent_session(
            job,
            command,
            &self.context.storage,
            self.context.workspace.as_deref(),
            ctx,
        )
    }

    fn context(&mut self, context: Context, ctx: &egui::Context) {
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
        self.current.launch_security = app_server::LaunchSecurity::from_state(&self.context.state);
        self.sessions = std::fs::read(self.context.storage.join("sessions.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .or_else(|| serde_json::from_value(self.context.state["sessions"].clone()).ok())
            .unwrap_or_default();
        if let Some(id) = self
            .context
            .workspace
            .as_ref()
            .and_then(|p| self.sessions.get(p))
            .cloned()
        {
            self.current.restore_session(id);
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
        self.current.tick(self.context.workspace.as_deref(), ctx);
        if let (Some(root), Some(id)) = (&self.context.workspace, self.current.saved_session()) {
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
        self.current
            .show(ui, self.context.workspace.as_deref(), ctx);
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
    if std::env::args().nth(1).as_deref() == Some("--agent-worker") {
        focus_addon_support::agent::entrypoint(agent_worker::run);
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--agent-delete-sessions") {
        focus_addon_support::agent::session_deletion_entrypoint(agent_worker::delete_sessions);
        return;
    }
    if std::env::args().any(|arg| arg == "--version") {
        println!("focus-addon-codex {}", ADDON_BUILD_VERSION);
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
