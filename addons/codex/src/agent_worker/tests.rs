use super::*;
#[test]
fn deletion_initializes_and_targets_only_the_recorded_thread() {
    let (mut server, requests) = AppServer::capture_requests();
    let replies = server.reply_channel();
    let transport = std::thread::spawn(move || {
        let request = || {
            requests
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        };
        let initialize = request();
        assert_eq!(initialize["method"], "initialize");
        replies
            .send(json!({"id": initialize["id"], "result": {}}))
            .unwrap();
        assert_eq!(request()["method"], "initialized");
        let deletion = request();
        assert_eq!(deletion["method"], "thread/delete");
        assert_eq!(deletion["params"], json!({"threadId": "thread-42"}));
        replies
            .send(json!({"id": deletion["id"], "result": {}}))
            .unwrap();
    });
    delete_session_threads(&mut server, vec!["thread-42".into()]).unwrap();
    transport.join().unwrap();
}

#[test]
fn session_naming_sends_the_literal_name_to_codex() {
    let (mut server, requests) = AppServer::capture_requests();
    server.scripted_events(vec![json!({"id":1,"result":{}})]);
    set_session_name(&mut server, "thread-42", "#164 [open] Édition…").unwrap();
    let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(request["method"], "thread/name/set");
    assert_eq!(
        request["params"],
        json!({"threadId":"thread-42","name":"#164 [open] Édition…"})
    );
}

