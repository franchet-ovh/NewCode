use super::*;
use crate::api::Host;
use focus_addon_sdk::{AgentCheckpoint, GitOperation, Service, ServiceReply, View, Widget};
use std::collections::VecDeque;

#[derive(Default)]
struct Fake {
    replies: VecDeque<ServiceReply>,
    requests: Vec<Service>,
    harness: Option<String>,
}
impl Fake {
    fn from(replies: Vec<ServiceReply>) -> Self {
        Self {
            replies: replies.into(),
            requests: vec![],
            harness: None,
        }
    }
}
impl Host for Fake {
    fn service(&mut self, _: u64, service: Service) -> Result<ServiceReply, String> {
        if matches!(service, Service::AgentHarness) {
            self.requests.push(service);
            return Ok(ServiceReply::success(
                self.harness.as_deref().unwrap_or("codex"),
            ));
        }
        self.requests.push(service);
        Ok(self.replies.pop_front().expect("Unexpected service call"))
    }
    fn publish(&mut self, _: &View) -> Result<(), String> {
        Ok(())
    }
}
fn ok(value: Value) -> ServiceReply {
    ServiceReply::success(value.to_string())
}
fn text(value: &str) -> ServiceReply {
    ServiceReply::success(value)
}
fn repo() -> Repo {
    Repo {
        remote: "origin".into(),
        instance: String::new(),
        owner: "owner".into(),
        name: "project".into(),
    }
}
fn app() -> App {
    let root = std::env::temp_dir().join(format!(
        "focus-github-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    App {
        repos: vec![repo()],
        metadata: json!({"default_branch":"main","_base":"main"}),
        context: Context {
            generation: 1,
            workspace: Some(root.clone()),
            storage: root,
            ..Default::default()
        },
        ..Default::default()
    }
}
fn action(id: &str, values: Value) -> Action {
    Action {
        generation: 1,
        id: id.into(),
        values: serde_json::from_value(values).unwrap(),
    }
}
fn pr(sha: &str, merged: bool) -> Value {
    json!({"number":42,"node_id":"pr-id","state":"open","head":{"sha":sha,"ref":"issue-42","repo":{"full_name":"owner/project"}},"base":{"ref":"main"},"merged_at":if merged {json!("today")} else {Value::Null}})
}
#[test]
fn recognizes_github_remotes_without_confusing_other_hosts() {
    for url in [
        "git@github.com:owner/project.git",
        "https://github.com/owner/project.git",
        "ssh://git@github.com/owner/project",
    ] {
        assert_eq!(parse_remote("origin", url), Some(repo()));
    }
    assert!(parse_remote("origin", "https://github.com.example/owner/project.git").is_none());
    assert!(parse_remote("origin", "https://github.com/owner/project/extra").is_none());
}
#[test]
fn falls_back_only_when_gh_is_missing() {
    let mut api = Api::default();
    let mut host = Fake::from(vec![
        ServiceReply::error("missing_tool", "missing"),
        ok(json!({"id":1})),
    ]);
    assert_eq!(
        api.request(&mut host, 1, "GET", "repos/owner/project", None)
            .unwrap()["id"],
        1
    );
    assert!(
        matches!(&host.requests[1], Service::Http { url, .. } if url == "https://api.github.com/repos/owner/project")
    );
    let mut api = Api::default();
    let mut host = Fake::from(vec![ServiceReply::error("command", "HTTP 403")]);
    assert!(
        api.request(&mut host, 1, "GET", "repos/owner/project", None)
            .is_err()
    );
    assert!(!api.no_gh);
    assert_eq!(host.requests.len(), 1);
}
#[test]
fn issue_list_excludes_pull_requests() {
    let mut app = app();
    let mut host = Fake::from(vec![
        ok(json!([{"number":1,"title":"Issue"},{"number":2,"pull_request":{}}])),
        text("main\n"),
    ]);
    app.refresh(&mut host, false).unwrap();
    assert_eq!(app.items.len(), 1);
    assert_eq!(app.items[0]["number"], 1);
}

#[test]
fn issue_list_displays_ordered_labels_from_the_list_response() {
    let mut app = app();
    let labeled = json!({
        "number": 3,
        "title": "Multiple labels",
        "labels": [
            {"name": "light", "color": "F0f0f0"},
            {"name": "dark", "color": "13203a"},
            {"name": "invalid", "color": "#ffffff"},
            {"name": "missing color"},
            {"name": "signed", "color": "+12345"}
        ]
    });
    let mut host = Fake::from(vec![
        ok(json!([
            {"number": 1, "title": "Missing labels"},
            {"number": 2, "title": "One label", "labels": [{"name": "bug", "color": "ff0000"}]},
            labeled,
            {"number": 4, "title": "Empty labels", "labels": []}
        ])),
        text("main\n"),
        ok(labeled),
        ok(json!([])),
    ]);
    app.refresh(&mut host, false).unwrap();
    assert!(matches!(
        host.requests.as_slice(),
        [Service::Run { args, .. }, Service::Git { .. }] if args[5].contains("/issues?")
    ));

    let view: View =
        serde_json::from_value(serde_json::to_value(app.view(false)).unwrap()).unwrap();
    let badges = |id: &str| {
        view.sidebar
            .iter()
            .find_map(|widget| match widget {
                Widget::Button {
                    id: button, style, ..
                } if button == id => Some(
                    style
                        .badges
                        .iter()
                        .map(|badge| (badge.text.as_str(), badge.color))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .unwrap()
    };
    assert!(badges("item:1").is_empty());
    assert_eq!(badges("item:2"), [("bug", Some([255, 0, 0]))]);
    assert_eq!(
        badges("item:3"),
        [
            ("light", Some([240, 240, 240])),
            ("dark", Some([19, 32, 58])),
            ("invalid", None),
            ("missing color", None),
            ("signed", None),
        ]
    );
    assert!(badges("item:4").is_empty());

    app.perform(&mut host, action("item:3", json!({}))).unwrap();
    let view = app.view(false);
    assert_eq!(view.title, "#3 Multiple labels");
    assert!(view.sidebar.iter().any(|widget| matches!(
        widget,
        Widget::Button { id, style, .. } if id == "item:3" && style.selected
    )));
}
#[test]
fn issue_branch_links_fetches_and_checks_out_without_creating_pr() {
    let mut app = app();
    app.detail = Detail::Item {
        value: json!({"number":42,"node_id":"issue-id"}),
        pull: false,
    };
    let mut host = Fake::from(vec![
        text(""),
        text(""),
        ServiceReply::error("command", "HTTP 404"),
        ok(json!({"commit":{"sha":"base-sha"}})),
        ok(json!({"data":{"createLinkedBranch":{}}})),
        text("fetched"),
        text("switched"),
    ]);
    app.issue_branch(
        &mut host,
        &action(
            "branch",
            json!({"branch":"issue-42","base":"main","reuse":false}),
        ),
    )
    .unwrap();
    assert!(host.requests.iter().any(
        |r| matches!(r, Service::Run{input:Some(body),..} if body.contains("createLinkedBranch"))
    ));
    assert!(
        matches!(host.requests.last().unwrap(), Service::Git {operation: GitOperation::Checkout {branch,..}} if branch == "issue-42")
    );
    assert_eq!(app.branch, "issue-42");
    let _ = fs::remove_dir_all(&app.context.storage);
}
#[test]
fn existing_issue_branch_requires_explicit_reuse() {
    let mut app = app();
    app.detail = Detail::Item {
        value: json!({"number":42,"node_id":"issue-id"}),
        pull: false,
    };
    let mut host = Fake::from(vec![text(""), text(""), ok(json!({"name":"issue-42"}))]);
    assert!(
        app.issue_branch(
            &mut host,
            &action("branch", json!({"branch":"issue-42","base":"main"}))
        )
        .unwrap_err()
        .contains("Reuse")
    );
    assert_eq!(host.requests.len(), 3);
}
#[test]
fn different_push_repository_is_rejected_before_push() {
    let mut app = app();
    app.detail = Detail::CreatePr {
        head: "issue-42".into(),
        title: "Fix".into(),
        body: String::new(),
    };
    let mut host = Fake::from(vec![text("git@github.com:other/project.git")]);
    let error = app
        .create_pr(
            &mut host,
            &action("create_pr", json!({"base":"main","title":"Fix","body":""})),
        )
        .unwrap_err();
    assert!(error.contains("different push repository"));
    assert_eq!(host.requests.len(), 1);
}
#[test]
fn pushes_before_creating_pr_and_links_associated_issue() {
    let mut app = app();
    app.detail = Detail::CreatePr {
        head: "issue-42".into(),
        title: "Fix".into(),
        body: String::new(),
    };
    app.stored
        .associations
        .insert(app.association(&repo(), "issue-42"), 42);
    let mut host = Fake::from(vec![
        text("git@github.com:owner/project.git\n"),
        text("issue-42\n"),
        ok(json!({})),
        text("pushed"),
        ok(json!([])),
        ok(pr("sha", false)),
    ]);
    app.create_pr(
        &mut host,
        &action(
            "create_pr",
            json!({"base":"main","title":"Fix issue","body":"Description"}),
        ),
    )
    .unwrap();
    assert!(matches!(
        &host.requests[3],
        Service::Git {
            operation: GitOperation::Push { .. }
        }
    ));
    assert!(
        matches!(host.requests.last().unwrap(), Service::Run { input:Some(body),..} if body.contains("Closes #42"))
    );
}
#[test]
fn changed_pr_head_blocks_merge_and_cleanup_is_opt_in() {
    let mut app = app();
    app.detail = Detail::Item {
        value: pr("old", false),
        pull: true,
    };
    assert!(
        all_widgets(&app.view(false).detail)
            .into_iter()
            .any(|w| matches!(w, Widget::Checkbox{id,checked:false,..} if id == "delete"))
    );
    let mut host = Fake::from(vec![ok(pr("new", false))]);
    assert!(
        app.merge(&mut host, &action("merge", json!({})))
            .unwrap_err()
            .contains("head changed")
    );
    assert_eq!(host.requests.len(), 1);
    app.detail = Detail::Item {
        value: pr("sha", false),
        pull: true,
    };
    let mut host = Fake::from(vec![
        ok(pr("sha", false)),
        text("scheduled"),
        ok(pr("sha", false)),
    ]);
    app.merge(&mut host, &action("merge", json!({"delete":false})))
        .unwrap();
    assert!(app.stored.cleanup.is_empty());
    assert!(
        matches!(&host.requests[1], Service::Run { args,..} if args.contains(&"--match-head-commit".into()) && !args.contains(&"--delete-branch".into()))
    );
}
#[test]
fn direct_api_respects_merge_queue_and_expected_head() {
    let mut app = app();
    app.api.no_gh = true;
    app.detail = Detail::Item {
        value: pr("sha", false),
        pull: true,
    };
    let mut host = Fake::from(vec![
        ok(pr("sha", false)),
        ok(
            json!({"data":{"node":{"isMergeQueueEnabled":true,"isInMergeQueue":false,"mergeStateStatus":"CLEAN"}}}),
        ),
        ok(json!({"data":{}})),
        ok(pr("sha", false)),
    ]);
    app.merge(&mut host, &action("merge", json!({}))).unwrap();
    assert!(
        matches!(&host.requests[2], Service::Http {body:Some(body),..} if body["query"].as_str().unwrap().contains("enqueuePullRequest") && body["variables"]["sha"] == "sha")
    );
}
#[test]
fn cleanup_waits_for_merge_and_preserves_remote_new_commits() {
    let mut app = app();
    app.stored.cleanup.push(Cleanup {
        repo: repo(),
        workspace: app.context.workspace.clone().unwrap(),
        number: 42,
        branch: "issue-42".into(),
        sha: "sha".into(),
        base: "main".into(),
        local_done: false,
        remote_done: false,
    });
    let mut host = Fake::from(vec![ok(pr("sha", false))]);
    app.check_cleanup(&mut host).unwrap();
    assert_eq!(host.requests.len(), 1);
    assert_eq!(app.stored.cleanup.len(), 1);
    let mut host = Fake::from(vec![
        ok(pr("sha", true)),
        ok(json!({"default_branch":"main"})),
        ok(json!({"commit":{"sha":"new-work"}})),
    ]);
    app.check_cleanup(&mut host).unwrap();
    assert_eq!(app.stored.cleanup.len(), 1);
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Git { .. }))
    );
    let _ = fs::remove_dir_all(&app.context.storage);
}

fn assistant_ready(app: &mut App, id: &str) {
    use focus_addon_sdk::{
        AssistantCapabilities, AssistantChoice, AssistantModel, InstalledAssistant,
    };
    app.update_assistants(vec![InstalledAssistant {
        id: id.into(),
        name: id.into(),
        enabled: true,
        error: None,
        capabilities: Some(AssistantCapabilities {
            ready: true,
            models: vec![AssistantModel {
                id: "model".into(),
                label: "Model".into(),
                reasoning: vec!["low".into(), "high".into()],
                default_reasoning: Some("low".into()),
            }],
            modes: vec![
                AssistantChoice {
                    id: "default".into(),
                    label: "Default".into(),
                },
                AssistantChoice {
                    id: "plan".into(),
                    label: "Plan".into(),
                },
            ],
            default_model: "model".into(),
            ..Default::default()
        }),
    }]);
    app.detail = Detail::Item {
        pull: false,
        value: json!({"number":42,"node_id":"issue-id",
        "title":"Fix startup", "body":"The container fails", "html_url":"https://github.com/owner/project/issues/42"}),
    };
}
fn assistant_action() -> Action {
    action(
        "issue_assistant",
        json!({"branch":"issue-42","base":"main","reuse":true,
        "assistant":"codex","assistant_model":"model","assistant_mode":"plan","assistant_reasoning":"high"}),
    )
}
#[test]
fn issue_session_uses_live_plan_high_choices_after_successful_checkout() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    assert_eq!(app.assistant_selection.mode, "plan");
    assert_eq!(app.assistant_selection.reasoning.as_deref(), Some("high"));
    let mut host = Fake::from(vec![
        text(""),
        text(""),
        ok(json!({"name":"issue-42"})),
        text("fetched"),
        text("switched"),
        text("starting"),
    ]);
    app.issue_assistant(&mut host, &assistant_action()).unwrap();
    assert!(matches!(
        &host.requests[4],
        Service::Git {
            operation: GitOperation::Checkout { .. }
        }
    ));
    let Service::StartAssistant { addon, session } = &host.requests[5] else {
        panic!("No AI handoff")
    };
    assert_eq!(addon, "codex");
    assert_eq!(session.selection.mode, "plan");
    assert_eq!(session.selection.reasoning.as_deref(), Some("high"));
    assert!(session.prompt.contains("owner/project"));
    assert!(session.prompt.contains("Issue #42: Fix startup"));
    assert!(session.prompt.contains("The container fails"));
    assert!(
        session
            .prompt
            .contains("https://github.com/owner/project/issues/42")
    );
    let _ = fs::remove_dir_all(&app.context.storage);
}
#[test]
fn missing_disabled_or_stale_assistant_options_do_not_change_branches() {
    let mut app = app();
    let mut host = Fake::default();
    assert!(app.issue_assistant(&mut host, &assistant_action()).is_err());
    assistant_ready(&mut app, "codex");
    app.assistants[0].enabled = false;
    assert!(
        app.issue_assistant(&mut host, &assistant_action())
            .unwrap_err()
            .contains("Enable")
    );
    app.assistants[0].enabled = true;
    app.assistants[0].capabilities.as_mut().unwrap().models[0].reasoning = vec!["low".into()];
    assert!(
        app.issue_assistant(&mut host, &assistant_action())
            .unwrap_err()
            .contains("reasoning")
    );
    assert!(host.requests.is_empty());
}
#[test]
fn cancelled_checkout_never_starts_an_assistant_session() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut host = Fake::from(vec![
        text(""),
        text(""),
        ok(json!({"name":"issue-42"})),
        text("fetched"),
        ServiceReply::error("cancelled", "Checkout cancelled"),
    ]);
    assert!(
        app.issue_assistant(&mut host, &assistant_action())
            .unwrap_err()
            .contains("cancelled")
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|s| matches!(s, Service::StartAssistant { .. }))
    );
    let _ = fs::remove_dir_all(&app.context.storage);
}
#[test]
fn switching_assistants_exposes_only_their_supported_options() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut other = app.assistants[0].clone();
    other.id = "opencode".into();
    other.name = "OpenCode".into();
    let caps = other.capabilities.as_mut().unwrap();
    caps.models[0].id = "other".into();
    caps.models[0].reasoning.clear();
    caps.models[0].default_reasoning = None;
    caps.modes.retain(|m| m.id == "default");
    app.assistants.push(other);
    app.assistant_options(&action(
        "assistant_options",
        json!({"assistant":"opencode"}),
    ));
    assert_eq!(app.assistant_selection.model, "other");
    assert_eq!(app.assistant_selection.mode, "default");
    assert!(app.assistant_selection.reasoning.is_none());
    assert!(
        app.issue_assistant_widgets()
            .iter()
            .any(|w| matches!(w, Widget::Select{id,value,options,..}
                if id == "assistant_reasoning" && value.is_empty() && options.len() == 1))
    );
}

