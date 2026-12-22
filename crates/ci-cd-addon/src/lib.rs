mod api;
mod assistant;
mod automation;
mod automation_lifecycle;
mod issue_workflow;
mod provider;
#[cfg(test)]
mod tests;
mod view;
mod workflows;

pub use api::Host;
use api::read;
use focus_addon_sdk::{
    Action, Connection, Context, Message, PROTOCOL_VERSION, ServiceCall, ServiceReply,
};
pub use provider::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
struct Cleanup {
    repo: Repo,
    workspace: PathBuf,
    number: u64,
    branch: String,
    sha: String,
    base: String,
    #[serde(default)]
    local_done: bool,
    #[serde(default)]
    remote_done: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    automation: BTreeMap<String, bool>,
    #[serde(default)]
    associations: BTreeMap<String, u64>,
    #[serde(default)]
    cleanup: Vec<Cleanup>,
    #[serde(default)]
    remotes: BTreeMap<PathBuf, String>,
}
#[derive(Default)]
enum Detail {
    Item {
        value: Box<Item>,
        pull: bool,
    },
    CreatePr {
        head: String,
        title: String,
        body: String,
    },
    #[default]
    None,
}
struct App {
    provider: Box<dyn Provider>,
    state: State,
}

struct State {
    assistants: Vec<focus_addon_sdk::InstalledAssistant>,
    assistant: String,
    assistant_selection: focus_addon_sdk::AssistantSelection,
    assistant_notice: String,
    context: Context,
    repos: Vec<Repo>,
    selected: usize,
    metadata: Repository,
    items: Vec<Item>,
    pulls: bool,
    page: u32,
    more: bool,
    query: String,
    detail: Detail,
    drafts: BTreeMap<String, BTreeMap<String, Value>>,
    notice: String,
    notice_error: bool,
    stored: Stored,
    refreshed: Option<Instant>,
    automation_checked: Option<Instant>,
    automation_workers: usize,
    max_parallel_tasks: std::num::NonZeroUsize,
    issue_label_checks: issue_workflow::LabelChecks,
    reply_checks: BTreeMap<(String, u64), Instant>,
    finished_issues: BTreeSet<issue_workflow::IssueKey>,
    cooldown: Option<Instant>,
    branch: String,
}
impl Default for State {
    fn default() -> Self {
        Self {
            context: Context::default(),
            repos: vec![],
            selected: 0,
            metadata: Repository::default(),
            items: vec![],
            pulls: false,
            page: 1,
            more: false,
            query: String::new(),
            detail: Detail::None,
            drafts: BTreeMap::new(),
            notice: String::new(),
            notice_error: false,
            stored: Stored::default(),
            refreshed: None,
            automation_checked: None,
            automation_workers: 0,
            max_parallel_tasks: std::num::NonZeroUsize::MIN,
            issue_label_checks: BTreeMap::new(),
            reply_checks: BTreeMap::new(),
            finished_issues: BTreeSet::new(),
            cooldown: None,
            branch: String::new(),
            assistants: vec![],
            assistant: String::new(),
            assistant_selection: Default::default(),
            assistant_notice: String::new(),
        }
    }
}
impl App {
    fn new(provider: impl Provider + 'static) -> Self {
        Self {
            provider: Box::new(provider),
            state: State::default(),
        }
    }

    fn call<T>(
        &mut self,
        host: &mut impl Host,
        operation: impl FnOnce(&mut dyn Provider, &mut Request) -> ProviderResult<T>,
    ) -> ProviderResult<T> {
        let mut cx = Request {
            host,
            generation: self.state.context.generation,
        };
        let result = operation(self.provider.as_mut(), &mut cx);
        if let Err(ProviderError {
            kind: ErrorKind::RateLimit { retry_seconds },
            ..
        }) = &result
        {
            self.state.cooldown =
                Some(Instant::now() + Duration::from_secs((*retry_seconds).clamp(1, 86400)));
        }
        result
    }

    fn issue(&mut self, host: &mut impl Host, repo: &Repo, number: u64) -> Result<Item, String> {
        Ok(self.call(host, |provider, cx| {
            provider.item(cx, repo, ItemKind::Issue, number)
        })?)
    }

