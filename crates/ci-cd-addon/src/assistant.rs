//! Issue-to-assistant handoff using catalogs advertised by installed addons.
use crate::{App, Detail, api::Host};
use focus_addon_sdk::{
    Action, AssistantCapabilities, AssistantSession, InstalledAssistant, Service, Widget as W,
};

impl App {
    fn selected_assistant(&self) -> Option<&InstalledAssistant> {
        self.state
            .assistants
            .iter()
            .find(|a| a.id == self.state.assistant)
    }
    pub(crate) fn update_assistants(&mut self, entries: Vec<InstalledAssistant>) {
        self.state.assistants = entries;
        if !self
            .state
            .assistants
            .iter()
            .any(|a| a.id == self.state.assistant)
        {
            self.state.assistant = self
                .state
                .assistants
                .iter()
                .find(|a| a.enabled)
                .or_else(|| self.state.assistants.first())
                .map(|a| a.id.clone())
                .unwrap_or_default();
            self.state.assistant_selection = Default::default();
        }
        if let Some(caps) = self
            .selected_assistant()
            .and_then(|a| a.capabilities.as_ref())
            && caps.validate(&self.state.assistant_selection).is_err()
        {
            self.state.assistant_selection = caps.preferred();
        }
        self.state.assistant_notice.clear();
    }
    pub(crate) fn load_assistants(&mut self, host: &mut impl Host) {
        let result = host
            .service(self.state.context.generation, Service::Assistants)
            .and_then(|reply| reply.result())
            .and_then(|text| {
                serde_json::from_str(&text).map_err(|e| format!("Invalid assistant catalog: {e}"))
            });
        match result {
            Ok(entries) => self.update_assistants(entries),
            Err(error) => self.state.assistant_notice = format!("Cannot load AI options: {error}"),
        }
    }
    pub(crate) fn assistant_options(&mut self, action: &Action) {
        let id = action.text("assistant");
        let changed = id != self.state.assistant;
        if self.state.assistants.iter().any(|a| a.id == id) {
            self.state.assistant = id;
        }
        let Some(mut caps) = self
            .selected_assistant()
            .and_then(|a| a.capabilities.clone())
        else {
            return;
        };
        if changed {
            self.state.assistant_selection = caps.preferred();
            return;
        }
        let model = action.text("assistant_model");
        if caps.models.iter().any(|m| m.id == model) {
            caps.default_model = model;
        }
        let mut selection = caps.preferred();
        let mode = action.text("assistant_mode");
        if caps.modes.iter().any(|m| m.id == mode) {
            selection.mode = mode;
        }
        let reasoning = action.text("assistant_reasoning");
        if reasoning.is_empty() {
            selection.reasoning = None;
        } else if caps
            .models
            .iter()
            .find(|m| m.id == selection.model)
            .is_some_and(|m| m.reasoning.contains(&reasoning))
        {
            selection.reasoning = Some(reasoning);
        }
        self.state.assistant_selection = selection;
    }
    pub(crate) fn issue_assistant(
        &mut self,
        host: &mut impl Host,
        action: &Action,
    ) -> Result<bool, String> {
        let chosen = action.text("assistant");
        if !chosen.is_empty() {
            self.state.assistant = chosen;
        }
        let selected = self
            .selected_assistant()
            .ok_or("Install Codex or OpenCode in Addons first")?;
        if !selected.enabled {
            return Err("Enable the selected assistant in Addons first".into());
        }
        let caps = selected
            .capabilities
            .as_ref()
            .ok_or("Connect or update the selected assistant to load AI options")?;
        let isolated = action.checked("isolated");
        if !caps.ready && !isolated {
            return Err(format!("{} is not ready: {}", selected.name, caps.status));
        }
        let mut selection = self.state.assistant_selection.clone();
        if action.values.contains_key("assistant_model") {
            selection.model = action.text("assistant_model");
        }
        if action.values.contains_key("assistant_mode") {
            selection.mode = action.text("assistant_mode");
        }
        if action.values.contains_key("assistant_reasoning") {
            let reasoning = action.text("assistant_reasoning");
            selection.reasoning = (!reasoning.is_empty()).then_some(reasoning);
        }
        caps.validate(&selection)?;
        if isolated && selection.mode == "plan" {
            return Err(
                "Select an implementation mode instead of Plan for an unattended issue agent"
                    .into(),
            );
        }
        let Detail::Item { value, pull: false } = &self.state.detail else {
            return Err("Select an issue first".into());
        };
        let name = selected.name.clone();
        let mut session = AssistantSession {
            selection,
            prompt: format!(
                "Work on this {} issue in the current workspace using the selected mode.\n\nRepository: {}\nIssue #{}: {}\nURL: {}\n\nIssue description:\n{}",
                self.provider.identity().name,
                self.repo()?.scope(),
                value.number.unwrap_or_default(),
                value.title,
                value.url.as_deref().unwrap_or_default(),
                value.body.as_deref().unwrap_or("No description provided.")
            ),
        };
        if isolated {
            let harness = host
                .service(self.state.context.generation, Service::AgentHarness)?
                .result()?;
            if self.state.assistant != harness {
                return Err(format!(
                    "Select {harness}, the configured Agents harness, before starting an isolated job"
                ));
            }
            let Detail::Item { value, pull: false } = &self.state.detail else {
                return Err("Select an issue first".into());
            };
            let repo = self.repo()?;
            let number = value.number.ok_or("Invalid issue number")?;
            let mut metadata = serde_json::json!({"repo":repo,"number":number,"title":value.title,"state":value.state,"base":action.text("base"),"url":value.url.as_deref().unwrap_or_default(),"queued":action.checked("queued"),"phase":if action.checked("queued") {"implementation"} else {"manual"}});
            let launcher = self.issue_launcher(
                host,
                &repo,
                number,
                action.checked("queued").then_some("ai:validated"),
            )?;
            metadata["workflow_launcher"] = serde_json::json!(launcher);
            if action.checked("queued") {
                session.prompt.push_str(&format!(
                    "\n\nValidated implementation plan:\n{}",
                    action.text("plan")
                ));
            }
            if self.provider.capabilities().prepare_draft {
                metadata["open_draft"] = serde_json::json!(true);
            } else {
                self.prepare_issue_branch(host, action, false)?;
            }
            let request = focus_addon_sdk::AgentRequest {
                key: repo.issue_key(number),
                assistant: self.state.assistant.clone(),
                remote: repo.remote,
                branch: action.text("branch"),
                session,
                skill: crate::automation::SKILL.into(),
                metadata,
                retry: false,
            };
            let record = self.start_issue_job(host, request)?;
            self.state.notice = format!(
                "Issue agent {}. Worktree: {}. See Agents for progress.",
                record.status,
                record.worktree.display()
            );
            return Ok(matches!(record.status.as_str(), "preparing" | "running"));
        }
        self.issue_branch(host, action)?;
        host.service(
            self.state.context.generation,
            Service::StartAssistant {
                addon: self.state.assistant.clone(),
                session,
            },
        )
        .and_then(|reply| reply.result())
        .map_err(|error| {
            format!("Issue branch checked out, but {name} could not start: {error}")
        })?;
        self.state.notice =
            format!("Issue branch checked out. A new session is starting in {name}.");
        Ok(false)
    }
    pub(crate) fn issue_assistant_widgets(&self) -> Vec<W> {
        let mut widgets = vec![W::heading("Work with an assistant")];
        if !self.state.assistant_notice.is_empty() {
            widgets.push(W::text(&self.state.assistant_notice));
        }
        if self.state.assistants.is_empty() {
            widgets.push(W::text(
                "Install and enable Codex or OpenCode in Addons to start an AI session.",
            ));
        } else {
            widgets.push(select(
                "assistant",
                "Assistant",
                &self.state.assistant,
                self.state
                    .assistants
                    .iter()
                    .map(|a| {
                        (
                            a.id.clone(),
                            format!("{}{}", a.name, if a.enabled { "" } else { " (disabled)" }),
                        )
                    })
                    .collect(),
            ));
        }
        let assistant = self.selected_assistant();
        let caps = assistant.and_then(|a| a.capabilities.as_ref());
        if let Some(caps) = caps {
            widgets.extend(self.capability_widgets(caps));
        }
        if let Some(assistant) = assistant {
            if !assistant.enabled {
                widgets.push(W::text("Enable this assistant in Addons first."));
            } else if let Some(error) = &assistant.error {
                widgets.push(W::text(error));
            } else if let Some(caps) = caps {
                if !caps.ready {
                    widgets.push(W::text(format!("{}: {}", assistant.name, caps.status)));
                }
            } else {
                widgets.push(W::text("Waiting for assistant capabilities. Connect the assistant, or update it if these options do not appear."));
            }
        }
        widgets.push(W::Checkbox {
            id: "isolated".into(),
            label: "Run unattended in an isolated worktree (Agents)".into(),
            checked: false,
        });
        widgets.push(W::button("assistant_refresh", "Reload AI options"));
        widgets.push(W::Button {
            style: focus_addon_sdk::ButtonStyle {
                role: focus_addon_sdk::ButtonRole::Primary,
                ..Default::default()
            },
            id: "issue_assistant".into(),
            label: "Create branch, checkout & start AI".into(),
            enabled: assistant.is_some_and(|a| a.enabled && a.error.is_none())
                && caps.is_some_and(|c| {
                    c.ready && c.validate(&self.state.assistant_selection).is_ok()
                }),
        });
        widgets
    }
    fn capability_widgets(&self, caps: &AssistantCapabilities) -> Vec<W> {
        let selection = &self.state.assistant_selection;
        let mut widgets = vec![
            select(
                "assistant_model",
                "Model",
                &selection.model,
                caps.models
                    .iter()
                    .map(|m| (m.id.clone(), m.label.clone()))
                    .collect(),
            ),
            select(
                "assistant_mode",
                "Mode",
                &selection.mode,
                caps.modes
                    .iter()
                    .map(|m| (m.id.clone(), m.label.clone()))
                    .collect(),
            ),
        ];
        if let Some(model) = caps.models.iter().find(|m| m.id == selection.model) {
            let mut options = vec![(String::new(), "Provider default".into())];
            options.extend(model.reasoning.iter().map(|r| (r.clone(), r.clone())));
            widgets.push(select(
                "assistant_reasoning",
                "Reasoning",
                selection.reasoning.as_deref().unwrap_or(""),
                options,
            ));
        }
        widgets
    }
}
fn select(id: &str, label: &str, value: &str, options: Vec<(String, String)>) -> W {
    W::Select {
        id: id.into(),
        label: label.into(),
        value: value.into(),
        options,
        on_change: Some("assistant_options".into()),
    }
}
