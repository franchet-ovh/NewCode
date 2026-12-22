use super::*;
use focus_addon_sdk::{AgentHarness, AgentResult, AssistantChoice, AssistantModel, Manifest};

pub(crate) fn environment() -> AgentEnvironment {
    let source = Manifest {
        id: ID.into(),
        ..Default::default()
    };
    AgentEnvironment {
        sources: vec![source],
        selected: "harness".into(),
        issue_manager: ID.into(),
        harnesses: vec![AgentHarness {
            manifest: Manifest {
                id: "harness".into(),
                background_agents: true,
                ..Default::default()
            },
            executable: Default::default(),
            enabled: true,
            state: json!({}),
            capabilities: Some(AssistantCapabilities {
                ready: true,
                models: vec![AssistantModel {
                    id: "model".into(),
                    reasoning: vec!["medium".into()],
                    ..Default::default()
                }],
                modes: ["plan", "default"]
                    .into_iter()
                    .map(|id| AssistantChoice {
                        id: id.into(),
                        label: id.into(),
                    })
                    .collect(),
                ..Default::default()
            }),
        }],
        ..Default::default()
    }
}

pub(crate) fn draft(title: &str) -> Issue {
    Issue {
        title: title.into(),
        description: "Description".into(),
        ..Default::default()
    }
}

#[test]
fn concurrent_creates_get_distinct_ids_and_stale_edits_fail() {
    let workspace = tempfile::tempdir().unwrap();
    let env = environment();
    std::thread::scope(|scope| {
        for index in 0..8 {
            let workspace = &workspace;
            let env = &env;
            scope.spawn(move || {
                save(workspace.path(), draft(&format!("Issue {index}")), env).unwrap()
            });
        }
    });
    let issues = list(workspace.path()).unwrap();
    assert_eq!(
        issues.iter().map(|issue| issue.id).collect::<Vec<_>>(),
        (1..=8).collect::<Vec<_>>()
    );
    let mut edit = issues[0].clone();
    edit.title = "Updated title".into();
    save(workspace.path(), edit, &env).unwrap();
    assert!(save(workspace.path(), issues[0].clone(), &env).is_err());
    assert_eq!(list(workspace.path()).unwrap()[0].title, "Updated title");
}

#[test]
fn malformed_json_is_preserved_and_labels_are_validated() {
    let workspace = tempfile::tempdir().unwrap();
    let workspace = workspace.path();
    let dir = workspace.join(".focus-editor");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("issues.json");
    fs::write(&file, "{ broken").unwrap();
    assert!(save(workspace, draft("Issue"), &environment()).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "{ broken");
    fs::remove_file(file).unwrap();
    for label in ["ai:model:unknown", "bug", "ai:fix_tests", VERIFIED] {
        let mut issue = draft("Invalid label");
        issue.labels.insert(label.into());
        assert!(save(workspace, issue, &environment()).is_err());
    }
}

#[test]
fn status_labels_are_available_and_can_be_saved_together() {
    let workspace = tempfile::tempdir().unwrap();
    let env = environment();
    let available = labels(&env);
    let mut issue = draft("Issue with statuses");
    for label in ["BACKLOG", "TODO", "DOING", "DONE"] {
        assert!(available.contains(label));
        issue.labels.insert(label.into());
    }
    let expected = issue.labels.clone();
    save(workspace.path(), issue, &env).unwrap();
    assert_eq!(list(workspace.path()).unwrap()[0].labels, expected);
}