fn all_widgets(widgets: &[Widget]) -> Vec<&Widget> {
    let mut result = Vec::new();
    for widget in widgets {
        result.push(widget);
        if let Widget::Row { children, .. } = widget {
            result.extend(all_widgets(children));
        }
    }
    result
}

#[test]
fn pr_drafts_survive_navigation_and_do_not_cross_repositories() {
    let mut app = app();
    app.detail = Detail::CreatePr {
        head: "feature".into(),
        title: "Generated".into(),
        body: "Generated body".into(),
    };
    let mut host = Fake::default();
    app.perform(
        &mut host,
        action(
            "filter",
            json!({"title":"My draft", "body":"Unfinished description", "query":""}),
        ),
    )
    .unwrap();
    app.detail = Detail::None;
    app.detail = Detail::CreatePr {
        head: "feature".into(),
        title: "Generated".into(),
        body: "Generated body".into(),
    };
    let view = app.view(false);
    assert!(all_widgets(&view.detail).iter().any(|w| matches!(w, Widget::Input { id, value, .. } if id == "body" && value == "Unfinished description")));
    app.repos[0].name = "other".into();
    let view = app.view(false);
    assert!(all_widgets(&view.detail).iter().any(
        |w| matches!(w, Widget::Input { id, value, .. } if id == "title" && value == "Generated")
    ));
    assert!(
        host.requests.is_empty(),
        "Local filtering must not use GitHub API calls"
    );
}

#[test]
fn github_navigation_and_primary_actions_have_semantic_presentation() {
    let mut app = app();
    app.detail = Detail::Item {
        value: json!({"number":75,"title":"UI upgrade","body":"Details"}),
        pull: false,
    };
    app.items = vec![json!({"number":75,"title":"UI upgrade"})];
    let view = app.view(false);
    assert!(all_widgets(&view.sidebar).iter().any(
        |w| matches!(w, Widget::Button { id, style, .. } if id == "item:75" && style.selected)
    ));
    assert!(all_widgets(&view.detail).iter().any(|w| matches!(w, Widget::Button { id, style, .. } if id == "branch" && style.role == focus_addon_sdk::ButtonRole::Primary)));
}

