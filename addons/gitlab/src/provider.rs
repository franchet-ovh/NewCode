use focus_addon_sdk::{AgentFailure, GithubQueuePage, Service, ServiceReply};
use focus_ci_cd_addon::*;
use serde_json::{Value, json};
use url::Url;

pub struct GitLab {
    origin: String,
}

const IDENTITY: Identity = Identity {
    id: "gitlab",
    name: "GitLab",
    remote_name: "GitLab",
    review: "merge request",
    review_title: "Merge request",
    reviews_title: "Merge requests",
    queue_method: "gitlab.agents",
    queue_changed: "gitlab.queue_changed",
    queue_error: "github_queue",
};

const CAPABILITIES: Capabilities = Capabilities {
    publish_issue_usage: false,
    prepare_draft: false,
    require_same_repository_review: true,
    recheck_before_publication: true,
    rebase_before_merge: false,
    auto_merge_label_alias: None,
    check_repair_label: None,
};

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().into()
}

fn segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn array(value: &Value) -> ProviderResult<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or("Invalid GitLab list response".into())
}

fn response_text(reply: ServiceReply) -> ProviderResult<String> {
    if reply.ok {
        return Ok(reply.output);
    }
    let status = reply
        .output
        .strip_prefix("HTTP ")
        .and_then(|code| code.get(..3))
        .and_then(|code| code.parse::<u16>().ok());
    let kind = if reply.code == "rate_limit" || status == Some(429) {
        let retry_seconds = reply
            .output
            .split_once("Retry after ")
            .and_then(|(_, tail)| tail.split_whitespace().next()?.parse().ok())
            .unwrap_or(60);
        ErrorKind::RateLimit { retry_seconds }
    } else {
        match status {
            Some(404) => ErrorKind::Missing,
            Some(409 | 422) => ErrorKind::Conflict,
            _ => ErrorKind::Other,
        }
    };
    Err(ProviderError {
        kind,
        message: reply.output,
    })
}

fn conflicts(value: &Value) -> bool {
    value["detailed_merge_status"] == "conflict" || value["has_conflicts"] == true
}

fn item(value: &Value, project: Option<(&Repo, u64)>) -> Item {
    let owned = |field: &str| {
        project.and_then(|(repo, id)| (value[field].as_u64() == Some(id)).then(|| repo.slug()))
    };
    let merged = value["state"] == "merged";
    Item {
        number: value["iid"].as_u64(),
        id: value["id"].as_u64().map(|id| id.to_string()),
        url: value["web_url"].as_str().map(str::to_owned),
        title: string(&value["title"]),
        body: value["description"].as_str().map(str::to_owned),
        author: string(&value["author"]["username"]),
        state: if value["state"] == "opened" {
            "open".into()
        } else {
            string(&value["state"])
        },
        labels: value["labels"].as_array().map(|labels| {
            labels
                .iter()
                .filter_map(|label| {
                    let name = label.as_str().or_else(|| label["name"].as_str())?;
                    Some(Label::from_hex(
                        name.into(),
                        label["color"]
                            .as_str()
                            .unwrap_or_default()
                            .trim_start_matches('#'),
                    ))
                })
                .collect()
        }),
        source: Revision {
            branch: value["source_branch"].as_str().map(str::to_owned),
            sha: value["sha"].as_str().map(str::to_owned),
            repository: owned("source_project_id"),
        },
        target: Revision {
            branch: value["target_branch"].as_str().map(str::to_owned),
            sha: None,
            repository: owned("target_project_id"),
        },
        draft: value["draft"].as_bool(),
        merged,
        cleanup_ready: merged
            && !value["merged_at"].is_null()
            && (value["head_pipeline"].is_null()
                || matches!(
                    value["head_pipeline"]["status"].as_str(),
                    Some("success" | "skipped")
                )),
        conflicts: conflicts(value),
    }
}

fn human(user: &Value) -> Option<u64> {
    (user["bot"] != true).then(|| user["id"].as_u64()).flatten()
}

fn comment(value: &Value) -> Comment {
    Comment {
        id: value["id"].as_u64(),
        body: value["body"].as_str().map(str::to_owned),
        human_author: (value["system"] == false)
            .then(|| human(&value["author"]))
            .flatten(),
    }
}

fn verify_iid(value: &Value, number: u64) -> ProviderResult<()> {
    if value["iid"].as_u64() != Some(number) {
        return Err("GitLab returned a different issue or merge request IID".into());
    }
    Ok(())
}