#[test]
fn queue_prepares_both_phases_and_scopes_jobs_to_the_workspace() {
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let env = environment();
    let mut issue = draft("Issue");
    issue.labels.insert("ai:ready".into());
    let first = save(one.path(), issue.clone(), &env).unwrap();
    save(two.path(), issue, &env).unwrap();
    let plan = queue(one.path(), &env).unwrap().pop().unwrap();
    let other = queue(two.path(), &env).unwrap().pop().unwrap();
    assert_ne!(plan.key, other.key);
    assert_eq!(plan.metadata["review_manager"], "none");
    assert_eq!(plan.session.selection.mode, "plan");
    assert!(prepare(one.path(), &env, plan, false).unwrap().is_some());

    let mut issue = first;
    issue.labels = ["ai:validated", "ai:model:model", "ai:level:medium"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    save(one.path(), issue, &env).unwrap();
    let implementation = queue(one.path(), &env).unwrap().pop().unwrap();
    assert_eq!(implementation.session.selection.mode, "default");
    assert_eq!(
        implementation.session.selection.reasoning.as_deref(),
        Some("medium")
    );

    let mut changed = env.clone();
    changed.review_manager = "gitlab".into();
    changed.sources.push(Manifest {
        id: "gitlab".into(),
        ..Default::default()
    });
    let retained = prepare(one.path(), &changed, implementation.clone(), true)
        .unwrap()
        .unwrap();
    assert_eq!(retained.metadata["review_manager"], "none");
    let mut issue = list(one.path()).unwrap().pop().unwrap();
    issue.title = "Edited after queue discovery".into();
    save(one.path(), issue, &env).unwrap();
    assert!(
        prepare(one.path(), &env, implementation, true)
            .unwrap()
            .is_none()
    );
}

pub(crate) fn ready_record(
    workspace: &Path,
    mut request: AgentRequest,
    selection: Option<AssistantSelection>,
) -> AgentRecord {
    request.metadata["workflow_attempt"] =
        json!(request.metadata["issue_revision"].as_u64().unwrap());
    AgentRecord {
        id: "local-job".into(),
        owner: ID.into(),
        workspace: workspace.into(),
        worktree: workspace.join("retained-worktree"),
        worktree_runtime: None,
        container_worktree: false,
        session_in_container: None,
        request,
        status: "completed".into(),
        message: String::new(),
        session_id: None,
        session_history: vec![],
        diagnostic: None,
        failure: None,
        result: Some(AgentResult {
            status: "ready".into(),
            summary: "Ready".into(),
            tests: vec![],
            title: "Result".into(),
            body: "Reviewed plan".into(),
            selection,
        }),
        usage_attempts: vec![],
        pr_url: None,
        tree_fingerprint: None,
    }
}

#[test]
fn saves_plan_and_records_local_handoff_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path();
    let env = environment();
    let mut issue = draft("Run both phases");
    issue.labels.insert(workflow_labels::READY.into());
    save(workspace, issue, &env).unwrap();
    let plan = queue(workspace, &env).unwrap().pop().unwrap();
    let selection = AssistantSelection {
        model: "model".into(),
        mode: "default".into(),
        reasoning: Some("medium".into()),
    };
    let record = ready_record(workspace, plan, Some(selection));
    save_result(workspace, &record, &env).unwrap();
    save_result(workspace, &record, &env).unwrap();
    let mut issue = list(workspace).unwrap().pop().unwrap();
    assert_eq!(issue.revision, 2);
    assert!(!issue.labels.contains(VERIFIED));
    assert_eq!(issue.plan.as_ref().unwrap().body, "Reviewed plan");
    assert!(issue.labels.contains("ai:model:model"));
    assert!(issue.labels.contains("ai:level:medium"));
    issue.labels.insert(workflow_labels::VALIDATED.into());
    save(workspace, issue, &env).unwrap();

    let implementation = queue(workspace, &env).unwrap().pop().unwrap();
    assert!(implementation.session.prompt.contains("Reviewed plan"));
    let record = ready_record(workspace, implementation, None);
    save_result(workspace, &record, &env).unwrap();
    save_result(workspace, &record, &env).unwrap();
    let issue = list(workspace).unwrap().pop().unwrap();
    assert_eq!(issue.revision, 4);
    assert!(issue.labels.contains(VERIFIED));
    assert!(issue.labels.contains(workflow_labels::VALIDATED));
    assert_eq!(issue.worktree.as_deref(), Some(record.worktree.as_path()));
    assert!(issue.review_url.is_none());
    assert!(queue(workspace, &env).unwrap().is_empty());
}

#[test]
fn forge_handoff_verifies_only_after_publication_and_rejects_stale_results() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path();
    let mut env = environment();
    env.review_manager = "github".into();
    env.sources.push(Manifest {
        id: "github".into(),
        ..Default::default()
    });
    let mut issue = draft("Publish result");
    issue.labels.extend(
        [
            "ai:validated",
            "ai:model:model",
            "ai:level:default",
            "ai:automerge",
        ]
        .map(str::to_owned),
    );
    let issue = save(workspace, issue, &env).unwrap();
    let request = queue(workspace, &env).unwrap().pop().unwrap();
    let mut record = ready_record(workspace, request, None);
    assert_eq!(
        save_result(workspace, &record, &env).unwrap_err(),
        "Missing published review URL"
    );
    let mut edit = list(workspace).unwrap().pop().unwrap();
    assert_eq!(edit.revision, issue.revision);
    assert!(!edit.labels.contains(VERIFIED));

    edit.title = "Updated title".into();
    let edit = save(workspace, edit, &env).unwrap();
    let url = "https://example.com/pull/1";
    record.pr_url = Some(url.into());
    assert!(save_result(workspace, &record, &env).is_err());
    let request = queue(workspace, &env).unwrap().pop().unwrap();
    let mut record = ready_record(workspace, request, None);
    record.pr_url = Some(url.into());
    save_result(workspace, &record, &env).unwrap();
    assert!(save(workspace, edit, &env).is_err());

    let mut verified = list(workspace).unwrap().pop().unwrap();
    assert_eq!(verified.review_url.as_deref(), Some(url));
    assert!(verified.labels.contains(VERIFIED));
    assert!(verified.labels.contains("ai:validated"));
    assert!(verified.labels.contains("ai:automerge"));
    verified.title = "Edited after handoff".into();
    let mut saved = save(workspace, verified, &env).unwrap();
    assert!(saved.labels.remove(VERIFIED));
    assert!(
        save(workspace, saved, &env)
            .unwrap()
            .labels
            .contains(VERIFIED)
    );
}

#[test]
fn saved_document_preserves_the_existing_serialization_format() {
    let workspace = tempfile::tempdir().unwrap();
    save(workspace.path(), draft("Issue"), &environment()).unwrap();
    let path = workspace.path().join(".focus-editor/issues.json");
    let contents = fs::read_to_string(path).unwrap();
    assert!(contents.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&contents).unwrap(),
        json!({
            "version": 1,
            "next_id": 2,
            "issues": [{
                "id": 1, "revision": 1, "title": "Issue", "description": "Description",
                "labels": [], "plan": null, "review_url": null,
                "worktree": null, "result_attempt": null
            }]
        })
    );
}