fn agent_record(status: &str) -> focus_addon_sdk::AgentRecord {
    focus_addon_sdk::AgentRecord {
        id: "job-42".into(),
        owner: "github".into(),
        workspace: "/tmp/source".into(),
        worktree: "/tmp/worktree".into(),
        request: focus_addon_sdk::AgentRequest {
            key: "owner/project#42".into(),
            assistant: "codex".into(),
            remote: "origin".into(),
            branch: "ai/issue-42".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "issue".into(),
            },
            skill: crate::automation::SKILL.into(),
            metadata: json!({"repo":repo(),"number":42,"title":"Fix startup","base":"main","queued":true}),
            retry: false,
        },
        status: status.into(),
        message: "completed".into(),
        session_id: Some("session-42".into()),
        session_history: vec![],
        diagnostic: None,
        failure: None,
        pr_url: None,
        usage_attempts: vec![],
        tree_fingerprint: None,
        result: Some(focus_addon_sdk::AgentResult {
            status: "ready".into(),
            summary: "Fixed".into(),
            tests: vec!["cargo test: passed".into()],
            title: "Fix startup".into(),
            body: "Fixed the issue".into(),
            selection: None,
        }),
    }
}
fn queued_issue() -> Value {
    json!({"number":42,"node_id":"issue-id","title":"Fix startup","body":"The container fails","state":"open","labels":[{"name":"ai:ready"}],"html_url":"https://github.com/owner/project/issues/42"})
}

#[test]
fn github_tick_leaves_discovery_to_agents() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut host = Fake::from(vec![ok(json!([]))]);
    app.automation_tick(&mut host).unwrap();
    assert!(matches!(host.requests.as_slice(), [Service::Agents]));
    assert!(app.view(false).sidebar.iter().any(|widget| matches!(
        widget,
        Widget::Button { id, enabled: true, .. } if id == "automation_sync"
    )));
    assert!(app.view(true).sidebar.iter().any(|widget| matches!(
        widget,
        Widget::Button { id, enabled: false, .. } if id == "automation_sync"
    )));
}

#[test]
fn discovery_and_sync_respect_pause_and_cooldown() {
    let mut app = app();
    let mut host = Fake::default();
    app.stored.automation.insert(repo().slug(), false);
    assert!(app.queue_page(&mut host, 0).unwrap().requests.is_empty());
    assert!(app.queue_page(&mut host, 0).unwrap().next.is_none());
    assert!(app.view(false).sidebar.iter().any(|widget| matches!(
        widget, Widget::Text { text, .. } if text == "Queue paused"
    )));
    app.stored.automation.insert(repo().slug(), true);
    app.cooldown = Some(Instant::now() + Duration::from_secs(120));
    assert!(
        app.queue_page(&mut host, 0)
            .unwrap_err()
            .contains("rate limit")
    );
    assert!(app.view(false).sidebar.iter().any(|widget| matches!(
        widget, Widget::Button { id, enabled: false, .. } if id == "automation_sync"
    )));
    assert!(host.requests.is_empty());
}

#[test]
fn changing_repository_invalidates_the_old_lifecycle_check() {
    let mut app = app();
    app.repos.push(Repo {
        remote: "fork".into(),
        instance: String::new(),
        owner: "contributor".into(),
        ..repo()
    });
    app.automation_checked = Some(Instant::now());
    let mut host = Fake::from(vec![
        ok(json!({"default_branch":"main"})),
        text("main"),
        ok(json!([])),
        text("main"),
    ]);
    app.perform(&mut host, action("repository", json!({"remote":"fork"})))
        .unwrap();
    assert_eq!(app.repo().unwrap().remote, "fork");
    assert!(app.automation_checked.is_none());
    fs::remove_dir_all(&app.context.storage).unwrap();
}

#[test]
fn discovery_returns_all_candidates_even_when_every_slot_is_occupied() {
    for limit in [1, 3, 5] {
        let mut app = app();
        assistant_ready(&mut app, "codex");
        app.max_parallel_tasks = std::num::NonZeroUsize::new(limit).unwrap();
        app.automation_workers = 3;
        let running = agent_record("running");
        let issues: Vec<_> = (43..=45)
            .map(|number| {
                let mut issue = queued_issue();
                issue["number"] = json!(number);
                issue
            })
            .collect();
        let mut host = Fake::from(vec![
            ok(json!([running])),
            ok(json!(issues)),
            ok(json!([])),
            ok(json!([])),
            ok(json!([])),
        ]);
        let page = app.queue_page(&mut host, 50).unwrap();
        let keys: Vec<_> = page
            .requests
            .iter()
            .map(|request| request.key.as_str())
            .collect();
        assert_eq!(
            keys,
            [
                "owner/project#43:plan",
                "owner/project#44:plan",
                "owner/project#45:plan"
            ]
        );
        assert!(page.next.is_none());
        assert!(
            !host
                .requests
                .iter()
                .any(|service| matches!(service, Service::StartAgent { .. }))
        );
        assert!(host.replies.is_empty());
    }
}

#[test]
fn completion_reopens_the_queue_while_another_worker_is_active() {
    let mut app = app();
    app.automation_workers = 2;
    app.automation_checked = Some(Instant::now());
    let mut running = agent_record("running");
    running.owner = "other-source".into();
    let mut host = Fake::from(vec![ok(json!([running]))]);
    app.issue_workflow_tick(&mut host).unwrap();
    assert_eq!(app.automation_workers, 1);
    assert!(app.automation_checked.is_none());
}

#[test]
fn ready_queue_plans_without_creating_a_branch_or_worktree() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    app.branch = "my-work".into();
    let previous = app.form_key();
    let mut host = Fake::from(vec![
        ok(json!([])),
        ok(json!([queued_issue()])),
        ok(json!([])),
        ok(queued_issue()),
        ok(json!([label_event(1, "ai:ready", 71)])),
    ]);
    let request = app
        .queue_page(&mut host, 50)
        .unwrap()
        .requests
        .pop()
        .unwrap();
    let request = app
        .prepare_queued_issue(&mut host, request, None)
        .unwrap()
        .unwrap();
    assert_eq!(app.branch, "my-work");
    assert_eq!(app.form_key(), previous);
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Git { .. } | Service::StartAgent { .. }))
    );
    assert_eq!(request.session.selection.mode, "plan");
    assert!(request.branch.is_empty());
    assert_eq!(request.key, "owner/project#42:plan");
    assert!(request.skill.contains("planning-only"));
    assert!(request.session.prompt.contains("Live harness capabilities"));
    assert_eq!(request.metadata["phase"], "plan");
    assert_eq!(request.metadata["workflow_launcher"], 71);
    assert!(host.replies.is_empty());
}

#[test]
fn completed_agent_pushes_before_creating_a_non_draft_pr() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let record = agent_record("completed");
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(queued_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([])),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("committed"),
        text("pushed"),
        ok(json!({"html_url":"https://github.com/owner/project/pull/43"})),
        text("published"),
    ]);
    app.automation_tick(&mut host).unwrap();
    let push = host
        .requests
        .iter()
        .position(|r| {
            matches!(
                r,
                Service::AgentGit {
                    operation: GitOperation::PublishRebased { remote, branch, base },
                    ..
                } if remote == "origin" && branch == "ai/issue-42" && base == "main"
            )
        })
        .unwrap();
    let create = host
        .requests
        .iter()
        .position(
            |r| matches!(r,Service::Run{input:Some(body),..} if body.contains("\"draft\":false")),
        )
        .unwrap();
    let comment = host
        .requests
        .iter()
        .position(|request| {
            matches!(
                request, Service::Run { input: Some(body), .. }
                if body.contains("focus-agent-token-usage") && body.contains("partial")
            )
        })
        .unwrap();
    assert!(comment < push && push < create);
    assert!(
        matches!(host.requests.last().unwrap(),Service::AgentUpdate{status,pr_url:Some(_),..} if status=="published")
    );
}

#[test]
fn failed_rebased_publication_blocks_without_creating_a_pr() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let mut host = Fake::from(vec![
        ok(json!([agent_record("completed")])),
        text("claimed"),
        ok(queued_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([])),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("committed"),
        ServiceReply::error("git", "Could not rebase onto origin/main"),
        text("blocked"),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(matches!(
        host.requests.as_slice(),
        [.., Service::AgentGit { operation: GitOperation::PublishRebased { .. }, .. },
         Service::AgentUpdate { status, message, .. }]
         if status == "blocked" && message.contains("Could not rebase")
    ));
    assert!(!host.requests.iter().any(
        |r| matches!(r, Service::Run {input:Some(body),..} if body.contains("\"draft\":false"))
    ));
}

#[test]
fn publication_conflict_is_checkpointed_and_queued_until_an_agent_is_available() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let mut record = agent_record("completed");
    let conflict = focus_addon_sdk::AgentRebaseConflict {
        original_head: "1".repeat(40),
        base_commit: "2".repeat(40),
    };
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(queued_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([])),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("committed"),
        ServiceReply::error(
            focus_addon_sdk::AGENT_REBASE_CONFLICT,
            serde_json::to_string(&conflict).unwrap(),
        ),
        text("checkpointed"),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(matches!(
        host.requests.last(),
        Some(Service::AgentUpdate {
            status,
            checkpoint: Some(AgentCheckpoint::RebaseConflict { conflict: saved, .. }),
            ..
        }) if status == "completed" && *saved == conflict
    ));

    record.request.metadata["rebase_repair_pending"] = json!(true);
    record.request.metadata["rebase_conflict"] = json!(conflict);
    let mut busy = Fake::from(vec![
        ok(json!([record])),
        ServiceReply::error(
            "agent",
            "Maximum parallel tasks reached; waiting for a worker slot",
        ),
    ]);
    app.automation_checked = None;
    app.automation_tick(&mut busy).unwrap();
    assert!(matches!(
        busy.requests.as_slice(),
        [Service::Agents, Service::StartAgent { request }] if request.retry
    ));

    let mut running = record.clone();
    running.status = "preparing".into();
    let mut available = Fake::from(vec![
        ok(json!([record])),
        ok(json!(running)),
        ok(json!({})),
        ok(json!([])),
    ]);
    app.automation_checked = None;
    app.automation_tick(&mut available).unwrap();
    assert!(matches!(
        available.requests.get(1),
        Some(Service::StartAgent { request })
            if request.retry && request.metadata["rebase_conflict"] == json!(conflict)
    ));
    assert!(
        !available
            .requests
            .iter()
            .any(|r| matches!(r, Service::AgentGit { .. }))
    );

    record.request.metadata["rebase_repair_pending"] = Value::Null;
    let mut recovered = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(queued_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([])),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("clean"),
        text("pushed"),
        ok(json!({"html_url":"https://github.com/owner/project/pull/43"})),
        text("published"),
    ]);
    app.automation_checked = None;
    app.automation_tick(&mut recovered).unwrap();
    assert!(matches!(
        recovered.requests.as_slice(),
        [.., Service::AgentGit { operation: GitOperation::PublishRebased { .. }, .. },
         Service::Run { input: Some(body), .. }, Service::AgentUpdate { status, pr_url: Some(_), .. }]
            if status == "published" && body.contains("\"draft\":false")
    ));
}

