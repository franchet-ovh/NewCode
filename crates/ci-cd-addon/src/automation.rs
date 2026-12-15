//! Label-driven queue. Coding runs in addon-owned worktrees, publication stays here.
use crate::{
    App, Detail, Repo,
    api::{Host, segment, string},
};
use focus_addon_sdk::{
    AGENT_REBASE_CONFLICT, Action, AgentCheckpoint, AgentFailure, AgentRebaseConflict, AgentRecord,
    AgentRequest, AssistantCapabilities, AssistantSelection, AssistantSession, GitOperation,
    GithubQueuePage, Service,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) fn has_label(issue: &serde_json::Value, name: &str) -> bool {
    issue["labels"]
        .as_array()
        .is_some_and(|labels| labels.iter().any(|label| label["name"] == name))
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
pub(crate) fn same_repo_pr(pr: &Value, repo: &Repo) -> bool {
    let slug = repo.slug();
    ["head", "base"].iter().all(|side| {
        pr[*side]["repo"]["full_name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(&slug))
    })
}

pub(crate) fn repair_matches(pr: &Value, repo: &Repo, request: &AgentRequest) -> bool {
    pr["state"] == "open"
        && same_repo_pr(pr, repo)
        && pr["node_id"].as_str().is_some()
        && pr["node_id"] == request.metadata["pr_node_id"]
        && pr["number"] == request.metadata["pr_number"]
        && pr["head"]["ref"] == request.branch
        && pr["head"]["sha"].as_str().is_some()
        && pr["head"]["sha"] == request.metadata["expected_head"]
        && pr["base"]["ref"].as_str().is_some()
        && pr["base"]["ref"] == request.metadata["base"]
}

pub(crate) fn tracked_pr_number(record: &AgentRecord, repo: &Repo) -> Option<u64> {
    record.request.metadata["pr_number"].as_u64().or_else(|| {
        let (prefix, number) = record.pr_url.as_deref()?.rsplit_once('/')?;
        let expected = if repo.instance.is_empty() {
            format!("https://github.com/{}/pull", repo.slug())
        } else {
            format!("{}/-/merge_requests", repo.scope())
        };
        if prefix.eq_ignore_ascii_case(&expected) {
            number.parse().ok()
        } else {
            None
        }
    })
}

pub(crate) const FIX_TESTS_LABEL: &str = "ai:fix_tests";

pub(crate) fn auto_merge_enabled(issue: &Value) -> bool {
    has_label(issue, "ai:automerge")
        || (crate::provider() == "github" && has_label(issue, "ai:auto-merge"))
}

pub(crate) fn repair_eligible(issue: &Value, request: &AgentRequest) -> bool {
    issue["state"] == "open"
        && has_label(issue, "ai:validated")
        && match request.metadata["repair_reason"].as_str() {
            Some("checks") if crate::provider() == "github" => has_label(issue, FIX_TESTS_LABEL),
            Some("conflict") => true,
            Some("checks" | "behind") => auto_merge_enabled(issue),
            // Older jobs recorded only whether this was a conflict repair.
            _ => request.metadata["conflict_repair"] == true || auto_merge_enabled(issue),
        }
}

enum ExistingPull {
    None,
    Deferred,
    Open(Value),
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
            .and_then(|r| self.stored.automation.get(&r.scope()).copied())
            .unwrap_or(true)
    }
    pub(crate) fn toggle_automation(&mut self) -> Result<(), String> {
        let repo = self.repo()?;
        let enabled = !self.automation_enabled();
        self.stored.automation.insert(repo.scope(), enabled);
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
                message: crate::provider_text(message),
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
    pub(crate) fn pull_by_number(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
    ) -> Result<Value, String> {
        self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!("{}/pulls/{number}", repo.endpoint()),
            None,
        )
    }

    fn issue_pull(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
        conventional: &[Value],
    ) -> Result<ExistingPull, String> {
        if crate::provider() == "gitlab" {
            let linked = self.api.request(
                host,
                self.context.generation,
                "GET",
                &format!(
                    "{}/issues/{number}/related_merge_requests?per_page=100",
                    repo.endpoint()
                ),
                None,
            )?;
            let linked = linked.as_array().ok_or("Missing related merge requests")?;
            if conventional.len() >= 100 || linked.len() >= 100 {
                return Ok(ExistingPull::Deferred);
            }
            let mut candidates = std::collections::BTreeMap::new();
            for pr in conventional
                .iter()
                .chain(linked)
                .filter(|pr| pr["state"] == "open")
            {
                if !same_repo_pr(pr, repo) {
                    return Ok(ExistingPull::Deferred);
                }
                let id = pr["node_id"]
                    .as_str()
                    .ok_or("Missing merge request identity")?;
                let iid = pr["number"].as_u64().ok_or("Missing merge request IID")?;
                candidates.insert(id, iid);
            }
            return match candidates.len() {
                0 if conventional.is_empty() => Ok(ExistingPull::None),
                1 => {
                    let (id, iid) = candidates.into_iter().next().unwrap();
                    let pr = self.pull_by_number(host, repo, iid)?;
                    if pr["node_id"] == id && pr["state"] == "open" && same_repo_pr(&pr, repo) {
                        Ok(ExistingPull::Open(pr))
                    } else {
                        Ok(ExistingPull::Deferred)
                    }
                }
                _ => Ok(ExistingPull::Deferred),
            };
        }
        let linked = self.api.graphql(host, self.context.generation,
            "query($owner:String!,$repo:String!,$number:Int!){repository(owner:$owner,name:$repo){issue(number:$number){closedByPullRequestsReferences(first:100){nodes{id number state repository{nameWithOwner}} pageInfo{hasNextPage}}}}}",
            json!({"owner":repo.owner,"repo":repo.name,"number":number}))?;
        let links = &linked["repository"]["issue"]["closedByPullRequestsReferences"];
        let nodes = links["nodes"]
            .as_array()
            .ok_or("Missing linked pull requests")?;
        if conventional.len() == 100 || links["pageInfo"]["hasNextPage"] != false {
            return Ok(ExistingPull::Deferred);
        }
        let mut candidates = std::collections::BTreeMap::new();
        for pr in conventional.iter().filter(|pr| pr["state"] == "open") {
            candidates.insert(
                pr["node_id"]
                    .as_str()
                    .ok_or("Missing pull request identity")?,
                pr["number"].as_u64().ok_or("Missing pull request number")?,
            );
        }
        for pr in nodes.iter().filter(|pr| pr["state"] == "OPEN") {
            if !pr["repository"]["nameWithOwner"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(&repo.slug()))
            {
                return Ok(ExistingPull::Deferred);
            }
            candidates.insert(
                pr["id"]
                    .as_str()
                    .ok_or("Missing linked pull request identity")?,
                pr["number"]
                    .as_u64()
                    .ok_or("Missing linked pull request number")?,
            );
        }
        match candidates.len() {
            0 if conventional.is_empty() => Ok(ExistingPull::None),
            1 => {
                let (id, number) = candidates.into_iter().next().unwrap();
                let pr = self.pull_by_number(host, repo, number)?;
                if pr["node_id"] == id
                    && pr["number"] == number
                    && pr["state"] == "open"
                    && same_repo_pr(&pr, repo)
                {
                    Ok(ExistingPull::Open(pr))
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
    ) -> Result<Value, String> {
        self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!(
                "{}/pulls?state=all&per_page=100&head={}",
                repo.endpoint(),
                segment(&format!("{}:{branch}", repo.owner))
            ),
            None,
        )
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
        let base = request.metadata["base"].as_str().ok_or("Missing PR base")?;
        let marker = request.metadata["draft_marker"]
            .as_str()
            .ok_or("Missing draft marker")?;
        let branch = &request.branch;
        let issue = self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!("{}/issues/{number}", repo.endpoint()),
            None,
        )?;
        if issue["state"] != "open"
            || (request.metadata["queued"] == true
                && (!self.automation_enabled() || !has_label(&issue, "ai:validated")))
        {
            return Err("Issue is no longer eligible for draft preparation".into());
        }
        if branch == base || issue["pull_request"].is_object() {
            return Err(
                "Draft preparation requires an issue and a branch distinct from the PR base".into(),
            );
        }
        let url = crate::api::read(
            host,
            self.context.generation,
            &["remote", "get-url", "--push", &request.remote],
        )?;
        if crate::parse_remote(&request.remote, url.trim())
            .is_none_or(|remote| !remote.scope().eq_ignore_ascii_case(&repo.scope()))
        {
            return Err("Agent remote pushes to another repository".into());
        }
        let pulls = self.branch_pulls(host, &repo, branch)?;
        let pulls = pulls.as_array().ok_or("Invalid pull request list")?;
        let branch_endpoint = format!("{}/branches/{}", repo.endpoint(), segment(branch));
        let starter =
            match self
                .api
                .request(host, self.context.generation, "GET", &branch_endpoint, None)
            {
                Ok(existing) if existing["commit"]["commit"]["message"] == marker => {
                    existing["commit"]["sha"]
                        .as_str()
                        .ok_or("Missing draft starter SHA")?
                        .to_owned()
                }
                Ok(_) => return Err("The remote branch already exists with a different tip".into()),
                Err(error)
                    if error.contains("404")
                        && pulls.is_empty()
                        && request.metadata["starter_sha"].is_null() =>
                {
                    crate::api::git(
                        host,
                        self.context.generation,
                        GitOperation::PushDraftStarter {
                            remote: request.remote.clone(),
                            branch: branch.clone(),
                            base: base.into(),
                            message: marker.into(),
                            url: url.trim().into(),
                        },
                    )?
                }
                Err(error) => return Err(error),
            };
        let starter = starter.trim();
        let pr = match pulls.as_slice() {
            [] if request.metadata["pr_number"].is_null() => self.api.request(host, self.context.generation, "POST",
                &format!("{}/pulls", repo.endpoint()),
                Some(json!({"title": issue["title"], "body": format!("Implementing #{number}.\n\n<!-- {marker} -->"), "head": branch, "base": base, "draft": true})))?,
            [pr] => pr.clone(),
            [] => return Err("The tracked draft no longer exists".into()),
            _ => return Err("Multiple pull requests match the draft branch".into()),
        };
        if !same_repo_pr(&pr, &repo)
            || pr["head"]["ref"] != *branch
            || pr["base"]["ref"] != base
            || pr["head"]["sha"] != starter
            || pr["state"] != "open"
            || pr["draft"] != true
            || !pr["body"]
                .as_str()
                .is_some_and(|body| body.contains(&format!("<!-- {marker} -->")))
            || !pr["number"].is_u64()
            || !pr["node_id"].is_string()
            || !pr["html_url"].is_string()
            || (request.metadata["pr_number"].is_u64()
                && (pr["number"] != request.metadata["pr_number"]
                    || pr["node_id"] != request.metadata["pr_node_id"]
                    || pr["head"]["sha"] != request.metadata["starter_sha"]))
        {
            return Err("Existing pull request does not match this job's draft".into());
        }
        Ok(
            json!({"starter_sha":starter,"pr_number":pr["number"],"pr_node_id":pr["node_id"],"pr_url":pr["html_url"]}),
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
            let pr_number = tracked_pr_number(record, &repo).ok_or("Missing draft PR number")?;
            let pr = self.pull_by_number(host, &repo, pr_number)?;
            if !same_repo_pr(&pr, &repo)
                || pr["number"] != pr_number
                || pr["node_id"] != record.request.metadata["pr_node_id"]
                || pr["state"] != "open"
                || pr["base"]["ref"] != base
                || pr["head"]["ref"] != branch.as_str()
                || pr["head"]["sha"] != pushed_head.unwrap_or(starter)
                || (pushed_head.is_none() && pr["draft"] != true)
            {
                return Err("Draft PR identity, state or head changed; worktree retained".into());
            }
            Some(pr)
        } else {
            None
        };
        let repair_target = if repair {
            if !repair_eligible(&issue, &record.request) {
                return Err("Issue labels changed before repair publication".into());
            }
            let pr_number = tracked_pr_number(record, &repo)
                .ok_or("Repair is missing its original pull request identity")?;
            let pr = self.pull_by_number(host, &repo, pr_number)?;
            let mut request = record.request.clone();
            // Repairs queued by earlier versions stored the PR URL and original head.
            if request.metadata["pr_number"].is_null()
                && pr["html_url"].as_str() == record.pr_url.as_deref()
            {
                request.metadata["pr_number"] = json!(pr_number);
                request.metadata["pr_node_id"] = pr["node_id"].clone();
            }
            if !repair_matches(&pr, &repo, &request) {
                return Err(
                    "Repair PR changed or closed before publication; worktree retained".into(),
                );
            }
            Some((request, pr_number))
        } else if draft.is_some() {
            None
        } else {
            // Reconcile publication after a crash/timeout before making any new mutation.
            let pulls = self.branch_pulls(host, &repo, branch)?;
            let existing;
            let pr = if crate::provider() == "gitlab" {
                let conventional = pulls.as_array().ok_or("Invalid merge request list")?;
                existing = self.issue_pull(host, &repo, number, conventional)?;
                match &existing {
                    ExistingPull::Open(pr)
                        if same_repo_pr(pr, &repo)
                            && pr["head"]["ref"] == branch.as_str()
                            && pr["base"]["ref"] == base =>
                    {
                        Some(pr)
                    }
                    ExistingPull::None => None,
                    _ => {
                        return Err(
                            "Existing merge request is ambiguous or has different branches".into(),
                        );
                    }
                }
            } else {
                pulls.as_array().and_then(|v| v.first())
            };
            if let Some(pr) = pr {
                self.publish_issue_usage(host, record, jobs)?;
                return self.agent_update(
                    host,
                    record,
                    "published",
                    "Existing pull request found",
                    pr["html_url"].as_str().map(str::to_owned),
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
                "Committing verified pull request repair"
            } else if draft.is_some() {
                "Publishing verified changes to the draft pull request"
            } else {
                "Committing verified changes and creating pull request"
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
            let issue = self.api.request(
                host,
                self.context.generation,
                "GET",
                &format!("{}/issues/{number}", repo.endpoint()),
                None,
            )?;
            if !repair_eligible(&issue, &record.request) {
                return Err(
                    "Issue eligibility changed before repair push; worktree retained".into(),
                );
            }
            let latest = self.pull_by_number(host, &repo, pr_number)?;
            if !repair_matches(&latest, &repo, &request) {
                return Err("Repair PR changed or closed before push; worktree retained".into());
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
                "Verified repair published to existing pull request",
                record.pr_url.clone(),
            );
        }
        let final_head = {
            let publication = host.service(
                self.context.generation,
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
            let latest = self.api.request(
                host,
                self.context.generation,
                "PATCH",
                &format!("{}/pulls/{}", repo.endpoint(), pr["number"]),
                Some(json!({"title":title,"body":body})),
            )?;
            if !same_repo_pr(&latest, &repo)
                || latest["state"] != "open"
                || latest["node_id"] != pr["node_id"]
                || latest["base"]["ref"] != base
                || latest["head"]["ref"] != branch.as_str()
                || latest["head"]["sha"].as_str() != final_head.as_deref()
            {
                return Err(
                    "Pull request changed during publication; inspect the retained worktree".into(),
                );
            }
            if latest["draft"] == true {
                let ready = self.api.graphql(host, self.context.generation,
                    "mutation($id:ID!){markPullRequestReadyForReview(input:{pullRequestId:$id}){pullRequest{isDraft headRefOid}}}",
                    json!({"id":pr["node_id"]}))?;
                let ready = &ready["markPullRequestReadyForReview"]["pullRequest"];
                if ready["isDraft"] != false
                    || ready["headRefOid"].as_str() != final_head.as_deref()
                {
                    return Err("Could not verify the ready-for-review pull request head".into());
                }
            }
            return self.agent_update(
                host,
                record,
                "published",
                "Pull request ready for review",
                record.pr_url.clone(),
            );
        }
        if crate::provider() == "gitlab" {
            let issue = self.api.request(
                host,
                self.context.generation,
                "GET",
                &format!("{}/issues/{number}", repo.endpoint()),
                None,
            )?;
            if issue["state"] != "open"
                || (record.request.metadata["queued"] == true && !has_label(&issue, required_label))
            {
                return Err("Issue eligibility changed during publication".into());
            }
            let conventional = self.branch_pulls(host, &repo, branch)?;
            if !matches!(
                self.issue_pull(
                    host,
                    &repo,
                    number,
                    conventional
                        .as_array()
                        .ok_or("Invalid merge request list")?
                )?,
                ExistingPull::None
            ) {
                return Err("A merge request appeared during publication. Check remote state before retrying".into());
            }
        }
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
            r.owner == crate::provider()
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
        self.automation_workers = crate::issue_workflow::worker_count(queue_jobs);
        let mut slots = self
            .max_parallel_tasks
            .get()
            .saturating_sub(self.automation_workers);
        for record in jobs.iter().filter(|r| {
            r.owner == crate::provider()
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
            let key = repo.issue_key(number);
            let plan_key = format!("{key}:plan");
            let plan = jobs
                .iter()
                .find(|job| job.owner == crate::provider() && job.request.key == plan_key);
            if jobs
                .iter()
                .any(|job| job.owner == crate::provider() && job.request.key == key)
                || (label == "ai:ready" && plan.is_some())
            {
                continue;
            }
            let branch = format!("ai/issue-{number}");
            let selection = if label == "ai:validated" {
                match label_selection(issue, &caps) {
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
            let conventional = existing.as_array().ok_or("Invalid pull request response")?;
            let adoption = if label == "ai:validated" {
                match self.issue_pull(host, &repo, number, conventional)? {
                    ExistingPull::Open(pr) if pr["mergeable"] == false => Some(pr),
                    ExistingPull::None if plan.is_some_and(|job| job.status == "planned") => None,
                    ExistingPull::Deferred => {
                        eprintln!(
                            "WARN Deferring pull request selection for {key}; inspect existing PRs"
                        );
                        continue;
                    }
                    _ => continue,
                }
            } else if conventional.is_empty() {
                None
            } else {
                continue;
            };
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
                let selection = selection.ok_or("Missing validated implementation settings")?;
                let plan = plan
                    .and_then(|job| job.result.as_ref())
                    .map_or("", |result| result.body.as_str());
                prompt = format!(
                    "Work on this {} issue in the current workspace using the selected mode.\n\n{prompt}\n\nValidated implementation plan:\n{plan}",
                    crate::provider_text("GitHub")
                );
                (key, branch, selection, SKILL, "implementation")
            };
            let mut request = AgentRequest {
                key,
                assistant: harness.clone(),
                remote: repo.remote.clone(),
                branch,
                session: AssistantSession { selection, prompt },
                skill: crate::provider_text(skill),
                metadata: json!({"repo":repo,"number":number,"title":string(issue,"title"),
                    "state":string(issue,"state"),"base":string(&self.metadata,"_base"),
                    "url":string(issue,"html_url"),"phase":phase,"queued":true}),
                retry: false,
            };
            if let Some(pr) = adoption {
                crate::automation_lifecycle::prepare_repair(
                    &mut request,
                    &pr,
                    crate::automation_lifecycle::RepairReason::Conflict,
                    "",
                )?;
            }
            requests.push(request);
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
        let label = if request.metadata["repair"] == true {
            "ai:validated"
        } else if planning || request.metadata["queued"] != true {
            "ai:ready"
        } else {
            "ai:validated"
        };
        if recovery != Some(AgentFailure::GithubMerge)
            && (issue["state"] != "open"
                || ((planning || request.metadata["queued"] == true || finishing)
                    && !has_label(&issue, label))
                || (request.metadata["repair"] == true && !repair_eligible(&issue, &request)))
        {
            return Ok(None);
        }
        if recovery.is_some() {
            self.automation_checked = None;
            return Ok(Some(request));
        }
        if !planning {
            let plan_key = format!("{}:plan", request.key);
            let repair = request.metadata["repair"] == true;
            if !repair
                && !self.tracked_jobs(host)?.iter().any(|job| {
                    job.owner == crate::provider()
                        && job.request.key == plan_key
                        && job.status == "planned"
                })
            {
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
        if !planning {
            // Recheck the selection before preparing a branch or starting an adopted repair.
            let conventional = self.branch_pulls(host, &repo, &format!("ai/issue-{number}"))?;
            let existing = self.issue_pull(
                host,
                &repo,
                number,
                conventional
                    .as_array()
                    .ok_or("Invalid pull request response")?,
            )?;
            match existing {
                ExistingPull::Open(pr)
                    if request.metadata["repair"] == true
                        && pr["mergeable"] == false
                        && repair_matches(&pr, &repo, &request) => {}
                ExistingPull::None if request.metadata["repair"] != true => (),
                _ => return Ok(None),
            }
        }
        request.metadata["workflow_launcher"] =
            json!(self.issue_launcher(host, &repo, number, Some(label))?);
        if !planning && request.metadata["repair"] != true && crate::provider() == "github" {
            request.metadata["open_draft"] = json!(true);
        }
        if crate::provider() == "gitlab" && !planning && request.metadata["repair"] != true {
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
