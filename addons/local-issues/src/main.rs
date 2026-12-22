use focus_addon_sdk::{
    AgentCall, AgentEnvironment, Context, GithubQueuePage, Service, ServiceReply,
};
use focus_addon_support::runner::{self, Panel};
mod local_issues;
use focus_ci_cd_addon::workflow_labels;
use local_issues::{Issue, STATUS_LABELS, VERIFIED};
use std::{path::PathBuf, sync::mpsc};

include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

struct StatusFilter {
    text: String,
    terms: Vec<(&'static str, bool)>,
    error: Option<String>,
}

impl Default for StatusFilter {
    fn default() -> Self {
        Self {
            text: "!DONE".into(),
            terms: vec![("DONE", true)],
            error: None,
        }
    }
}

impl StatusFilter {
    fn update(&mut self) {
        let terms = self
            .text
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|term| !term.is_empty())
            .map(|term| {
                let name = term.strip_prefix('!').unwrap_or(term);
                STATUS_LABELS
                    .into_iter()
                    .find(|label| label.eq_ignore_ascii_case(name))
                    .map(|label| (label, term.starts_with('!')))
                    .ok_or_else(|| format!("Invalid status term: {term}"))
            })
            .collect::<Result<Vec<_>, _>>();
        match terms {
            Ok(terms) => {
                self.terms = terms;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn matches(&self, issue: &Issue) -> bool {
        self.terms.is_empty()
            || self.terms.iter().any(|(label, negated)| {
                issue
                    .labels
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(label))
                    != *negated
            })
    }
}

#[derive(Default)]
struct App {
    workspace: Option<PathBuf>,
    environment: AgentEnvironment,
    issues: Vec<Issue>,
    draft: Option<Issue>,
    original: Option<Issue>,
    label_search: String,
    status_filter: StatusFilter,
    pending_selection: Option<u64>,
    status: String,
    saving: Option<mpsc::Receiver<Result<Issue, String>>>,
}

impl App {
    fn reload(&mut self) {
        if let Some(workspace) = &self.workspace {
            match local_issues::list(workspace) {
                Ok(issues) => {
                    self.update_issues(issues);
                    self.status.clear();
                }
                Err(error) => self.status = error,
            }
        }
    }

    fn update_issues(&mut self, issues: Vec<Issue>) {
        if !self.dirty()
            && let Some(draft) = &self.draft
            && draft.id != 0
        {
            let refreshed = issues.iter().find(|issue| issue.id == draft.id).cloned();
            if let Some(issue) = refreshed {
                self.original = Some(issue.clone());
                self.draft = Some(issue);
            } else {
                self.set_draft(None);
            }
        }
        self.issues = issues;
    }

    fn dirty(&self) -> bool {
        self.draft
            .as_ref()
            .zip(self.original.as_ref())
            .is_some_and(|(draft, original)| {
                draft.title != original.title
                    || draft.description != original.description
                    || draft.labels != original.labels
            })
    }

    fn set_draft(&mut self, issue: Option<Issue>) {
        self.original = issue.clone();
        self.draft = issue;
        self.label_search.clear();
    }

    fn select(&mut self, id: u64) {
        let issue = if id == 0 {
            Some(Issue::default())
        } else {
            self.issues.iter().find(|issue| issue.id == id).cloned()
        };
        self.set_draft(issue);
        self.status.clear();
    }

