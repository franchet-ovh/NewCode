//! Label-driven queue. Coding runs in addon-owned worktrees, publication stays here.
use crate::{
    App, Detail, Repo,
    api::{Host, segment, string},
};
use focus_addon_sdk::{
    Action, AgentFailure, AgentRecord, AgentRequest, AssistantCapabilities, AssistantSelection,
    AssistantSession, GitOperation, GithubQueuePage, Service,
};
use serde_json::json;
use std::time::{Duration, Instant};

pub(crate) fn has_label(issue: &serde_json::Value, name: &str) -> bool {
    issue["labels"]
        .as_array()
        .is_some_and(|labels| labels.iter().any(|label| label["name"] == name))
}
fn label_selection(
    issue: &serde_json::Value,
    caps: &AssistantCapabilities,
) -> Result<AssistantSelection, String> {
    let read = |prefix: &str| -> Result<String, String> {
        let values: Vec<_> = issue["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str()?.strip_prefix(prefix))
            .collect();
        if values.len() != 1 || values[0].is_empty() {
            return Err(format!("Expected exactly one {prefix} label"));
        }
        Ok(values[0].into())
    };
    let model = read("ai:model:")?;
    let level = read("ai:level:")?;
    let selection = AssistantSelection {
        model,
        mode: implementation_mode(caps)?,
        reasoning: if level == "default" {
            None
        } else {
            Some(level)
        },
    };
    caps.validate(&selection)?;
    Ok(selection)
}
fn implementation_mode(caps: &AssistantCapabilities) -> Result<String, String> {
    caps.modes
        .iter()
        .find(|m| m.id == "default")
        .or_else(|| caps.modes.iter().find(|m| m.id != "plan"))
        .map(|m| m.id.clone())
        .ok_or("Selected harness has no implementation mode".into())
}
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
        eprintln!(
            "INFO Agents queue for {} is {}",
            repo.slug(),
            if enabled { "enabled" } else { "paused" }
        );
        self.automation_checked = None;
        self.notice = if enabled {
            "Issue queue enabled"
        } else {
            "Issue queue paused; running agents are unchanged"
        }
        .into();
        Ok(())
    }
    pub(crate) fn agent_update(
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
                checkpoint: None,
            },
        )
        .and_then(|r| r.result())
        .map(|_| ())
    }
    pub(crate) fn agent_git(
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
            record.pr_url.clone(),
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
        let required_label = if record.request.metadata["phase"] == "implementation" {
            "ai:validated"
        } else {
            "ai:ready"
        };
        if record.request.metadata["queued"].as_bool() == Some(true)
            && !has_label(&issue, required_label)
        {
            return Err(format!(
                "The {required_label} label was removed; publication cancelled"
            ));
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
        let existing = pulls.as_array().and_then(|v| v.first());
        if let Some(pr) =
            existing.filter(|_| record.request.metadata["repair"].as_bool() != Some(true))
        {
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
            record.pr_url.clone(),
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
        if record.request.metadata["repair"].as_bool() == Some(true) {
            let head = self.agent_git(
                host,
                record,
                GitOperation::Read {
                    args: vec!["rev-parse".into(), "HEAD".into()],
                },
            )?;
            if record.request.metadata["expected_head"].as_str() == Some(head.trim()) {
                return Err("Repair returned ready without a new commit; inspect the failed checks before retrying".into());
            }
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
        } else {
            self.agent_git(
                host,
                record,
                GitOperation::PublishRebased {
                    remote: record.request.remote.clone(),
                    branch: branch.clone(),
                    base: base.into(),
                },
            )?;
        }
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
        let pr = if let Some(pr) = existing {
            pr.clone()
        } else {
            self.api.request(
                host,
                self.context.generation,
                "POST",
                &format!("{}/pulls", repo.endpoint()),
                Some(json!({"title":title,"body":body,"head":branch,"base":base,"draft":false})),
            )?
        };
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
    pub(crate) fn queue_cooldown_remaining(&self) -> Option<Duration> {
        self.cooldown
            .and_then(|until| until.checked_duration_since(Instant::now()))
    }

    pub(crate) fn automation_tick(&mut self, host: &mut impl Host) -> Result<(), String> {
        if self.repos.is_empty()
            || self.queue_cooldown_remaining().is_some()
            || self
                .automation_checked
                .is_some_and(|t| t.elapsed() < crate::issue_workflow::ISSUE_POLL_INTERVAL)
        {
            return Ok(());
        }
        self.automation_checked = Some(Instant::now());
        let jobs = self.tracked_jobs(host)?;
        let mut publication_finished = false;
        for record in jobs.iter().filter(|r| {
            r.owner == "github" && matches!(r.status.as_str(), "completed" | "publishing")
        }) {
            if record
                .result
                .as_ref()
                .is_some_and(|r| r.status == "needs_input")
            {
                continue;
            }
            if record.request.metadata["phase"] == "plan"
                && !self.assistants.iter().any(|a| {
                    a.id == record.request.assistant
                        && a.enabled
                        && a.capabilities
                            .as_ref()
                            .is_some_and(|c| !c.models.is_empty())
                })
            {
                // Catalog notifications may arrive after retained jobs at editor startup.
                eprintln!(
                    "INFO Agents plan for {} is waiting for the harness catalog",
                    record.request.key
                );
                continue;
            }
            let result = if record.request.metadata["phase"] == "plan" {
                self.publish_plan(host, record)
            } else {
                self.publish_agent(host, record)
            };
            if let Err(error) = result {
                eprintln!(
                    "WARN Agents publication for {} stopped: {error}",
                    record.request.key
                );
                self.agent_update(
                    host,
                    record,
                    "blocked",
                    &format!("Publication stopped: {error}"),
                    record.pr_url.clone(),
                )?;
            }
            publication_finished = true;
        }
        let enabled = self.automation_enabled();
        // Publication can free the slot and make a plan eligible during this poll.
        let updated_jobs = if publication_finished && enabled {
            Some(self.tracked_jobs(host)?)
        } else {
            None
        };
        let queue_jobs = updated_jobs.as_deref().unwrap_or(&jobs);
        let publication_pending = queue_jobs
            .iter()
            .any(|r| matches!(r.status.as_str(), "completed" | "publishing"));
        self.automation_workers = crate::issue_workflow::worker_count(queue_jobs);
        let mut slots = self
            .max_parallel_tasks
            .get()
            .saturating_sub(self.automation_workers);
        for record in jobs.iter().filter(|r| {
            r.owner == "github"
                && matches!(r.status.as_str(), "published" | "merging")
                && r.request.metadata["phase"] == "implementation"
        }) {
            match self.monitor_agent(host, record, !publication_pending && enabled && slots > 0) {
                Ok(true) => {
                    slots -= 1;
                }
                Ok(false) => (),
                Err(error) => self.agent_update(
                    host,
                    record,
                    "blocked",
                    &format!("Merge monitoring stopped: {error}"),
                    record.pr_url.clone(),
                )?,
            }
        }
        Ok(())
    }

    pub(crate) fn queue_page(
        &mut self,
        host: &mut impl Host,
        cursor: u16,
    ) -> Result<GithubQueuePage, String> {
        if self.repos.is_empty() || !self.automation_enabled() {
            return Ok(GithubQueuePage::default());
        }
        if let Some(remaining) = self.queue_cooldown_remaining() {
            return Err(format!(
                "GitHub rate limit. Retry after {} seconds",
                remaining.as_secs().max(1)
            ));
        }
        // Keep individual replies comfortably below the addon message size limit.
        const PAGE_SIZE: usize = 20;
        const PAGES_PER_LABEL: u16 = 50;
        let label = match cursor / PAGES_PER_LABEL {
            0 => "ai:validated",
            1 => "ai:ready",
            _ => return Err("Invalid issue queue cursor".into()),
        };
        let page = cursor % PAGES_PER_LABEL + 1;
        let repo = self.repo()?;
        let harness = host
            .service(self.context.generation, Service::AgentHarness)?
            .result()?;
        // A newly started GitHub process may receive the first pull before
        // the editor's assistant-catalog notification.
        if !self.assistants.iter().any(|a| {
            a.id == harness
                && a.enabled
                && a.capabilities
                    .as_ref()
                    .is_some_and(|caps| !caps.models.is_empty())
        }) {
            self.load_assistants(host);
        }
        let caps = self
            .assistants
            .iter()
            .find(|a| a.id == harness && a.enabled)
            .and_then(|a| a.capabilities.clone())
            .filter(|c| !c.models.is_empty())
            .ok_or_else(|| format!("Waiting for the {harness} harness to connect"))?;
        let jobs = self.tracked_jobs(host)?;
        let list = self.api.request(host, self.context.generation, "GET", &format!(
            "{}/issues?state=open&labels={}&sort=created&direction=asc&per_page={PAGE_SIZE}&page={page}",
            repo.endpoint(), segment(label)), None)?;
        let issues = list.as_array().ok_or("Invalid issue queue response")?;
        let next = if issues.len() < PAGE_SIZE {
            (label == "ai:validated").then_some(PAGES_PER_LABEL)
        } else if page < PAGES_PER_LABEL {
            Some(cursor + 1)
        } else {
            return Err(format!(
                "Queue scan reached 1000 issues; narrow the {label} backlog"
            ));
        };
        let mut requests = Vec::new();
        for issue in issues {
            if issue.get("pull_request").is_some() {
                continue;
            }
            let number = issue["number"].as_u64().ok_or("Invalid queued issue")?;
            let key = format!("{}#{number}", repo.slug());
            let plan_key = format!("{key}:plan");
            let plan = jobs
                .iter()
                .find(|job| job.owner == "github" && job.request.key == plan_key);
            if jobs
                .iter()
                .any(|job| job.owner == "github" && job.request.key == key)
                || (label == "ai:ready" && plan.is_some())
                || (label == "ai:validated" && plan.is_none_or(|job| job.status != "planned"))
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
            if !existing
                .as_array()
                .ok_or("Invalid pull request response")?
                .is_empty()
            {
                continue;
            }
            let mut prompt = format!(
                "Repository: {}\nIssue #{number}: {}\nURL: {}\nIssue description:\n{}",
                repo.slug(),
                string(issue, "title"),
                string(issue, "html_url"),
                string(issue, "body")
            );
            let (key, branch, selection, skill, phase) = if label == "ai:ready" {
                let mut selection = caps.preferred();
                selection.reasoning = caps
                    .models
                    .iter()
                    .find(|m| m.id == selection.model)
                    .and_then(|m| m.default_reasoning.clone());
                selection.mode = "plan".into();
                caps.validate(&selection)?;
                prompt.push_str(&format!(
                    "\n\nLive harness capabilities (use exact IDs for the implementation selection):\n{}",
                    serde_json::to_string(&caps).map_err(|error| error.to_string())?,
                ));
                (
                    plan_key,
                    String::new(),
                    selection,
                    include_str!("../skills/plan-issue/SKILL.md"),
                    "plan",
                )
            } else {
                let selection = match label_selection(issue, &caps) {
                    Ok(selection) => selection,
                    Err(error) => {
                        eprintln!("WARN Skipping issue {key}: {error}");
                        continue;
                    }
                };
                let plan = plan
                    .and_then(|job| job.result.as_ref())
                    .map_or("", |result| result.body.as_str());
                prompt = format!(
                    "Work on this GitHub issue in the current workspace using the selected mode.\n\n{prompt}\n\nValidated implementation plan:\n{plan}"
                );
                (key, branch, selection, SKILL, "implementation")
            };
            requests.push(AgentRequest {
                key,
                assistant: harness.clone(),
                remote: repo.remote.clone(),
                branch,
                session: AssistantSession { selection, prompt },
                skill: skill.into(),
                metadata: json!({"repo":repo,"number":number,"title":string(issue,"title"),
                    "state":string(issue,"state"),"base":string(&self.metadata,"_base"),
                    "url":string(issue,"html_url"),"phase":phase,"queued":true}),
                retry: false,
            });
        }
        Ok(GithubQueuePage { requests, next })
    }

    pub(crate) fn prepare_queued_issue(
        &mut self,
        host: &mut impl Host,
        mut request: AgentRequest,
        recovery: Option<AgentFailure>,
    ) -> Result<Option<AgentRequest>, String> {
        let repo = self.repo()?;
        let planning = request.metadata["phase"] == "plan";
        let finishing = matches!(
            recovery,
            Some(AgentFailure::GithubMerge | AgentFailure::GithubPublication)
        );
        if request.metadata["repo"] != json!(repo)
            || (!finishing && !self.automation_enabled() && request.metadata["queued"] == true)
        {
            return Ok(None);
        }
        let number = request.metadata["number"]
            .as_u64()
            .ok_or("Invalid queued issue")?;
        let issue = self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!("{}/issues/{number}", repo.endpoint()),
            None,
        )?;
        let label = if planning || request.metadata["queued"] != true {
            "ai:ready"
        } else {
            "ai:validated"
        };
        if recovery != Some(AgentFailure::GithubMerge)
            && (issue["state"] != "open"
                || ((planning || request.metadata["queued"] == true || finishing)
                    && !has_label(&issue, label))
                || (request.metadata["repair"] == true && !has_label(&issue, "ai:automerge")))
        {
            return Ok(None);
        }
        if recovery.is_some() {
            self.automation_checked = None;
            return Ok(Some(request));
        }
        if !planning {
            let plan_key = format!("{}:plan", request.key);
            if !self.tracked_jobs(host)?.iter().any(|job| {
                job.owner == "github" && job.request.key == plan_key && job.status == "planned"
            }) {
                return Ok(None);
            }
            let Some(caps) = self
                .assistants
                .iter()
                .find(|a| a.id == request.assistant && a.enabled)
                .and_then(|a| a.capabilities.as_ref())
            else {
                return Ok(None);
            };
            if label_selection(&issue, caps).ok().as_ref() != Some(&request.session.selection) {
                return Ok(None);
            }
        }
        request.metadata["workflow_launcher"] =
            json!(self.issue_launcher(host, &repo, number, Some(label))?);
        if !planning {
            let previous = std::mem::replace(
                &mut self.detail,
                Detail::Item {
                    value: issue,
                    pull: false,
                },
            );
            let action = Action {
                generation: self.context.generation,
                id: "issue_assistant".into(),
                values: [
                    ("branch".into(), json!(request.branch)),
                    ("base".into(), request.metadata["base"].clone()),
                    ("reuse".into(), json!(true)),
                ]
                .into(),
            };
            let result = self.prepare_issue_branch(host, &action, false);
            self.detail = previous;
            result?;
        }
        self.automation_checked = None;
        Ok(Some(request))
    }
}
