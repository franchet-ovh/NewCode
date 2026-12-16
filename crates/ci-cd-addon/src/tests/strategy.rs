use super::*;
use serde::de::DeserializeOwned;

pub(super) struct Strategy;

fn invoke(cx: &mut Request, args: &[&str], input: Option<Value>) -> ProviderResult<String> {
    let reply = cx.service(Service::Run {
        program: "fixture".into(),
        args: args.iter().map(|arg| (*arg).into()).collect(),
        input: input.map(|value| value.to_string()),
        credential: true,
    })?;
    if reply.ok {
        return Ok(reply.output);
    }
    let kind = match reply.code.as_str() {
        "missing" => ErrorKind::Missing,
        "conflict" => ErrorKind::Conflict,
        "limited" => ErrorKind::RateLimit { retry_seconds: 120 },
        _ => ErrorKind::Other,
    };
    Err(ProviderError {
        kind,
        message: reply.output,
    })
}

fn decode<T: DeserializeOwned>(text: &str) -> ProviderResult<T> {
    serde_json::from_str(text).map_err(|error| ProviderError::other(format!("{error}: {text}")))
}

fn load<T: DeserializeOwned>(cx: &mut Request, op: &str) -> ProviderResult<T> {
    decode(&invoke(cx, &[op], None)?)
}

fn page<T: DeserializeOwned>(cx: &mut Request, op: &str, limit: usize) -> ProviderResult<Page<T>> {
    Ok(Page::from_count(load(cx, op)?, limit))
}

pub(super) fn fixtures_item(value: Value) -> Item {
    decode(&value.to_string()).unwrap()
}

impl Provider for Strategy {
    fn identity(&self) -> &Identity {
        &Identity {
            id: "fixture",
            name: "Forge",
            remote_name: "Forge",
            review: "pull request",
            review_title: "Pull request",
            reviews_title: "Pull requests",
            queue_method: "fixture.agents",
            queue_changed: "fixture.queue_changed",
            queue_error: "fixture_queue",
        }
    }

    fn capabilities(&self) -> &Capabilities {
        &Capabilities {
            publish_issue_usage: true,
            prepare_draft: true,
            require_same_repository_review: false,
            recheck_before_publication: false,
            rebase_before_merge: true,
            auto_merge_label_alias: Some("ai:auto-merge"),
            check_repair_label: Some("ai:fix_tests"),
        }
    }

    fn connection_label(&self) -> &str {
        "Fixture connection"
    }

    fn parse_remote(&self, remote: &str, url: &str) -> Option<Repo> {
        let (owner, name) = url
            .strip_prefix("https://forge.example/")?
            .strip_suffix(".git")?
            .split_once('/')?;
        Some(Repo {
            owner: owner.into(),
            name: name.into(),
            remote: remote.into(),
            ..repo()
        })
    }

    fn review_number_from_url(&self, repo: &Repo, url: &str) -> Option<u64> {
        url.strip_prefix(&format!("https://forge.example/{}/pull/", repo.slug()))?
            .parse()
            .ok()
    }

    fn queue_request(&self, _: Service) -> Result<QueueRequest, String> {
        unreachable!()
    }
    fn queue_response(&self, _: QueuePage) -> Result<String, String> {
        unreachable!()
    }

    fn repository(&mut self, cx: &mut Request, _: &Repo) -> ProviderResult<Repository> {
        load(cx, "repository")
    }

    fn list(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        listing: Listing,
        _: u32,
    ) -> ProviderResult<Page<Item>> {
        match listing {
            Listing::Updated(ItemKind::Issue) => page(cx, "list_issues", 50),
            Listing::Updated(ItemKind::Review) => page(cx, "list_reviews", 50),
            Listing::Queued(_) => page(cx, "list_queued", QUEUE_PAGE_SIZE),
            Listing::Branch { .. } => page(cx, "list_branch_reviews", 100),
        }
    }