#[test]
fn publication_recovery_finds_existing_pr_without_committing_or_pushing_again() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let record = agent_record("publishing");
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(queued_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([{"html_url":"https://github.com/owner/project/pull/43"}])),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("published"),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(!host.requests.iter().any(|r| matches!(
        r,
        Service::AgentGit {
            operation: GitOperation::Commit { .. }
                | GitOperation::Push { .. }
                | GitOperation::PublishRebased { .. },
            ..
        }
    )));
}

#[test]
fn removing_ready_label_stops_publication_and_blocked_jobs_are_not_restarted() {
    let mut app = app();
    let record = agent_record("completed");
    let mut issue = queued_issue();
    issue["labels"] = json!([]);
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(issue),
        text("blocked"),
        ok(json!([agent_record("blocked")])),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(
        host.requests.iter().any(|r| matches!(r, Service::AgentUpdate{status,message,..} if status=="blocked" && message.contains("label was removed")))
    );
    app.automation_checked = None;
    assistant_ready(&mut app, "codex");
    let mut host = Fake::from(vec![
        ok(json!([agent_record("blocked")])),
        ok(json!([queued_issue()])),
    ]);
    assert!(app.queue_page(&mut host, 50).unwrap().requests.is_empty());
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::StartAgent { .. }))
    );
}

#[test]
fn isolated_plan_mode_is_rejected_before_creating_a_branch() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut host = Fake::default();
    let mut action = assistant_action();
    action.values.insert("isolated".into(), json!(true));
    assert!(
        app.issue_assistant(&mut host, &action)
            .unwrap_err()
            .contains("implementation mode")
    );
    assert!(host.requests.is_empty());
}

fn planned_record(status: &str) -> focus_addon_sdk::AgentRecord {
    let mut record = agent_record(status);
    record.id = "plan-42".into();
    record.request.key.push_str(":plan");
    record.request.branch.clear();
    record.request.session.selection.mode = "plan".into();
    record.request.metadata["phase"] = json!("plan");
    record.result.as_mut().unwrap().selection = Some(focus_addon_sdk::AssistantSelection {
        model: "model".into(),
        mode: "default".into(),
        reasoning: Some("low".into()),
    });
    record
}
fn validated_issue() -> Value {
    let mut issue = queued_issue();
    issue["labels"] =
        json!([{"name":"ai:validated"},{"name":"ai:model:model"},{"name":"ai:level:low"}]);
    issue
}
fn linked_pulls(nodes: Value) -> ServiceReply {
    ok(
        json!({"data":{"repository":{"issue":{"closedByPullRequestsReferences":{
            "nodes":nodes,"pageInfo":{"hasNextPage":false}
        }}}}}),
    )
}

#[test]
fn validated_queue_uses_label_settings_and_the_reviewed_plan() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let previous = app.form_key();
    let mut host = Fake::from(vec![
        ok(json!([planned_record("planned")])),
        ok(json!([validated_issue()])),
        ok(json!([])),
        linked_pulls(json!([])),
        ok(validated_issue()),
        ok(json!([planned_record("planned")])),
        ok(json!([])),
        linked_pulls(json!([])),
        ok(json!([
            label_event(5, "ai:validated", 83),
            label_event(3, "ai:validated", 71)
        ])),
    ]);
    let page = app.queue_page(&mut host, 0).unwrap();
    assert_eq!(page.next, Some(50));
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Git { .. }))
    );
    let request = app
        .prepare_queued_issue(&mut host, page.requests.into_iter().next().unwrap(), None)
        .unwrap()
        .unwrap();
    assert_eq!(request.session.selection.model, "model");
    assert_eq!(request.session.selection.mode, "default");
    assert_eq!(request.session.selection.reasoning.as_deref(), Some("low"));
    assert!(
        request
            .session
            .prompt
            .contains("Validated implementation plan:\nFixed the issue")
    );
    assert_eq!(request.metadata["open_draft"], true);
    assert_eq!(request.metadata["phase"], "implementation");
    assert_eq!(request.metadata["workflow_launcher"], 83);
    assert_eq!(app.form_key(), previous);
    assert!(!host.requests.iter().any(|r| matches!(
        r,
        Service::Git {
            operation: GitOperation::Checkout { .. }
        }
    )));
}

fn linked_pr(number: u64) -> Value {
    json!({"id":format!("pr-{number}"),"number":number,"state":"OPEN",
        "repository":{"nameWithOwner":"owner/project"}})
}

#[test]
fn validated_queue_adopts_one_conflicting_pr_without_a_saved_plan() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut pr = merge_pr(false);
    pr["head"]["ref"] = json!("contributor-fix");
    pr["base"]["ref"] = json!("release");
    pr["mergeable"] = json!(false);
    let mut host = Fake::from(vec![
        ok(json!([])),
        ok(json!([validated_issue()])),
        ok(json!([])),
        linked_pulls(json!([linked_pr(43)])),
        ok(pr.clone()),
        ok(validated_issue()),
        ok(json!([])),
        linked_pulls(json!([linked_pr(43)])),
        ok(pr),
        ok(json!([label_event(5, "ai:validated", 83)])),
    ]);
    let request = app
        .queue_page(&mut host, 0)
        .unwrap()
        .requests
        .pop()
        .unwrap();
    let request = app
        .prepare_queued_issue(&mut host, request, None)
        .unwrap()
        .unwrap();
    assert_eq!(request.key, "owner/project#42");
    assert_eq!(request.branch, "contributor-fix");
    assert_eq!(request.metadata["base"], "release");
    assert_eq!(request.metadata["pr_number"], 43);
    assert_eq!(request.metadata["expected_head"], "head-sha");
    assert_eq!(request.metadata["repair_attempts"], 1);
    assert_eq!(request.session.selection.reasoning.as_deref(), Some("low"));
    assert!(!request.retry);
    assert!(host.replies.is_empty());
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Git { .. }))
    );
}

#[test]
fn existing_prs_prevent_fresh_implementation_when_unsafe_or_unknown() {
    for scenario in ["multiple", "fork", "unknown", "not conflicting"] {
        let mut app = app();
        assistant_ready(&mut app, "codex");
        let mut pr = merge_pr(false);
        let mut replies = vec![
            ok(json!([planned_record("planned")])),
            ok(json!([validated_issue()])),
            ok(json!([pr.clone()])),
        ];
        if scenario == "multiple" {
            replies.push(linked_pulls(json!([linked_pr(44)])));
        } else {
            // The same PR can appear in both lookups.
            replies.push(linked_pulls(json!([linked_pr(43)])));
            if scenario == "fork" {
                pr["head"]["repo"]["full_name"] = json!("fork/project");
                pr["mergeable"] = json!(false);
            } else if scenario == "not conflicting" {
                pr["mergeable"] = json!(true);
            }
            replies.push(ok(pr));
        }
        let mut host = Fake::from(replies);
        assert!(
            app.queue_page(&mut host, 0).unwrap().requests.is_empty(),
            "{scenario}"
        );
        assert!(host.replies.is_empty());
    }
}

#[test]
fn queued_implementation_is_dropped_if_its_saved_plan_was_removed() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut host = Fake::from(vec![
        ok(json!([planned_record("planned")])),
        ok(json!([validated_issue()])),
        ok(json!([])),
        linked_pulls(json!([])),
        ok(validated_issue()),
        ok(json!([])),
    ]);
    let request = app
        .queue_page(&mut host, 0)
        .unwrap()
        .requests
        .pop()
        .unwrap();
    assert!(
        app.prepare_queued_issue(&mut host, request, None)
            .unwrap()
            .is_none()
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|service| matches!(service, Service::Git { .. }))
    );
    assert!(host.replies.is_empty());
}

#[test]
fn completed_worker_publishes_without_scanning_for_more_work() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut finished = agent_record("running");
    finished.request.metadata["phase"] = json!("implementation");
    let mut host = Fake::from(vec![
        ok(json!([finished])),
        ok(issue_with_labels(&["ai:running"])),
        ok(json!([finished])),
    ]);
    app.issue_workflow_tick(&mut host).unwrap();
    app.automation_tick(&mut host).unwrap();

    finished.status = "completed".into();
    let mut published = finished.clone();
    published.status = "published".into();
    let mut host = Fake::from(vec![
        ok(json!([finished])),
        ok(validated_issue()),
        ok(json!([finished])),
        text("claimed"),
        ok(validated_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([{"html_url":"https://github.com/owner/project/pull/44"}])),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("published"),
        ok(json!([published])),
    ]);
    app.issue_workflow_tick(&mut host).unwrap();
    app.automation_tick(&mut host).unwrap();
    assert!(host.requests.iter().any(|service| matches!(service,
        Service::AgentUpdate { status, .. } if status == "published")));
    assert!(!host.requests.iter().any(|service| matches!(service,
        Service::Run { args, .. } if args.iter().any(|arg| arg.contains("&labels=")))));
    assert!(host.replies.is_empty());
}

