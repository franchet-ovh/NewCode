use super::*;
#[test]
fn unconfigured_or_changed_harness_never_creates_a_job() {
    let root = tempfile::tempdir().unwrap();
    let mut app = App::default();
    app.environment(AgentEnvironment {
        root: root.path().join("agents"),
        ..Default::default()
    })
    .unwrap();
    let request = focus_addon_sdk::AgentRequest {
        key: "issue".into(),
        assistant: "codex".into(),
        remote: "origin".into(),
        branch: "job".into(),
        session: focus_addon_sdk::AssistantSession {
            selection: Default::default(),
            prompt: "Fix issue".into(),
        },
        skill: String::new(),
        metadata: serde_json::Value::Null,
        retry: false,
    };
    assert!(
        app.start(
            "github".into(),
            root.path().into(),
            request.clone(),
            &egui::Context::default()
        )
        .is_err()
    );
    app.jobs.environment.selected = "opencode".into();
    assert!(
        app.start(
            "github".into(),
            root.path().into(),
            request,
            &egui::Context::default()
        )
        .is_err()
    );
    assert!(app.jobs.records.is_empty());
}
fn job(id: &str, status: &str, message: &str) -> AgentRecord {
    AgentRecord {
        id: id.into(),
        owner: "github".into(),
        workspace: PathBuf::new(),
        worktree: PathBuf::new(),
        worktree_runtime: None,
        container_worktree: false,
        session_in_container: None,
        request: focus_addon_sdk::AgentRequest {
            key: "owner/repo#42:plan".into(),
            assistant: "codex".into(),
            remote: "origin".into(),
            branch: String::new(),
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: String::new(),
            },
            skill: String::new(),
            metadata: serde_json::json!({"title":"A long issue title that must stay on one row"}),
            retry: false,
        },
        status: status.into(),
        message: message.into(),
        session_id: None,
        session_history: vec![],
        diagnostic: None,
        failure: None,
        result: None,
        pr_url: None,
        usage_attempts: vec![],
        tree_fingerprint: None,
    }
}

#[test]
fn job_row_preview_uses_issue_metadata_and_supports_older_records() {
    let mut record = job("plan", "blocked", "Needs clarification");
    assert_eq!(job_issue_number(&record), Some(42));
    record.request.metadata["number"] = 17.into();
    assert_eq!(job_issue_number(&record), Some(17));
    record.request.metadata = serde_json::Value::Null;
    assert_eq!(job_title(&record), "owner/repo#42:plan");
    record.request.key = "legacy job".into();
    assert_eq!(job_issue_number(&record), None);
    assert_eq!(
        job_title_preview(
            "short
  title"
        ),
        "short title"
    );
    assert_eq!(
        job_title_preview(&"é".repeat(25)),
        format!("{}…", "é".repeat(23))
    );
}

