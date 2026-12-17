use focus_addon_sdk::{
    AgentCall, AgentEnvironment, Context, GithubQueuePage, Service, ServiceReply,
};
use focus_addon_support::runner::{self, Panel};
use focus_ci_cd_addon::local_issues::{self, Issue};
use std::{path::PathBuf, sync::mpsc};

include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

#[derive(Default)]
struct App {
    workspace: Option<PathBuf>,
    environment: AgentEnvironment,
    issues: Vec<Issue>,
    draft: Option<Issue>,
    status: String,
    saving: Option<mpsc::Receiver<Result<(), String>>>,
}

impl App {
    fn reload(&mut self) {
        if let Some(workspace) = &self.workspace {
            match local_issues::list(workspace) {
                Ok(issues) => {
                    self.issues = issues;
                    self.status.clear();
                }
                Err(error) => self.status = error,
            }
        }
    }

    fn call(&mut self, call: AgentCall) -> Result<String, String> {
        if call.owner != "agents" {
            return Err("Local issue workflow requests are restricted to Agents".into());
        }
        let workspace = call
            .workspace
            .and_then(|path| path.canonicalize().ok())
            .filter(|path| self.workspace.as_ref() == Some(path))
            .ok_or("Workspace changed")?;
        self.environment = call.environment;
        match call.service {
            Service::LocalIssueQueue => {
                let requests = local_issues::queue(&workspace, &self.environment)?;
                serde_json::to_string(&GithubQueuePage {
                    requests,
                    next: None,
                })
                .map_err(|error| error.to_string())
            }
            Service::PrepareLocalIssue { request, recovery } => serde_json::to_string(
                &local_issues::prepare(&workspace, &self.environment, request, recovery.is_some())?,
            )
            .map_err(|error| error.to_string()),
            Service::SaveLocalIssueResult { record } => {
                local_issues::save_result(&workspace, &record, &self.environment)?;
                self.reload();
                Ok("Local issue saved".into())
            }
            _ => Err("Unsupported local issue service".into()),
        }
    }
}

impl Panel for App {
    fn context(&mut self, context: Context, _: &egui::Context) {
        let workspace = context.workspace.and_then(|path| path.canonicalize().ok());
        if workspace != self.workspace {
            self.workspace = workspace;
            self.issues.clear();
            self.draft = None;
            self.saving = None;
            self.status.clear();
        }
        self.reload();
    }

    fn notification(&mut self, method: &str, params: serde_json::Value, _: &egui::Context) {
        if method == "agents.environment"
            && let Ok(environment) = serde_json::from_value(params)
        {
            self.environment = environment;
        }
    }

    fn service(&mut self, call: AgentCall, _: &egui::Context) -> ServiceReply {
        self.call(call)
            .map(ServiceReply::success)
            .unwrap_or_else(|error| ServiceReply::error("local_issues", error))
    }

    fn tick(&mut self, _: &egui::Context) {
        let Some(saving) = &self.saving else { return };
        let result = match saving.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("Issue save stopped unexpectedly".into()),
        };
        self.saving = None;
        match result {
            Ok(()) => {
                self.draft = None;
                self.reload();
            }
            Err(error) => self.status = error,
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &egui::Context) {
        ui.heading("Local Issues");
        let Some(workspace) = self.workspace.clone() else {
            ui.label("Open a workspace to manage issues.");
            return;
        };
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        if self.saving.is_some() {
            ui.label("Saving issue…");
            return;
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(draft) = &mut self.draft {
                ui.label(if draft.id == 0 {
                    "New issue".into()
                } else {
                    format!("Edit issue #{}", draft.id)
                });
                ui.label("Title");
                ui.text_edit_singleline(&mut draft.title);
                ui.label("Description");
                ui.text_edit_multiline(&mut draft.description);
                let options = local_issues::labels(&self.environment);
                ui.collapsing("Labels", |ui| {
                    for label in options.union(&draft.labels).cloned().collect::<Vec<_>>() {
                        let mut enabled = draft.labels.contains(&label);
                        if ui.checkbox(&mut enabled, &label).changed() {
                            if enabled {
                                draft.labels.insert(label);
                            } else {
                                draft.labels.remove(&label);
                            }
                        }
                    }
                });
                if let Some(plan) = &draft.plan {
                    ui.collapsing("Saved plan", |ui| ui.label(&plan.body));
                }
                if let Some(url) = &draft.review_url {
                    ui.hyperlink_to("Open review request", url);
                }
                if let Some(path) = &draft.worktree {
                    ui.label(format!("Agent worktree {}", path.display()));
                }
                let (save, cancel) = ui
                    .horizontal(|ui| (ui.button("Save").clicked(), ui.button("Cancel").clicked()))
                    .inner;
                if save {
                    let (sender, receiver) = mpsc::channel();
                    let draft = draft.clone();
                    let environment = self.environment.clone();
                    std::thread::spawn(move || {
                        let result =
                            local_issues::save(&workspace, draft, &environment).map(|_| ());
                        let _ = sender.send(result);
                    });
                    self.saving = Some(receiver);
                    self.status.clear();
                } else if cancel {
                    self.draft = None;
                    self.reload();
                }
            } else {
                ui.horizontal(|ui| {
                    if ui.button("New issue").clicked() {
                        self.draft = Some(Issue::default());
                    }
                    if ui.button("Refresh").clicked() {
                        self.reload();
                    }
                });
                if self.issues.is_empty() {
                    ui.label("No local issues.");
                }
                for issue in &self.issues {
                    if ui
                        .button(format!("#{} {}", issue.id, issue.title))
                        .clicked()
                    {
                        self.draft = Some(issue.clone());
                    }
                    if !issue.labels.is_empty() {
                        ui.label(issue.labels.iter().cloned().collect::<Vec<_>>().join(", "));
                    }
                }
            }
        });
    }

    fn state(&self) -> String {
        if self.saving.is_some() {
            "Saving issue…".into()
        } else {
            self.status.clone()
        }
    }
}

fn main() {
    if print_addon_info() {
        return;
    }
    if std::env::args().any(|arg| arg == "--version") {
        println!("focus-addon-local-issues {}", ADDON_BUILD_VERSION);
        return;
    }
    if let Err(error) = runner::run(App::default()) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