    fn repo(&self) -> Result<Repo, String> {
        self.state
            .repos
            .get(self.state.selected)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "The workspace has no {} remote",
                    self.provider.identity().remote_name
                )
            })
    }
    fn association(&self, repo: &Repo, branch: &str) -> String {
        format!(
            "{}:{}:{branch}",
            self.state
                .context
                .workspace
                .as_deref()
                .unwrap_or(std::path::Path::new(""))
                .display(),
            repo.scope()
        )
    }
    fn store(&self) -> Result<(), String> {
        fs::create_dir_all(&self.state.context.storage).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                &self.state.context.storage,
                fs::Permissions::from_mode(0o700),
            )
            .map_err(|e| e.to_string())?;
        }
        let path = self.state.context.storage.join("state.json");
        let temporary = path.with_extension("tmp");
        fs::write(
            &temporary,
            serde_json::to_vec_pretty(&self.state.stored).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        fs::rename(temporary, path).map_err(|e| e.to_string())
    }
    fn reset(&mut self, context: Context, host: &mut impl Host) -> Result<(), String> {
        self.state = State {
            context,
            issue_label_checks: std::mem::take(&mut self.state.issue_label_checks),
            reply_checks: std::mem::take(&mut self.state.reply_checks),
            finished_issues: std::mem::take(&mut self.state.finished_issues),
            ..State::default()
        };
        self.state.stored = fs::read(self.state.context.storage.join("state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if self.state.context.workspace.is_none() {
            return Ok(());
        }
        let names = read(host, self.state.context.generation, &["remote"])?;
        for remote in names.lines() {
            let url = read(
                host,
                self.state.context.generation,
                &["remote", "get-url", remote],
            )?;
            if let Some(repo) = self.provider.parse_remote(remote, url.trim()) {
                self.state.repos.push(repo);
            }
        }
        let preferred = self
            .state
            .context
            .workspace
            .as_ref()
            .and_then(|w| self.state.stored.remotes.get(w))
            .map(String::as_str)
            .unwrap_or("origin");
        self.state.selected = self
            .state
            .repos
            .iter()
            .position(|r| r.remote == preferred)
            .unwrap_or(0);
        if self.state.repos.is_empty() {
            eprintln!(
                "INFO Agents queue unavailable: workspace has no {} remote",
                self.provider.identity().remote_name
            );
            return Ok(());
        }
        eprintln!(
            "INFO Agents queue for {} is {}",
            self.repo()?.slug(),
            if self.automation_enabled() {
                "enabled"
            } else {
                "paused"
            }
        );
        self.load_repository(host)
    }
    fn load_repository(&mut self, host: &mut impl Host) -> Result<(), String> {
        let repo = self.repo()?;
        self.state.items.clear();
        self.state.page = 1;
        self.state.detail = Detail::None;
        let mut metadata = self.call(host, |provider, cx| provider.repository(cx, &repo))?;
        metadata.preferred_base = self.call(host, |provider, cx| {
            provider.preferred_base(cx, &repo, &metadata.default_branch)
        })?;
        self.state.metadata = metadata;
        self.state.branch = read(
            host,
            self.state.context.generation,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?
        .trim()
        .to_owned();
        if let Some(workspace) = &self.state.context.workspace {
            self.state
                .stored
                .remotes
                .insert(workspace.clone(), repo.remote);
            self.store()?;
        }
        self.refresh(host, false)
    }
    fn refresh(&mut self, host: &mut impl Host, more: bool) -> Result<(), String> {
        if self
            .state
            .cooldown
            .is_some_and(|until| until > Instant::now())
        {
            return Err(
                "Requests are paused until the rate-limit retry time. Try again later.".into(),
            );
        }
        let repo = self.repo()?;
        let page = if more { self.state.page + 1 } else { 1 };
        let kind = ItemKind::for_review(self.state.pulls);
        let listing = self.call(host, |provider, cx| {
            provider.list(cx, &repo, Listing::Updated(kind), page)
        })?;
        self.state.more = listing.more;
        if !more {
            self.state.items.clear();
        }
        for item in listing.items {
            if !self
                .state
                .items
                .iter()
                .any(|existing| existing.number == item.number)
            {
                self.state.items.push(item);
            }
        }
        self.state.page = page;
        self.state.refreshed = Some(Instant::now());
        self.state.branch = read(
            host,
            self.state.context.generation,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?
        .trim()
        .to_owned();
        Ok(())
    }
    fn perform(&mut self, host: &mut impl Host, action: Action) -> Result<(), String> {
        if action.generation != self.state.context.generation {
            return Ok(());
        }
        let form = self.form_key();
        let draft: BTreeMap<_, _> = action
            .values
            .iter()
            .filter(|(key, _)| {
                matches!(
                    key.as_str(),
                    "branch" | "base" | "reuse" | "title" | "body" | "delete"
                )
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !draft.is_empty() {
            self.state.drafts.insert(form.clone(), draft);
        }
        let completes_form = matches!(
            action.id.as_str(),
            "create_pr" | "branch" | "issue_assistant"
        );
        self.state.notice.clear();
        self.state.notice_error = false;
        match action.id.as_str() {
            "issues" | "pulls" => {
                self.state.pulls = action.id == "pulls";
                self.state.detail = Detail::None;
                self.refresh(host, false)?;
            }
            "repository" => {
                let remote = action.text("remote");
                let selected = self
                    .state
                    .repos
                    .iter()
                    .position(|r| r.remote == remote)
                    .ok_or("Select a repository")?;
                if self.state.selected != selected {
                    self.state.selected = selected;
                    self.state.automation_checked = None;
                }
                self.load_repository(host)?;
            }
            "refresh" => {
                self.refresh(host, false)?;
                self.check_cleanup(host)?;
            }
            "more" => self.refresh(host, true)?,
            "filter" => self.state.query = action.text("query"),
            "new_pr" => self.prepare_pr(host)?,
            "create_pr" => self.create_pr(host, &action)?,
            "branch" => self.issue_branch(host, &action)?,
            "issue_assistant" => {
                self.issue_assistant(host, &action)?;
            }
            "assistant_options" => self.assistant_options(&action),
            "automation_toggle" => self.toggle_automation()?,
            "automation_sync" => (),
            "assistant_refresh" => self.load_assistants(host),
            "merge" => self.merge(host, &action)?,
            "cleanup" => self.check_cleanup(host)?,
            id if id.starts_with("item:") => {
                let number: u64 = id[5..].parse().map_err(|_| "Invalid issue number")?;
                let repo = self.repo()?;
                let kind = ItemKind::for_review(self.state.pulls);
                let value =
                    self.call(host, |provider, cx| provider.item(cx, &repo, kind, number))?;
                self.state.detail = Detail::Item {
                    value: Box::new(value),
                    pull: self.state.pulls,
                };
                if !self.state.pulls {
                    self.load_assistants(host);
                }
            }
            _ => (),
        }
        if completes_form {
            self.state.drafts.remove(&form);
        }
        Ok(())
    }
    fn report(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            self.state.notice_error = true;
            self.state.notice = error;
        }
    }
}

/// Serve the addon over the editor protocol on stdin and stdout.
pub fn run(provider: impl Provider + 'static) -> Result<(), String> {
    let mut connection = Connection::new(io::BufReader::new(io::stdin()), io::stdout());
    let mut app = App::new(provider);
    let queue_method = app.provider.identity().queue_method;
    let queue_changed_method = app.provider.identity().queue_changed;
    let queue_error = app.provider.identity().queue_error;
    while let Some(message) = connection.receive().map_err(|e| e.to_string())? {
        let mut reveal_detail = false;
        match message.method.as_deref() {
            Some("initialize") => {
                let params = message.params.unwrap_or_default();
                if params["protocol"].as_u64() != Some(PROTOCOL_VERSION as u64) {
                    return Err("Unsupported host protocol".into());
                }
                connection
                    .send(Message::response(
                        message.id.unwrap_or(0),
                        json!({"protocol":PROTOCOL_VERSION}),
                    ))
                    .map_err(|e| e.to_string())?;
                let context =
                    serde_json::from_value(params["context"].clone()).map_err(|e| e.to_string())?;
                let result = app.reset(context, &mut connection);
                app.report(result);
                if !app.state.repos.is_empty()
                    && let Ok(jobs) = app.tracked_jobs(&mut connection)
                {
                    app.update_finished_issues(&jobs);
                }
            }
            Some("context.changed") => {
                let context = serde_json::from_value(message.params.unwrap_or_default())
                    .map_err(|e| e.to_string())?;
                let result = app.reset(context, &mut connection);
                app.report(result);
            }
            Some("action") => {
                let action: Action = serde_json::from_value(message.params.unwrap_or_default())
                    .map_err(|e| e.to_string())?;
                if action.generation != app.state.context.generation {
                    continue;
                }
                reveal_detail = action.id.starts_with("item:")
                    || matches!(action.id.as_str(), "new_pr" | "create_pr");
                if action.id != "filter" {
                    connection.publish(&app.view(true))?;
                }
                let queue_changed =
                    matches!(action.id.as_str(), "repository" | "automation_toggle");
                let sync = action.id == "automation_sync";
                let result = app.perform(&mut connection, action);
                if queue_changed
                    || (sync
                        && app.automation_enabled()
                        && app.queue_cooldown_remaining().is_none())
                {
                    connection
                        .send(Message::notification(
                            queue_changed_method,
                            json!({
                                "generation":app.state.context.generation, "invalidate":queue_changed
                            }),
                        ))
                        .map_err(|error| error.to_string())?;
                }
                app.report(result);
            }
            Some(method) if method == queue_method => {
                let Some(id) = message.id else { continue };
                let result =
                    serde_json::from_value::<ServiceCall>(message.params.unwrap_or_default())
                        .map_err(|error| error.to_string())
                        .and_then(|call| {
                            if call.generation != app.state.context.generation {
                                return Err("Workspace changed".into());
                            }
                            if app.queue_cooldown_remaining().is_some() {
                                return Err(
                                    "Requests are paused until the rate-limit retry time".into()
                                );
                            }
                            if let focus_addon_sdk::Service::PrepareLocalReview {
                                provider,
                                request,
                            } = call.service
                            {
                                if provider.id() != app.provider.identity().id {
                                    return Err("PR/MR manager changed".into());
                                }
                                return encode(Some(
                                    app.prepare_local_review(&mut connection, request)?,
                                ));
                            }
                            match app.provider.queue_request(call.service)? {
                                QueueRequest::List { cursor } => {
                                    let page = app.queue_page(&mut connection, cursor)?;
                                    app.provider.queue_response(page)
                                }
                                QueueRequest::Draft(request) => {
                                    encode(app.prepare_draft(&mut connection, request)?)
                                }
                                QueueRequest::Prepare { request, recovery } => encode(
                                    app.prepare_queued_issue(&mut connection, request, recovery)?,
                                ),
                            }
                        });
                let reply = match result {
                    Ok(value) => ServiceReply::success(value),
                    Err(error) => {
                        app.report(Err(error.clone()));
                        ServiceReply::error(queue_error, error)
                    }
                };
                connection
                    .send(Message::response(id, reply))
                    .map_err(|error| error.to_string())?;
            }
            Some("tick" | "agents.parallelism") => {
                if message.method.as_deref() == Some("agents.parallelism") {
                    let params = message.params.as_ref().unwrap_or(&Value::Null);
                    if params["generation"].as_u64() != Some(app.state.context.generation) {
                        continue;
                    }
                    let Ok(limit) = serde_json::from_value(params["limit"].clone()) else {
                        continue;
                    };
                    if app.state.max_parallel_tasks == limit {
                        continue;
                    }
                    app.state.max_parallel_tasks = limit;
                    app.state.automation_checked = None;
                }
                let visible = message
                    .params
                    .as_ref()
                    .and_then(|v| v["visible"].as_bool())
                    .unwrap_or(false);
                if !app.state.cooldown.is_some_and(|t| t > Instant::now())
                    && let Err(error) = app.issue_workflow_tick(&mut connection)
                    && !app.state.repos.is_empty()
                    && !error.starts_with("Install and enable Agents")
                {
                    eprintln!("WARN Agents issue workflow check failed: {error}");
                    app.report(Err(error));
                }
                if !app.state.repos.is_empty()
                    && !app.state.cooldown.is_some_and(|t| t > Instant::now())
                {
                    let result = app.automation_tick(&mut connection);
                    if let Err(error) = &result {
                        eprintln!("WARN Agents queue check failed: {error}");
                    }
                    app.report(result);
                    let result = app.check_cleanup(&mut connection);
                    app.report(result);
                    if visible
                        && app
                            .state
                            .refreshed
                            .is_some_and(|t| t.elapsed() >= issue_workflow::ISSUE_POLL_INTERVAL)
                    {
                        let result = app.refresh(&mut connection, false);
                        app.report(result);
                    }
                }
            }
            Some("shutdown") => break,
            Some("assistants.changed") => {
                let params = message.params.unwrap_or_default();
                if params["generation"].as_u64() == Some(app.state.context.generation)
                    && let Ok(entries) = serde_json::from_value(params["assistants"].clone())
                {
                    app.update_assistants(entries);
                }
            }
            _ => (),
        }
        let mut view = app.view(false);
        view.reveal_detail = reveal_detail;
        connection.publish(&view)?;
    }
    Ok(())
}

pub mod local_issues;

pub mod workflow_labels {
    pub const READY: &str = "ai:ready";
    pub const VALIDATED: &str = "ai:validated";
    pub const RUNNING: &str = "ai:running";
    pub const ASKING: &str = "ai:asking";
    pub const AUTOMERGE: &str = "ai:automerge";
    pub const AUTO_MERGE: &str = "ai:auto-merge";
    pub const FIX_TESTS: &str = "ai:fix_tests";
    pub const ISSUE: &[&str] = &[READY, VALIDATED, RUNNING, ASKING];
    pub const GITHUB_REVIEW: &[&str] = &[AUTOMERGE, AUTO_MERGE, FIX_TESTS];
}

/// Shared label-based implementation selection for issue providers.
pub use automation::label_selection;
/// Instructions used for implementation requests.
pub const SOLVE_ISSUE_SKILL: &str = include_str!("../skills/solve-issue/SKILL.md");
/// Instructions used for planning requests.
pub const PLAN_ISSUE_SKILL: &str = include_str!("../skills/plan-issue/SKILL.md");