    fn show_list(&mut self, ui: &mut egui::Ui, height: f32) {
        let start = ui.cursor().top();
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Filter by status");
            let input = ui
                .text_edit_singleline(&mut self.status_filter.text)
                .labelled_by(label.id);
            if input.changed() {
                self.status_filter.update();
            }
        });
        if let Some(error) = &self.status_filter.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let filter_height = ui.cursor().top() - start;
        egui::ScrollArea::vertical()
            .id_salt("issue_list")
            .max_height((height - filter_height).max(0.0))
            .min_scrolled_height(0.0)
            .auto_shrink(false)
            .show(ui, |ui| {
                let mut selected = None;
                ui.add_enabled_ui(self.saving.is_none(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("New issue").clicked() {
                            selected = Some(0);
                        }
                        if ui.button("Refresh").clicked() {
                            self.reload();
                        }
                    });
                    if self.issues.is_empty() {
                        ui.label("No local issues.");
                    }
                    let mut matching = self
                        .issues
                        .iter()
                        .filter(|issue| self.status_filter.matches(issue))
                        .peekable();
                    if !self.issues.is_empty() && matching.peek().is_none() {
                        ui.label("No issues match the status filter");
                    }
                    for issue in matching {
                        let active = self
                            .draft
                            .as_ref()
                            .is_some_and(|draft| draft.id == issue.id);
                        if ui
                            .selectable_label(active, format!("#{} {}", issue.id, issue.title))
                            .clicked()
                        {
                            selected = Some(issue.id);
                        }
                        show_chips(ui, &issue.labels);
                    }
                });
                if let Some(id) = selected
                    && self.draft.as_ref().is_none_or(|draft| draft.id != id)
                {
                    if self.dirty() {
                        self.pending_selection = Some(id);
                    } else {
                        self.select(id);
                    }
                }
            });
    }

    fn show_detail(&mut self, ui: &mut egui::Ui, height: f32, workspace: PathBuf) {
        let Some(draft) = &mut self.draft else {
            ui.label("Select an issue or create a new one.");
            return;
        };
        let footer_height = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
        egui::ScrollArea::vertical()
            .id_salt(("issue_detail", draft.id))
            .max_height((height - footer_height).max(0.0))
            .min_scrolled_height(0.0)
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.add_enabled_ui(self.saving.is_none(), |ui| {
                    ui.heading(if draft.id == 0 {
                        "New issue".into()
                    } else {
                        format!("Issue #{}", draft.id)
                    });
                    ui.label("Title");
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.title).desired_width(f32::INFINITY),
                    );
                    ui.label("Description");
                    ui.add(
                        egui::TextEdit::multiline(&mut draft.description)
                            .desired_width(f32::INFINITY),
                    );
                    ui.strong("Labels");
                    show_chips(ui, &draft.labels);
                    ui.label("Search labels");
                    ui.text_edit_singleline(&mut self.label_search);
                    let search = self.label_search.to_lowercase();
                    let options = local_issues::labels(&self.environment);
                    let matching: Vec<_> = options
                        .union(&draft.labels)
                        .filter(|label| {
                            label.as_str() != VERIFIED && label.to_lowercase().contains(&search)
                        })
                        .cloned()
                        .collect();
                    if matching.is_empty() {
                        ui.label("No matching labels.");
                    }
                    for label in matching {
                        let mut enabled = draft.labels.contains(&label);
                        if ui.checkbox(&mut enabled, &label).changed() {
                            if enabled {
                                draft.labels.insert(label);
                            } else {
                                draft.labels.remove(&label);
                            }
                        }
                    }
                    if let Some(plan) = &draft.plan {
                        ui.collapsing("Saved plan", |ui| ui.label(&plan.body));
                    }
                    if let Some(url) = &draft.review_url {
                        ui.hyperlink_to("Open review request", url);
                    }
                    if let Some(path) = &draft.worktree {
                        ui.label(format!("Agent worktree {}", path.display()));
                    }
                });
            });
        let (save, cancel) = ui
            .add_enabled_ui(self.saving.is_none(), |ui| {
                ui.horizontal(|ui| (ui.button("Save").clicked(), ui.button("Cancel").clicked()))
                    .inner
            })
            .inner;
        if save {
            let (sender, receiver) = mpsc::channel();
            let draft = draft.clone();
            let environment = self.environment.clone();
            std::thread::spawn(move || {
                let _ = sender.send(local_issues::save(&workspace, draft, &environment));
            });
            self.saving = Some(receiver);
            self.status.clear();
        } else if cancel {
            self.set_draft(None);
            self.reload();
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
            self.set_draft(None);
            self.pending_selection = None;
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
            Ok(issue) => {
                if self
                    .draft
                    .as_ref()
                    .is_some_and(|draft| draft.id == issue.id)
                {
                    self.original = Some(issue.clone());
                    self.draft = Some(issue);
                } else {
                    self.set_draft(Some(issue));
                }
                self.reload();
            }
            Err(error) => self.status = error,
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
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
        }
        if ui.available_width() >= 640.0 {
            let height = ui.available_height();
            ui.columns(2, |columns| {
                self.show_list(&mut columns[0], height);
                self.show_detail(&mut columns[1], height, workspace);
            });
        } else {
            let height = ui.available_height();
            self.show_list(ui, height * 0.4);
            ui.separator();
            self.show_detail(ui, ui.available_height(), workspace);
        }
        if let Some(id) = self.pending_selection {
            let modal =
                egui::Modal::new(egui::Id::new("discard_local_issue_edits")).show(ctx, |ui| {
                    ui.heading("Discard unsaved issue edits?");
                    ui.horizontal(|ui| {
                        if ui.button("Keep editing").clicked() {
                            self.pending_selection = None;
                        }
                        if ui.button("Discard edits").clicked() {
                            self.select(id);
                            self.pending_selection = None;
                        }
                    });
                });
            if modal.should_close() {
                self.pending_selection = None;
            }
        }
    }

    fn state(&self) -> String {
        if self.saving.is_some() {
            "Saving issue…".into()
        } else {
            self.status.clone()
        }
    }
}

