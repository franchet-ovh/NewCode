use super::*;
use focus_addon_sdk::View;
use std::collections::VecDeque;

struct Fake {
    replies: VecDeque<ServiceReply>,
    services: Vec<Service>,
}

impl Fake {
    fn new(replies: impl IntoIterator<Item = ServiceReply>) -> Self {
        Self {
            replies: replies.into_iter().collect(),
            services: Vec::new(),
        }
    }

    fn request(&mut self) -> Request<'_> {
        Request {
            host: self,
            generation: 1,
        }
    }
}

impl Host for Fake {
    fn service(&mut self, generation: u64, service: Service) -> Result<ServiceReply, String> {
        assert_eq!(generation, 1);
        self.services.push(service);
        Ok(self
            .replies
            .pop_front()
            .expect("unexpected provider request"))
    }

    fn publish(&mut self, _: &View) -> Result<(), String> {
        unreachable!()
    }
}

fn reply(value: Value) -> ServiceReply {
    ServiceReply::success(value.to_string())
}

fn repo() -> Repo {
    GitHub::default()
        .parse_remote("origin", "https://github.com/owner/project.git")
        .unwrap()
}

#[test]
fn recognizes_github_remotes_without_confusing_other_hosts() {
    let provider = GitHub::default();
    for url in [
        "git@github.com:owner/project.git",
        "https://github.com/owner/project.git",
        "ssh://git@github.com/owner/project",
    ] {
        assert_eq!(provider.parse_remote("origin", url), Some(repo()));
    }
    assert!(
        provider
            .parse_remote("origin", "https://github.com.example/owner/project.git")
            .is_none()
    );
    assert!(
        provider
            .parse_remote("origin", "https://github.com/owner/project/extra")
            .is_none()
    );
}

#[test]
fn falls_back_to_https_only_when_cli_is_missing() {
    let mut provider = GitHub::default();
    let mut host = Fake::new([
        ServiceReply::error("missing_tool", "missing"),
        reply(json!({"default_branch":"main"})),
    ]);
    assert_eq!(
        provider
            .repository(&mut host.request(), &repo())
            .unwrap()
            .default_branch,
        "main"
    );
    assert!(
        matches!(&host.services[1], Service::Http { url, credential: true, .. }
        if url == "https://api.github.com/repos/owner/project")
    );

    let mut provider = GitHub::default();
    let mut host = Fake::new([ServiceReply::error(
        "command",
        "gh: access denied (HTTP 403)",
    )]);
    assert!(provider.repository(&mut host.request(), &repo()).is_err());
    assert_eq!(host.services.len(), 1);
    assert!(!provider.no_cli);
}

#[test]
fn issue_listing_filters_pull_requests_after_counting_the_page() {
    let mut provider = GitHub::default();
    let mut items = vec![
        json!({"number":1,"labels":[{"name":"bug","color":"ff0000"},{"name":"invalid","color":"#ffffff"}]}),
    ];
    items.extend((2..=50).map(|number| json!({"number":number,"pull_request":{}})));
    let mut host = Fake::new([reply(json!(items))]);
    let page = provider
        .list(
            &mut host.request(),
            &repo(),
            Listing::Updated(ItemKind::Issue),
            3,
        )
        .unwrap();
    assert!(page.more);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].number, Some(1));
    let labels = page.items[0].labels.as_ref().unwrap();
    assert_eq!(labels[0].color, Some([255, 0, 0]));
    assert_eq!(labels[1].color, None);
    assert!(matches!(&host.services[0], Service::Run { args, .. }
        if args[5] == "repos/owner/project/issues?state=open&sort=updated&direction=desc&per_page=50&page=3"));
}

#[test]
fn merge_queue_and_cli_requests_are_guarded_by_the_expected_head() {
    let review = Item {
        number: Some(42),
        id: Some("pr-id".into()),
        ..Item::default()
    };
    let mut host = Fake::new([ServiceReply::success("queued")]);
    GitHub::default()
        .merge(&mut host.request(), &repo(), &review, "sha")
        .unwrap();
    assert!(matches!(&host.services[0], Service::Run { args, .. }
        if args.windows(2).any(|args| args == ["--match-head-commit", "sha"])
            && !args.iter().any(|arg| arg == "--delete-branch")));

    let mut host = Fake::new([
        reply(
            json!({"data":{"node":{"isMergeQueueEnabled":true,"isInMergeQueue":false,"mergeStateStatus":"CLEAN"}}}),
        ),
        reply(json!({"data":{}})),
    ]);
    GitHub { no_cli: true }
        .merge(&mut host.request(), &repo(), &review, "sha")
        .unwrap();
    assert!(
        matches!(&host.services[1], Service::Http { body: Some(body), .. }
        if body["query"].as_str().unwrap().contains("enqueuePullRequest") && body["variables"]["sha"] == "sha")
    );
}