#[test]
fn validation_requires_a_published_plan_and_supported_unambiguous_labels() {
    for plan in [false, true] {
        let mut app = app();
        assistant_ready(&mut app, "codex");
        let mut issue = validated_issue();
        issue["labels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"ai:model:unknown"}));
        let mut host = Fake::from(vec![
            ok(if plan {
                json!([planned_record("planned")])
            } else {
                json!([])
            }),
            ok(json!([issue])),
        ]);
        if plan {
            host.replies.push_back(ok(json!([])));
        }
        assert!(app.queue_page(&mut host, 0).unwrap().requests.is_empty());
        assert!(
            !host
                .requests
                .iter()
                .any(|r| matches!(r, Service::StartAgent { .. } | Service::Git { .. }))
        );
    }
}
fn start_request(host: &Fake) -> &Service {
    host.requests
        .iter()
        .find(|r| matches!(r, Service::StartAgent { .. }))
        .unwrap()
}

fn label_event(id: u64, label: &str, user: u64) -> Value {
    json!({"id": id, "event": "labeled", "label": {"name": label}, "actor": {"id": user, "type":"User"}})
}

fn issue_with_labels(labels: &[&str]) -> Value {
    let mut issue = queued_issue();
    issue["labels"] = json!(
        labels
            .iter()
            .map(|name| json!({"name": name}))
            .collect::<Vec<_>>()
    );
    issue
}

#[test]
fn clarification_is_persisted_before_asking_and_reconciled_after_restart() {
    for planning in [true, false] {
        let mut app = app();
        let mut job = if planning {
            planned_record("needs_input")
        } else {
            agent_record("needs_input")
        };
        let result = job.result.as_mut().unwrap();
        result.status = "needs_input".into();
        result.summary = "Which platform should we support?".into();
        result.body = if planning {
            json!([{"question": result.summary}]).to_string()
        } else {
            String::new()
        };

        let mut host = Fake::from(vec![
            ok(json!([job])),
            text("claimed"),
            ok(queued_issue()),
            ok(json!([])),
            ok(json!({"id":20})),
            text("saved"),
            ok(issue_with_labels(&["ai:running", "bug"])),
            text(""),
            ok(json!({})),
            ok(json!({})),
        ]);
        app.issue_workflow_tick(&mut host).unwrap();
        let comment = host
            .requests
            .iter()
            .find_map(|request| match request {
                Service::Run {
                    args,
                    input: Some(input),
                    ..
                } if args.iter().any(|arg| arg.ends_with("/comments")) => {
                    Some(serde_json::from_str::<Value>(input).unwrap())
                }
                _ => None,
            })
            .unwrap();
        let body = comment["body"].as_str().unwrap();
        assert!(body.contains("Which platform should we support?"));
        assert!(!body.contains("\"question\""));
        assert!(matches!(&host.requests[5], Service::AgentUpdate {
            checkpoint: Some(AgentCheckpoint::Question { id: 20, .. }), status, ..
        } if status == "needs_input"));
        assert!(matches!(&host.requests[7], Service::Run { args, .. }
            if args[4] == "DELETE" && args[5].ends_with("/labels/ai%3Arunning")));
        assert!(
            matches!(host.requests.last().unwrap(), Service::Run { input: Some(input), .. }
            if input == r#"{"labels":["ai:asking"]}"#)
        );

        job.status = "publishing".into();
        let mut restarted = App::default();
        let mut host = Fake::from(vec![
            ok(json!([job])),
            text("claimed"),
            ok(queued_issue()),
            ok(json!([{"id":20,"body":body}])),
            text("saved"),
            ok(issue_with_labels(&["ai:asking"])),
        ]);
        restarted.issue_workflow_tick(&mut host).unwrap();
        assert!(
            !host
                .requests
                .iter()
                .any(|r| matches!(r, Service::Run { input: Some(_), .. }))
        );
    }
}

#[test]
fn first_launcher_reply_is_saved_and_label_failure_defers_resume() {
    let mut app = app();
    let mut job = agent_record("needs_input");
    job.result.as_mut().unwrap().status = "needs_input".into();
    job.request.metadata["workflow_attempt"] = json!(1);
    job.request.metadata["workflow_launcher"] = json!(71);
    job.request.metadata["workflow_question_id"] = json!(20);
    let launcher = json!({"id":71, "type":"User"});
    let comments = json!([
        {"id":19,"user":launcher,"body":"An older comment"},
        {"id":21,"user":{"id":90,"type":"User"},"body":"Another user's comment"},
        {"id":22,"user":launcher,"body":"<!-- focus-agent-plan:plan-42 -->\nAddon's comment"},
        {"id":23,"user":launcher,"body":"Support Linux"},
        {"id":24,"user":launcher,"body":"Also support Windows"}
    ]);
    let mut host = Fake::from(vec![
        ok(json!([job])),
        ok(comments),
        text("saved"),
        ok(issue_with_labels(&["ai:asking", "bug"])),
        ServiceReply::error("command", "HTTP 503"),
    ]);
    assert!(
        app.issue_workflow_tick(&mut host)
            .unwrap_err()
            .contains("503")
    );
    assert!(matches!(&host.requests[2], Service::AgentUpdate {
        checkpoint: Some(AgentCheckpoint::Reply { question_id: 20, id: 23, body, .. }), ..
    } if body == "Support Linux"));
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::StartAgent { .. }))
    );

    job.request.metadata["workflow_reply"] = json!({"id":23,"body":"Support Linux"});
    let mut restarted = App::default();
    let mut host = Fake::from(vec![
        ok(json!([job])),
        ok(issue_with_labels(&["ai:asking", "bug"])),
        text(""),
        ok(json!(agent_record("preparing"))),
        ok(json!({})),
        ok(json!({})),
    ]);
    restarted.issue_workflow_tick(&mut host).unwrap();
    assert!(matches!(&host.requests[2], Service::Run { args, .. }
        if args[4] == "DELETE" && args[5].ends_with("/labels/ai%3Aasking")));
    assert!(matches!(&host.requests[3], Service::StartAgent { request }
        if request.retry && request.metadata["resume_reply_id"] == 23));
}

#[test]
fn waiting_issues_poll_for_replies_every_five_minutes() {
    let mut app = app();
    let mut job = agent_record("needs_input");
    job.result.as_mut().unwrap().status = "needs_input".into();
    job.request.metadata["workflow_attempt"] = json!(1);
    job.request.metadata["workflow_launcher"] = json!(71);
    job.request.metadata["workflow_question_id"] = json!(20);
    let jobs = json!([job]);
    let mut host = Fake::from(vec![
        ok(jobs.clone()),
        ok(json!([])),
        ok(issue_with_labels(&["ai:asking"])),
        ok(jobs.clone()),
        ok(jobs),
        ok(json!([])),
    ]);
    app.issue_workflow_tick(&mut host).unwrap();
    app.issue_workflow_tick(&mut host).unwrap();
    assert_eq!(host.requests.len(), 4);
    *app.reply_checks.values_mut().next().unwrap() =
        Instant::now() - issue_workflow::ISSUE_POLL_INTERVAL;
    app.issue_workflow_tick(&mut host).unwrap();
    assert_eq!(host.requests.len(), 6);
}

#[test]
fn finished_issues_are_hidden_from_the_issue_list_after_restart() {
    let mut app = app();
    let finished = agent_record("published");
    let mut failed = agent_record("blocked");
    failed.request.metadata["number"] = json!(43);
    app.items = vec![queued_issue(), json!({"number":43,"title":"Failed"})];
    let mut host = Fake::from(vec![
        ok(json!([finished, failed])),
        ok(issue_with_labels(&["ai:asking", "ai:running", "bug"])),
        text(""),
        text(""),
        ok(issue_with_labels(&["bug"])),
    ]);
    app.issue_workflow_tick(&mut host).unwrap();
    let view = app.view(false);
    let widgets = all_widgets(&view.sidebar);
    assert!(
        !widgets
            .iter()
            .any(|w| matches!(w, Widget::Button { id, .. } if id == "item:42"))
    );
    assert!(
        widgets
            .iter()
            .any(|w| matches!(w, Widget::Button { id, .. } if id == "item:43"))
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Run { input: Some(_), .. }))
    );
}