impl GitLab {
    pub fn configured() -> Result<Self, String> {
        let url = Url::parse(&focus_addon_sdk::gitlab_origin_setting())
            .map_err(|_| "Invalid FOCUS_GITLAB_ORIGIN")?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
        {
            return Err("FOCUS_GITLAB_ORIGIN must be an HTTPS origin".into());
        }
        Ok(Self {
            origin: url.origin().ascii_serialization(),
        })
    }

    fn project(&self, repo: &Repo) -> ProviderResult<String> {
        if repo.instance != self.origin {
            return Err("GitLab instance changed".into());
        }
        Ok(format!("projects/{}", segment(&repo.slug())))
    }

    fn text(
        &self,
        cx: &mut Request,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> ProviderResult<String> {
        response_text(cx.service(Service::Http {
            method: method.into(),
            url: format!("{}/api/v4/{path}", self.origin),
            body,
            credential: true,
        })?)
    }

    fn request(
        &self,
        cx: &mut Request,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> ProviderResult<Value> {
        let text = self.text(cx, method, path, body)?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|_| "GitLab returned invalid JSON".into())
    }

    fn project_id(&self, cx: &mut Request, path: &str) -> ProviderResult<u64> {
        self.request(cx, "GET", path, None)?["id"]
            .as_u64()
            .ok_or("Missing GitLab project identity".into())
    }

    fn review(&self, cx: &mut Request, project: &str, number: u64) -> ProviderResult<Value> {
        let value = self.request(
            cx,
            "GET",
            &format!("{project}/merge_requests/{number}"),
            None,
        )?;
        verify_iid(&value, number)?;
        Ok(value)
    }
}

impl Provider for GitLab {
    fn identity(&self) -> &Identity {
        &IDENTITY
    }
    fn capabilities(&self) -> &Capabilities {
        &CAPABILITIES
    }
    fn connection_label(&self) -> &str {
        "GitLab HTTPS API · OS keyring"
    }
    fn parse_remote(&self, remote: &str, url: &str) -> Option<Repo> {
        let origin = Url::parse(&self.origin).ok()?;
        let ssh_prefix = format!("git@{}:", origin.host_str()?);
        let path = if origin.port().is_none() && url.starts_with(&ssh_prefix) {
            url.strip_prefix(&ssh_prefix)?.to_owned()
        } else {
            let url = Url::parse(url).ok()?;
            if url.query().is_some() || url.fragment().is_some() || url.password().is_some() {
                return None;
            }
            match url.scheme() {
                "https" if url.origin() == origin.origin() && url.username().is_empty() => (),
                "ssh"
                    if origin.port().is_none()
                        && url.host_str() == origin.host_str()
                        && url.username() == "git" => {}
                _ => return None,
            }
            url.path().strip_prefix('/')?.to_owned()
        };
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let (namespace, name) = path.rsplit_once('/')?;
        if path.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        }) {
            return None;
        }
        Some(Repo {
            remote: remote.into(),
            instance: self.origin.clone(),
            owner: namespace.into(),
            name: name.into(),
        })
    }

    fn review_number_from_url(&self, repo: &Repo, url: &str) -> Option<u64> {
        let (prefix, number) = url.rsplit_once('/')?;
        (repo.instance == self.origin
            && prefix.eq_ignore_ascii_case(&format!("{}/-/merge_requests", repo.scope())))
        .then(|| number.parse().ok())
        .flatten()
    }

    fn queue_request(&self, service: Service) -> Result<QueueRequest, String> {
        match service {
            Service::GitlabQueue { cursor } => Ok(QueueRequest::List { cursor }),
            Service::PrepareGitlabIssue { request, recovery } => Ok(QueueRequest::Prepare {
                request,
                recovery: recovery.map(|failure| match failure {
                    AgentFailure::GithubMerge => Recovery::Merge,
                    AgentFailure::GithubPublication => Recovery::Publication,
                    AgentFailure::Quota
                    | AgentFailure::HarnessUnavailable
                    | AgentFailure::Communication => Recovery::Worker,
                }),
            }),
            _ => Err("Unsupported GitLab queue request".into()),
        }
    }

    fn queue_response(&self, page: QueuePage) -> Result<String, String> {
        // The editor uses this SDK envelope for both providers.
        serde_json::to_string(&GithubQueuePage {
            requests: page.requests,
            next: page.next,
        })
        .map_err(|error| error.to_string())
    }

    fn repository(&mut self, cx: &mut Request, repo: &Repo) -> ProviderResult<Repository> {
        let value = self.request(cx, "GET", &self.project(repo)?, None)?;
        let default_branch = string(&value["default_branch"]);
        Ok(Repository {
            preferred_base: default_branch.clone(),
            default_branch,
            deletes_merged_branches: value["remove_source_branch_after_merge"] == true,
        })
    }

    fn list(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        listing: Listing,
        page: u32,
    ) -> ProviderResult<Page<Item>> {
        let project = self.project(repo)?;
        let (kind, query, limit) = match listing {
            Listing::Updated(kind) => (
                kind,
                format!("state=opened&order_by=updated_at&sort=desc&per_page=50&page={page}"),
                50,
            ),
            Listing::Queued(label) => (
                ItemKind::Issue,
                format!(
                    "state=opened&labels={}&order_by=created_at&sort=asc&per_page={QUEUE_PAGE_SIZE}&page={page}",
                    segment(label)
                ),
                QUEUE_PAGE_SIZE,
            ),
            Listing::Branch { name, open_only } => {
                let source = segment(name);
                let query = if open_only {
                    format!("state=opened&source_branch={source}")
                } else {
                    format!("per_page=100&source_branch={source}")
                };
                (ItemKind::Review, query, 100)
            }
        };
        let (resource, id) = match kind {
            ItemKind::Issue => ("issues", None),
            ItemKind::Review => ("merge_requests", Some(self.project_id(cx, &project)?)),
        };
        let value = self.request(
            cx,
            "GET",
            &format!("{project}/{resource}?{query}&scope=all"),
            None,
        )?;
        Ok(Page::from_count(
            array(&value)?
                .iter()
                .map(|value| item(value, id.map(|id| (repo, id))))
                .collect(),
            limit,
        ))
    }

    fn item(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        kind: ItemKind,
        number: u64,
    ) -> ProviderResult<Item> {
        let project = self.project(repo)?;
        match kind {
            ItemKind::Issue => {
                let value = self.request(cx, "GET", &format!("{project}/issues/{number}"), None)?;
                verify_iid(&value, number)?;
                Ok(item(&value, None))
            }
            ItemKind::Review => {
                let id = self.project_id(cx, &project)?;
                Ok(item(&self.review(cx, &project, number)?, Some((repo, id))))
            }
        }
    }

    fn linked_reviews(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
    ) -> ProviderResult<Page<ReviewLink>> {
        let project = self.project(repo)?;
        let id = self.project_id(cx, &project)?;
        let value = self.request(
            cx,
            "GET",
            &format!("{project}/issues/{issue}/related_merge_requests?per_page=100"),
            None,
        )?;
        let values = array(&value)?;
        let items = values
            .iter()
            .filter(|review| review["state"] == "opened")
            .map(|review| {
                Ok(ReviewLink {
                    id: review["id"]
                        .as_u64()
                        .ok_or("Missing linked merge request identity")?
                        .to_string(),
                    number: review["iid"]
                        .as_u64()
                        .ok_or("Missing linked merge request IID")?,
                    same_repository: review["source_project_id"].as_u64() == Some(id)
                        && review["target_project_id"].as_u64() == Some(id),
                })
            })
            .collect::<ProviderResult<Vec<_>>>()?;
        Ok(Page {
            items,
            more: values.len() >= 100,
        })
    }

    fn create_review(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: NewReview,
    ) -> ProviderResult<Item> {
        if review.draft {
            return Err("This addon does not prepare draft merge requests".into());
        }
        let project = self.project(repo)?;
        let id = self.project_id(cx, &project)?;
        let value = self.request(cx, "POST", &format!("{project}/merge_requests"), Some(json!({
            "title":review.content.title, "description":review.content.body, "source_branch":review.source, "target_branch":review.target
        })))?;
        Ok(item(&value, Some((repo, id))))
    }

    fn update_draft(
        &mut self,
        _: &mut Request,
        _: &Repo,
        _: u64,
        _: ReviewContent,
    ) -> ProviderResult<Item> {
        Err("This addon does not prepare draft merge requests".into())
    }

    fn mark_ready(&mut self, _: &mut Request, _: &Item, _: &str) -> ProviderResult<()> {
        Err("This addon does not prepare draft merge requests".into())
    }

    fn branch(&mut self, cx: &mut Request, repo: &Repo, name: &str) -> ProviderResult<Branch> {
        let value = self.request(
            cx,
            "GET",
            &format!(
                "{}/repository/branches/{}",
                self.project(repo)?,
                segment(name)
            ),
            None,
        )?;
        Ok(Branch {
            sha: value["commit"]["id"].as_str().map(str::to_owned),
            message: value["commit"]["message"].as_str().map(str::to_owned),
        })
    }

    fn create_issue_branch(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        _: &Item,
        name: &str,
        base: &Branch,
    ) -> ProviderResult<()> {
        let sha = base
            .sha
            .as_deref()
            .filter(|sha| !sha.is_empty())
            .ok_or("Missing base commit")?;
        self.request(
            cx,
            "POST",
            &format!("{}/repository/branches", self.project(repo)?),
            Some(json!({"branch":name,"ref":sha})),
        )?;
        Ok(())
    }

    fn user(&mut self, cx: &mut Request) -> ProviderResult<Option<u64>> {
        Ok(self.request(cx, "GET", "user", None)?["id"].as_u64())
    }

    fn label(&mut self, cx: &mut Request, repo: &Repo, label: &str) -> ProviderResult<()> {
        self.request(
            cx,
            "GET",
            &format!("{}/labels/{}", self.project(repo)?, segment(label)),
            None,
        )?;
        Ok(())
    }

    fn create_label(&mut self, cx: &mut Request, repo: &Repo, label: &str) -> ProviderResult<()> {
        self.request(
            cx,
            "POST",
            &format!("{}/labels", self.project(repo)?),
            Some(json!({"name":label,"color":"#c5def5"})),
        )?;
        Ok(())
    }

    fn add_labels(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        labels: &[&str],
    ) -> ProviderResult<()> {
        let value = self.request(
            cx,
            "PUT",
            &format!("{}/issues/{issue}", self.project(repo)?),
            Some(json!({"add_labels":labels.join(",")})),
        )?;
        verify_iid(&value, issue)
    }

    fn remove_label(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        label: &str,
    ) -> ProviderResult<()> {
        let value = self.request(
            cx,
            "PUT",
            &format!("{}/issues/{issue}", self.project(repo)?),
            Some(json!({"remove_labels":label})),
        )?;
        verify_iid(&value, issue)
    }

    fn label_events(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        page: u32,
    ) -> ProviderResult<Page<LabelEvent>> {
        let value = self.request(
            cx,
            "GET",
            &format!(
                "{}/issues/{issue}/resource_label_events?per_page=100&page={page}",
                self.project(repo)?
            ),
            None,
        )?;
        let values = array(&value)?;
        Ok(Page {
            more: values.len() >= 100,
            items: values
                .iter()
                .filter(|value| value["action"] == "add")
                .filter_map(|value| {
                    Some(LabelEvent {
                        id: value["id"].as_u64()?,
                        label: value["label"]["name"].as_str()?.into(),
                        human_actor: human(&value["user"]),
                    })
                })
                .collect(),
        })
    }

    fn comments(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        page: u32,
    ) -> ProviderResult<Page<Comment>> {
        let value = self.request(
            cx,
            "GET",
            &format!(
                "{}/issues/{issue}/notes?per_page=100&page={page}",
                self.project(repo)?
            ),
            None,
        )?;
        Ok(Page::from_count(
            array(&value)?.iter().map(comment).collect(),
            100,
        ))
    }

    fn post_comment(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        body: &str,
    ) -> ProviderResult<Comment> {
        let value = self.request(
            cx,
            "POST",
            &format!("{}/issues/{issue}/notes", self.project(repo)?),
            Some(json!({"body":body})),
        )?;
        Ok(comment(&value))
    }

    fn checks(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: &Item,
    ) -> ProviderResult<CheckReport> {
        let number = review.number.ok_or("Missing merge request IID")?;
        let value = self.review(cx, &self.project(repo)?, number)?;
        if value["id"].as_u64().map(|id| id.to_string()) != review.id {
            return Err("Merge request identity changed while checking the pipeline".into());
        }
        let status = value["detailed_merge_status"].as_str();
        let pipeline = &value["head_pipeline"];
        let checks = match pipeline["status"].as_str() {
            Some("success" | "skipped") => Checks::Passed,
            Some("failed" | "canceled") if pipeline["sha"] == value["sha"] => Checks::Failed,
            None if pipeline.is_null() && (status == Some("mergeable") || review.merged) => {
                Checks::Passed
            }
            _ => Checks::Pending,
        };
        let mergeability = if conflicts(&value) {
            Mergeability::Conflicting
        } else if matches!(status, Some("mergeable" | "need_rebase")) {
            Mergeability::Mergeable
        } else if checks == Checks::Failed {
            Mergeability::Blocked
        } else {
            Mergeability::Unknown
        };
        Ok(CheckReport {
            head: value["sha"].as_str().map(str::to_owned),
            mergeability,
            behind: status == Some("need_rebase"),
            checks,
            incomplete: false,
            summary: String::new(),
            failures: vec![FailedCheck {
                id: pipeline["id"].as_u64(),
                log_id: None,
            }],
        })
    }

    fn failure_details(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        report: &CheckReport,
    ) -> ProviderResult<String> {
        let project = self.project(repo)?;
        let id = report
            .failures
            .first()
            .and_then(|failure| failure.id)
            .ok_or("Missing failed pipeline identity")?;
        let jobs = self.request(
            cx,
            "GET",
            &format!("{project}/pipelines/{id}/jobs?scope%5B%5D=failed&per_page=100"),
            None,
        )?;
        let mut details = format!("GitLab pipeline {id} failed\n");
        for job in jobs
            .as_array()
            .ok_or("Invalid pipeline jobs")?
            .iter()
            .take(3)
        {
            details.push_str(&format!(
                "- {}: {} ({})\n",
                job["name"], job["failure_reason"], job["web_url"]
            ));
            if let Some(id) = job["id"].as_u64()
                && let Ok(trace) = self.text(cx, "GET", &format!("{project}/jobs/{id}/trace"), None)
            {
                let tail: String = trace
                    .chars()
                    .rev()
                    .take(16000)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                details.push_str(&tail);
                details.push('\n');
            }
        }
        Ok(details)
    }

    fn merge(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: &Item,
        head: &str,
    ) -> ProviderResult<()> {
        if !review.in_repository(repo) || !review.is_open() {
            return Err("Select an open merge request with both branches in this project".into());
        }
        if head.is_empty()
            || review.source.sha.as_deref() != Some(head)
            || review.draft == Some(true)
        {
            return Err("The merge request head is missing, changed, or draft".into());
        }
        let iid = review.number.ok_or("Missing merge request IID")?;
        let project = self.project(repo)?;
        let current = self.review(cx, &project, iid)?;
        if current["sha"] != head
            || current["draft"] == true
            || current["state"] != "opened"
            || current["source_branch"].as_str() != review.source.branch.as_deref()
            || current["target_branch"].as_str() != review.target.branch.as_deref()
        {
            return Err("The merge request changed before merge".into());
        }
        if matches!(
            current["head_pipeline"]["status"].as_str(),
            Some("failed" | "canceled")
        ) {
            return Err("The merge request pipeline failed".into());
        }
        let info = self.request(cx, "GET", &project, None)?;
        let id = info["id"]
            .as_u64()
            .ok_or("Missing GitLab project identity")?;
        if current["id"].as_u64().map(|id| id.to_string()) != review.id
            || current["source_project_id"].as_u64() != Some(id)
            || current["target_project_id"].as_u64() != Some(id)
        {
            return Err("The merge request project or identity changed before merge".into());
        }
        if info["merge_trains_enabled"] == true {
            let path = format!("{project}/merge_trains/merge_requests/{iid}");
            match self.request(cx, "GET", &path, None) {
                Ok(train)
                    if train["merge_request"]["iid"].as_u64() == Some(iid)
                        && matches!(
                            train["status"].as_str(),
                            Some("idle" | "fresh" | "stale" | "merging")
                        ) =>
                {
                    return Ok(());
                }
                Ok(_) => (),
                Err(error) if error.kind == ErrorKind::Missing => (),
                Err(error) => return Err(error),
            }
            self.request(
                cx,
                "POST",
                &path,
                Some(json!({"sha":head,"auto_merge":true,"squash":true})),
            )?;
        } else {
            let value = self.request(cx, "PUT", &format!("{project}/merge_requests/{iid}/merge"), Some(json!({
                "sha":head,"auto_merge":true,"merge_when_pipeline_succeeds":true,"squash":true,"should_remove_source_branch":false
            })))?;
            verify_iid(&value, iid)?;
        }
        Ok(())
    }
}
