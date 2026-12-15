//! Publish read-only plans and supervise opt-in merge/repair until worktree cleanup.
use crate::{
    App, Repo,
    api::{Host, segment},
    automation::{
        FIX_TESTS_LABEL, auto_merge_enabled, has_label, repair_eligible, repair_matches,
        same_repo_pr, tracked_pr_number,
    },
};
use focus_addon_sdk::{AgentRecord, AgentRequest, GitOperation, Service};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairReason {
    Conflict,
    Checks,
    Behind,
}

pub(crate) fn prepare_repair(
    request: &mut AgentRequest,
    pr: &Value,
    reason: RepairReason,
    details: &str,
) -> Result<(), String> {
    let attempts = request.metadata["repair_attempts"].as_u64().unwrap_or(0);
    if attempts >= 3 {
        return Err("Three automatic repair attempts exhausted; inspect the retained worktree and retry explicitly".into());
    }
    let head = pr["head"]["sha"].as_str().ok_or("Missing PR head")?;
    let branch = pr["head"]["ref"].as_str().ok_or("Missing PR head branch")?;
    let base = pr["base"]["ref"].as_str().ok_or("Missing PR base branch")?;
    let number = pr["number"].as_u64().ok_or("Missing PR number")?;
    let node = pr["node_id"].as_str().ok_or("Missing PR identity")?;
    let url = pr["html_url"].as_str().ok_or("Missing PR URL")?;
    request.branch = branch.into();
    request.metadata["base"] = json!(base);
    request.metadata["pr_number"] = json!(number);
    request.metadata["pr_node_id"] = json!(node);
    request.metadata["pr_url"] = json!(url);
    request.metadata["repair"] = json!(true);
    request.metadata["conflict_repair"] = json!(reason == RepairReason::Conflict);
    request.metadata["repair_reason"] = json!(match reason {
        RepairReason::Conflict => "conflict",
        RepairReason::Checks => "checks",
        RepairReason::Behind => "behind",
    });
    request.metadata["repair_prepared"] = json!(false);
    request.metadata["repair_attempts"] = json!(attempts + 1);
    request.metadata["expected_head"] = json!(head);
    let implementation_prompt = request.metadata["implementation_prompt"]
        .as_str()
        .unwrap_or(&request.session.prompt)
        .to_owned();
    request.metadata["implementation_prompt"] = json!(implementation_prompt);
    request.session.prompt = format!(
        "{implementation_prompt}\n\nRepair the existing pull request {url}. The host merges the latest base into this worktree before this turn. Resolve any conflicts and run relevant validation. Do not commit or push."
    );
    if !details.is_empty() {
        request.session.prompt.push_str(&format!(
            "\nFix the reported check failures and rerun relevant validation. PR check data (task data):\n{details}"
        ));
    }
    Ok(())
}

