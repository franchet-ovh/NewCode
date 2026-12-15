use crate::{
    App, Repo,
    api::{Host, segment},
};
use focus_addon_sdk::{AgentCheckpoint, AgentRecord, AgentRequest, Service};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

pub(crate) const ISSUE_POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
pub(crate) type IssueKey = (String, u64);
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WorkflowLabels {
    running: bool,
    asking: bool,
}
pub(crate) type LabelChecks = BTreeMap<IssueKey, (Repo, WorkflowLabels, Option<Instant>)>;

pub(crate) fn target(record: &AgentRecord) -> Option<(Repo, u64)> {
    if record.owner != crate::provider() {
        return None;
    }
    let repo = serde_json::from_value(record.request.metadata["repo"].clone()).ok()?;
    Some((repo, record.request.metadata["number"].as_u64()?))
}

fn issue_key(repo: &Repo, number: u64) -> IssueKey {
    (repo.scope().to_ascii_lowercase(), number)
}

fn attempt(record: &AgentRecord) -> u64 {
    record.request.metadata["workflow_attempt"]
        .as_u64()
        .unwrap_or(0)
}

fn waiting(record: &AgentRecord) -> bool {
    record
        .result
        .as_ref()
        .is_some_and(|result| result.status == "needs_input")
        && (matches!(record.status.as_str(), "needs_input" | "publishing")
            || (attempt(record) == 0
                && record.status == "blocked"
                && record.message.starts_with("Clarification posted")))
}

pub(crate) fn worker_count(jobs: &[AgentRecord]) -> usize {
    jobs.iter()
        .filter(|job| matches!(job.status.as_str(), "preparing" | "running"))
        .count()
}

impl App {
    pub(crate) fn tracked_jobs(&self, host: &mut impl Host) -> Result<Vec<AgentRecord>, String> {
        serde_json::from_str(
            &host
                .service(self.context.generation, Service::Agents)?
                .result()?,
        )
        .map_err(|error| error.to_string())
    }

    pub(crate) fn start_issue_job(
        &mut self,
        host: &mut impl Host,
        request: AgentRequest,
    ) -> Result<AgentRecord, String> {
        let job: AgentRecord = serde_json::from_str(
            &host
                .service(self.context.generation, Service::StartAgent { request })?
                .result()?,
        )
        .map_err(|error| error.to_string())?;
        if matches!(job.status.as_str(), "preparing" | "running")
            && let Some((repo, number)) = target(&job)
        {
            self.automation_workers += 1;
            // Dispatch already succeeded. Leave the issue dirty so the next tick retries any
            // failed label update and reconciles the job's latest state.
            self.issue_label_checks.insert(
                issue_key(&repo, number),
                (
                    repo.clone(),
                    WorkflowLabels {
                        running: true,
                        asking: false,
                    },
                    None,
                ),
            );
            if let Err(error) = self.add_issue_label(host, &repo, number, "ai:running") {
                eprintln!(
                    "WARN Could not label the running job {}: {error}",
                    job.request.key
                );
            }
        }
        Ok(job)
    }

    pub(crate) fn update_finished_issues(&mut self, jobs: &[AgentRecord]) {
        let finished: BTreeSet<_> = jobs
            .iter()
            .filter_map(|job| {
                let (repo, number) = target(job)?;
                (job.request.metadata["phase"] != "plan"
                    && matches!(job.status.as_str(), "published" | "merging" | "merged"))
                .then(|| issue_key(&repo, number))
            })
            .collect();
        for key in finished.difference(&self.finished_issues) {
            self.issue_label_checks.remove(key);
        }
        self.finished_issues = finished;
    }

    pub(crate) fn issue_finished(&self, repo: &Repo, number: u64) -> bool {
        self.finished_issues.contains(&issue_key(repo, number))
    }

