use focus_addon_sdk::{AgentFailure, GithubQueuePage, Service, ServiceReply};
use focus_ci_cd_addon::*;
use serde_json::{Value, json};

#[derive(Default)]
pub struct GitHub {
    no_cli: bool,
}

const IDENTITY: Identity = Identity {
    id: "github",
    name: "GitHub",
    remote_name: "GitHub.com",
    review: "pull request",
    review_title: "Pull request",
    reviews_title: "Pull requests",
    queue_method: "github.agents",
    queue_changed: "github.queue_changed",
    queue_error: "github_queue",
};

const CAPABILITIES: Capabilities = Capabilities {
    publish_issue_usage: true,
    prepare_draft: true,
    require_same_repository_review: false,
    recheck_before_publication: false,
    rebase_before_merge: true,
    auto_merge_label_alias: Some(focus_ci_cd_addon::workflow_labels::AUTO_MERGE),
    check_repair_label: Some(focus_ci_cd_addon::workflow_labels::FIX_TESTS),
};

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().into()
}

fn segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn repository_path(repo: &Repo) -> String {
    format!("repos/{}", repo.slug())
}

fn item_path(repo: &Repo, kind: ItemKind) -> String {
    let path = match kind {
        ItemKind::Issue => "issues",
        ItemKind::Review => "pulls",
    };
    format!("{}/{path}", repository_path(repo))
}

fn array(value: &Value) -> ProviderResult<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or("Invalid GitHub list response".into())
}

