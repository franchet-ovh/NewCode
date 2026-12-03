//! Label-driven queue. Coding runs in editor-owned worktrees, publication stays here.
use crate::{
    App, Detail, Repo,
    api::{Host, segment, string},
};
use focus_addon_sdk::{Action, AgentRecord, GitOperation, Service};
use serde_json::json;
use std::time::{Duration, Instant};

pub(crate) const SKILL: &str = include_str!("../skills/solve-issue/SKILL.md");
impl App {
    pub(crate) fn automation_enabled(&self) -> bool {
        self.repo()
            .ok()
            .and_then(|r| self.stored.automation.get(&r.slug()).copied())
            .unwrap_or(true)
    }
    pub(crate) fn toggle_automation(&mut self) -> Result<(), String> {
        let repo = self.repo()?;
        let enabled = !self.automation_enabled();
        self.stored.automation.insert(repo.slug(), enabled);
        self.store()?;
        self.automation_checked = None;
        self.notice = if enabled {
            "ai:ready queue enabled"
        } else {
            "ai:ready queue paused; running agents are unchanged"
        }
        .into();
        Ok(())
    }
    fn agent_update(
        &self,
        host: &mut impl Host,
        record: &AgentRecord,
        status: &str,
        message: &str,
        pr_url: Option<String>,
    ) -> Result<(), String> {
        host.service(
            self.context.generation,
            Service::AgentUpdate {
                id: record.id.clone(),
                status: status.into(),
                message: message.into(),
                pr_url,
            },
        )
        .and_then(|r| r.result())
        .map(|_| ())
    }
    fn agent_git(
        &self,
        host: &mut impl Host,
        record: &AgentRecord,
        operation: GitOperation,
    ) -> Result<String, String> {
        host.service(
            self.context.generation,
            Service::AgentGit {
                id: record.id.clone(),
                operation,
            },
        )
        .and_then(|r| r.result())
    }
    fn publish_agent(&mut self, host: &mut impl Host, record: &AgentRecord) -> Result<(), String> {
        let result = record
            .result
            .as_ref()
            .filter(|r| r.status == "ready")
            .ok_or("Agent has no ready result")?;
        let repo: Repo = serde_json::from_value(record.request.metadata["repo"].clone())
            .map_err(|e| e.to_string())?;
        let base = record.request.metadata["base"]
            .as_str()
            .ok_or("Missing base branch")?;
        let number = record.request.metadata["number"]
            .as_u64()
            .ok_or("Missing issue number")?;
        let branch = &record.request.branch;
        self.agent_update(
            host,
            record,
            "publishing",
            "Checking remote state before publication",
            None,
        )?;
        let issue = self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!("{}/issues/{number}", repo.endpoint()),
            None,
        )?;
        if issue["state"].as_str() != Some("open") {
            return Err("The issue is no longer open".into());
        }
        if record.request.metadata["queued"].as_bool() == Some(true)
            && !issue["labels"].as_array().is_some_and(|labels| {
                labels
                    .iter()
                    .any(|label| label["name"].as_str() == Some("ai:ready"))
            })
        {
            return Err("The ai:ready label was removed; publication cancelled".into());
        }
        let current = self.agent_git(
            host,
            record,
            GitOperation::Read {
                args: vec![
                    "remote".into(),
                    "get-url".into(),
                    "--push".into(),
                    record.request.remote.clone(),
                ],
            },
        )?;
        if crate::parse_remote(&record.request.remote, current.trim())
            .is_none_or(|r| !r.slug().eq_ignore_ascii_case(&repo.slug()))
        {
            return Err("Agent remote pushes to another repository".into());
        }
        // Reconcile publication after a crash/timeout before making any new mutation.
        let endpoint = format!(
            "{}/pulls?state=all&head={}",
            repo.endpoint(),
            segment(&format!("{}:{branch}", repo.owner))
        );
        let pulls = self
            .api
            .request(host, self.context.generation, "GET", &endpoint, None)?;
        if let Some(pr) = pulls.as_array().and_then(|v| v.first()) {
            return self.agent_update(
                host,
                record,
                "published",
                "Existing pull request found",
                pr["html_url"].as_str().map(str::to_owned),
            );
        }
        self.agent_update(
            host,
            record,
            "publishing",
            "Committing verified changes and creating pull request",
            None,
        )?;
        let title = if result.title.trim().is_empty() {
            record.request.metadata["title"]
                .as_str()
                .unwrap_or("Resolve issue")
        } else {
            result.title.trim()
        };
        self.agent_git(
            host,
            record,
            GitOperation::Commit {
                message: format!("{title}\n\nCloses #{number}"),
            },
        )?;
        let range = format!("{}/{base}..HEAD", record.request.remote);
        let commits = self.agent_git(
            host,
            record,
            GitOperation::Read {
                args: vec!["rev-list".into(), "--count".into(), range],
            },
        )?;
        if commits.trim() == "0" {
            return Err("Agent returned ready but made no changes; no PR created".into());
        }
        self.agent_git(
            host,
            record,
            GitOperation::Push {
                remote: record.request.remote.clone(),
                branch: branch.clone(),
            },
        )?;
        let body = format!(
            "{}\n\nValidation:\n{}\n\nCloses #{number}\n\nAgent session: {}",
            result.body.trim(),
            result
                .tests
                .iter()
                .map(|t| format!("- {t}"))
                .collect::<Vec<_>>()
                .join("\n"),
            record.session_id.as_deref().unwrap_or("unavailable")
        );
        let pr = self.api.request(
            host,
            self.context.generation,
            "POST",
            &format!("{}/pulls", repo.endpoint()),
            Some(json!({"title":title,"body":body,"head":branch,"base":base,"draft":false})),
        )?;
        let url = pr["html_url"]
            .as_str()
            .ok_or("GitHub did not return a PR URL; check remote state before retrying")?;
        self.agent_update(
            host,
            record,
            "published",
            "Ready-for-review pull request created",
            Some(url.into()),
        )
    }
    pub(crate) fn automation_tick(&mut self, host: &mut impl Host) -> Result<(), String> {
        if self.repos.is_empty()
            || self
                .automation_checked
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return Ok(());
        }
        self.automation_checked = Some(Instant::now());
        let jobs: Vec<AgentRecord> = serde_json::from_str(
            &host
                .service(self.context.generation, Service::Agents)?
                .result()?,
        )
        .map_err(|e| e.to_string())?;
        for record in jobs.iter().filter(|r| {
            r.owner == "github" && matches!(r.status.as_str(), "completed" | "publishing")
        }) {
            if let Err(error) = self.publish_agent(host, record) {
                self.agent_update(host, record, "blocked", &format!("Publication stopped: {error}. Retry explicitly after checking the remote state."), None)?;
            }
        }
        if !self.automation_enabled()
            || jobs.iter().any(|r| {
                matches!(
                    r.status.as_str(),
                    "preparing" | "running" | "completed" | "publishing"
                )
            })
        {
            return Ok(());
        }
        // Use the advertised model and reasoning, but execute queued tasks instead of entering Plan mode.
        let Some(assistant) = self
            .assistants
            .iter()
            .find(|a| a.id == "codex" && a.enabled)
        else {
            return Ok(());
        };
        let Some(caps) = assistant
            .capabilities
            .as_ref()
            .filter(|c| !c.models.is_empty())
        else {
            return Ok(());
        };
        let mut selection =
            if self.assistant == "codex" && caps.validate(&self.assistant_selection).is_ok() {
                self.assistant_selection.clone()
            } else {
                caps.preferred()
            };
        selection.mode = caps
            .modes
            .iter()
            .find(|m| m.id == "default")
            .or_else(|| caps.modes.iter().find(|m| m.id != "plan"))
            .ok_or("Codex has no implementation mode")?
            .id
            .clone();
        let repo = self.repo()?;
        let mut page = 1;
        loop {
            let endpoint = format!(
                "{}/issues?state=open&labels=ai%3Aready&sort=created&direction=asc&per_page=50&page={page}",
                repo.endpoint()
            );
            let list = self
                .api
                .request(host, self.context.generation, "GET", &endpoint, None)?;
            let items = list.as_array().ok_or("Invalid issue queue response")?;
            for issue in items {
                if issue.get("pull_request").is_some() {
                    continue;
                }
                let number = issue["number"].as_u64().ok_or("Invalid queued issue")?;
                let key = format!("{}#{number}", repo.slug());
                if jobs
                    .iter()
                    .any(|r| r.owner == "github" && r.request.key == key)
                {
                    continue;
                }
                let branch = format!("ai/issue-{number}");
                let existing = self.api.request(
                    host,
                    self.context.generation,
                    "GET",
                    &format!(
                        "{}/pulls?state=all&head={}",
                        repo.endpoint(),
                        segment(&format!("{}:{branch}", repo.owner))
                    ),
                    None,
                )?;
                if existing.as_array().is_some_and(|v| !v.is_empty()) {
                    continue;
                }
                // The same issue action handles both the button and automatic dispatch.
                let previous_detail = std::mem::replace(
                    &mut self.detail,
                    Detail::Item {
                        value: issue.clone(),
                        pull: false,
                    },
                );
                let previous_branch = self.branch.clone();
                let previous_assistant = self.assistant.clone();
                let previous_selection = self.assistant_selection.clone();
                self.assistant = "codex".into();
                self.assistant_selection = selection.clone();
                let action = Action { generation:self.context.generation, id: "issue_assistant".into(), values: serde_json::from_value(json!({"assistant":"codex","branch":branch,"base":string(&self.metadata,"_base"),"reuse":true,"isolated":true,"queued":true})).unwrap() };
                let result = self.issue_assistant(host, &action);
                self.detail = previous_detail;
                self.branch = previous_branch;
                self.assistant = previous_assistant;
                self.assistant_selection = previous_selection;
                return result;
            }
            if items.len() < 50 {
                break;
            }
            page += 1;
            if page > 20 {
                return Err(
                    "Queue scan reached 1000 issues; narrow the ai:ready backlog before retrying"
                        .into(),
                );
            }
        }
        Ok(())
    }
}