#[test]
fn unattended_permissions_are_scoped_to_the_worker_invocation() {
    let input = AgentWorkerInput {
        session_name: None,
        settings: Value::Null,
        resume: None,
        directory: "/tmp/job".into(),
        skill: "/tmp/job/skills/solve-issue/SKILL.md".into(),
        writable_roots: vec!["/tmp/repo/.git".into()],
        session: focus_addon_sdk::AssistantSession {
            selection: Default::default(),
            prompt: "issue".into(),
        },
    };
    for (settings, sandbox) in [
        (Value::Null, "workspace-write"),
        (json!({"launch_security": ""}), "workspace-write"),
        (
            json!({"launch_security": "no-approvals"}),
            "workspace-write",
        ),
        (
            json!({"launch_security": "workspace-write"}),
            "workspace-write",
        ),
        (
            json!({"launch_security": "full-access"}),
            "danger-full-access",
        ),
    ] {
        let mut input = AgentWorkerInput {
            settings,
            ..input.clone()
        };
        for resume in [None, Some("session-42".into())] {
            input.resume = resume;
            let command = implementation_command(&input).unwrap();
            let args: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            assert_eq!(
                &args[..6],
                &[
                    "exec",
                    "--json",
                    "--sandbox",
                    sandbox,
                    "-c",
                    "approval_policy=\"never\""
                ]
            );
            let scoped = sandbox == "workspace-write";
            assert_eq!(
                args.contains(&"sandbox_workspace_write.network_access=true"),
                scoped
            );
            assert_eq!(
                args.iter().any(|arg| arg.contains("/tmp/repo/.git")),
                scoped
            );
            if input.resume.is_some() {
                assert_eq!(&args[args.len() - 3..], &["resume", "session-42", "-"]);
            }
        }
    }
    let invalid = AgentWorkerInput {
        settings: json!({"launch_security": "invalid"}),
        ..input
    };
    assert!(implementation_command(&invalid).is_err());
    assert_eq!(schema()["additionalProperties"], false);
}
#[test]
fn planner_uses_native_plan_mode_and_read_only_policy() {
    let input = AgentWorkerInput {
        session_name: None,
        settings: json!({"launch_security": "full-access"}),
        resume: None,
        directory: "/tmp/job".into(),
        skill: "/tmp/job/skills/solve-issue/SKILL.md".into(),
        writable_roots: vec!["/repo/.git".into()],
        session: focus_addon_sdk::AssistantSession {
            selection: focus_addon_sdk::AssistantSelection {
                model: "model".into(),
                mode: "plan".into(),
                reasoning: Some("low".into()),
            },
            prompt: "Issue data".into(),
        },
    };
    let turn = plan_turn(&input, "plan-thread");
    assert_eq!(turn["collaborationMode"]["mode"], "plan");
    assert_eq!(turn["collaborationMode"]["settings"]["model"], "model");
    assert_eq!(
        turn["collaborationMode"]["settings"]["reasoning_effort"],
        "low"
    );
    assert!(turn["collaborationMode"]["settings"]["developer_instructions"].is_null());
    assert_eq!(turn["sandboxPolicy"], json!({"type":"readOnly"}));
    assert_eq!(turn["approvalPolicy"], "never");
    assert!(
        turn["outputSchema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("selection"))
    );
    assert!(
        turn["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Do not edit files")
    );
}
#[test]
fn planning_transport_initializes_a_read_only_thread_and_collects_the_result() {
    for resume in [None, Some("plan-thread".to_owned())] {
        let input = AgentWorkerInput {
            session_name: resume.as_ref().map(|_| "#164 [closed] New title".into()),
            settings: Value::Null,
            resume,
            directory: "/tmp/job".into(),
            skill: "/tmp/skill".into(),
            writable_roots: vec![],
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "issue".into(),
            },
        };
        let (mut server, captured) = crate::app_server::AppServer::capture_requests();
        let result = json!({"status":"ready","summary":"Analyzed","tests":[],"title":"Plan","body":"Implement and test","selection":{"model":"model","mode":"default","reasoning":"low"}});
        server.scripted_events(vec![json!({"id":1,"result":{}}), json!({"id":2,"result":{"thread":{"id":"plan-thread"}}}), json!({"method":"item/completed","params":{"threadId":"plan-thread","item":{"type":"commandExecution","status":"failed","aggregatedOutput":"sandbox: read-only file system"}}}), json!({"method":"item/completed","params":{"threadId":"plan-thread","item":{"type":"agentMessage","text":result.to_string()}}}), json!({"method":"turn/completed","params":{"threadId":"plan-thread","turn":{"status":"completed"}}})]);
        let mut events = Vec::new();
        plan_session(
            &input,
            &mut server,
            std::path::Path::new("/repo"),
            &mut |event| {
                events.push(event);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(events[0].session_id.as_deref(), Some("plan-thread"));
        assert_eq!(
            events[1].diagnostic.as_deref(),
            Some("sandbox: read-only file system")
        );
        assert_eq!(
            events[2]
                .result
                .as_ref()
                .unwrap()
                .selection
                .as_ref()
                .unwrap()
                .model,
            "model"
        );
        let requests: Vec<_> = (0..4)
            .map(|_| {
                captured
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
            })
            .collect();
        assert_eq!(requests[0]["method"], "initialize");
        assert_eq!(requests[1]["method"], "initialized");
        if input.resume.is_some() {
            assert_eq!(requests[2]["method"], "thread/resume");
            assert_eq!(requests[2]["params"]["threadId"], "plan-thread");
        } else {
            assert_eq!(requests[2]["method"], "thread/start");
        }
        assert_eq!(requests[2]["params"]["sandbox"], "read-only");
        assert_eq!(requests[3]["params"]["collaborationMode"]["mode"], "plan");
    }
}
#[test]
fn unattended_planning_turns_questions_into_a_needs_input_result() {
    let input = AgentWorkerInput {
        session_name: None,
        settings: Value::Null,
        resume: None,
        directory: "/tmp/job".into(),
        skill: "/tmp/skill".into(),
        writable_roots: vec![],
        session: focus_addon_sdk::AssistantSession {
            selection: Default::default(),
            prompt: "issue".into(),
        },
    };
    let (mut server, _) = crate::app_server::AppServer::capture_requests();
    server.scripted_events(vec![json!({"id":90,"method":"item/tool/requestUserInput","params":{"questions":[{"question":"Which platform?"}]}})]);
    let mut events = Vec::new();
    plan_session(
        &input,
        &mut server,
        std::path::Path::new("/repo"),
        &mut |event| {
            events.push(event);
            Ok(())
        },
    )
    .unwrap();
    let result = events[0].result.as_ref().unwrap();
    assert_eq!(result.status, "needs_input");
    assert!(result.summary.contains("Which platform?"));
}

#[test]
fn usage_uses_latest_turn_total_without_recounting_resumed_thread() {
    let event = |id, total, last, output| {
        json!({"turnId":id, "tokenUsage":{
            "total":{"inputTokens":total, "outputTokens":output},
            "last":{"inputTokens":last, "outputTokens":0}
        }})
    };
    let mut usage = TurnUsage::default();
    let first = event("turn-2", 112, 12, Some(20));
    assert!(
        usage
            .update(&event("turn-1", 100, 8, Some(20)), Some("turn-2"))
            .is_none()
    );
    let snapshot = usage.update(&first, Some("turn-2")).unwrap();
    assert_eq!(snapshot.id.as_deref(), Some("turn-2"));
    assert_eq!(snapshot.tokens.input_tokens, Some(12));
    assert_eq!(snapshot.tokens.output_tokens, Some(0));
    assert!(usage.update(&first, Some("turn-2")).is_none());
    let final_snapshot = usage
        .update(&event("turn-2", 140, 28, Some(23)), Some("turn-2"))
        .unwrap();
    assert_eq!(final_snapshot.tokens.input_tokens, Some(40));
    assert_eq!(final_snapshot.tokens.output_tokens, Some(3));
    assert_eq!(usage.latest_for("turn-2"), Some(final_snapshot.tokens));

    usage.update(&event("turn-2", 5, 0, Some(1)), Some("turn-2"));
    let after_reset = usage
        .update(&event("turn-2", 12, 7, Some(2)), Some("turn-2"))
        .unwrap();
    assert_eq!(after_reset.tokens.input_tokens, Some(47));
    assert_eq!(after_reset.tokens.output_tokens, Some(4));

    let next = usage.update(&event("turn-3", 150, 10, None), Some("turn-3"));
    let next = next.unwrap().tokens;
    assert_eq!(next.input_tokens, Some(10));
    assert_eq!(next.output_tokens, None);
}