fn response_text(reply: ServiceReply) -> ProviderResult<String> {
    if reply.ok {
        return Ok(reply.output);
    }
    let status = reply
        .output
        .strip_prefix("HTTP ")
        .or_else(|| reply.output.split_once("(HTTP ").map(|(_, tail)| tail))
        .and_then(|code| code.get(..3))
        .and_then(|code| code.parse::<u16>().ok());
    let rate_limited = reply.code == "rate_limit"
        || status == Some(429)
        || reply.output.to_ascii_lowercase().contains("rate limit");
    let kind = if rate_limited {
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

fn revision(value: &Value) -> Revision {
    Revision {
        branch: value["ref"].as_str().map(str::to_owned),
        sha: value["sha"].as_str().map(str::to_owned),
        repository: value["repo"]["full_name"].as_str().map(str::to_owned),
    }
}

fn item(value: &Value) -> Item {
    Item {
        number: value["number"].as_u64(),
        id: value["node_id"].as_str().map(str::to_owned),
        url: value["html_url"].as_str().map(str::to_owned),
        title: string(&value["title"]),
        body: value["body"].as_str().map(str::to_owned),
        author: string(&value["user"]["login"]),
        state: string(&value["state"]),
        labels: value["labels"].as_array().map(|labels| {
            labels
                .iter()
                .filter_map(|label| {
                    Some(Label::from_hex(
                        label["name"].as_str()?.into(),
                        label["color"].as_str().unwrap_or_default(),
                    ))
                })
                .collect()
        }),
        source: revision(&value["head"]),
        target: revision(&value["base"]),
        draft: value["draft"].as_bool(),
        merged: value["merged"] == true || !value["merged_at"].is_null(),
        cleanup_ready: !value["merged_at"].is_null(),
        conflicts: value["mergeable"] == false,
    }
}

fn human(user: &Value) -> Option<u64> {
    (user["type"] == "User")
        .then(|| user["id"].as_u64())
        .flatten()
}

fn comment(value: &Value) -> Comment {
    Comment {
        id: value["id"].as_u64(),
        body: value["body"].as_str().map(str::to_owned),
        human_author: human(&value["user"]),
    }
}

impl GitHub {
    fn request(
        &mut self,
        cx: &mut Request,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> ProviderResult<Value> {
        let mut reply = None;
        if !self.no_cli {
            let mut args = vec![
                "api".into(),
                "--hostname".into(),
                "github.com".into(),
                "--method".into(),
                method.into(),
                path.into(),
            ];
            if body.is_some() {
                args.extend(["--input".into(), "-".into()]);
            }
            reply = self.cli(cx, args, body.as_ref().map(Value::to_string))?;
        }
        let reply = match reply {
            Some(reply) => reply,
            None => response_text(cx.service(Service::Http {
                method: method.into(),
                url: format!("https://api.github.com/{}", path.trim_start_matches('/')),
                body,
                credential: true,
            })?)?,
        };
        if reply.trim().is_empty() {
            return Ok(Value::Null);
        }
        let value: Value =
            serde_json::from_str(&reply).map_err(|_| "GitHub returned an invalid response")?;
        if let Some(errors) = value.get("errors") {
            let message = format!("GitHub: {errors}");
            if errors
                .as_array()
                .is_some_and(|errors| errors.iter().any(|error| error["type"] == "RATE_LIMITED"))
            {
                return Err(ProviderError {
                    kind: ErrorKind::RateLimit { retry_seconds: 60 },
                    message,
                });
            }
            return Err(ProviderError::other(message));
        }
        Ok(value)
    }

    fn cli(
        &mut self,
        cx: &mut Request,
        args: Vec<String>,
        input: Option<String>,
    ) -> ProviderResult<Option<String>> {
        let reply = cx.service(Service::Run {
            program: "gh".into(),
            args,
            input,
            credential: true,
        })?;
        if reply.code == "missing_tool" {
            self.no_cli = true;
            return Ok(None);
        }
        response_text(reply).map(Some)
    }

    fn graphql(
        &mut self,
        cx: &mut Request,
        query: &str,
        variables: Value,
    ) -> ProviderResult<Value> {
        self.request(
            cx,
            "POST",
            "graphql",
            Some(json!({"query":query,"variables":variables})),
        )
        .map(|value| value["data"].clone())
    }
}

impl Provider for GitHub {
    fn identity(&self) -> &Identity {
        &IDENTITY
    }
    fn capabilities(&self) -> &Capabilities {
        &CAPABILITIES
    }
    fn connection_label(&self) -> &str {
        if self.no_cli {
            "GitHub HTTPS API · OS keyring"
        } else {
            "gh login · OS keyring"
        }
    }
    fn parse_remote(&self, remote: &str, url: &str) -> Option<Repo> {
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

    fn review_number_from_url(&self, repo: &Repo, url: &str) -> Option<u64> {
        let (prefix, number) = url.rsplit_once('/')?;
        prefix
            .eq_ignore_ascii_case(&format!("https://github.com/{}/pull", repo.slug()))
            .then(|| number.parse().ok())
            .flatten()
    }

    fn queue_request(&self, service: Service) -> Result<QueueRequest, String> {
        match service {
            Service::GithubQueue { cursor } => Ok(QueueRequest::List { cursor }),
            Service::PrepareGithubDraft { request, .. } => Ok(QueueRequest::Draft(request)),
            Service::PrepareGithubIssue { request, recovery } => Ok(QueueRequest::Prepare {
                request,
                recovery: recovery.map(|failure| match failure {
                    AgentFailure::GithubMerge => Recovery::Merge,
                    AgentFailure::GithubPublication => Recovery::Publication,
                    AgentFailure::Quota
                    | AgentFailure::HarnessUnavailable
                    | AgentFailure::Communication => Recovery::Worker,
                }),
            }),
            _ => Err("Unsupported GitHub queue request".into()),
        }
    }

    fn queue_response(&self, page: QueuePage) -> Result<String, String> {
        serde_json::to_string(&GithubQueuePage {
            requests: page.requests,
            next: page.next,
        })
        .map_err(|error| error.to_string())
    }

    fn repository(&mut self, cx: &mut Request, repo: &Repo) -> ProviderResult<Repository> {
        let value = self.request(cx, "GET", &repository_path(repo), None)?;
        let default_branch = string(&value["default_branch"]);
        Ok(Repository {
            preferred_base: default_branch.clone(),
            default_branch,
            deletes_merged_branches: value["delete_branch_on_merge"] == true,
        })
    }

    fn preferred_base(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        default_branch: &str,
    ) -> ProviderResult<String> {
        if default_branch != "main" {
            match self.branch(cx, repo, "main") {
                Ok(_) => return Ok("main".into()),
                Err(error) if error.kind == ErrorKind::Missing => (),
                Err(error) => return Err(error),
            }
        }
        Ok(default_branch.into())
    }

    fn list(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        listing: Listing,
        page: u32,
    ) -> ProviderResult<Page<Item>> {
        let (kind, query, limit) = match listing {
            Listing::Updated(kind) => (
                kind,
                format!("state=open&sort=updated&direction=desc&per_page=50&page={page}"),
                50,
            ),
            Listing::Queued(label) => (
                ItemKind::Issue,
                format!(
                    "state=open&labels={}&sort=created&direction=asc&per_page={QUEUE_PAGE_SIZE}&page={page}",
                    segment(label)
                ),
                QUEUE_PAGE_SIZE,
            ),
            Listing::Branch { name, open_only } => {
                let head = segment(&format!("{}:{name}", repo.owner));
                let query = if open_only {
                    format!("state=open&head={head}")
                } else {
                    format!("state=all&per_page=100&head={head}")
                };
                (ItemKind::Review, query, 100)
            }
        };
        let value = self.request(
            cx,
            "GET",
            &format!("{}?{query}", item_path(repo, kind)),
            None,
        )?;
        let values = array(&value)?;
        Ok(Page {
            more: values.len() >= limit,
            items: values
                .iter()
                .filter(|value| {
                    matches!(kind, ItemKind::Review) || value.get("pull_request").is_none()
                })
                .map(item)
                .collect(),
        })
    }

    fn item(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        kind: ItemKind,
        number: u64,
    ) -> ProviderResult<Item> {
        let value = self.request(
            cx,
            "GET",
            &format!("{}/{number}", item_path(repo, kind)),
            None,
        )?;
        if matches!(kind, ItemKind::Issue) && value.get("pull_request").is_some() {
            return Err("The selected item is a pull request".into());
        }
        Ok(item(&value))
    }

    fn linked_reviews(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
    ) -> ProviderResult<Page<ReviewLink>> {
        let data = self.graphql(cx,
            "query($owner:String!,$repo:String!,$number:Int!){repository(owner:$owner,name:$repo){issue(number:$number){closedByPullRequestsReferences(first:100){nodes{id number state repository{nameWithOwner}} pageInfo{hasNextPage}}}}}",
            json!({"owner":repo.owner,"repo":repo.name,"number":issue}))?;
        let links = &data["repository"]["issue"]["closedByPullRequestsReferences"];
        let slug = repo.slug();
        let items = array(&links["nodes"])?
            .iter()
            .filter(|review| review["state"] == "OPEN")
            .map(|review| {
                Ok(ReviewLink {
                    id: review["id"]
                        .as_str()
                        .ok_or("Missing linked pull request identity")?
                        .into(),
                    number: review["number"]
                        .as_u64()
                        .ok_or("Missing linked pull request number")?,
                    same_repository: review["repository"]["nameWithOwner"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(&slug)),
                })
            })
            .collect::<ProviderResult<Vec<_>>>()?;
        Ok(Page {
            items,
            more: links["pageInfo"]["hasNextPage"] != false,
        })
    }

    fn create_review(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: NewReview,
    ) -> ProviderResult<Item> {
        let value = self.request(cx, "POST", &item_path(repo, ItemKind::Review), Some(json!({
            "title":review.content.title, "body":review.content.body, "head":review.source, "base":review.target, "draft":review.draft
        })))?;
        Ok(item(&value))
    }

    fn update_draft(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        number: u64,
        content: ReviewContent,
    ) -> ProviderResult<Item> {
        let value = self.request(
            cx,
            "PATCH",
            &format!("{}/{number}", item_path(repo, ItemKind::Review)),
            Some(json!({"title":content.title,"body":content.body})),
        )?;
        Ok(item(&value))
    }

    fn mark_ready(&mut self, cx: &mut Request, review: &Item, head: &str) -> ProviderResult<()> {
        let data = self.graphql(cx,
            "mutation($id:ID!){markPullRequestReadyForReview(input:{pullRequestId:$id}){pullRequest{isDraft headRefOid}}}",
            json!({"id":review.id.as_deref().ok_or("Missing draft pull request identity")?}))?;
        let ready = &data["markPullRequestReadyForReview"]["pullRequest"];
        if ready["isDraft"] != false || ready["headRefOid"] != head {
            return Err("Could not verify the ready-for-review pull request head".into());
        }
        Ok(())
    }

    fn branch(&mut self, cx: &mut Request, repo: &Repo, name: &str) -> ProviderResult<Branch> {
        let value = self.request(
            cx,
            "GET",
            &format!("{}/branches/{}", repository_path(repo), segment(name)),
            None,
        )?;
        Ok(Branch {
            sha: value["commit"]["sha"].as_str().map(str::to_owned),
            message: value["commit"]["commit"]["message"]
                .as_str()
                .map(str::to_owned),
        })
    }

    fn create_issue_branch(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        issue: &Item,
        name: &str,
        base: &Branch,
    ) -> ProviderResult<()> {
        self.graphql(cx,
            "mutation($issue:ID!,$oid:GitObjectID!,$name:String!){createLinkedBranch(input:{issueId:$issue,oid:$oid,name:$name}){linkedBranch{ref{name}}}}",
            json!({"issue":issue.id.as_deref().ok_or("Missing issue identity")?,"oid":base.sha.as_deref().ok_or("Missing base commit")?,"name":name}))?;
        Ok(())
    }

    fn user(&mut self, cx: &mut Request) -> ProviderResult<Option<u64>> {
        Ok(self.request(cx, "GET", "user", None)?["id"].as_u64())
    }

    fn label(&mut self, cx: &mut Request, repo: &Repo, label: &str) -> ProviderResult<()> {
        self.request(
            cx,
            "GET",
            &format!("{}/labels/{}", repository_path(repo), segment(label)),
            None,
        )?;
        Ok(())
    }

    fn create_label(&mut self, cx: &mut Request, repo: &Repo, label: &str) -> ProviderResult<()> {
        self.request(
            cx,
            "POST",
            &format!("{}/labels", repository_path(repo)),
            Some(json!({"name":label,"color":"c5def5"})),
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
        self.request(
            cx,
            "POST",
            &format!("{}/issues/{issue}/labels", repository_path(repo)),
            Some(json!({"labels":labels})),
        )?;
        Ok(())
    }

    fn remove_label(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        label: &str,
    ) -> ProviderResult<()> {
        self.request(
            cx,
            "DELETE",
            &format!(
                "{}/issues/{issue}/labels/{}",
                repository_path(repo),
                segment(label)
            ),
            None,
        )?;
        Ok(())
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
                "{}/issues/{issue}/events?per_page=100&page={page}",
                repository_path(repo)
            ),
            None,
        )?;
        let values = array(&value)?;
        Ok(Page {
            more: values.len() >= 100,
            items: values
                .iter()
                .filter(|value| value["event"] == "labeled")
                .filter_map(|value| {
                    Some(LabelEvent {
                        id: value["id"].as_u64()?,
                        label: value["label"]["name"].as_str()?.into(),
                        human_actor: human(&value["actor"]),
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
                "{}/issues/{issue}/comments?per_page=100&page={page}",
                repository_path(repo)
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
            &format!("{}/issues/{issue}/comments", repository_path(repo)),
            Some(json!({"body":body})),
        )?;
        Ok(comment(&value))
    }

    fn edit_comment(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        _: u64,
        comment: u64,
        body: &str,
    ) -> ProviderResult<()> {
        self.request(
            cx,
            "PATCH",
            &format!("{}/issues/comments/{comment}", repository_path(repo)),
            Some(json!({"body":body})),
        )?;
        Ok(())
    }

    fn checks(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: &Item,
    ) -> ProviderResult<CheckReport> {
        let data = self.graphql(cx,
            "query($id:ID!){node(id:$id){... on PullRequest{mergeable mergeStateStatus commits(last:1){nodes{commit{oid statusCheckRollup{state contexts(first:100){nodes{... on CheckRun{databaseId name status conclusion detailsUrl} ... on StatusContext{context state description targetUrl}} pageInfo{hasNextPage}}}}}}}}}",
            json!({"id":review.id.as_deref().ok_or("Missing pull request identity")?}))?;
        let node = &data["node"];
        let commit = &node["commits"]["nodes"][0]["commit"];
        if !commit.is_object() {
            return Err("GitHub did not return PR check state".into());
        }
        let rollup = &commit["statusCheckRollup"];
        let prefix = format!("https://github.com/{}/actions/runs/", repo.slug());
        let contexts = rollup["contexts"]["nodes"].as_array();
        let unfinished = contexts.into_iter().flatten().any(|check| {
            check["status"]
                .as_str()
                .is_some_and(|status| status != "COMPLETED")
                || matches!(check["state"].as_str(), Some("PENDING" | "EXPECTED"))
        });
        let failures = contexts
            .into_iter()
            .flatten()
            .filter(|check| {
                matches!(
                    check["conclusion"].as_str(),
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
            .map(|check| FailedCheck {
                id: check["databaseId"].as_u64(),
                log_id: check["detailsUrl"]
                    .as_str()
                    .and_then(|url| url.strip_prefix(&prefix))
                    .and_then(|path| path.split('/').next()?.parse().ok()),
            })
            .collect();
        Ok(CheckReport {
            head: commit["oid"].as_str().map(str::to_owned),
            mergeability: match node["mergeable"].as_str() {
                Some("MERGEABLE") => Mergeability::Mergeable,
                Some("CONFLICTING") => Mergeability::Conflicting,
                _ => Mergeability::Unknown,
            },
            behind: node["mergeStateStatus"] == "BEHIND",
            checks: if unfinished {
                Checks::Pending
            } else {
                match rollup["state"].as_str() {
                    Some("PENDING" | "EXPECTED") => Checks::Pending,
                    Some("FAILURE" | "ERROR") => Checks::Failed,
                    _ => Checks::Passed,
                }
            },
            incomplete: rollup["contexts"]["pageInfo"]["hasNextPage"] == true,
            summary: rollup.to_string(),
            failures,
        })
    }

    fn failure_details(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        report: &CheckReport,
    ) -> ProviderResult<String> {
        let mut details = report.summary.clone();
        let mut runs = std::collections::BTreeSet::new();
        for failure in &report.failures {
            if let Some(id) = failure.id {
                let path = format!("{}/check-runs/{id}", repository_path(repo));
                let output = self.request(cx, "GET", &path, None)?;
                let annotations =
                    self.request(cx, "GET", &format!("{path}/annotations?per_page=100"), None)?;
                details.extend(
                    format!(
                        "\nCheck output: {}\nAnnotations: {annotations}",
                        output["output"]
                    )
                    .chars()
                    .take(16000),
                );
            }
            if let Some(run) = failure.log_id
                && !self.no_cli
                && runs.insert(run)
                && let Some(logs) = self.cli(
                    cx,
                    vec![
                        "run".into(),
                        "view".into(),
                        run.to_string(),
                        "--repo".into(),
                        format!("github.com/{}", repo.slug()),
                        "--log-failed".into(),
                    ],
                    None,
                )?
            {
                details.push_str("\nFailed Actions logs (bounded excerpt):\n");
                details.extend(logs.chars().take(16000));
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
        let number = review.number.ok_or("Invalid pull request number")?;
        if !self.no_cli
            && self
                .cli(
                    cx,
                    vec![
                        "pr".into(),
                        "merge".into(),
                        number.to_string(),
                        "--repo".into(),
                        format!("github.com/{}", repo.slug()),
                        "--auto".into(),
                        "--squash".into(),
                        "--match-head-commit".into(),
                        head.into(),
                    ],
                    None,
                )?
                .is_some()
        {
            return Ok(());
        }
        let id = review
            .id
            .as_deref()
            .ok_or("Missing pull request identity")?;
        let state = self.graphql(cx, "query($id:ID!){node(id:$id){... on PullRequest{isMergeQueueEnabled isInMergeQueue mergeStateStatus}}}", json!({"id":id}))?;
        let node = &state["node"];
        if node["isInMergeQueue"] != true {
            let mutation = match (
                node["isMergeQueueEnabled"] == true,
                node["mergeStateStatus"] == "CLEAN",
            ) {
                (true, true) => {
                    "mutation($id:ID!,$sha:GitObjectID!){enqueuePullRequest(input:{pullRequestId:$id,expectedHeadOid:$sha}){mergeQueueEntry{id}}}"
                }
                (false, true) => {
                    "mutation($id:ID!,$sha:GitObjectID!){mergePullRequest(input:{pullRequestId:$id,expectedHeadOid:$sha,mergeMethod:SQUASH}){pullRequest{merged}}}"
                }
                (_, false) => {
                    "mutation($id:ID!,$sha:GitObjectID!){enablePullRequestAutoMerge(input:{pullRequestId:$id,expectedHeadOid:$sha,mergeMethod:SQUASH}){pullRequest{id}}}"
                }
            };
            self.graphql(cx, mutation, json!({"id":id,"sha":head}))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