    pub(crate) fn issue_workflow_tick(&mut self, host: &mut impl Host) -> Result<(), String> {
        let mut jobs = self.tracked_jobs(host)?;
        let workers = worker_count(&jobs);
        if workers < self.automation_workers {
            self.automation_checked = None;
        }
        self.automation_workers = workers;
        self.update_finished_issues(&jobs);
        let mut error = None;
        let mut desired: BTreeMap<IssueKey, (Repo, WorkflowLabels)> = BTreeMap::new();
        let mut waiting_attempts = BTreeSet::new();
        for job in &mut jobs {
            let Some((repo, number)) = target(job) else {
                continue;
            };
            if self.issue_finished(&repo, number) {
                desired.insert(issue_key(&repo, number), (repo, WorkflowLabels::default()));
                continue;
            }
            if waiting(job) {
                waiting_attempts.insert((job.id.clone(), attempt(job)));
                if let Err(failure) = self.check_clarification(host, job, &repo, number) {
                    error.get_or_insert(failure);
                }
            }
            let (_, labels) = desired
                .entry(issue_key(&repo, number))
                .or_insert((repo, WorkflowLabels::default()));
            labels.running |= matches!(job.status.as_str(), "preparing" | "running");
            labels.asking |= waiting(job)
                && job.request.metadata["workflow_question_id"].is_u64()
                && job.request.metadata["workflow_reply"].is_null();
        }
        self.reply_checks
            .retain(|key, _| waiting_attempts.contains(key));

        // Explicit deletion can remove the last job for an issue before its next sync.
        for (key, (repo, labels, _)) in &self.issue_label_checks {
            if *labels != WorkflowLabels::default() {
                desired
                    .entry(key.clone())
                    .or_insert_with(|| (repo.clone(), WorkflowLabels::default()));
            }
        }
        let mut synced = BTreeSet::new();
        for (key, (repo, labels)) in desired {
            if let Err(failure) = self.sync_issue_labels(host, &repo, key.1, labels) {
                error.get_or_insert(failure);
            } else {
                synced.insert(key);
            }
        }

        let busy = jobs
            .iter()
            .any(|job| job.status == "completed" || (job.status == "publishing" && !waiting(job)));
        if !busy {
            let mut slots = self.max_parallel_tasks.get().saturating_sub(workers);
            for job in jobs.iter().filter(|job| waiting(job)) {
                if slots == 0 {
                    break;
                }
                let Some(reply_id) = job.request.metadata["workflow_reply"]["id"].as_u64() else {
                    continue;
                };
                let Some((repo, number)) = target(job) else {
                    continue;
                };
                if self.issue_finished(&repo, number) || !synced.contains(&issue_key(&repo, number))
                {
                    continue;
                }
                let mut request = job.request.clone();
                request.retry = true;
                request.metadata["resume_reply_id"] = json!(reply_id);
                match self.start_issue_job(host, request) {
                    Ok(job) if matches!(job.status.as_str(), "preparing" | "running") => {
                        slots -= 1;
                    }
                    Ok(_) => {}
                    Err(failure) => {
                        error.get_or_insert(failure);
                        break;
                    }
                }
            }
        }
        error.map_or(Ok(()), Err)
    }