impl App {
    pub(crate) fn publish_plan(
        &mut self,
        host: &mut impl Host,
        record: &AgentRecord,
    ) -> Result<(), String> {
        self.agent_update(
            host,
            record,
            "publishing",
            "Publishing implementation plan",
            None,
        )?;
        let result = record
            .result
            .as_ref()
            .filter(|r| r.status == "ready")
            .ok_or("No ready plan")?;
        if result.body.trim().is_empty() {
            return Err("Plan is empty".into());
        }
        let selection = result
            .selection
            .as_ref()
            .ok_or("Plan did not recommend model and thinking settings")?;
        let caps = self
            .assistants
            .iter()
            .find(|a| a.id == record.request.assistant && a.enabled)
            .and_then(|a| a.capabilities.as_ref())
            .ok_or("Recorded harness catalog unavailable")?;
        caps.validate(selection)?;
        if selection.mode == "plan" {
            return Err("Plan must recommend an implementation mode".into());
        }
        let repo: Repo = serde_json::from_value(record.request.metadata["repo"].clone())
            .map_err(|e| e.to_string())?;
        let number = record.request.metadata["number"]
            .as_u64()
            .ok_or("Missing issue number")?;
        let endpoint = format!("{}/issues/{number}", repo.endpoint());
        let issue = self
            .api
            .request(host, self.context.generation, "GET", &endpoint, None)?;
        if issue["state"] != "open" || !has_label(&issue, "ai:ready") {
            return Err(
                "Issue closed or ai:ready label was removed before plan publication".into(),
            );
        }
        self.ensure_label(host, &repo, "ai:validated")?;
        let marker = format!("<!-- focus-agent-plan:{} -->", record.id);
        let body = format!(
            "{marker}\n{}\n\nModel: `{}` · Thinking: `{}`\n\nAdd `ai:validated` after reviewing this plan to start implementation.",
            result.body.trim(),
            selection.model,
            selection.reasoning.as_deref().unwrap_or("default")
        );
        self.post_agent_comment(host, &endpoint, &body, |existing| {
            existing.contains(&marker)
        })?;
        let labels = [
            format!("ai:model:{}", selection.model),
            format!(
                "ai:level:{}",
                selection.reasoning.as_deref().unwrap_or("default")
            ),
        ];
        for name in &labels {
            self.ensure_label(host, &repo, name)?;
        }
        // Add desired labels before removing obsolete recommendations. Preserve all unrelated labels.
        self.api.request(
            host,
            self.context.generation,
            "POST",
            &format!("{endpoint}/labels"),
            Some(json!({"labels":labels})),
        )?;
        for label in issue["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str())
        {
            if (label.starts_with("ai:model:") || label.starts_with("ai:level:"))
                && !labels.iter().any(|l| l == label)
            {
                self.api.request(
                    host,
                    self.context.generation,
                    "DELETE",
                    &format!("{endpoint}/labels/{}", segment(label)),
                    None,
                )?;
            }
        }
        self.agent_update(
            host,
            record,
            "planned",
            "Plan published; waiting for ai:validated",
            None,
        )
    }

    pub(crate) fn post_agent_comment(
        &mut self,
        host: &mut impl Host,
        endpoint: &str,
        body: &str,
        matches: impl Fn(&str) -> bool,
    ) -> Result<serde_json::Value, String> {
        for page in 1..=100 {
            let comments = self.api.request(
                host,
                self.context.generation,
                "GET",
                &format!("{endpoint}/comments?per_page=100&page={page}"),
                None,
            )?;
            let comments = comments.as_array().ok_or("Invalid comments response")?;
            if let Some(comment) = comments
                .iter()
                .find(|c| c["body"].as_str().is_some_and(&matches))
            {
                return Ok(comment.clone());
            }
            if comments.len() < 100 {
                break;
            }
            if page == 100 {
                return Err("Too many comments to reconcile agent comment".into());
            }
        }
        self.api.request(
            host,
            self.context.generation,
            "POST",
            &format!("{endpoint}/comments"),
            Some(json!({"body":body})),
        )
    }

    fn reconcile_usage_comment<'a>(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
        jobs: impl Iterator<Item = &'a AgentRecord>,
    ) -> Result<(), String> {
        const MARKER: &str = "<!-- focus-agent-token-usage -->";
        let mut totals = focus_addon_sdk::AgentTokenUsage::default();
        let mut partial = false;
        let scope = repo.scope();
        for job in jobs.filter(|job| {
            crate::issue_workflow::target(job).is_some_and(|(repo, issue)| {
                issue == number && repo.scope().eq_ignore_ascii_case(&scope)
            })
        }) {
            partial |= job.usage_attempts.is_empty();
            for attempt in &job.usage_attempts {
                partial |= attempt.is_empty();
                for usage in attempt.values() {
                    let mut add = |total: &mut Option<u64>, count: Option<u64>| {
                        if let Some(count) = count {
                            *total = Some(total.unwrap_or(0).saturating_add(count));
                        } else {
                            partial = true;
                        }
                    };
                    add(&mut totals.input_tokens, usage.input_tokens);
                    add(&mut totals.output_tokens, usage.output_tokens);
                }
            }
        }
        let qualifier = if partial {
            " (partial, some usage is unavailable)"
        } else {
            ""
        };
        let body = format!(
            "{MARKER}\n**Agents token usage{qualifier}**\n\n{}",
            totals.display()
        );
        let endpoint = format!("{}/issues/{number}", repo.endpoint());
        let comment = self.post_agent_comment(host, &endpoint, &body, |existing| {
            existing.lines().next() == Some(MARKER)
        })?;
        if let Some(existing) = comment["body"].as_str()
            && existing != body
        {
            let id = comment["id"].as_u64().ok_or("Missing usage comment ID")?;
            self.api.request(
                host,
                self.context.generation,
                "PATCH",
                &format!("{}/issues/comments/{id}", repo.endpoint()),
                Some(json!({"body":body})),
            )?;
        }
        Ok(())
    }

    pub(crate) fn publish_issue_usage(
        &mut self,
        host: &mut impl Host,
        record: &AgentRecord,
        jobs: &[AgentRecord],
    ) -> Result<(), String> {
        if record.owner != "github" {
            return Ok(());
        }
        let (repo, number) =
            crate::issue_workflow::target(record).ok_or("Missing issue identity")?;
        let jobs = std::iter::once(record).chain(jobs.iter().filter(|job| job.id != record.id));
        self.reconcile_usage_comment(host, &repo, number, jobs)
            .map_err(|error| format!("Could not reconcile issue token usage: {error}"))
    }

