//! Label-driven queue. Coding runs in addon-owned worktrees, publication stays here.
use crate::automation_lifecycle::RepairReason;
use crate::{
    App, Detail, ErrorKind, Item, ItemKind, Listing, NewReview, Page, QueuePage, Recovery, Repo,
    ReviewContent, api::Host,
};
use focus_addon_sdk::{
    AGENT_REBASE_CONFLICT, Action, AgentCheckpoint, AgentRebaseConflict, AgentRecord, AgentRequest,
    AssistantCapabilities, AssistantSelection, AssistantSession, GitOperation, Service,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) fn has_label(issue: &Item, name: &str) -> bool {
    issue
        .labels
        .iter()
        .flatten()
        .any(|label| label.name == name)
}

fn legacy_publication_conflict(record: &AgentRecord) -> bool {
    record.status == "blocked"
        && record.pr_url.is_none()
        && record.request.metadata["repair"] != true
        && record
            .result
            .as_ref()
            .is_some_and(|result| result.status == "ready")
        && record
            .message
            .starts_with("Publication stopped: Could not rebase onto ")
        && record.message.contains("could not apply ")
        && !record
            .message
            .contains("Could not confirm or abort the rebase")
}
pub(crate) fn repair_matches(pr: &Item, repo: &Repo, request: &AgentRequest) -> bool {
    pr.is_open()
        && pr.in_repository(repo)
        && pr.id.is_some()
        && pr.id.as_deref() == request.metadata["pr_node_id"].as_str()
        && pr.number == request.metadata["pr_number"].as_u64()
        && pr.source.branch.as_deref() == Some(&request.branch)
        && pr.source.sha.is_some()
        && pr.source.sha.as_deref() == request.metadata["expected_head"].as_str()
        && pr.target.branch.is_some()
        && pr.target.branch.as_deref() == request.metadata["base"].as_str()
}

enum ExistingPull {
    None,
    Deferred,
    Open(Box<Item>),
}

fn issue_labels(issue: &Item) -> impl Iterator<Item = &str> + Clone {
    issue
        .labels
        .iter()
        .flatten()
        .map(|label| label.name.as_str())
}