#[test]
fn plan_publication_is_reconciled_and_preserves_unrelated_labels() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let record = planned_record("publishing");
    let mut issue = queued_issue();
    issue["labels"]
        .as_array_mut()
        .unwrap()
        .extend([json!({"name":"bug"}), json!({"name":"ai:model:old"})]);
    let mut host = Fake::from(vec![
        text("claimed"),
        ok(issue),
        ok(json!({})),
        ok(json!([{"body":"<!-- focus-agent-plan:plan-42 -->\nExisting plan"}])),
        ok(json!({})),
        ok(json!({})),
        ok(json!([])),
        text(""),
        text("planned"),
    ]);
    app.publish_plan(&mut host, &record).unwrap();
    assert!(!host.requests.iter().any(|r| matches!(r, Service::Run {args,input:Some(_),..} if args.iter().any(|a| a.ends_with("/comments")))));
    let deleted: Vec<_> = host
        .requests
        .iter()
        .filter_map(|r| match r {
            Service::Run { args, .. } if args.iter().any(|a| a == "DELETE") => args.last(),
            _ => None,
        })
        .collect();
    assert_eq!(deleted.len(), 1);
    assert!(deleted[0].ends_with("ai%3Amodel%3Aold"));
    assert!(
        matches!(host.requests.last(), Some(Service::AgentUpdate {status,..}) if status == "planned")
    );
}
#[test]
fn plan_is_posted_once_and_missing_recommendation_labels_are_created() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut host = Fake::from(vec![
        text("claimed"),
        ok(queued_issue()),
        ServiceReply::error("command", "HTTP 404"),
        ServiceReply::error("command", "HTTP 422"),
        ok(json!({})),
        ok(json!([])),
        ok(json!({})),
        ServiceReply::error("command", "HTTP 404"),
        ok(json!({})),
        ServiceReply::error("command", "HTTP 404"),
        ok(json!({})),
        ok(json!([])),
        text("planned"),
    ]);
    app.publish_plan(&mut host, &planned_record("completed"))
        .unwrap();
    assert!(host.requests.iter().any(|r| matches!(r, Service::Run {input:Some(body),..} if body.contains("focus-agent-plan:plan-42") && body.contains("ai:validated"))));
    assert_eq!(host.requests.iter().filter(|r| matches!(r, Service::Run {input:Some(body),..} if body.contains("\"color\":\"c5def5\""))).count(), 3);
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Run {input:Some(body),..}
        if body.starts_with("{\"labels\":") && body.contains("ai:validated")))
    );
}
#[test]
fn unsupported_plan_recommendation_cannot_publish() {
    let mut app = app();
    assistant_ready(&mut app, "codex");
    let mut record = planned_record("completed");
    record
        .result
        .as_mut()
        .unwrap()
        .selection
        .as_mut()
        .unwrap()
        .model = "unavailable".into();
    let mut host = Fake::from(vec![text("claimed")]);
    assert!(
        app.publish_plan(&mut host, &record)
            .unwrap_err()
            .contains("model")
    );
    assert_eq!(host.requests.len(), 1);
}
#[test]
fn planning_and_implementation_share_the_single_dispatch_slot() {
    for phase in ["plan", "implementation"] {
        let mut app = app();
        assistant_ready(&mut app, "codex");
        let mut record = agent_record("running");
        record.request.metadata["phase"] = json!(phase);
        let mut host = Fake::from(vec![ok(json!([record]))]);
        app.automation_tick(&mut host).unwrap();
        assert_eq!(host.requests.len(), 1);
    }
}
fn merge_record() -> focus_addon_sdk::AgentRecord {
    let mut record = agent_record("published");
    record.request.metadata["phase"] = json!("implementation");
    record.pr_url = Some("https://github.com/owner/project/pull/43".into());
    record
}
fn fix_tests_issue() -> Value {
    let mut issue = validated_issue();
    issue["labels"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"ai:fix_tests"}));
    issue
}
fn merge_issue() -> Value {
    let mut issue = validated_issue();
    issue["labels"].as_array_mut().unwrap().extend([
        json!({"name":"ai:automerge"}),
        json!({"name":"ai:fix_tests"}),
    ]);
    issue
}
fn merge_pr(merged: bool) -> Value {
    json!({
        "number":43,"state":if merged {"closed"} else {"open"},"node_id":"pr-43","draft":false,
        "html_url":"https://github.com/owner/project/pull/43",
        "head":{"sha":"head-sha","ref":"ai/issue-42","repo":{"full_name":"owner/project"}},
        "base":{"ref":"main","repo":{"full_name":"owner/project"}},
        "merged_at":if merged {json!("today")} else {Value::Null}
    })
}
fn checks(mergeable: &str, state: &str) -> ServiceReply {
    ok(
        json!({"data":{"node":{"mergeable":mergeable,"commits":{"nodes":[{"commit":{"oid":"head-sha","statusCheckRollup":{"state":state,"contexts":{"nodes":[],"pageInfo":{"hasNextPage":false}}}}}]}}}}),
    )
}
fn repair_record() -> focus_addon_sdk::AgentRecord {
    let mut record = merge_record();
    record.status = "completed".into();
    crate::automation_lifecycle::prepare_repair(
        &mut record.request,
        &merge_pr(false),
        crate::automation_lifecycle::RepairReason::Conflict,
        "",
    )
    .unwrap();
    record
}

#[test]
fn merge_requires_opt_in_and_pending_checks_prevent_merge_and_cleanup() {
    let mut app = app();
    for (mergeable, state) in [("MERGEABLE", "FAILURE"), ("UNKNOWN", "FAILURE")] {
        let mut host = Fake::from(vec![
            ok(validated_issue()),
            ok(merge_pr(false)),
            text("claimed"),
            checks(mergeable, state),
            text("published"),
        ]);
        assert!(
            !app.monitor_agent(&mut host, &merge_record(), true, &[])
                .unwrap()
        );
        assert_eq!(host.requests.len(), 5);
    }
    let mut host = Fake::from(vec![
        ok(merge_issue()),
        ok(merge_pr(false)),
        text("merging"),
        checks("MERGEABLE", "PENDING"),
        text("waiting"),
    ]);
    assert!(
        !app.monitor_agent(&mut host, &merge_record(), true, &[])
            .unwrap()
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::StartAgent { .. }))
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Run {args,..} if args.iter().any(|a| a == "merge")))
    );
}
#[test]
fn both_auto_merge_labels_add_fix_tests_and_request_a_guarded_merge() {
    for label in ["ai:automerge", "ai:auto-merge"] {
        let mut app = app();
        let mut issue = validated_issue();
        issue["labels"]
            .as_array_mut()
            .unwrap()
            .extend([json!({"name":label}), json!({"name":"keep-me"})]);
        let mut host = Fake::from(vec![
            ok(issue.clone()),
            ok(merge_pr(false)),
            ok(json!({"name":"ai:fix_tests"})),
            ok(
                json!([{"name":"ai:validated"},{"name":label},{"name":"keep-me"},{"name":"ai:fix_tests"}]),
            ),
            text("merging"),
            checks("MERGEABLE", "SUCCESS"),
            text("https://github.com/owner/project.git"),
            text(""),
            ok(issue),
            ok(json!([])),
            ok(json!({"id": 20})),
            text("merge requested"),
            text("waiting"),
        ]);
        assert!(
            !app.monitor_agent(&mut host, &merge_record(), true, &[])
                .unwrap()
        );
        assert!(host.replies.is_empty());
        assert!(
            host.requests
                .iter()
                .any(|r| matches!(r, Service::Run {args,input:Some(body),..}
            if args.iter().any(|a| a == "POST")
                && args.iter().any(|a| a.ends_with("/issues/42/labels"))
                && body == r#"{"labels":["ai:fix_tests"]}"#))
        );
        let comment = host.requests.iter().position(|r| {
            matches!(r, Service::Run {input:Some(body), ..} if body.contains("focus-agent-token-usage"))
        }).unwrap();
        let merge = host.requests.iter().position(|r| {
            matches!(r, Service::Run {args,..} if args.windows(2).any(|a| a == ["--match-head-commit", "head-sha"]) && args.iter().any(|a| a == "--auto"))
        }).unwrap();
        assert!(comment < merge);
    }
}

#[test]
fn pending_checks_keep_worker_capacity_even_when_the_rollup_failed() {
    for pending in [json!({"status":"IN_PROGRESS"}), json!({"state":"PENDING"})] {
        let mut app = app();
        let mut state: Value =
            serde_json::from_str(&checks("MERGEABLE", "FAILURE").result().unwrap()).unwrap();
        state["data"]["node"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"] =
            json!([{"status":"COMPLETED","conclusion":"FAILURE"}, pending]);
        let mut host = Fake::from(vec![
            ok(json!([merge_record()])),
            ok(fix_tests_issue()),
            ok(merge_pr(false)),
            text("claimed"),
            ok(state),
            text("waiting"),
        ]);
        app.automation_tick(&mut host).unwrap();
        assert_eq!(app.automation_workers, 0);
        assert!(host.replies.is_empty());
        assert!(
            matches!(host.requests.last(), Some(Service::AgentUpdate {message,..}) if message == "Waiting for PR checks")
        );
        assert!(
            !host
                .requests
                .iter()
                .any(|r| matches!(r, Service::StartAgent { .. } | Service::AgentGit { .. }))
        );
    }
}

#[test]
fn fix_tests_repairs_failures_and_leaves_successful_checks_for_review() {
    let mut app = app();
    let mut started = merge_record();
    started.status = "preparing".into();
    let mut host = Fake::from(vec![
        ok(fix_tests_issue()),
        ok(merge_pr(false)),
        text("claimed"),
        checks("MERGEABLE", "FAILURE"),
        ok(fix_tests_issue()),
        ok(merge_pr(false)),
        text("released"),
        ok(json!(started)),
        ok(json!({})),
        ok(json!({})),
    ]);
    assert!(
        app.monitor_agent(&mut host, &merge_record(), true, &[])
            .unwrap()
    );
    let Service::StartAgent { request } = start_request(&host) else {
        panic!("No repair");
    };
    assert_eq!(request.metadata["repair_reason"], "checks");
    assert!(
        request
            .session
            .prompt
            .contains("Fix the reported check failures")
    );
    assert!(host.replies.is_empty());

    let mut pr = merge_pr(false);
    pr["head"]["sha"] = json!("repaired-head");
    let mut successful: Value =
        serde_json::from_str(&checks("MERGEABLE", "SUCCESS").result().unwrap()).unwrap();
    successful["data"]["node"]["commits"]["nodes"][0]["commit"]["oid"] = json!("repaired-head");
    let mut host = Fake::from(vec![
        ok(fix_tests_issue()),
        ok(pr.clone()),
        text("claimed"),
        checks("MERGEABLE", "FAILURE"),
        text("waiting for current head"),
        ok(fix_tests_issue()),
        ok(pr),
        text("claimed"),
        ok(successful),
        text("available for review"),
    ]);
    for _ in 0..2 {
        assert!(
            !app.monitor_agent(&mut host, &merge_record(), true, &[])
                .unwrap()
        );
    }
    assert!(host.replies.is_empty());
    assert!(
        matches!(host.requests.last(), Some(Service::AgentUpdate {message,..}) if message == "Pull request available for review")
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Run {args,..} if args.iter().any(|a| a == "merge")))
    );
}

#[test]
fn check_repair_revalidates_labels_and_head_before_dispatch() {
    let mut changed = merge_pr(false);
    changed["head"]["sha"] = json!("new-head");
    for (issue, pr) in [
        (validated_issue(), merge_pr(false)),
        (fix_tests_issue(), changed),
    ] {
        let mut app = app();
        let mut host = Fake::from(vec![
            ok(fix_tests_issue()),
            ok(merge_pr(false)),
            text("claimed"),
            checks("MERGEABLE", "FAILURE"),
            ok(issue),
            ok(pr),
            text("waiting"),
        ]);
        assert!(
            !app.monitor_agent(&mut host, &merge_record(), true, &[])
                .unwrap()
        );
        assert!(host.replies.is_empty());
        assert!(
            !host
                .requests
                .iter()
                .any(|r| matches!(r, Service::StartAgent { .. }))
        );
    }
}

#[test]
fn check_repair_requires_its_label_before_push() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let mut record = repair_record();
    record.request.metadata["repair_reason"] = json!("checks");
    record.request.metadata["conflict_repair"] = json!(false);
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(fix_tests_issue()),
        text("https://github.com/owner/project.git"),
        ok(merge_pr(false)),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("committed"),
        text("repaired-sha"),
        ok(validated_issue()),
        text("blocked"),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(host.replies.is_empty());
    assert!(
        matches!(host.requests.last(), Some(Service::AgentUpdate {status,message,..})
        if status == "blocked" && message.contains("before repair push"))
    );
    assert!(!host.requests.iter().any(|r| matches!(
        r,
        Service::AgentGit {
            operation: GitOperation::PushRepair { .. },
            ..
        }
    )));
}

