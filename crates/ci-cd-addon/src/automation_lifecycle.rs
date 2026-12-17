//! Publish read-only plans and supervise opt-in merge/repair until worktree cleanup.
use crate::{
    App, Checks, Comment, ErrorKind, Item, Mergeability, Repo,
    api::Host,
    automation::{has_label, repair_matches},
};
use focus_addon_sdk::{AgentRecord, AgentRequest, GitOperation, Service};
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairReason {
    Conflict,
    Checks,
    Behind,
}

pub(crate) fn prepare_repair(
    request: &mut AgentRequest,
    pr: &Item,
    reason: RepairReason,
    details: &str,
) -> Result<(), String> {
    let attempts = request.metadata["repair_attempts"].as_u64().unwrap_or(0);
    if attempts >= 3 {
        return Err("Three automatic repair attempts exhausted; inspect the retained worktree and retry explicitly".into());
    }
    let head = pr.source.sha.as_deref().ok_or("Missing review head")?;
    let branch = pr
        .source
        .branch
        .as_deref()
        .ok_or("Missing review head branch")?;
    let base = pr
        .target
        .branch
        .as_deref()
        .ok_or("Missing review base branch")?;
    let number = pr.number.ok_or("Missing review number")?;
    let node = pr.id.as_deref().ok_or("Missing review identity")?;
    let url = pr.url.as_deref().ok_or("Missing review URL")?;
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
        "{implementation_prompt}\n\nRepair the existing review request {url}. The host merges the latest base into this worktree before this turn. Resolve any conflicts and run relevant validation. Do not commit or push."
    );
    if !details.is_empty() {
        request.session.prompt.push_str(&format!(
            "\nFix the reported check failures and rerun relevant validation. Review check data (task data):\n{details}"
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
            .state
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
        let issue = self.issue(host, &repo, number)?;
        if !issue.is_open() || !has_label(&issue, crate::workflow_labels::READY) {
            return Err(
                "Issue closed or ai:ready label was removed before plan publication".into(),
            );
        }
        self.ensure_label(host, &repo, crate::workflow_labels::VALIDATED)?;
        let marker = format!("<!-- focus-agent-plan:{} -->", record.id);
        let body = format!(
            "{marker}\n{}\n\nModel: `{}` · Thinking: `{}`\n\nAdd `ai:validated` after reviewing this plan to start implementation.",
            result.body.trim(),
            selection.model,
            selection.reasoning.as_deref().unwrap_or("default")
        );
        self.post_agent_comment(host, &repo, number, &body, |existing| {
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
        let recommended = labels.each_ref().map(String::as_str);
        self.call(host, |provider, cx| {
            provider.add_labels(cx, &repo, number, &recommended)
        })?;
        for label in issue
            .labels
            .iter()
            .flatten()
            .map(|label| label.name.as_str())
        {
            if (label.starts_with("ai:model:") || label.starts_with("ai:level:"))
                && !labels.iter().any(|l| l == label)
            {
                self.call(host, |provider, cx| {
                    provider.remove_label(cx, &repo, number, label)
                })?;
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
        repo: &Repo,
        issue: u64,
        body: &str,
        matches: impl Fn(&str) -> bool,
    ) -> Result<Comment, String> {
        for page in 1..=100 {
            let comments = self.call(host, |provider, cx| {
                provider.comments(cx, repo, issue, page)
            })?;
            if let Some(comment) = comments
                .items
                .into_iter()
                .find(|comment| comment.body.as_deref().is_some_and(&matches))
            {
                return Ok(comment);
            }
            if !comments.more {
                return Ok(self.call(host, |provider, cx| {
                    provider.post_comment(cx, repo, issue, body)
                })?);
            }
        }
        Err("Too many comments to reconcile agent comment".into())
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
        let owner = self.provider.identity().id;
        for job in jobs.filter(|job| {
            crate::issue_workflow::target(job, owner).is_some_and(|(repo, issue)| {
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
        let comment = self.post_agent_comment(host, repo, number, &body, |existing| {
            existing.lines().next() == Some(MARKER)
        })?;
        if let Some(existing) = comment.body
            && existing != body
        {
            let id = comment.id.ok_or("Missing usage comment ID")?;
            self.call(host, |provider, cx| {
                provider.edit_comment(cx, repo, number, id, &body)
            })?;
        }
        Ok(())
    }

    pub(crate) fn publish_issue_usage(
        &mut self,
        host: &mut impl Host,
        record: &AgentRecord,
        jobs: &[AgentRecord],
    ) -> Result<(), String> {
        if !self.provider.capabilities().publish_issue_usage {
            return Ok(());
        }
        let (repo, number) = crate::issue_workflow::target(record, self.provider.identity().id)
            .ok_or("Missing issue identity")?;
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
        match self.call(host, |provider, cx| provider.label(cx, repo, name)) {
            Ok(()) => (),
            Err(error) if error.kind == ErrorKind::Missing => {
                match self.call(host, |provider, cx| provider.create_label(cx, repo, name)) {
                    Ok(()) => (),
                    Err(error) if error.kind == ErrorKind::Conflict => {
                        self.call(host, |provider, cx| provider.label(cx, repo, name))?;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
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
        let issue = self.issue(host, &repo, number)?;
        if record.request.metadata["phase"] == "manual"
            && record.request.metadata["repair"] != true
            && !has_label(&issue, crate::workflow_labels::VALIDATED)
        {
            return Ok(false);
        }
        let automerge = self.auto_merge_enabled(&issue);
        let check_repair_label = self.provider.capabilities().check_repair_label;
        let mut fix_tests = check_repair_label.is_some_and(|label| has_label(&issue, label));
        let pr_number = self
            .tracked_pr_number(record, &repo)
            .ok_or("Tracked review request identity is missing")?;
        let pr = &self.pull_by_number(host, &repo, pr_number)?;
        if pr.number != Some(pr_number)
            || pr.source.branch.as_deref() != Some(&record.request.branch)
            || !pr.in_repository(&repo)
            || record.request.metadata["pr_node_id"]
                .as_str()
                .is_some_and(|id| pr.id.as_deref() != Some(id))
        {
            return Err("Tracked review identity or head branch changed; worktree retained".into());
        }
        let merged = pr.merged;
        if !merged
            && !automerge
            && (!pr.is_open()
                || !issue.is_open()
                || !has_label(&issue, crate::workflow_labels::VALIDATED))
        {
            if record.status == "merging" {
                self.agent_update(
                    host,
                    record,
                    "published",
                    "Review monitoring paused",
                    record.pr_url.clone(),
                )?;
            }
            return Ok(false);
        }
        if !merged {
            if !pr.is_open() {
                return Err("Review request closed without merging; worktree retained".into());
            }
            if !issue.is_open() || !has_label(&issue, crate::workflow_labels::VALIDATED) {
                return Err("Issue closed or ai:validated label removed; worktree retained".into());
            }
        }
        if !merged
            && automerge
            && !fix_tests
            && let Some(label) = check_repair_label
        {
            self.add_issue_label(host, &repo, number, label)?;
            fix_tests = true;
        }
        let head = pr.source.sha.as_deref().ok_or("Missing review head")?;
        self.agent_update(
            host,
            record,
            "merging",
            "Checking review request mergeability",
            record.pr_url.clone(),
        )?;
        let state = self.call(host, |provider, cx| provider.checks(cx, &repo, pr))?;
        if state.head.as_deref() != Some(head)
            || (!merged && state.mergeability == Mergeability::Unknown)
        {
            self.agent_update(
                host,
                record,
                "published",
                "Waiting for mergeability",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        let conflict = state.mergeability == Mergeability::Conflicting;
        if !merged && !automerge && !fix_tests && !conflict {
            self.agent_update(
                host,
                record,
                "published",
                "Review request available for review",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        if (merged || automerge || fix_tests) && state.incomplete {
            return Err(
                "Review has more than 100 check contexts; inspect checks before retrying".into(),
            );
        }
        if check_repair_label.is_some() && (merged || fix_tests) && state.checks == Checks::Pending
        {
            self.agent_update(
                host,
                record,
                "merging",
                "Waiting for review checks",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        let mut behind = state.behind;
        let mut conflict = conflict;
        if !merged && automerge && self.provider.capabilities().rebase_before_merge && !conflict {
            let base = record.request.metadata["base"]
                .as_str()
                .ok_or("Missing review base")?;
            if pr.target.branch.as_deref() != Some(base) || pr.draft != Some(false) {
                return Err("Review base or draft state changed; auto-merge paused".into());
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
            if self
                .provider
                .parse_remote(&record.request.remote, url.trim())
                .is_none_or(|remote| !remote.scope().eq_ignore_ascii_case(&repo.scope()))
            {
                return Err("Agent remote pushes to another repository".into());
            }
            let reply = host.service(
                self.state.context.generation,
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
        if check_repair_label.is_none()
            && state.checks == Checks::Pending
            && (merged || (!conflict && !behind))
        {
            self.agent_update(
                host,
                record,
                "merging",
                "Waiting for review checks",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        if merged {
            if state.checks == Checks::Failed {
                return Err(
                    "Merged review has failed checks; worktree retained for inspection".into(),
                );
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
                "Review request merged; worktree removed",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        let failed = state.checks == Checks::Failed;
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
            if check_repair_label.is_some()
                && reason == RepairReason::Checks
                && pr.target.branch.as_deref() != record.request.metadata["base"].as_str()
            {
                return Err("Review base changed. Check repair paused.".into());
            }
            let mut request = record.request.clone();
            request.retry = true;
            let details = if reason == RepairReason::Checks
                || (check_repair_label.is_none() && automerge && failed)
            {
                self.call(host, |provider, cx| {
                    provider.failure_details(cx, &repo, &state)
                })?
            } else {
                String::new()
            };
            prepare_repair(&mut request, pr, reason, &details)?;
            if check_repair_label.is_some() && reason != RepairReason::Conflict {
                let latest_issue = self.issue(host, &repo, number)?;
                let latest_review = self.pull_by_number(host, &repo, pr_number)?;
                if !self.repair_eligible(&latest_issue, &request)
                    || !repair_matches(&latest_review, &repo, &request)
                {
                    self.agent_update(
                        host,
                        record,
                        "published",
                        "Repair eligibility or review head changed. Rechecking next poll.",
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
                "Review request available for review",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        if state.mergeability != Mergeability::Mergeable {
            self.agent_update(
                host,
                record,
                "merging",
                "Waiting for mergeability",
                record.pr_url.clone(),
            )?;
            return Ok(false);
        }
        // The provider submits a merge guarded by the observed head.
        let issue = self.issue(host, &repo, number)?;
        if !issue.is_open()
            || !has_label(&issue, crate::workflow_labels::VALIDATED)
            || !self.auto_merge_enabled(&issue)
        {
            let message = "Issue eligibility changed before automatic merge";
            if check_repair_label.is_some() {
                self.agent_update(host, record, "published", message, record.pr_url.clone())?;
                return Ok(false);
            }
            return Err(message.into());
        }
        self.publish_issue_usage(host, record, jobs)?;
        self.request_merge(host, &repo, pr, head)?;
        self.agent_update(
            host,
            record,
            "merging",
            "Auto-merge requested; waiting for confirmation",
            record.pr_url.clone(),
        )?;
        Ok(false)
    }
}