    fn item(&mut self, cx: &mut Request, _: &Repo, kind: ItemKind, _: u64) -> ProviderResult<Item> {
        load(
            cx,
            match kind {
                ItemKind::Issue => "issue",
                ItemKind::Review => "review",
            },
        )
    }

    fn linked_reviews(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
    ) -> ProviderResult<Page<ReviewLink>> {
        page(cx, "linked_reviews", 100)
    }

    fn create_review(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        review: NewReview,
    ) -> ProviderResult<Item> {
        decode(&invoke(
            cx,
            &["create_review"],
            Some(json!({
                "title":review.content.title, "body":review.content.body, "source":review.source, "target":review.target, "draft":review.draft
            })),
        )?)
    }

    fn update_draft(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
        content: ReviewContent,
    ) -> ProviderResult<Item> {
        decode(&invoke(
            cx,
            &["update_draft"],
            Some(json!({"title":content.title,"body":content.body})),
        )?)
    }

    fn mark_ready(&mut self, cx: &mut Request, _: &Item, head: &str) -> ProviderResult<()> {
        invoke(cx, &["mark_ready"], Some(json!(head)))?;
        Ok(())
    }

    fn branch(&mut self, cx: &mut Request, _: &Repo, _: &str) -> ProviderResult<Branch> {
        load(cx, "branch")
    }

    fn create_issue_branch(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: &Item,
        name: &str,
        base: &Branch,
    ) -> ProviderResult<()> {
        invoke(
            cx,
            &["create_issue_branch"],
            Some(json!({"branch":name,"sha":base.sha})),
        )?;
        Ok(())
    }

    fn user(&mut self, cx: &mut Request) -> ProviderResult<Option<u64>> {
        let value: Value = load(cx, "user")?;
        Ok(value["id"].as_u64())
    }

    fn label(&mut self, cx: &mut Request, _: &Repo, label: &str) -> ProviderResult<()> {
        invoke(cx, &["label", label], None)?;
        Ok(())
    }

    fn create_label(&mut self, cx: &mut Request, _: &Repo, label: &str) -> ProviderResult<()> {
        invoke(cx, &["create_label", label], Some(json!({"name":label})))?;
        Ok(())
    }

    fn add_labels(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
        labels: &[&str],
    ) -> ProviderResult<()> {
        invoke(cx, &["add_labels"], Some(json!({"labels":labels})))?;
        Ok(())
    }

    fn remove_label(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
        label: &str,
    ) -> ProviderResult<()> {
        invoke(cx, &["remove_label", label], None)?;
        Ok(())
    }

    fn label_events(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
        _: u32,
    ) -> ProviderResult<Page<LabelEvent>> {
        page(cx, "label_events", 100)
    }

    fn comments(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
        _: u32,
    ) -> ProviderResult<Page<Comment>> {
        page(cx, "comments", 100)
    }

    fn post_comment(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
        body: &str,
    ) -> ProviderResult<Comment> {
        decode(&invoke(cx, &["post_comment"], Some(json!({"body":body})))?)
    }

    fn edit_comment(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: u64,
        comment: u64,
        body: &str,
    ) -> ProviderResult<()> {
        invoke(
            cx,
            &["edit_comment", &comment.to_string()],
            Some(json!({"body":body})),
        )?;
        Ok(())
    }

    fn checks(&mut self, cx: &mut Request, _: &Repo, _: &Item) -> ProviderResult<CheckReport> {
        load(cx, "checks")
    }

    fn failure_details(
        &mut self,
        cx: &mut Request,
        _: &Repo,
        _: &CheckReport,
    ) -> ProviderResult<String> {
        invoke(cx, &["failure_details"], None)
    }

    fn merge(&mut self, cx: &mut Request, _: &Repo, _: &Item, head: &str) -> ProviderResult<()> {
        invoke(cx, &["merge", head], None)?;
        Ok(())
    }
}