#[test]
fn conflicts_and_failed_checks_resume_a_bounded_repair_job() {
    for (mergeable, state) in [
        ("CONFLICTING", "SUCCESS"),
        ("CONFLICTING", "PENDING"),
        ("MERGEABLE", "FAILURE"),
    ] {
        let mut app = app();
        let mut record = merge_record();
        if state == "PENDING" {
            record.request.metadata["phase"] = json!("manual");
            record.request.metadata["queued"] = json!(false);
        }
        let mut started = record.clone();
        started.status = "preparing".into();
        let mut replies = vec![
            ok(json!([record])),
            ok(if mergeable == "CONFLICTING" {
                validated_issue()
            } else {
                merge_issue()
            }),
            ok(merge_pr(false)),
            text("merging"),
            checks(mergeable, state),
        ];
        if mergeable == "MERGEABLE" {
            replies.extend([
                text("https://github.com/owner/project.git"),
                text(""),
                ok(merge_issue()),
                ok(merge_pr(false)),
            ]);
        }
        replies.extend([
            text("released"),
            ok(json!(started)),
            ok(json!({})),
            ok(json!({})),
        ]);
        let mut host = Fake::from(replies);
        app.automation_tick(&mut host).unwrap();
        let Service::StartAgent { request } = start_request(&host) else {
            panic!("No repair")
        };
        assert!(request.retry);
        assert_eq!(request.key, "owner/project#42");
        assert_eq!(request.metadata["repair"], true);
        assert_eq!(request.metadata["expected_head"], "head-sha");
        assert_eq!(request.metadata["repair_attempts"], 1);
        assert!(request.session.prompt.contains("Resolve any conflicts"));
    }
}
#[test]
fn repairs_wait_for_the_single_worker_and_stop_after_repeated_failure() {
    for allowed in [false, true] {
        let mut app = app();
        let mut record = merge_record();
        record.request.metadata["repair_attempts"] = json!(3);
        let mut replies = vec![
            ok(merge_issue()),
            ok(merge_pr(false)),
            text("merging"),
            checks("CONFLICTING", "FAILURE"),
        ];
        if !allowed {
            replies.push(text("waiting"));
        }
        let mut host = Fake::from(replies);
        let result = app.monitor_agent(&mut host, &record, allowed, &[]);
        if allowed {
            assert!(result.unwrap_err().contains("Three automatic repair"));
        } else {
            assert!(!result.unwrap());
        }
        assert!(
            !host
                .requests
                .iter()
                .any(|r| matches!(r, Service::StartAgent { .. }))
        );
    }
}
#[test]
fn repaired_results_push_the_existing_pr_instead_of_skipping_publication() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let record = repair_record();
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(validated_issue()),
        text("https://github.com/owner/project.git"),
        ok(merge_pr(false)),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("committed"),
        text("repaired-sha"),
        ok(validated_issue()),
        ok(merge_pr(false)),
        text("pushed"),
        text("published"),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(host.requests.iter().any(|r| matches!(
        r,
        Service::AgentGit {
            operation: GitOperation::PushRepair { .. },
            ..
        }
    )));
    assert!(!host.requests.iter().any(
        |r| matches!(r, Service::Run {input:Some(body),..} if body.contains("\"draft\":false"))
    ));
}
#[test]
fn repair_publication_stops_if_the_pr_changes_after_the_commit() {
    for (field, value) in [
        (
            "head",
            json!({"sha":"new-sha","ref":"ai/issue-42","repo":{"full_name":"owner/project"}}),
        ),
        (
            "base",
            json!({"ref":"release","repo":{"full_name":"owner/project"}}),
        ),
        ("state", json!("closed")),
        ("node_id", json!("other-pr")),
    ] {
        let mut app = app();
        app.stored.automation.insert(repo().slug(), false);
        let record = repair_record();
        let mut changed = merge_pr(false);
        changed[field] = value;
        let mut host = Fake::from(vec![
            ok(json!([record])),
            text("claimed"),
            ok(validated_issue()),
            text("https://github.com/owner/project.git"),
            ok(merge_pr(false)),
            ok(json!([])),
            ok(json!({"id": 20})),
            text("publishing"),
            text("committed"),
            text("repaired-sha"),
            ok(validated_issue()),
            ok(changed),
            text("blocked"),
        ]);
        app.automation_tick(&mut host).unwrap();
        assert!(
            matches!(host.requests.last(), Some(Service::AgentUpdate {
            status, message, pr_url: Some(_), ..
        }) if status == "blocked" && message.contains("changed or closed before push")),
            "{field}"
        );
        assert!(!host.requests.iter().any(|r| matches!(
            r,
            Service::AgentGit {
                operation: GitOperation::PushRepair { .. },
                ..
            }
        )));
    }
}

#[test]
fn merged_pr_removes_only_its_worktree_after_successful_checks() {
    let mut app = app();
    let mut record = merge_record();
    let path = app.context.storage.join("worktree");
    fs::create_dir_all(&path).unwrap();
    record.worktree = path;
    let mut host = Fake::from(vec![
        ok(merge_issue()),
        ok(merge_pr(true)),
        text("merging"),
        checks("MERGEABLE", "SUCCESS"),
        text("removed"),
        text("merged"),
    ]);
    assert!(!app.monitor_agent(&mut host, &record, true, &[]).unwrap());
    assert!(host.requests.iter().any(|r| matches!(r, Service::AgentGit {id,operation:GitOperation::RemoveWorktree {expected}} if id == &record.id && expected == "head-sha")));
    assert!(
        matches!(host.requests.last(), Some(Service::AgentUpdate {status,..}) if status == "merged")
    );
    fs::remove_dir_all(&app.context.storage).unwrap();
}
#[test]
fn merged_pr_with_errors_retains_the_worktree() {
    let mut app = app();
    let mut host = Fake::from(vec![
        ok(merge_issue()),
        ok(merge_pr(true)),
        text("merging"),
        checks("MERGEABLE", "FAILURE"),
    ]);
    assert!(
        app.monitor_agent(&mut host, &merge_record(), true, &[])
            .unwrap_err()
            .contains("failed checks")
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::AgentGit { .. }))
    );
}

#[test]
fn repair_receives_private_check_output_and_logs_without_the_addon_credential() {
    let mut app = app();
    let mut started = merge_record();
    started.status = "preparing".into();
    let state = json!({"data":{"node":{"mergeable":"MERGEABLE","commits":{"nodes":[{"commit":{"oid":"head-sha","statusCheckRollup":{"state":"FAILURE","contexts":{"nodes":[{"databaseId":99,"name":"Tests","conclusion":"FAILURE","detailsUrl":"https://github.com/owner/project/actions/runs/123/job/99"}],"pageInfo":{"hasNextPage":false}}}}}]}}}});
    let mut host = Fake::from(vec![
        ok(merge_issue()),
        ok(merge_pr(false)),
        text("merging"),
        ok(state),
        text("https://github.com/owner/project.git"),
        text(""),
        ok(json!({"output":{"summary":"Test suite failed"}})),
        ok(json!([{"message":"assertion failed"}])),
        text("error: compiler diagnostic"),
        ok(merge_issue()),
        ok(merge_pr(false)),
        text("released"),
        ok(json!(started)),
        ok(json!({})),
        ok(json!({})),
    ]);
    assert!(
        app.monitor_agent(&mut host, &merge_record(), true, &[])
            .unwrap()
    );
    let Service::StartAgent { request } = start_request(&host) else {
        panic!("No repair")
    };
    assert!(request.session.prompt.contains("Test suite failed"));
    assert!(request.session.prompt.contains("assertion failed"));
    assert!(request.session.prompt.contains("compiler diagnostic"));
    assert!(host.requests.iter().any(|r| matches!(r, Service::Run {args,credential:true,..} if args.iter().any(|a| a == "--log-failed"))));
}

#[test]
fn a_manual_merge_also_completes_worktree_cleanup_without_requesting_a_merge() {
    let mut app = app();
    let mut host = Fake::from(vec![
        ok(validated_issue()),
        ok(merge_pr(true)),
        text("claimed"),
        checks("MERGEABLE", "SUCCESS"),
        text("merged"),
    ]);
    assert!(
        !app.monitor_agent(&mut host, &merge_record(), true, &[])
            .unwrap()
    );
    assert!(
        matches!(host.requests.last(), Some(Service::AgentUpdate {status,..}) if status == "merged")
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Run {args,..} if args.iter().any(|a| a == "merge")))
    );
}