pub(crate) fn label_selection<'a>(
    labels: impl Iterator<Item = &'a str> + Clone,
    caps: &AssistantCapabilities,
) -> Result<AssistantSelection, String> {
    let read = |prefix: &str| -> Result<String, String> {
        let values: Vec<_> = labels
            .clone()
            .filter_map(|label| label.strip_prefix(prefix))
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
    pub(crate) fn auto_merge_enabled(&self, issue: &Item) -> bool {
        has_label(issue, crate::workflow_labels::AUTOMERGE)
            || self
                .provider
                .capabilities()
                .auto_merge_label_alias
                .is_some_and(|label| has_label(issue, label))
    }

    pub(crate) fn repair_eligible(&self, issue: &Item, request: &AgentRequest) -> bool {
        issue.is_open()
            && has_label(issue, crate::workflow_labels::VALIDATED)
            && match request.metadata["repair_reason"].as_str() {
                Some("checks") => self.provider.capabilities().check_repair_label.map_or_else(
                    || self.auto_merge_enabled(issue),
                    |label| has_label(issue, label),
                ),
                Some("conflict") => true,
                Some("behind") => self.auto_merge_enabled(issue),
                // Older jobs recorded only whether this was a conflict repair.
                _ => request.metadata["conflict_repair"] == true || self.auto_merge_enabled(issue),
            }
    }

    pub(crate) fn automation_enabled(&self) -> bool {
        self.repo()
            .ok()
            .and_then(|r| self.state.stored.automation.get(&r.scope()).copied())
            .unwrap_or(true)
    }
    pub(crate) fn toggle_automation(&mut self) -> Result<(), String> {
        let repo = self.repo()?;
        let enabled = !self.automation_enabled();
        self.state.stored.automation.insert(repo.scope(), enabled);
        self.store()?;
        eprintln!(
            "INFO Agents queue for {} is {}",
            repo.slug(),
            if enabled { "enabled" } else { "paused" }
        );
        self.state.automation_checked = None;
        self.state.notice = if enabled {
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
            self.state.context.generation,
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
            self.state.context.generation,
            Service::AgentGit {
                id: record.id.clone(),
                operation,
            },
        )
        .and_then(|r| r.result())
    }
    pub(crate) fn tracked_pr_number(&self, record: &AgentRecord, repo: &Repo) -> Option<u64> {
        record.request.metadata["pr_number"].as_u64().or_else(|| {
            self.provider
                .review_number_from_url(repo, record.pr_url.as_deref()?)
        })
    }

    pub(crate) fn pull_by_number(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
    ) -> Result<Item, String> {
        Ok(self.call(host, |provider, cx| {
            provider.item(cx, repo, ItemKind::Review, number)
        })?)
    }

    fn issue_pull(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
        conventional: &Page<Item>,
    ) -> Result<ExistingPull, String> {
        let linked = self.call(host, |provider, cx| {
            provider.linked_reviews(cx, repo, number)
        })?;
        if conventional.more || linked.more {
            return Ok(ExistingPull::Deferred);
        }
        let mut candidates = std::collections::BTreeMap::new();
        for review in conventional.items.iter().filter(|review| review.is_open()) {
            if !review.in_repository(repo)
                && self.provider.capabilities().require_same_repository_review
            {
                return Ok(ExistingPull::Deferred);
            }
            candidates.insert(
                review
                    .id
                    .as_deref()
                    .ok_or("Missing review request identity")?,
                review.number.ok_or("Missing review request number")?,
            );
        }
        for link in &linked.items {
            if !link.same_repository {
                return Ok(ExistingPull::Deferred);
            }
            candidates.insert(&link.id, link.number);
        }
        match candidates.len() {
            0 if conventional.items.is_empty() => Ok(ExistingPull::None),
            1 => {
                let (id, number) = candidates.into_iter().next().unwrap();
                let review = self.pull_by_number(host, repo, number)?;
                if review.id.as_deref() == Some(id)
                    && review.number == Some(number)
                    && review.is_open()
                    && review.in_repository(repo)
                {
                    Ok(ExistingPull::Open(Box::new(review)))
                } else {
                    Ok(ExistingPull::Deferred)
                }
            }
            _ => Ok(ExistingPull::Deferred),
        }
    }

    fn branch_pulls(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        branch: &str,
    ) -> Result<Page<Item>, String> {
        Ok(self.call(host, |provider, cx| {
            provider.list(
                cx,
                repo,
                Listing::Branch {
                    name: branch,
                    open_only: false,
                },
                1,
            )
        })?)
    }

    pub(crate) fn prepare_draft(
        &mut self,
        host: &mut impl Host,
        request: AgentRequest,
    ) -> Result<Value, String> {
        let repo = self.repo()?;
        if request.metadata["repo"] != json!(repo)
            || request.remote != repo.remote
            || request.session.selection.mode == "plan"
            || request.metadata["repair"] == true
        {
            return Err("Draft preparation does not match the selected repository or job".into());
        }
        let number = request.metadata["number"]
            .as_u64()
            .ok_or("Missing issue number")?;
        let base = request.metadata["base"]
            .as_str()
            .ok_or("Missing review base")?;
        let marker = request.metadata["draft_marker"]
            .as_str()
            .ok_or("Missing draft marker")?;
        let branch = &request.branch;
        let issue = self.issue(host, &repo, number)?;
        if !issue.is_open()
            || (request.metadata["queued"] == true
                && (!self.automation_enabled()
                    || !has_label(&issue, crate::workflow_labels::VALIDATED)))
        {
            return Err("Issue is no longer eligible for draft preparation".into());
        }
        if branch == base {
            return Err(
                "Draft preparation requires an issue and a branch distinct from the review base"
                    .into(),
            );
        }
        let url = crate::api::read(
            host,
            self.state.context.generation,
            &["remote", "get-url", "--push", &request.remote],
        )?;
        if self
            .provider
            .parse_remote(&request.remote, url.trim())
            .is_none_or(|remote| !remote.scope().eq_ignore_ascii_case(&repo.scope()))
        {
            return Err("Agent remote pushes to another repository".into());
        }
        let pulls = self.branch_pulls(host, &repo, branch)?;
        let pulls = pulls.items;
        let starter = match self.call(host, |provider, cx| provider.branch(cx, &repo, branch)) {
            Ok(existing) if existing.message.as_deref() == Some(marker) => {
                existing.sha.ok_or("Missing draft starter SHA")?
            }
            Ok(_) => return Err("The remote branch already exists with a different tip".into()),
            Err(error)
                if error.kind == ErrorKind::Missing
                    && pulls.is_empty()
                    && request.metadata["starter_sha"].is_null() =>
            {
                crate::api::git(
                    host,
                    self.state.context.generation,
                    GitOperation::PushDraftStarter {
                        remote: request.remote.clone(),
                        branch: branch.clone(),
                        base: base.into(),
                        message: marker.into(),
                        url: url.trim().into(),
                    },
                )?
            }
            Err(error) => return Err(error.into()),
        };
        let starter = starter.trim();
        let pr = match pulls.as_slice() {
            [] if request.metadata["pr_number"].is_null() => self.call(host, |provider, cx| {
                provider.create_review(
                    cx,
                    &repo,
                    NewReview {
                        content: ReviewContent {
                            title: &issue.title,
                            body: &format!("Implementing #{number}.\n\n<!-- {marker} -->"),
                        },
                        source: branch,
                        target: base,
                        draft: true,
                    },
                )
            })?,
            [pr] => pr.clone(),
            [] => return Err("The tracked draft no longer exists".into()),
            _ => return Err("Multiple review requests match the draft branch".into()),
        };
        if !pr.in_repository(&repo)
            || pr.source.branch.as_deref() != Some(branch.as_str())
            || pr.target.branch.as_deref() != Some(base)
            || pr.source.sha.as_deref() != Some(starter)
            || !pr.is_open()
            || pr.draft != Some(true)
            || !pr
                .body
                .as_deref()
                .is_some_and(|body| body.contains(&format!("<!-- {marker} -->")))
            || pr.number.is_none()
            || pr.id.is_none()
            || pr.url.is_none()
            || (request.metadata["pr_number"].is_u64()
                && (pr.number != request.metadata["pr_number"].as_u64()
                    || pr.id.as_deref() != request.metadata["pr_node_id"].as_str()
                    || pr.source.sha.as_deref() != request.metadata["starter_sha"].as_str()))
        {
            return Err("Existing review request does not match this job's draft".into());
        }
        Ok(json!({"starter_sha":starter,"pr_number":pr.number,"pr_node_id":pr.id,"pr_url":pr.url}))
    }

    pub(crate) fn prepare_local_review(
        &mut self,
        host: &mut impl Host,
        mut request: AgentRequest,
    ) -> Result<AgentRequest, String> {
        let workspace = self
            .state
            .context
            .workspace
            .as_deref()
            .ok_or("Open a workspace first")?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        crate::local_issues::eligible(&workspace, &request)?;
        if request.metadata["phase"] != "implementation"
            || request.metadata["review_manager"] != self.provider.identity().id
        {
            return Err("The job does not target this PR/MR manager".into());
        }
        let repo = self.repo()?;
        let url = crate::api::read(
            host,
            self.state.context.generation,
            &["remote", "get-url", "--push", &repo.remote],
        )?;
        if self
            .provider
            .parse_remote(&repo.remote, url.trim())
            .is_none_or(|target| target.scope() != repo.scope())
        {
            return Err("The selected remote pushes to another repository".into());
        }
        if self.state.metadata.preferred_base.is_empty() {
            return Err("Configure a base branch in the selected PR/MR manager".into());
        }
        request.metadata["base"] = json!(self.state.metadata.preferred_base);
        request.metadata["push_url"] = json!(url.trim());
        request.remote = repo.remote.clone();
        Ok(request)
    }

    pub(crate) fn publish_local_review(
        &mut self,
        host: &mut impl Host,
        record: &AgentRecord,
    ) -> Result<(), String> {
        use crate::local_issues::eligible;

        let issue = eligible(&record.workspace, &record.request)?;
        let result = record
            .result
            .as_ref()
            .filter(|result| result.status == "ready")
            .ok_or("Missing ready result")?;
        let base = record.request.metadata["base"]
            .as_str()
            .ok_or("Missing review base")?;
        let url = record.request.metadata["push_url"]
            .as_str()
            .ok_or("Missing review destination")?;
        let remote = &record.request.remote;
        let branch = &record.request.branch;
        let repo = self
            .provider
            .parse_remote(remote, url)
            .ok_or("The recorded remote does not match the selected PR/MR manager")?;
        let marker = format!("<!-- Focus local issue {} / {} -->", record.id, issue.id);
        self.agent_update(
            host,
            record,
            "publishing",
            "Checking the local issue review destination",
            None,
        )?;

        let current = self.agent_git(
            host,
            record,
            GitOperation::Read {
                args: vec![
                    "remote".into(),
                    "get-url".into(),
                    "--push".into(),
                    remote.clone(),
                ],
            },
        )?;
        if current.trim() != url {
            return Err("The recorded review remote changed".into());
        }
        let reviews = self.branch_pulls(host, &repo, branch)?;
        if reviews.more || reviews.items.len() > 1 {
            return Err("Multiple review requests match the local issue branch".into());
        }

        let matches = |review: &Item, head: &str| {
            review.in_repository(&repo)
                && review.is_open()
                && review.source.branch.as_deref() == Some(branch.as_str())
                && review.target.branch.as_deref() == Some(base)
                && review.source.sha.as_deref() == Some(head)
                && review
                    .body
                    .as_deref()
                    .is_some_and(|body| body.contains(&marker))
        };
        let title = if result.title.trim().is_empty() {
            &issue.title
        } else {
            result.title.trim()
        };
        let title = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('#', "＃");
        let publish_operation = |expected| GitOperation::PublishLocalReview {
            remote: remote.clone(),
            branch: branch.clone(),
            base: base.into(),
            url: url.into(),
            expected,
        };
        let prepared = record.request.metadata["prepared_review_head"].as_str();
        let head = if let Some(existing) = reviews.items.first() {
            let head = self.agent_git(
                host,
                record,
                GitOperation::Read {
                    args: vec!["rev-parse".into(), "HEAD".into()],
                },
            )?;
            if prepared != Some(head.trim()) || !matches(existing, head.trim()) {
                return Err(
                    "Existing review request does not match the recorded local issue head".into(),
                );
            }
            head.trim().into()
        } else {
            let head = if let Some(head) = prepared {
                head.to_owned()
            } else {
                eligible(&record.workspace, &record.request)?;
                self.agent_git(
                    host,
                    record,
                    GitOperation::Commit {
                        message: format!("Implement local workspace issue {}", issue.id),
                    },
                )?;
                let head = self
                    .agent_git(host, record, publish_operation(None))?
                    .trim()
                    .to_owned();
                self.checkpoint(
                    host,
                    record,
                    "publishing",
                    "Verified local issue review head",
                    AgentCheckpoint::LeasedPush { head: head.clone() },
                )?;
                head
            };
            eligible(&record.workspace, &record.request)?;
            self.agent_git(host, record, publish_operation(Some(head.clone())))?;
            head
        };

        eligible(&record.workspace, &record.request)?;
        let review = if let Some(existing) = reviews.items.into_iter().next() {
            existing
        } else {
            // Generated content is quoted as code so forge issue references are inert.
            let plain = |text: &str| {
                text.lines()
                    .map(|line| format!("    {line}"))
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    )
            };
            let body = format!(
                "Local workspace issue {}

{}

Validation

{}

{marker}",
                issue.id,
                plain(&result.body),
                plain(&result.tests.join(
                    "
"
                ))
            );
            self.call(host, |provider, cx| {
                provider.create_review(
                    cx,
                    &repo,
                    NewReview {
                        content: ReviewContent {
                            title: &title,
                            body: &body,
                        },
                        source: branch,
                        target: base,
                        draft: false,
                    },
                )
            })?
        };
        if !matches(&review, &head) {
            return Err("Review identity or head changed during publication".into());
        }
        let review_url = review
            .url
            .ok_or("Missing review URL. Check remote state before retrying.")?;
        self.agent_update(
            host,
            record,
            "published",
            "Local issue review request ready for review",
            Some(review_url),
        )
    }

    fn publish_agent(
        &mut self,
        host: &mut impl Host,
        record: &AgentRecord,
        jobs: &[AgentRecord],
    ) -> Result<(), String> {
        if record.request.metadata["rebase_repair_pending"] == true {
            let mut request = record.request.clone();
            request.retry = true;
            return match self.start_issue_job(host, request) {
                Ok(_) => Ok(()),
                Err(error)
                    if error.starts_with("Maximum parallel tasks reached")
                        || error.starts_with("This addon is in use") =>
                {
                    Ok(())
                }
                Err(error) => Err(format!("Could not resume conflict resolution: {error}")),
            };
        }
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
        let issue = self.issue(host, &repo, number)?;
        if !issue.is_open() {
            return Err("The issue is no longer open".into());
        }
        let required_label = if record.request.metadata["phase"] == "implementation" {
            crate::workflow_labels::VALIDATED
        } else {
            crate::workflow_labels::READY
        };
        if record.request.metadata["queued"].as_bool() == Some(true)
            && !has_label(&issue, required_label)
        {
            return Err(format!(
                "The {required_label} label was removed; publication cancelled"
            ));
        }
        if record.request.metadata["review_manager"] == "none" {
            return self.agent_update(
                host,
                record,
                "published",
                "Verified changes retained in the agent worktree",
                None,
            );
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
        if self
            .provider
            .parse_remote(&record.request.remote, current.trim())
            .is_none_or(|r| !r.scope().eq_ignore_ascii_case(&repo.scope()))
        {
            return Err("Agent remote pushes to another repository".into());
        }
        let repair = record.request.metadata["repair"] == true;
        let starter = record.request.metadata["starter_sha"]
            .as_str()
            .filter(|_| !repair);
        let pushed_head = starter.and_then(|_| record.request.metadata["published_head"].as_str());
        let draft = if let Some(starter) = starter {
            let pr_number = self
                .tracked_pr_number(record, &repo)
                .ok_or("Missing draft review number")?;
            let pr = self.pull_by_number(host, &repo, pr_number)?;
            if !pr.in_repository(&repo)
                || pr.number != Some(pr_number)
                || pr.id.as_deref() != record.request.metadata["pr_node_id"].as_str()
                || !pr.is_open()
                || pr.target.branch.as_deref() != Some(base)
                || pr.source.branch.as_deref() != Some(branch.as_str())
                || pr.source.sha.as_deref() != Some(pushed_head.unwrap_or(starter))
                || (pushed_head.is_none() && pr.draft != Some(true))
            {
                return Err(
                    "Draft review identity, state or head changed; worktree retained".into(),
                );
            }
            Some(pr)
        } else {
            None
        };
        let repair_target = if repair {
            if !self.repair_eligible(&issue, &record.request) {
                return Err("Issue labels changed before repair publication".into());
            }
            let pr_number = self
                .tracked_pr_number(record, &repo)
                .ok_or("Repair is missing its original review request identity")?;
            let pr = self.pull_by_number(host, &repo, pr_number)?;
            let mut request = record.request.clone();
            // Repairs queued by earlier versions stored the PR URL and original head.
            if request.metadata["pr_number"].is_null()
                && pr.url.as_deref() == record.pr_url.as_deref()
            {
                request.metadata["pr_number"] = json!(pr_number);
                request.metadata["pr_node_id"] = json!(pr.id);
            }
            if !repair_matches(&pr, &repo, &request) {
                return Err(
                    "Repair review changed or closed before publication; worktree retained".into(),
                );
            }
            Some((request, pr_number))
        } else if draft.is_some() {
            None
        } else {
            // Reconcile publication after a crash/timeout before making any new mutation.
            let pulls = self.branch_pulls(host, &repo, branch)?;
            let pr = if self.provider.capabilities().recheck_before_publication {
                match self.issue_pull(host, &repo, number, &pulls)? {
                    ExistingPull::Open(pr)
                        if pr.in_repository(&repo)
                            && pr.source.branch.as_deref() == Some(branch.as_str())
                            && pr.target.branch.as_deref() == Some(base) =>
                    {
                        Some(*pr)
                    }
                    ExistingPull::None => None,
                    _ => {
                        return Err(
                            "Existing review request is ambiguous or has different branches".into(),
                        );
                    }
                }
            } else {
                pulls.items.into_iter().next()
            };
            if let Some(pr) = pr {
                self.publish_issue_usage(host, record, jobs)?;
                return self.agent_update(
                    host,
                    record,
                    "published",
                    "Existing review request found",
                    pr.url.as_deref().map(str::to_owned),
                );
            }
            None
        };
        self.publish_issue_usage(host, record, jobs)?;
        self.agent_update(
            host,
            record,
            "publishing",
            if repair {
                "Committing verified review request repair"
            } else if draft.is_some() {
                "Publishing verified changes to the draft review request"
            } else {
                "Committing verified changes and creating review request"
            },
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
        if let Some((request, pr_number)) = repair_target {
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
            let issue = self.issue(host, &repo, number)?;
            if !self.repair_eligible(&issue, &record.request) {
                return Err(
                    "Issue eligibility changed before repair push; worktree retained".into(),
                );
            }
            let latest = self.pull_by_number(host, &repo, pr_number)?;
            if !repair_matches(&latest, &repo, &request) {
                return Err(
                    "Repair review changed or closed before push; worktree retained".into(),
                );
            }
            self.agent_git(
                host,
                record,
                GitOperation::PushRepair {
                    remote: record.request.remote.clone(),
                    branch: branch.clone(),
                    url: current.trim().into(),
                    expected: record.request.metadata["expected_head"]
                        .as_str()
                        .unwrap()
                        .into(),
                },
            )?;
            return self.agent_update(
                host,
                record,
                "published",
                "Verified repair published to existing review request",
                record.pr_url.clone(),
            );
        }
        let final_head = {
            let publication = host.service(
                self.state.context.generation,
                Service::AgentGit {
                    id: record.id.clone(),
                    operation: if let Some(expected) = pushed_head.or(starter) {
                        GitOperation::PublishLeased {
                            remote: record.request.remote.clone(),
                            branch: branch.clone(),
                            base: base.into(),
                            expected: expected.into(),
                            url: current.trim().into(),
                            before_merge: false,
                        }
                    } else {
                        GitOperation::PublishRebased {
                            remote: record.request.remote.clone(),
                            branch: branch.clone(),
                            base: base.into(),
                        }
                    },
                },
            )?;
            if !publication.ok && publication.code == AGENT_REBASE_CONFLICT {
                let conflict: AgentRebaseConflict =
                    serde_json::from_str(&publication.output).map_err(|error| error.to_string())?;
                if record.request.metadata["rebase_repair_attempts"]
                    .as_u64()
                    .unwrap_or(0)
                    >= 3
                {
                    return Err("The base still conflicts after three automatic recovery attempts. Inspect the retained worktree and retry explicitly.".into());
                }
                return self.checkpoint(
                    host,
                    record,
                    "completed",
                    "Waiting for Agents to resolve rebase conflicts",
                    AgentCheckpoint::RebaseConflict {
                        attempt: record.request.metadata["workflow_attempt"]
                            .as_u64()
                            .unwrap_or(0),
                        conflict,
                    },
                );
            }
            let head = publication.result()?;
            if draft.is_some() {
                self.checkpoint(
                    host,
                    record,
                    "publishing",
                    "Draft branch updated",
                    AgentCheckpoint::LeasedPush { head: head.clone() },
                )?;
                Some(head)
            } else {
                None
            }
        };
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
        if let Some(pr) = draft {
            let review_number = pr.number.ok_or("Missing draft review number")?;
            let latest = self.call(host, |provider, cx| {
                provider.update_draft(
                    cx,
                    &repo,
                    review_number,
                    ReviewContent { title, body: &body },
                )
            })?;
            if !latest.in_repository(&repo)
                || !latest.is_open()
                || latest.number != Some(review_number)
                || latest.id != pr.id
                || latest.target.branch.as_deref() != Some(base)
                || latest.source.branch.as_deref() != Some(branch.as_str())
                || latest.source.sha.as_deref() != final_head.as_deref()
            {
                return Err(
                    "Review request changed during publication. Inspect the retained worktree."
                        .into(),
                );
            }
            if latest.draft == Some(true) {
                let head = final_head.as_deref().ok_or("Missing published head")?;
                self.call(host, |provider, cx| provider.mark_ready(cx, &latest, head))?;
            }
            return self.agent_update(
                host,
                record,
                "published",
                "Review request ready for review",
                record.pr_url.clone(),
            );
        }
        if self.provider.capabilities().recheck_before_publication {
            let issue = self.issue(host, &repo, number)?;
            if !issue.is_open()
                || (record.request.metadata["queued"] == true && !has_label(&issue, required_label))
            {
                return Err("Issue eligibility changed during publication".into());
            }
            let conventional = self.branch_pulls(host, &repo, branch)?;
            if !matches!(
                self.issue_pull(host, &repo, number, &conventional)?,
                ExistingPull::None
            ) {
                return Err("A review request appeared during publication. Check remote state before retrying".into());
            }
        }
        let pr = self.call(host, |provider, cx| {
            provider.create_review(
                cx,
                &repo,
                NewReview {
                    content: ReviewContent { title, body: &body },
                    source: branch,
                    target: base,
                    draft: false,
                },
            )
        })?;
        let url = pr
            .url
            .ok_or("Missing review URL. Check remote state before retrying.")?;
        self.agent_update(
            host,
            record,
            "published",
            "Review request created and ready for review",
            Some(url),
        )
    }
    pub(crate) fn queue_cooldown_remaining(&self) -> Option<Duration> {
        self.state
            .cooldown
            .and_then(|until| until.checked_duration_since(Instant::now()))
    }

    pub(crate) fn automation_tick(&mut self, host: &mut impl Host) -> Result<(), String> {
        if self.state.repos.is_empty()
            || self.queue_cooldown_remaining().is_some()
            || self
                .state
                .automation_checked
                .is_some_and(|t| t.elapsed() < crate::issue_workflow::ISSUE_POLL_INTERVAL)
        {
            return Ok(());
        }
        self.state.automation_checked = Some(Instant::now());
        let jobs = self.tracked_jobs(host)?;
        let mut publication_finished = false;
        let owner = self.provider.identity().id;
        let workspace = self
            .state
            .context
            .workspace
            .as_deref()
            .and_then(|path| path.canonicalize().ok());
        for record in jobs.iter().filter(|record| {
            record.owner == crate::local_issues::ID
                && record.request.metadata["phase"] == "implementation"
                && record.request.metadata["review_manager"] == owner
                && record.request.metadata["rebase_repair_pending"] != true
                && workspace.as_ref() == Some(&record.workspace)
                && matches!(record.status.as_str(), "completed" | "publishing")
        }) {
            if let Err(error) = self.publish_local_review(host, record) {
                self.agent_update(
                    host,
                    record,
                    "blocked",
                    &format!("Publication stopped: {error}"),
                    record.pr_url.clone(),
                )?;
            }
        }
        for record in jobs.iter().filter(|r| {
            r.owner == owner
                && (matches!(r.status.as_str(), "completed" | "publishing")
                    || legacy_publication_conflict(r))
        }) {
            if record
                .result
                .as_ref()
                .is_some_and(|r| r.status == "needs_input")
            {
                continue;
            }
            if record.request.metadata["phase"] == "plan"
                && !self.state.assistants.iter().any(|a| {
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
                self.publish_agent(host, record, &jobs)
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
        self.state.automation_workers = crate::issue_workflow::worker_count(queue_jobs);
        let mut slots = self
            .state
            .max_parallel_tasks
            .get()
            .saturating_sub(self.state.automation_workers);
        for record in jobs.iter().filter(|r| {
            r.owner == owner
                && r.request.metadata["review_manager"] != "none"
                && matches!(r.status.as_str(), "published" | "merging")
                && matches!(
                    r.request.metadata["phase"].as_str(),
                    Some("implementation" | "manual")
                )
        }) {
            match self.monitor_agent(
                host,
                record,
                !publication_pending && enabled && slots > 0,
                queue_jobs,
            ) {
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
    ) -> Result<QueuePage, String> {
        if self.state.repos.is_empty() || !self.automation_enabled() {
            return Ok(QueuePage::default());
        }
        if let Some(remaining) = self.queue_cooldown_remaining() {
            return Err(format!(
                "Provider rate limit. Retry after {} seconds",
                remaining.as_secs().max(1)
            ));
        }
        // Keep individual replies comfortably below the addon message size limit.
        const PAGES_PER_LABEL: u16 = 50;
        let label = match cursor / PAGES_PER_LABEL {
            0 => crate::workflow_labels::VALIDATED,
            1 => crate::workflow_labels::READY,
            _ => return Err("Invalid issue queue cursor".into()),
        };
        let page = cursor % PAGES_PER_LABEL + 1;
        let repo = self.repo()?;
        let harness = host
            .service(self.state.context.generation, Service::AgentHarness)?
            .result()?;
        // A newly started addon process may receive the first pull before
        // the editor's assistant-catalog notification.
        if !self.state.assistants.iter().any(|a| {
            a.id == harness
                && a.enabled
                && a.capabilities
                    .as_ref()
                    .is_some_and(|caps| !caps.models.is_empty())
        }) {
            self.load_assistants(host);
        }
        let caps = self
            .state
            .assistants
            .iter()
            .find(|a| a.id == harness && a.enabled)
            .and_then(|a| a.capabilities.clone())
            .filter(|c| !c.models.is_empty())
            .ok_or_else(|| format!("Waiting for the {harness} harness to connect"))?;
        let jobs = self.tracked_jobs(host)?;
        let issues = self.call(host, |provider, cx| {
            provider.list(cx, &repo, Listing::Queued(label), page.into())
        })?;
        let next = if !issues.more {
            (label == crate::workflow_labels::VALIDATED).then_some(PAGES_PER_LABEL)
        } else if page < PAGES_PER_LABEL {
            Some(cursor + 1)
        } else {
            return Err(format!(
                "Queue scan reached 1000 issues; narrow the {label} backlog"
            ));
        };
        let mut requests = Vec::new();
        for issue in &issues.items {
            let number = issue.number.ok_or("Invalid queued issue")?;
            let key = repo.issue_key(number);
            let plan_key = format!("{key}:plan");
            let plan = jobs.iter().find(|job| {
                job.owner == self.provider.identity().id && job.request.key == plan_key
            });
            if jobs
                .iter()
                .any(|job| job.owner == self.provider.identity().id && job.request.key == key)
                || (label == crate::workflow_labels::READY && plan.is_some())
            {
                continue;
            }
            let branch = format!("ai/issue-{number}");
            let selection = if label == crate::workflow_labels::VALIDATED {
                match label_selection(issue_labels(issue), &caps) {
                    Ok(selection) => Some(selection),
                    Err(error) => {
                        eprintln!("WARN Skipping issue {key}: {error}");
                        continue;
                    }
                }
            } else {
                None
            };
            let existing = self.branch_pulls(host, &repo, &branch)?;
            let conventional = &existing;
            let adoption = if label == crate::workflow_labels::VALIDATED {
                match self.issue_pull(host, &repo, number, conventional)? {
                    ExistingPull::Open(pr) if pr.conflicts => Some(pr),
                    ExistingPull::None if plan.is_some_and(|job| job.status == "planned") => None,
                    ExistingPull::Deferred => {
                        eprintln!(
                            "WARN Deferring review request selection for {key}; inspect existing PRs"
                        );
                        continue;
                    }
                    _ => continue,
                }
            } else if conventional.items.is_empty() {
                None
            } else {
                continue;
            };
            let mut prompt = format!(
                "Repository: {}\nIssue #{number}: {}\nURL: {}\nIssue description:\n{}",
                repo.slug(),
                issue.title,
                issue.url.as_deref().unwrap_or_default(),
                issue.body.as_deref().unwrap_or_default()
            );
            let (key, branch, selection, skill, phase) = if label == crate::workflow_labels::READY {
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
                let selection = selection.ok_or("Missing validated implementation settings")?;
                let plan = plan
                    .and_then(|job| job.result.as_ref())
                    .map_or("", |result| result.body.as_str());
                prompt = format!(
                    "Work on this {} issue in the current workspace using the selected mode.\n\n{prompt}\n\nValidated implementation plan:\n{plan}",
                    self.provider.identity().name
                );
                (key, branch, selection, SKILL, "implementation")
            };
            let mut request = AgentRequest {
                key,
                assistant: harness.clone(),
                remote: repo.remote.clone(),
                branch,
                session: AssistantSession { selection, prompt },
                skill: skill.into(),
                metadata: json!({"repo":repo,"number":number,"title":issue.title,
                    "state":issue.state,"base":self.state.metadata.preferred_base,
                    "url":issue.url.as_deref().unwrap_or_default(),"phase":phase,"queued":true}),
                retry: false,
            };
            if let Some(pr) = adoption {
                crate::automation_lifecycle::prepare_repair(
                    &mut request,
                    &pr,
                    RepairReason::Conflict,
                    "",
                )?;
            }
            requests.push(request);
        }
        Ok(QueuePage { requests, next })
    }

    pub(crate) fn prepare_queued_issue(
        &mut self,
        host: &mut impl Host,
        mut request: AgentRequest,
        recovery: Option<Recovery>,
    ) -> Result<Option<AgentRequest>, String> {
        let repo = self.repo()?;
        let planning = request.metadata["phase"] == "plan";
        let finishing = matches!(recovery, Some(Recovery::Merge | Recovery::Publication));
        if request.metadata["repo"] != json!(repo)
            || (!finishing && !self.automation_enabled() && request.metadata["queued"] == true)
        {
            return Ok(None);
        }
        let number = request.metadata["number"]
            .as_u64()
            .ok_or("Invalid queued issue")?;
        let issue = self.issue(host, &repo, number)?;
        let label = if request.metadata["repair"] == true {
            crate::workflow_labels::VALIDATED
        } else if planning || request.metadata["queued"] != true {
            crate::workflow_labels::READY
        } else {
            crate::workflow_labels::VALIDATED
        };
        if recovery != Some(Recovery::Merge)
            && (!issue.is_open()
                || ((planning || request.metadata["queued"] == true || finishing)
                    && !has_label(&issue, label))
                || (request.metadata["repair"] == true && !self.repair_eligible(&issue, &request)))
        {
            return Ok(None);
        }
        if recovery.is_some() {
            self.state.automation_checked = None;
            return Ok(Some(request));
        }
        if !planning {
            let plan_key = format!("{}:plan", request.key);
            let repair = request.metadata["repair"] == true;
            if !repair
                && !self.tracked_jobs(host)?.iter().any(|job| {
                    job.owner == self.provider.identity().id
                        && job.request.key == plan_key
                        && job.status == "planned"
                })
            {
                return Ok(None);
            }
            let Some(caps) = self
                .state
                .assistants
                .iter()
                .find(|a| a.id == request.assistant && a.enabled)
                .and_then(|a| a.capabilities.as_ref())
            else {
                return Ok(None);
            };
            if label_selection(issue_labels(&issue), caps).ok().as_ref()
                != Some(&request.session.selection)
            {
                return Ok(None);
            }
        }
        if !planning {
            // Recheck the selection before preparing a branch or starting an adopted repair.
            let conventional = self.branch_pulls(host, &repo, &format!("ai/issue-{number}"))?;
            let existing = self.issue_pull(host, &repo, number, &conventional)?;
            match existing {
                ExistingPull::Open(pr)
                    if request.metadata["repair"] == true
                        && pr.conflicts
                        && repair_matches(&pr, &repo, &request) => {}
                ExistingPull::None if request.metadata["repair"] != true => (),
                _ => return Ok(None),
            }
        }
        request.metadata["workflow_launcher"] =
            json!(self.issue_launcher(host, &repo, number, Some(label))?);
        if !planning
            && request.metadata["repair"] != true
            && self.provider.capabilities().prepare_draft
        {
            request.metadata["open_draft"] = json!(true);
        }
        if !self.provider.capabilities().prepare_draft
            && !planning
            && request.metadata["repair"] != true
        {
            let previous = std::mem::replace(
                &mut self.state.detail,
                Detail::Item {
                    value: Box::new(issue),
                    pull: false,
                },
            );
            let action = Action {
                generation: self.state.context.generation,
                id: "issue_assistant".into(),
                values: [
                    ("branch".into(), json!(request.branch)),
                    ("base".into(), request.metadata["base"].clone()),
                    ("reuse".into(), json!(true)),
                ]
                .into(),
            };
            let result = self.prepare_issue_branch(host, &action, false);
            self.state.detail = previous;
            result?;
        }
        self.state.automation_checked = None;
        Ok(Some(request))
    }
}