#[test]
fn draft_publication_requires_a_matching_ready_head() {
    let mut host = Fake::new([
        reply(json!({"number":42,"node_id":"pr-id","draft":true,"head":{"sha":"starter"}})),
        reply(json!({"number":42,"node_id":"pr-id","draft":true,"head":{"sha":"verified"}})),
        reply(
            json!({"data":{"markPullRequestReadyForReview":{"pullRequest":{"isDraft":false,"headRefOid":"other"}}}}),
        ),
        reply(
            json!({"data":{"markPullRequestReadyForReview":{"pullRequest":{"isDraft":false,"headRefOid":"verified"}}}}),
        ),
    ]);
    let mut provider = GitHub { no_cli: true };
    let draft = provider
        .create_review(
            &mut host.request(),
            &repo(),
            NewReview {
                content: ReviewContent {
                    title: "Issue",
                    body: "Draft marker",
                },
                source: "issue-42",
                target: "main",
                draft: true,
            },
        )
        .unwrap();
    assert_eq!(draft.source.sha.as_deref(), Some("starter"));
    assert_eq!(draft.draft, Some(true));

    let latest = provider
        .update_draft(
            &mut host.request(),
            &repo(),
            42,
            ReviewContent {
                title: "Fix issue",
                body: "Closes #42",
            },
        )
        .unwrap();
    assert!(
        provider
            .mark_ready(&mut host.request(), &latest, "verified")
            .is_err()
    );
    provider
        .mark_ready(&mut host.request(), &latest, "verified")
        .unwrap();
    assert!(
        matches!(&host.services[0], Service::Http { method, body: Some(body), .. }
        if method == "POST" && body["draft"] == true && body["head"] == "issue-42")
    );
    assert!(
        matches!(&host.services[1], Service::Http { method, url, body: Some(body), .. }
        if method == "PATCH" && url.ends_with("/pulls/42") && body["body"] == "Closes #42")
    );
    assert!(
        matches!(&host.services[3], Service::Http { body: Some(body), .. }
        if body["query"].as_str().unwrap().contains("markPullRequestReadyForReview") && body["variables"]["id"] == "pr-id")
    );
}

#[test]
fn transport_errors_preserve_missing_conflict_and_retry_semantics() {
    let missing =
        response_text(ServiceReply::error("command", "gh: Not Found (HTTP 404)")).unwrap_err();
    assert_eq!(missing.kind, ErrorKind::Missing);
    let conflict =
        response_text(ServiceReply::error("http", "HTTP 422 Unprocessable Entity")).unwrap_err();
    assert_eq!(conflict.kind, ErrorKind::Conflict);
    let limited = response_text(ServiceReply::error(
        "rate_limit",
        "Rate limit reached. Retry after 27 seconds.",
    ))
    .unwrap_err();
    assert_eq!(limited.kind, ErrorKind::RateLimit { retry_seconds: 27 });
}

#[test]
fn private_failure_details_are_fetched_through_credentialed_host_calls() {
    let mut host = Fake::new([
        reply(json!({"output":{"summary":"Test suite failed"}})),
        reply(json!([{"message":"assertion failed"}])),
        ServiceReply::success("error: compiler diagnostic"),
    ]);
    let report = CheckReport {
        head: Some("head-sha".into()),
        mergeability: Mergeability::Mergeable,
        behind: false,
        checks: Checks::Failed,
        incomplete: false,
        summary: String::new(),
        failures: vec![FailedCheck {
            id: Some(99),
            log_id: Some(123),
        }],
    };
    let details = GitHub::default()
        .failure_details(&mut host.request(), &repo(), &report)
        .unwrap();
    assert!(details.contains("Test suite failed"));
    assert!(details.contains("assertion failed"));
    assert!(details.contains("compiler diagnostic"));
    assert!(
        matches!(&host.services[2], Service::Run { args, credential: true, .. }
        if args == &["run", "view", "123", "--repo", "github.com/owner/project", "--log-failed"])
    );
}

#[test]
fn unfinished_contexts_keep_a_failed_rollup_pending() {
    for pending in [json!({"status":"IN_PROGRESS"}), json!({"state":"PENDING"})] {
        let mut host = Fake::new([reply(json!({"data":{"node":{
            "mergeable":"MERGEABLE",
            "commits":{"nodes":[{"commit":{"oid":"head-sha","statusCheckRollup":{
                "state":"FAILURE",
                "contexts":{"nodes":[{"status":"COMPLETED","conclusion":"FAILURE"}, pending]}
            }}}]}
        }}}))]);
        let review = Item {
            id: Some("review".into()),
            ..Item::default()
        };
        let report = GitHub::default()
            .checks(&mut host.request(), &repo(), &review)
            .unwrap();
        assert!(report.checks == Checks::Pending);
    }
}