#[test]
fn recovered_plans_wait_for_the_live_catalog_before_publication() {
    let mut app = app();
    let mut host = Fake::from(vec![ok(json!([planned_record("completed")]))]);
    app.automation_tick(&mut host).unwrap();
    assert!(matches!(host.requests.as_slice(), [Service::Agents]));
}

#[test]
fn a_noop_repair_stops_before_pushing_and_retains_its_pr_link() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let record = repair_record();
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(validated_issue()),
        text("https://github.com/owner/project.git"),
        ok(merge_pr(false)),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("no changes"),
        text("head-sha"),
        text("blocked"),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(
        matches!(host.requests.last(), Some(Service::AgentUpdate {status, message, pr_url:Some(_),..}) if status == "blocked" && message.contains("without a new commit"))
    );
    assert!(!host.requests.iter().any(|r| matches!(
        r,
        Service::AgentGit {
            operation: GitOperation::PushRepair { .. },
            ..
        }
    )));
}

#[test]
fn ready_queue_plans_with_the_configured_opencode_harness() {
    let mut app = app();
    assistant_ready(&mut app, "opencode");
    let mut host = Fake::from(vec![
        ok(json!([])),
        ok(json!([queued_issue()])),
        ok(json!([])),
    ]);
    host.harness = Some("opencode".into());
    let request = app
        .queue_page(&mut host, 50)
        .unwrap()
        .requests
        .pop()
        .unwrap();
    assert_eq!(request.assistant, "opencode");
    assert_eq!(request.session.selection.mode, "plan");
    assert!(request.branch.is_empty());
    assert!(host.replies.is_empty());
}

#[test]
fn claimed_job_reconciles_its_draft_after_a_lost_create_response() {
    let mut app = app();
    let mut request = merge_record().request;
    let marker = "Focus Agent draft job-42/123";
    request.metadata["draft_marker"] = json!(marker);
    let mut draft = merge_pr(false);
    draft["draft"] = json!(true);
    draft["body"] = json!(format!("Implementing #42.\n\n<!-- {marker} -->"));
    let mut first = Fake::from(vec![
        ok(validated_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([])),
        ServiceReply::error("command", "HTTP 404"),
        text("head-sha"),
        ServiceReply::error("timeout", "Response lost"),
    ]);
    assert!(app.prepare_draft(&mut first, request.clone()).is_err());
    assert!(matches!(first.requests.as_slice(), [
        ..,
        Service::Git { operation: GitOperation::PushDraftStarter { base, .. } },
        Service::Run { input: Some(body), .. }
    ] if base == "main" && body.contains("\"draft\":true")));
    let branch = ok(json!({"commit":{"sha":"head-sha","commit":{"message":marker}}}));
    let mut retry = Fake::from(vec![
        ok(validated_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([draft.clone()])),
        branch.clone(),
    ]);
    let identity = app.prepare_draft(&mut retry, request.clone()).unwrap();
    assert_eq!(
        identity,
        json!({
            "starter_sha":"head-sha","pr_number":43,"pr_node_id":"pr-43",
            "pr_url":"https://github.com/owner/project/pull/43"
        })
    );
    assert!(retry.replies.is_empty());
    assert_eq!(retry.requests.len(), 4);
    draft["body"] = json!("Another job's draft");
    let mut unrelated = Fake::from(vec![
        ok(validated_issue()),
        text("https://github.com/owner/project.git"),
        ok(json!([draft])),
        branch,
    ]);
    assert!(app.prepare_draft(&mut unrelated, request).is_err());
    assert_eq!(unrelated.requests.len(), 4);
}

#[test]
fn automated_merge_waits_after_pushing_a_rebased_head() {
    let mut app = app();
    let mut host = Fake::from(vec![
        ok(merge_issue()),
        ok(merge_pr(false)),
        text("merging"),
        checks("MERGEABLE", "SUCCESS"),
        text("https://github.com/owner/project.git"),
        text("rebased-head"),
        text("checkpoint"),
    ]);
    assert!(
        !app.monitor_agent(&mut host, &merge_record(), true, &[])
            .unwrap()
    );
    assert!(matches!(host.requests.last(), Some(Service::AgentUpdate {
        checkpoint: Some(focus_addon_sdk::AgentCheckpoint::LeasedPush { head }), ..
    }) if head == "rebased-head"));
    assert!(host.replies.is_empty());
}

#[test]
fn verified_result_marks_the_tracked_draft_ready_after_its_leased_push() {
    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let mut record = merge_record();
    record.status = "completed".into();
    record.request.metadata["pr_number"] = json!(43);
    record.request.metadata["pr_node_id"] = json!("pr-43");
    record.request.metadata["starter_sha"] = json!("head-sha");
    let mut draft = merge_pr(false);
    draft["draft"] = json!(true);
    let mut updated = draft.clone();
    updated["head"]["sha"] = json!("verified-head");
    let mut host = Fake::from(vec![
        ok(json!([record])),
        text("claimed"),
        ok(validated_issue()),
        text("https://github.com/owner/project.git"),
        ok(draft),
        ok(json!([])),
        ok(json!({"id": 20})),
        text("publishing"),
        text("committed"),
        text("verified-head"),
        text("checkpoint"),
        ok(updated),
        ok(
            json!({"data":{"markPullRequestReadyForReview":{"pullRequest":{
                "isDraft":false,"headRefOid":"verified-head"
            }}}}),
        ),
        text("published"),
    ]);
    app.automation_tick(&mut host).unwrap();
    assert!(matches!(host.requests.as_slice(), [
        ..,
        Service::AgentGit { operation: GitOperation::PublishLeased { expected, before_merge: false, .. }, .. },
        Service::AgentUpdate { checkpoint: Some(focus_addon_sdk::AgentCheckpoint::LeasedPush { .. }), .. },
        Service::Run { input: Some(details), .. },
        Service::Run { input: Some(ready), .. },
        Service::AgentUpdate { status, .. },
    ] if expected == "head-sha"
        && details.contains("Closes #42")
        && details.contains("cargo test")
        && ready.contains("markPullRequestReadyForReview")
        && status == "published"));
    assert!(host.replies.is_empty());
}

#[test]
fn usage_comment_retries_before_publication_and_updates_the_existing_marker() {
    use focus_addon_sdk::AgentTokenUsage;

    let mut app = app();
    app.stored.automation.insert(repo().slug(), false);
    let mut implementation = agent_record("completed");
    implementation.usage_attempts = vec![
        [(
            "initial".into(),
            AgentTokenUsage {
                input_tokens: Some(11),
                output_tokens: Some(0),
            },
        )]
        .into(),
        Default::default(),
        [(
            "repair".into(),
            AgentTokenUsage {
                input_tokens: Some(7),
                output_tokens: Some(4),
            },
        )]
        .into(),
    ];
    let mut plan = agent_record("planned");
    plan.id = "plan".into();
    plan.request.metadata["phase"] = json!("plan");
    plan.usage_attempts = vec![
        [(
            "plan".into(),
            AgentTokenUsage {
                input_tokens: Some(3),
                output_tokens: None,
            },
        )]
        .into(),
    ];
    let mut legacy = agent_record("blocked");
    legacy.id = "legacy".into();
    let mut other = implementation.clone();
    other.id = "different-issue".into();
    other.status = "planned".into();
    other.request.metadata["number"] = json!(44);

    let attempt = || {
        vec![
            ok(json!([implementation, plan, legacy, other])),
            text("claimed"),
            ok(queued_issue()),
            text("https://github.com/owner/project.git"),
            ok(json!([])),
        ]
    };
    let mut first = attempt();
    let stale_comment = json!([{"id":90,"body":"<!-- focus-agent-token-usage -->\nOlder totals"}]);
    first.extend([
        ok(stale_comment.clone()),
        ServiceReply::error("github", "HTTP 503 while writing the comment"),
        text("blocked"),
    ]);
    let mut host = Fake::from(first);
    app.automation_tick(&mut host).unwrap();
    assert!(
        matches!(host.requests.last(), Some(Service::AgentUpdate {status, message, ..})
        if status == "blocked" && message.contains("Could not reconcile issue token usage"))
    );
    assert!(!host.requests.iter().any(|r| matches!(
        r,
        Service::AgentGit {
            operation: GitOperation::Commit { .. } | GitOperation::PublishRebased { .. },
            ..
        }
    )));

    let mut second = attempt();
    second.extend([
        ok(stale_comment),
        ok(json!({"id":90})),
        text("publishing"),
        text("committed"),
        text("pushed"),
        ok(json!({"html_url":"https://github.com/owner/project/pull/43"})),
        text("published"),
    ]);
    app.automation_checked = None;
    let mut host = Fake::from(second);
    app.automation_tick(&mut host).unwrap();
    let patch = host
        .requests
        .iter()
        .position(|r| {
            matches!(r, Service::Run {args, input: Some(body), ..}
                if args.iter().any(|arg| arg == "PATCH")
                    && args.iter().any(|arg| arg.ends_with("/issues/comments/90"))
                    && body.contains("Input tokens: 21")
                    && body.contains("Output tokens: 4")
                    && body.contains("partial")
            )
        })
        .unwrap();
    let commit = host
        .requests
        .iter()
        .position(|r| {
            matches!(
                r,
                Service::AgentGit {
                    operation: GitOperation::Commit { .. },
                    ..
                }
            )
        })
        .unwrap();
    assert!(patch < commit);
    assert!(
        !host
            .requests
            .iter()
            .any(|r| matches!(r, Service::Run {args, ..}
                if args.iter().any(|arg| arg == "POST")
                    && args.iter().any(|arg| arg.ends_with("/issues/42/comments"))
            ))
    );
    assert!(host.replies.is_empty());
}