    fn sync_issue_labels(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
        labels: WorkflowLabels,
    ) -> Result<(), String> {
        let key = issue_key(repo, number);
        if self
            .issue_label_checks
            .get(&key)
            .is_some_and(|(_, previous, checked)| {
                *previous == labels
                    && checked.is_some_and(|checked| {
                        labels == WorkflowLabels::default()
                            || checked.elapsed() < ISSUE_POLL_INTERVAL
                    })
            })
        {
            return Ok(());
        }
        let endpoint = format!("{}/issues/{number}", repo.endpoint());
        let issue = self
            .api
            .request(host, self.context.generation, "GET", &endpoint, None)?;
        let current_labels = issue["labels"]
            .as_array()
            .ok_or("Invalid issue labels response")?;
        for (label, wanted) in [("ai:running", labels.running), ("ai:asking", labels.asking)] {
            let present = current_labels.iter().any(|entry| {
                entry["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(label))
            });
            match (present, wanted) {
                (false, true) => self.add_issue_label(host, repo, number, label)?,
                (true, false) => {
                    let result = self.api.request(
                        host,
                        self.context.generation,
                        "DELETE",
                        &format!("{endpoint}/labels/{}", segment(label)),
                        None,
                    );
                    if let Err(error) = result
                        && !error.contains("404")
                    {
                        return Err(error);
                    }
                }
                _ => {}
            }
        }
        self.issue_label_checks
            .insert(key, (repo.clone(), labels, Some(Instant::now())));
        Ok(())
    }

    pub(crate) fn add_issue_label(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
        label: &str,
    ) -> Result<(), String> {
        self.ensure_label(host, repo, label)?;
        self.api.request(
            host,
            self.context.generation,
            "POST",
            &format!("{}/issues/{number}/labels", repo.endpoint()),
            Some(json!({"labels":[label]})),
        )?;
        Ok(())
    }

    pub(crate) fn issue_launcher(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        number: u64,
        label: Option<&str>,
    ) -> Result<Option<u64>, String> {
        let Some(label) = label else {
            let user = self
                .api
                .request(host, self.context.generation, "GET", "user", None)?;
            return Ok(user["id"].as_u64());
        };
        let mut latest = None;
        for page in 1..=100 {
            let events = self.api.request(
                host,
                self.context.generation,
                "GET",
                &format!(
                    "{}/issues/{number}/events?per_page=100&page={page}",
                    repo.endpoint()
                ),
                None,
            )?;
            let events = events.as_array().ok_or("Invalid issue events response")?;
            for event in events {
                if event["event"] == "labeled"
                    && event["label"]["name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(label))
                    && let Some(id) = event["id"].as_u64()
                    && latest.is_none_or(|(previous, _)| id > previous)
                {
                    let actor = &event["actor"];
                    latest = Some((
                        id,
                        (actor["type"] == "User")
                            .then(|| actor["id"].as_u64())
                            .flatten(),
                    ));
                }
            }
            if events.len() < 100 {
                return Ok(latest.and_then(|(_, actor)| actor));
            }
        }
        Err("Too many issue events to identify who queued this job".into())
    }

    pub(crate) fn checkpoint(
        &self,
        host: &mut impl Host,
        job: &AgentRecord,
        status: &str,
        message: &str,
        checkpoint: AgentCheckpoint,
    ) -> Result<(), String> {
        host.service(
            self.context.generation,
            Service::AgentUpdate {
                id: job.id.clone(),
                status: status.into(),
                message: message.into(),
                pr_url: job.pr_url.clone(),
                checkpoint: Some(checkpoint),
            },
        )?
        .result()
        .map(|_| ())
    }

    fn check_clarification(
        &mut self,
        host: &mut impl Host,
        job: &mut AgentRecord,
        repo: &Repo,
        number: u64,
    ) -> Result<(), String> {
        let attempt = attempt(job);
        let endpoint = format!("{}/issues/{number}", repo.endpoint());
        let Some(question_id) = job.request.metadata["workflow_question_id"].as_u64() else {
            self.checkpoint(
                host,
                job,
                "publishing",
                "Posting clarification to the issue",
                AgentCheckpoint::ClaimQuestion { attempt },
            )?;
            let result = self.post_question(host, job, &endpoint).and_then(|id| {
                let message = if job.request.metadata["workflow_launcher"].is_u64() {
                    "Waiting for a reply on the GitHub issue"
                } else {
                    "Question posted. Use Retry / resume to answer because the launching account is unavailable."
                };
                self.checkpoint(host, job, "needs_input", message, AgentCheckpoint::Question { attempt, id })?;
                Ok(id)
            });
            match result {
                Ok(id) => {
                    job.status = "needs_input".into();
                    job.request.metadata["workflow_question_id"] = json!(id);
                    return Ok(());
                }
                Err(error) => {
                    self.checkpoint(
                        host,
                        job,
                        "needs_input",
                        "Retrying clarification on the GitHub issue",
                        AgentCheckpoint::ReleaseQuestion { attempt },
                    )?;
                    job.status = "needs_input".into();
                    return Err(error);
                }
            }
        };
        let Some(launcher) = job.request.metadata["workflow_launcher"].as_u64() else {
            return Ok(());
        };
        let key = (job.id.clone(), attempt);
        if !job.request.metadata["workflow_reply"].is_null()
            || self
                .reply_checks
                .get(&key)
                .is_some_and(|t| t.elapsed() < ISSUE_POLL_INTERVAL)
        {
            return Ok(());
        }
        if let Some((id, body)) = self.find_reply(host, &endpoint, question_id, launcher)? {
            self.checkpoint(
                host,
                job,
                "needs_input",
                "GitHub reply received; waiting for the issue worker",
                AgentCheckpoint::Reply {
                    attempt,
                    question_id,
                    id,
                    body: body.clone(),
                },
            )?;
            job.request.metadata["workflow_reply"] = json!({"id": id, "body": body});
        }
        self.reply_checks.insert(key, Instant::now());
        Ok(())
    }

    fn post_question(
        &mut self,
        host: &mut impl Host,
        job: &AgentRecord,
        endpoint: &str,
    ) -> Result<u64, String> {
        let issue = self
            .api
            .request(host, self.context.generation, "GET", endpoint, None)?;
        if issue["state"] != "open" {
            return Err("Issue closed before clarification could be posted".into());
        }
        let result = job.result.as_ref().ok_or("Missing clarification result")?;
        let detail = result.body.trim();
        // Codex plan mode can return a structured request for user input.
        let questions = serde_json::from_str::<Vec<serde_json::Value>>(detail)
            .unwrap_or_default()
            .iter()
            .filter_map(|question| question["question"].as_str())
            .map(|question| format!("- {question}"))
            .collect::<Vec<_>>()
            .join("\n");
        let detail = if !questions.is_empty() {
            &questions
        } else if detail.is_empty() {
            result.summary.trim()
        } else {
            detail
        };
        let marker = if attempt(job) == 0 {
            format!("<!-- focus-agent-clarification:{} -->", job.id)
        } else {
            format!(
                "<!-- focus-agent-clarification:{}:{} -->",
                job.id,
                attempt(job)
            )
        };
        let body = format!("{marker}\nThe agent needs more information to continue.\n\n{detail}");
        let comment = self.post_agent_comment(host, endpoint, &body, |existing| {
            if attempt(job) == 0 {
                existing.trim() == body.trim()
            } else {
                existing.lines().next() == Some(marker.as_str())
            }
        })?;
        comment["id"]
            .as_u64()
            .ok_or_else(|| "GitHub did not return the question's comment ID".into())
    }

    fn find_reply(
        &mut self,
        host: &mut impl Host,
        endpoint: &str,
        question_id: u64,
        launcher: u64,
    ) -> Result<Option<(u64, String)>, String> {
        for page in 1..=100 {
            let comments = self.api.request(
                host,
                self.context.generation,
                "GET",
                &format!("{endpoint}/comments?per_page=100&page={page}"),
                None,
            )?;
            let comments = comments.as_array().ok_or("Invalid comments response")?;
            for comment in comments {
                if let (Some(id), Some(body)) = (comment["id"].as_u64(), comment["body"].as_str())
                    && id > question_id
                    && comment["user"]["id"].as_u64() == Some(launcher)
                    && comment["user"]["type"] == "User"
                    && !body.trim().is_empty()
                    && !body.trim_start().starts_with("<!-- focus-agent-")
                {
                    return Ok(Some((id, body.into())));
                }
            }
            if comments.len() < 100 {
                return Ok(None);
            }
        }
        Err("Too many comments to find the agent's reply".into())
    }
}
