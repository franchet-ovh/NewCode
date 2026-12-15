mod api;
mod assistant;
mod automation;
mod automation_lifecycle;
mod gitlab;
mod issue_workflow;
#[cfg(test)]
mod tests;
mod view;
mod workflows;

use api::{Api, Host, read};
use focus_addon_sdk::{
    Action, Connection, Context, Message, PROTOCOL_VERSION, Service, ServiceCall, ServiceReply,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::PathBuf,
    time::{Duration, Instant},
};

static GITLAB_ORIGIN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn provider() -> &'static str {
    if GITLAB_ORIGIN.get().is_some() {
        "gitlab"
    } else {
        "github"
    }
}
fn provider_text(text: &str) -> String {
    if provider() == "github" {
        return text.into();
    }
    text.replace("GitHub.com", "GitLab")
        .replace("GitHub", "GitLab")
        .replace("Pull requests", "Merge requests")
        .replace("Pull request", "Merge request")
        .replace("pull requests", "merge requests")
        .replace("pull request", "merge request")
        .replace("PR", "MR")
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Repo {
    remote: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    instance: String,
    owner: String,
    name: String,
}
impl Repo {
    fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
    fn scope(&self) -> String {
        if self.instance.is_empty() {
            self.slug()
        } else {
            format!("{}/{}", self.instance, self.slug())
        }
    }
    fn issue_key(&self, number: u64) -> String {
        format!("{}#{number}", self.scope())
    }
    fn endpoint(&self) -> String {
        if self.instance.is_empty() {
            format!("repos/{}", self.slug())
        } else {
            format!(
                "{}/api/v4/projects/{}",
                self.instance,
                api::segment(&self.slug())
            )
        }
    }
}
fn parse_remote(remote: &str, url: &str) -> Option<Repo> {
    if let Some(instance) = GITLAB_ORIGIN.get() {
        let (owner, name) = gitlab::project_path(instance, url)?;
        return Some(Repo {
            remote: remote.into(),
            instance: instance.clone(),
            owner,
            name,
        });
    }
    let path = if let Some(path) = url.strip_prefix("git@github.com:") {
        path.to_owned()
    } else {
        let parsed = url::Url::parse(url).ok()?;
        if parsed.host_str()? != "github.com" || !matches!(parsed.scheme(), "https" | "ssh") {
            return None;
        }
        parsed.path().trim_start_matches('/').to_owned()
    };
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let (owner, name) = path.split_once('/')?;
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || !owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    Some(Repo {
        remote: remote.into(),
        instance: String::new(),
        owner: owner.into(),
        name: name.into(),
    })
}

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
enum Detail {
    Item {
        value: Value,
        pull: bool,
    },
    CreatePr {
        head: String,
        title: String,
        body: String,
    },
    None,
}
struct App {
    assistants: Vec<focus_addon_sdk::InstalledAssistant>,
    assistant: String,
    assistant_selection: focus_addon_sdk::AssistantSelection,
    assistant_notice: String,
    context: Context,
    api: Api,
    repos: Vec<Repo>,
    selected: usize,
    metadata: Value,
    items: Vec<Value>,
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
impl Default for App {
    fn default() -> Self {
        Self {
            context: Context::default(),
            api: Api::default(),
            repos: vec![],
            selected: 0,
            metadata: Value::Null,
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
    fn repo(&self) -> Result<Repo, String> {
        self.repos
            .get(self.selected)
            .cloned()
            .ok_or_else(|| "The workspace has no GitHub.com remote".into())
    }
    fn association(&self, repo: &Repo, branch: &str) -> String {
        format!(
            "{}:{}:{branch}",
            self.context
                .workspace
                .as_deref()
                .unwrap_or(std::path::Path::new(""))
                .display(),
            repo.scope()
        )
    }
    fn store(&self) -> Result<(), String> {
        fs::create_dir_all(&self.context.storage).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.context.storage, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let path = self.context.storage.join("state.json");
        let temporary = path.with_extension("tmp");
        fs::write(
            &temporary,
            serde_json::to_vec_pretty(&self.stored).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        fs::rename(temporary, path).map_err(|e| e.to_string())
    }
    fn reset(&mut self, context: Context, host: &mut impl Host) -> Result<(), String> {
        self.drafts.clear();
        let api = std::mem::take(&mut self.api);
        *self = Self {
            context,
            api,
            issue_label_checks: std::mem::take(&mut self.issue_label_checks),
            reply_checks: std::mem::take(&mut self.reply_checks),
            finished_issues: std::mem::take(&mut self.finished_issues),
            ..Self::default()
        };
        self.stored = fs::read(self.context.storage.join("state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if self.context.workspace.is_none() {
            return Ok(());
        }
        let names = read(host, self.context.generation, &["remote"])?;
        for remote in names.lines() {
            let url = read(
                host,
                self.context.generation,
                &["remote", "get-url", remote],
            )?;
            if let Some(repo) = parse_remote(remote, url.trim()) {
                self.repos.push(repo);
            }
        }
        let preferred = self
            .context
            .workspace
            .as_ref()
            .and_then(|w| self.stored.remotes.get(w))
            .map(String::as_str)
            .unwrap_or("origin");
        self.selected = self
            .repos
            .iter()
            .position(|r| r.remote == preferred)
            .unwrap_or(0);
        if self.repos.is_empty() {
            eprintln!("INFO Agents queue unavailable: workspace has no GitHub.com remote");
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
        self.items.clear();
        self.page = 1;
        self.detail = Detail::None;
        self.metadata =
            self.api
                .request(host, self.context.generation, "GET", &repo.endpoint(), None)?;
        let default = self.metadata["default_branch"].clone();
        self.metadata["_base"] = default.clone();
        if provider() == "github" && default.as_str() != Some("main") {
            match self.api.request(
                host,
                self.context.generation,
                "GET",
                &format!("{}/branches/main", repo.endpoint()),
                None,
            ) {
                Ok(_) => self.metadata["_base"] = json!("main"),
                Err(error) if error.contains("404") => (),
                Err(error) => return Err(error),
            }
        }
        self.branch = read(
            host,
            self.context.generation,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?
        .trim()
        .to_owned();
        if let Some(workspace) = &self.context.workspace {
            self.stored.remotes.insert(workspace.clone(), repo.remote);
            self.store()?;
        }
        self.refresh(host, false)
    }
    fn refresh(&mut self, host: &mut impl Host, more: bool) -> Result<(), String> {
        if self.cooldown.is_some_and(|until| until > Instant::now()) {
            return Err(
                "GitHub requests are paused until its rate-limit retry time. Try again later."
                    .into(),
            );
        }
        let repo = self.repo()?;
        let page = if more { self.page + 1 } else { 1 };
        let kind = if self.pulls { "pulls" } else { "issues" };
        let value = self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!(
                "{}/{kind}?state=open&sort=updated&direction=desc&per_page=50&page={page}",
                repo.endpoint()
            ),
            None,
        )?;
        let values = value.as_array().ok_or("Invalid GitHub list response")?;
        self.more = values.len() == 50;
        if !more {
            self.items.clear();
        }
        for value in values {
            if !self.pulls && value.get("pull_request").is_some() {
                continue;
            }
            if !self.items.iter().any(|v| v["number"] == value["number"]) {
                self.items.push(value.clone());
            }
        }
        self.page = page;
        self.refreshed = Some(Instant::now());
        self.branch = read(
            host,
            self.context.generation,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?
        .trim()
        .to_owned();
        Ok(())
    }
    fn perform(&mut self, host: &mut impl Host, action: Action) -> Result<(), String> {
        if action.generation != self.context.generation {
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
            self.drafts.insert(form.clone(), draft);
        }
        let completes_form = matches!(
            action.id.as_str(),
            "create_pr" | "branch" | "issue_assistant"
        );
        self.notice.clear();
        self.notice_error = false;
        match action.id.as_str() {
            "issues" | "pulls" => {
                self.pulls = action.id == "pulls";
                self.detail = Detail::None;
                self.refresh(host, false)?;
            }
            "repository" => {
                let remote = action.text("remote");
                let selected = self
                    .repos
                    .iter()
                    .position(|r| r.remote == remote)
                    .ok_or("Select a repository")?;
                if self.selected != selected {
                    self.selected = selected;
                    self.automation_checked = None;
                }
                self.load_repository(host)?;
            }
            "refresh" => {
                self.refresh(host, false)?;
                self.check_cleanup(host)?;
            }
            "more" => self.refresh(host, true)?,
            "filter" => self.query = action.text("query"),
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
                let kind = if self.pulls { "pulls" } else { "issues" };
                let value = self.api.request(
                    host,
                    self.context.generation,
                    "GET",
                    &format!("{}/{kind}/{number}", repo.endpoint()),
                    None,
                )?;
                self.detail = Detail::Item {
                    value,
                    pull: self.pulls,
                };
                if !self.pulls {
                    self.load_assistants(host);
                }
            }
            _ => (),
        }
        if completes_form {
            self.drafts.remove(&form);
        }
        Ok(())
    }
    fn report(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            self.notice_error = true;
            if error.contains("rate limit") || error.contains("Rate limit") {
                let seconds = error
                    .split("Retry after ")
                    .nth(1)
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(60)
                    .clamp(1, 86400);
                self.cooldown = Some(Instant::now() + Duration::from_secs(seconds));
            }
            self.notice = error;
        }
    }
}

pub fn run(gitlab: bool) -> Result<(), String> {
    if gitlab {
        let origin = gitlab::configured_origin()?;
        GITLAB_ORIGIN
            .set(origin)
            .map_err(|_| "GitLab already initialized")?;
    }
    let mut connection = Connection::new(io::BufReader::new(io::stdin()), io::stdout());
    let mut app = App::default();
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
                if !app.repos.is_empty()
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
                if action.generation != app.context.generation {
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
                            &format!("{}.queue_changed", provider()),
                            json!({
                                "generation":app.context.generation, "invalidate":queue_changed
                            }),
                        ))
                        .map_err(|error| error.to_string())?;
                }
                app.report(result);
            }
            Some(method) if method == format!("{}.agents", provider()) => {
                let Some(id) = message.id else { continue };
                let result =
                    serde_json::from_value::<ServiceCall>(message.params.unwrap_or_default())
                        .map_err(|error| error.to_string())
                        .and_then(|call| {
                            if call.generation != app.context.generation {
                                return Err("Workspace changed".into());
                            }
                            if app.queue_cooldown_remaining().is_some() {
                                return Err(
                                    "GitHub requests are paused until its rate-limit retry time"
                                        .into(),
                                );
                            }
                            if call.service.issue_provider() != Some(provider()) {
                                return Err("Queue request belongs to a different provider".into());
                            }
                            match call.service {
                                Service::GithubQueue { cursor }
                                | Service::GitlabQueue { cursor } => {
                                    app.queue_page(&mut connection, cursor).and_then(|page| {
                                        serde_json::to_string(&page)
                                            .map_err(|error| error.to_string())
                                    })
                                }
                                Service::PrepareGithubDraft { request, .. } => app
                                    .prepare_draft(&mut connection, request)
                                    .and_then(|identity| {
                                        serde_json::to_string(&identity)
                                            .map_err(|error| error.to_string())
                                    }),
                                Service::PrepareGithubIssue { request, recovery }
                                | Service::PrepareGitlabIssue { request, recovery } => app
                                    .prepare_queued_issue(&mut connection, request, recovery)
                                    .and_then(|request| {
                                        serde_json::to_string(&request)
                                            .map_err(|error| error.to_string())
                                    }),
                                _ => Err("Unsupported GitHub queue request".into()),
                            }
                        });
                let reply = match result {
                    Ok(value) => ServiceReply::success(value),
                    Err(error) => {
                        if app.queue_cooldown_remaining().is_none() {
                            app.report(Err(error.clone()));
                        }
                        ServiceReply::error("github_queue", error)
                    }
                };
                connection
                    .send(Message::response(id, reply))
                    .map_err(|error| error.to_string())?;
            }
            Some("tick" | "agents.parallelism") => {
                if message.method.as_deref() == Some("agents.parallelism") {
                    let params = message.params.as_ref().unwrap_or(&Value::Null);
                    if params["generation"].as_u64() != Some(app.context.generation) {
                        continue;
                    }
                    let Ok(limit) = serde_json::from_value(params["limit"].clone()) else {
                        continue;
                    };
                    if app.max_parallel_tasks == limit {
                        continue;
                    }
                    app.max_parallel_tasks = limit;
                    app.automation_checked = None;
                }
                let visible = message
                    .params
                    .as_ref()
                    .and_then(|v| v["visible"].as_bool())
                    .unwrap_or(false);
                if !app.cooldown.is_some_and(|t| t > Instant::now())
                    && let Err(error) = app.issue_workflow_tick(&mut connection)
                    && !app.repos.is_empty()
                    && !error.starts_with("Install and enable Agents")
                {
                    eprintln!("WARN Agents issue workflow check failed: {error}");
                    app.report(Err(error));
                }
                if !app.repos.is_empty() && !app.cooldown.is_some_and(|t| t > Instant::now()) {
                    let result = app.automation_tick(&mut connection);
                    if let Err(error) = &result {
                        eprintln!("WARN Agents queue check failed: {error}");
                    }
                    app.report(result);
                    let result = app.check_cleanup(&mut connection);
                    app.report(result);
                    if visible
                        && app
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
                if params["generation"].as_u64() == Some(app.context.generation)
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