#[test]
fn job_rows_are_compact_expand_independently_and_filter_finished_jobs() {
    let label_position = |output: &egui::FullOutput, label: &str| {
        output.shapes.iter().find_map(|clipped| {
            let egui::Shape::Text(text) = &clipped.shape else {
                return None;
            };
            let pos = text.visual_bounding_rect().center();
            (text.galley.job.text == label && clipped.clip_rect.contains(pos)).then_some(pos)
        })
    };
    for width in [180.0, 360.0] {
        let ctx = egui::Context::default();
        let mut app = App::default();
        for record in [
            job("a-plan", "blocked", "Planning details"),
            job("b-implementation", "running", "Implementation details"),
            job("c-previous", "published", "Previous job details"),
        ] {
            let mut record = record;
            record.request.key = match record.id.as_str() {
                "a-plan" => "other/repo#42:plan",
                "b-implementation" => "owner/repo#42",
                _ => "owner/repo#41",
            }
            .into();
            app.jobs.records.insert(record.id.clone(), record);
        }
        let mut plan = job("b-plan", "planned", "Earlier plan details");
        plan.request.key = "owner/repo#42:plan".into();
        app.jobs.records.insert(plan.id.clone(), plan);
        let frame = |app: &mut App, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 560.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| app.show(ui, &ctx),
            );
            output.textures_delta.clear();
            output
        };
        let output = frame(&mut app, vec![]);
        let running = label_position(&output, "Running").unwrap();
        assert!(label_position(&output, "Planned").is_none());
        let blocked = label_position(&output, "Error").unwrap();
        let number = label_position(&output, "#42:").unwrap();
        assert!(
            number.x < running.x && running.x < width,
            "width {width}, issue number {number:?}, state {running:?}"
        );
        assert!(running.y < blocked.y);
        assert!(label_position(&output, "Published").is_none());
        assert!(label_position(&output, "Planning details").is_none());
        assert!(label_position(&output, "Implementation details").is_none());

        frame(&mut app, vec![egui::Event::PointerMoved(running)]);
        for pressed in [true, false] {
            frame(
                &mut app,
                vec![egui::Event::PointerButton {
                    pos: running,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Default::default(),
                }],
            );
        }
        let mut output = frame(&mut app, vec![]);
        for _ in 0..15 {
            output = frame(&mut app, vec![]);
        }
        assert!(label_position(&output, "Implementation details").is_some());
        assert!(label_position(&output, "Planning details").is_none());

        let implementation = app.jobs.records.remove("b-implementation").unwrap();
        let output = frame(&mut app, vec![]);
        assert!(label_position(&output, "Earlier plan details").is_some());

        let mut implementation = implementation;
        implementation.status = "merged".into();
        app.jobs
            .records
            .insert(implementation.id.clone(), implementation);
        let output = frame(&mut app, vec![]);
        assert!(label_position(&output, "Planned").is_none());
        assert!(label_position(&output, "Merged").is_none());

        app.show_finished = true;
        let output = frame(&mut app, vec![]);
        assert!(label_position(&output, "Published").is_some());
        assert!(label_position(&output, "Previous job details").is_none());
    }
}

#[test]
fn listing_retained_jobs_does_not_require_a_configured_harness() {
    let root = tempfile::tempdir().unwrap();
    let mut app = App::default();
    let reply = app.service(
        AgentCall {
            owner: "github".into(),
            workspace: None,
            service: Service::Agents,
            environment: AgentEnvironment {
                root: root.path().join("agents"),
                ..Default::default()
            },
        },
        &egui::Context::default(),
    );
    assert!(reply.ok);
    assert_eq!(reply.output, "[]");
}

#[test]
fn task_summary_counts_only_records_from_the_requested_workspace() {
    let root = tempfile::tempdir().unwrap();
    let environment = AgentEnvironment {
        root: root.path().join("agents"),
        ..Default::default()
    };
    let mut app = App::default();
    app.environment(environment.clone()).unwrap();
    for (id, status, workspace) in [
        ("a", "running", "/one"),
        ("b", "preparing", "/one"),
        ("c", "completed", "/one"),
        ("d", "completed", "/one"),
        ("e", "unrecognized private status", "/one"),
        ("f", "running", "/two"),
    ] {
        let mut record = job(id, status, "private task description");
        record.workspace = workspace.into();
        jobs::save(&environment.root, &record).unwrap();
        app.jobs.records.insert(record.id.clone(), record);
    }
    let mut summary = |workspace: &str| {
        let reply = app.service(
            AgentCall {
                owner: "focus-editor".into(),
                workspace: Some(workspace.into()),
                service: Service::AgentTaskSummary,
                environment: environment.clone(),
            },
            &egui::Context::default(),
        );
        assert!(reply.ok);
        serde_json::from_str::<serde_json::Value>(&reply.output).unwrap()
    };
    assert_eq!(
        summary("/one"),
        serde_json::json!({"total": 5, "running": 1, "by_status": {
            "running": 1, "preparing": 1, "completed": 2, "other": 1
        }})
    );
    assert_eq!(
        summary("/empty"),
        serde_json::json!({"total": 0, "running": 0, "by_status": {}})
    );
}