fn show_chips(ui: &mut egui::Ui, labels: &std::collections::BTreeSet<String>) {
    if labels.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        for label in labels {
            let (light, dark) = if label.starts_with("ai:model:") {
                ([214, 231, 255], [39, 67, 109])
            } else if label.starts_with("ai:level:") {
                ([237, 223, 255], [73, 52, 105])
            } else if workflow_labels::GITHUB_REVIEW.contains(&label.as_str()) {
                ([255, 230, 195], [100, 65, 29])
            } else if label == VERIFIED || workflow_labels::ISSUE.contains(&label.as_str()) {
                ([208, 242, 220], [34, 79, 57])
            } else {
                ([230, 232, 235], [65, 68, 74])
            };
            let (rgb, foreground) = if ui.visuals().dark_mode {
                (dark, egui::Color32::WHITE)
            } else {
                (light, egui::Color32::BLACK)
            };
            let chip = egui::Frame::new()
                .fill(egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]))
                .corner_radius(5)
                .inner_margin(egui::Margin::symmetric(5, 2))
                .show(ui, |ui| {
                    ui.label(egui::RichText::new(label).color(foreground))
                });
            if label == VERIFIED {
                chip.response
                    .on_hover_text("Set by Agents after successful implementation handoff");
            }
        }
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_filter_defaults_to_not_done_and_retains_last_valid_terms() {
        let unlabeled = Issue::default();
        let mut done = unlabeled.clone();
        done.labels.insert("DONE".into());
        let mut todo_and_done = done.clone();
        todo_and_done.labels.insert("TODO".into());
        let mut filter = StatusFilter::default();
        assert_eq!(filter.text, "!DONE");
        assert!(filter.matches(&unlabeled));
        assert!(!filter.matches(&done));

        filter.text = "todo, !done BACKLOG".into();
        filter.update();
        assert!(filter.matches(&todo_and_done));
        assert!(filter.matches(&unlabeled));
        assert!(!filter.matches(&done));

        filter.text = "DONE, !unknown".into();
        filter.update();
        assert!(filter.error.is_some());
        assert!(!filter.matches(&done));

        filter.text.clear();
        filter.update();
        assert!(filter.error.is_none());
        assert!(filter.matches(&done));
    }

    #[test]
    fn refresh_updates_clean_details_and_keeps_dirty_drafts_at_their_original_revision() {
        let mut issue = Issue::default();
        issue.title.push_str("Issue");
        issue.id = 1;
        issue.revision = 1;
        let mut clean = App::default();
        clean.set_draft(Some(issue.clone()));
        let mut dirty = App::default();
        dirty.set_draft(Some(issue.clone()));
        dirty.draft.as_mut().unwrap().title = "Unsaved title".into();

        let mut updated = issue;
        updated.revision = 2;
        updated.labels.insert(VERIFIED.into());
        clean.update_issues(vec![updated.clone()]);
        dirty.update_issues(vec![updated]);

        assert!(!clean.dirty());
        assert_eq!(clean.draft.as_ref().unwrap().revision, 2);
        assert!(clean.draft.as_ref().unwrap().labels.contains(VERIFIED));
        assert!(dirty.dirty());
        assert_eq!(dirty.draft.as_ref().unwrap().revision, 1);
        assert_eq!(dirty.draft.as_ref().unwrap().title, "Unsaved title");
        assert!(dirty.issues[0].labels.contains(VERIFIED));
    }
}