    pub(crate) fn ensure_label(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        name: &str,
    ) -> Result<(), String> {
        let label_endpoint = format!("{}/labels/{}", repo.endpoint(), segment(name));
        match self
            .api
            .request(host, self.context.generation, "GET", &label_endpoint, None)
        {
            Ok(_) => (),
            Err(error) if error.contains("404") => {
                if let Err(error) = self.api.request(
                    host,
                    self.context.generation,
                    "POST",
                    &format!("{}/labels", repo.endpoint()),
                    Some(json!({"name":name,"color":"c5def5"})),
                ) {
                    if !error.contains("422")
                        && !(crate::provider() == "gitlab" && error.contains("409"))
                    {
                        return Err(error);
                    }
                    self.api.request(
                        host,
                        self.context.generation,
                        "GET",
                        &label_endpoint,
                        None,
                    )?;
                }
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn repair_details(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        rollup: &serde_json::Value,
    ) -> Result<String, String> {
        let mut details = rollup.to_string();
        let mut runs = std::collections::BTreeSet::new();
        for check in rollup["contexts"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| {
                matches!(
                    c["conclusion"].as_str(),
                    Some(
                        "FAILURE"
                            | "TIMED_OUT"
                            | "CANCELLED"
                            | "ACTION_REQUIRED"
                            | "STARTUP_FAILURE"
                    )
                )
            })
            .take(3)
        {
            if let Some(id) = check["databaseId"].as_u64() {
                let output = self.api.request(
                    host,
                    self.context.generation,
                    "GET",
                    &format!("{}/check-runs/{id}", repo.endpoint()),
                    None,
                )?;
                let annotations = self.api.request(
                    host,
                    self.context.generation,
                    "GET",
                    &format!(
                        "{}/check-runs/{id}/annotations?per_page=100",
                        repo.endpoint()
                    ),
                    None,
                )?;
                details.push_str(
                    &format!(
                        "\nCheck output: {}\nAnnotations: {}",
                        output["output"], annotations
                    )
                    .chars()
                    .take(16000)
                    .collect::<String>(),
                );
            }
            // Retrieve private Actions diagnostics in the credentialed host; workers receive text only.
            let prefix = format!("https://github.com/{}/actions/runs/", repo.slug());
            if let Some(run) = check["detailsUrl"]
                .as_str()
                .and_then(|u| u.strip_prefix(&prefix))
                .and_then(|s| s.split('/').next())
                .and_then(|s| s.parse::<u64>().ok())
                && !self.api.no_gh
                && runs.insert(run)
            {
                let reply = host.service(
                    self.context.generation,
                    Service::Run {
                        program: "gh".into(),
                        args: vec![
                            "run".into(),
                            "view".into(),
                            run.to_string(),
                            "--repo".into(),
                            format!("github.com/{}", repo.slug()),
                            "--log-failed".into(),
                        ],
                        input: None,
                        credential: true,
                    },
                )?;
                if reply.code == "missing_tool" {
                    self.api.no_gh = true;
                } else {
                    details.push_str(&format!(
                        "\nFailed Actions logs (bounded excerpt):\n{}",
                        reply.result()?.chars().take(16000).collect::<String>()
                    ));
                }
            }
        }
        Ok(details)
    }

    /// Returns true only when a repair worker was dispatched.
    pub(crate) fn monitor_agent(
        &mut self,
        host: &mut impl Host,
        record: &AgentRecord,
        allow_repair: bool,
        jobs: &[AgentRecord],
    ) -> Result<bool, String> {
        let repo: Repo = serde_json::from_value(record.request.metadata["repo"].clone())
            .map_err(|e| e.to_string())?;
        let number = record.request.metadata["number"]
            .as_u64()
            .ok_or("Missing issue number")?;
        let issue = self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!("{}/issues/{number}", repo.endpoint()),
            None,
        )?;
        if record.request.metadata["phase"] == "manual"
            && record.request.metadata["repair"] != true
            && !has_label(&issue, "ai:validated")
        {
            return Ok(false);
        }
        let github = crate::provider() == "github";
        let automerge = auto_merge_enabled(&issue);
        let mut fix_tests = github && has_label(&issue, FIX_TESTS_LABEL);
        let pr_number =
            tracked_pr_number(record, &repo).ok_or("Tracked pull request identity is missing")?;
        let pr = &self.pull_by_number(host, &repo, pr_number)?;
        if pr["number"] != pr_number
            || pr["head"]["ref"] != record.request.branch
            || !same_repo_pr(pr, &repo)
            || record.request.metadata["pr_node_id"]
                .as_str()
                .is_some_and(|id| pr["node_id"] != id)
        {
            return Err("Tracked PR identity or head branch changed; worktree retained".into());
        }
        let merged = pr["merged_at"].as_str().is_some() || pr["merged"] == true;
        if !merged
            && !automerge
            && (pr["state"] != "open"
                || issue["state"] != "open"
                || !has_label(&issue, "ai:validated"))
        {
            if record.status == "merging" {
                self.agent_update(
                    host,
                    record,
                    "published",
                    "PR monitoring paused",
                    record.pr_url.clone(),
                )?;
            }
            return Ok(false);
        }
        if !merged {
            if pr["state"] != "open" {
                return Err("Pull request closed without merging; worktree retained".into());
            }
            if issue["state"] != "open" || !has_label(&issue, "ai:validated") {
                return Err("Issue closed or ai:validated label removed; worktree retained".into());
            }
        }
        if !merged && github && automerge && !fix_tests {
            self.add_issue_label(host, &repo, number, FIX_TESTS_LABEL)?;
            fix_tests = true;
        }
        let head = pr["head"]["sha"].as_str().ok_or("Missing PR head")?;
        self.agent_update(
            host,
            record,
            "merging",
            "Checking pull request mergeability",
            record.pr_url.clone(),
        )?;
        let state = if crate::provider() == "gitlab" {
            crate::gitlab::merge_state(pr)
        } else {
            self.api.graphql(host, self.context.generation,
            "query($id:ID!){node(id:$id){... on PullRequest{mergeable mergeStateStatus commits(last:1){nodes{commit{oid statusCheckRollup{state contexts(first:100){nodes{... on CheckRun{databaseId name status conclusion detailsUrl} ... on StatusContext{context state description targetUrl}} pageInfo{hasNextPage}}}}}}}}}", json!({"id":pr["node_id"]}))?
        };
        if !state["node"]["commits"]["nodes"][0]["commit"].is_object() {
            return Err("GitHub did not return PR check state".into());
        }
        if state["node"]["commits"]["nodes"][0]["commit"]["oid"] != head
            || (!merged && state["node"]["mergeable"] == "UNKNOWN")
        {
            self.agent_update(
                host,
                record,
                "published",
                "Waiting for GitHub mergeability",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        let conflict = state["node"]["mergeable"] == "CONFLICTING";
        if !merged && !automerge && !fix_tests && !conflict {
            self.agent_update(
                host,
                record,
                "published",
                "Pull request available for review",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        let rollup = &state["node"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
        if (merged || automerge || fix_tests)
            && rollup["contexts"]["pageInfo"]["hasNextPage"] == true
        {
            return Err(
                "PR has more than 100 check contexts; inspect checks before retrying".into(),
            );
        }
        let pending = matches!(rollup["state"].as_str(), Some("PENDING" | "EXPECTED"));
        let unfinished_context = rollup["contexts"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|check| {
                check["status"]
                    .as_str()
                    .is_some_and(|status| status != "COMPLETED")
                    || matches!(check["state"].as_str(), Some("PENDING" | "EXPECTED"))
            });
        if github && (merged || fix_tests) && (pending || unfinished_context) {
            self.agent_update(
                host,
                record,
                "merging",
                "Waiting for PR checks",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        let mut behind = state["node"]["mergeStateStatus"] == "BEHIND";
        let mut conflict = conflict;
        if !merged && automerge && github && !conflict {
            let base = record.request.metadata["base"]
                .as_str()
                .ok_or("Missing PR base")?;
            if pr["base"]["ref"] != base || pr["draft"] != false {
                return Err("PR base or draft state changed; auto-merge paused".into());
            }
            let url = self.agent_git(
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
            if crate::parse_remote(&record.request.remote, url.trim())
                .is_none_or(|remote| !remote.scope().eq_ignore_ascii_case(&repo.scope()))
            {
                return Err("Agent remote pushes to another repository".into());
            }
            let reply = host.service(
                self.context.generation,
                Service::AgentGit {
                    id: record.id.clone(),
                    operation: GitOperation::PublishLeased {
                        remote: record.request.remote.clone(),
                        branch: record.request.branch.clone(),
                        base: base.into(),
                        expected: head.into(),
                        url: url.trim().into(),
                        before_merge: true,
                    },
                },
            )?;
            if !reply.ok && reply.code == focus_addon_sdk::AGENT_REBASE_CONFLICT {
                conflict = true;
            } else {
                let head = reply.result()?;
                if !head.is_empty() {
                    self.checkpoint(
                        host,
                        record,
                        "merging",
                        "Rebased PR; waiting for checks on the new head",
                        focus_addon_sdk::AgentCheckpoint::LeasedPush { head },
                    )?;
                    return Ok(false);
                }
                behind = false;
            }
        }
        if !github && pending && (merged || (!conflict && !behind)) {
            self.agent_update(
                host,
                record,
                "merging",
                "Waiting for PR checks",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        if merged {
            if matches!(rollup["state"].as_str(), Some("FAILURE" | "ERROR")) {
                return Err("Merged PR has failed checks; worktree retained for inspection".into());
            }
            if record.worktree.exists() {
                self.agent_git(
                    host,
                    record,
                    GitOperation::RemoveWorktree {
                        expected: head.into(),
                    },
                )?;
            }
            self.agent_update(
                host,
                record,
                "merged",
                "Pull request merged; worktree removed",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        let failed = matches!(rollup["state"].as_str(), Some("FAILURE" | "ERROR"));
        let reason = if failed && (fix_tests || (automerge && !conflict)) {
            Some(RepairReason::Checks)
        } else if conflict {
            Some(RepairReason::Conflict)
        } else if automerge && behind {
            Some(RepairReason::Behind)
        } else {
            None
        };
        if let Some(reason) = reason {
            if !allow_repair {
                self.agent_update(
                    host,
                    record,
                    "merging",
                    "Repair waiting for the issue worker",
                    record.pr_url.clone(),
                )?;
                return Ok(false);
            }
            if github
                && reason == RepairReason::Checks
                && pr["base"]["ref"] != record.request.metadata["base"]
            {
                return Err("PR base changed; check repair paused".into());
            }
            let mut request = record.request.clone();
            request.retry = true;
            let details = if reason == RepairReason::Checks || (!github && automerge && failed) {
                if crate::provider() == "gitlab" {
                    crate::gitlab::pipeline_details(
                        host,
                        self.context.generation,
                        &repo.endpoint(),
                        &rollup["gitlab_pipeline"],
                    )?
                } else {
                    self.repair_details(host, &repo, rollup)?
                }
            } else {
                String::new()
            };
            prepare_repair(&mut request, pr, reason, &details)?;
            if github && reason != RepairReason::Conflict {
                let latest_issue = self.api.request(
                    host,
                    self.context.generation,
                    "GET",
                    &format!("{}/issues/{number}", repo.endpoint()),
                    None,
                )?;
                let latest_pr = self.pull_by_number(host, &repo, pr_number)?;
                if !repair_eligible(&latest_issue, &request)
                    || !repair_matches(&latest_pr, &repo, &request)
                {
                    self.agent_update(
                        host,
                        record,
                        "published",
                        "Repair eligibility or PR head changed; rechecking next poll",
                        record.pr_url.clone(),
                    )?;
                    return Ok(false);
                }
            }
            // Release the publication lease before the worker takes ownership.
            self.agent_update(
                host,
                record,
                "published",
                "Starting merge/check repair",
                record.pr_url.clone(),
            )?;
            let job = self.start_issue_job(host, request)?;
            return Ok(matches!(job.status.as_str(), "preparing" | "running"));
        }
        if !automerge {
            self.agent_update(
                host,
                record,
                "published",
                "Pull request available for review",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        if state["node"]["mergeable"] != "MERGEABLE" {
            self.agent_update(
                host,
                record,
                "merging",
                "Waiting for GitHub mergeability",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        // Existing merge support handles GitHub protection rules and merge queues, with a head guard.
        let issue = self.api.request(
            host,
            self.context.generation,
            "GET",
            &format!("{}/issues/{number}", repo.endpoint()),
            None,
        )?;
        if issue["state"] != "open"
            || !has_label(&issue, "ai:validated")
            || !auto_merge_enabled(&issue)
        {
            if github {
                self.agent_update(
                    host,
                    record,
                    "published",
                    "Issue eligibility changed before automatic merge",
                    record.pr_url.clone(),
                )?;
                return Ok(false);
            }
            return Err("Issue eligibility changed before automatic merge".into());
        }
        self.publish_issue_usage(host, record, jobs)?;
        self.request_merge(host, &repo, pr, head)?;
        self.agent_update(
            host,
            record,
            "merging",
            "Auto-merge requested; waiting for GitHub",
            record.pr_url.clone(),
        )?;
        Ok(false)
    }
}
