use super::*;

fn output() -> Value {
    json!({"status":"ready","summary":"Done","tests":[],"title":"Fix","body":"Done"})
}

#[test]
fn accepts_only_a_valid_completed_result() {
    let result = output();
    let assistant = json!({
        "type":"assistant","time":{"completed":1},"finish":"stop",
        "content":[{"type":"reasoning","text":"ignored"},{"type":"text","text":result.to_string()}],
    });
    let idle = json!({"type":"idle","outcome":"succeeded"});
    assert!(
        completed_result(std::slice::from_ref(&assistant), false)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        completed_result(&[assistant.clone(), idle.clone()], false)
            .unwrap()
            .unwrap()
            .status,
        "ready"
    );
    assert!(completed_result(&[assistant, idle], true).is_err());
    assert!(parse_result(&format!("Example: {result}"), false).is_err());
    assert!(parse_result("{\"status\":\"ready\"}", false).is_err());
    let mut plan = output();
    plan["selection"] = json!({"model":"fixture","mode":"build","reasoning":null});
    assert!(parse_result(&format!("```json\n{plan}\n```"), true).is_ok());
}

#[test]
fn a_resumed_turn_ignores_old_results_and_follows_the_message_cursor() {
    let (mut server, commands, replies) = Server::capture();
    let worker = std::thread::spawn(move || {
        for (page, response) in [
            (
                "order=desc",
                json!({"data":[{"type":"idle","outcome":"succeeded"},{"type":"user","id":"msg_old"}]}),
            ),
            (
                "order=desc",
                json!({"data":[{"type":"idle","outcome":"succeeded"},{"type":"assistant","id":"msg_answer"}],"cursor":{"next":"older"}}),
            ),
            (
                "cursor=older",
                json!({"data":[{"type":"user","id":"msg_current"},{"type":"assistant","id":"msg_old_answer"}]}),
            ),
        ] {
            let request = commands.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(request.path.contains(page), "{}", request.path);
            replies
                .send(super::super::Event::Reply(request.id, Ok(response)))
                .unwrap();
        }
    });
    let cancel = AtomicBool::new(false);
    assert!(
        turn_messages(&mut server, "ses_test", "msg_current", &cancel)
            .unwrap()
            .is_empty()
    );
    let messages = turn_messages(&mut server, "ses_test", "msg_current", &cancel).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["id"], "msg_answer");
    worker.join().unwrap();
}

#[test]
fn native_forms_stop_unattended_work() {
    let form = json!({"sessionID":"ses_job","title":"Deployment","fields":[
        {"key":"platform","title":"Which platform?","description":"Choose a target.",
            "options":[{"label":"Linux","value":"linux"},{"value":"macOS"}]},
        {"key":"deploy","title":"Deploy now?","type":"boolean"}
    ]});
    let event = json!({"type":"form.created","data":{"form":form}});
    assert!(super::super::belongs_to(&event, "ses_job"));
    assert!(!super::super::belongs_to(&event, "ses_other"));
    let expected = "needs_input: Deployment\n- Which platform?\n  Choose a target.\n  - Linux\n  - macOS\n- Deploy now?\n  - Yes\n  - No";
    assert_eq!(check_input(&event).unwrap_err(), expected);

    let (mut server, commands, replies) = Server::capture();
    let worker = std::thread::spawn(move || {
        for (path, response) in [
            ("/api/session/ses_job/permission", json!({"data":[]})),
            ("/api/session/ses_job/form", json!({"data":[form]})),
        ] {
            let request = commands.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(request.path, path);
            replies
                .send(super::super::Event::Reply(request.id, Ok(response)))
                .unwrap();
        }
    });
    let result = run_turn(
        &mut server,
        "ses_job",
        "msg_current",
        false,
        &Default::default(),
        &mut |_| Ok(()),
    );
    worker.join().unwrap();
    assert_eq!(result.unwrap_err(), expected);
}

#[test]
fn cancellation_removes_only_the_accepted_prompt_and_interrupts_its_session() {
    let (mut server, commands, replies) = Server::capture();
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker_cancel = &cancel;
        let worker = scope.spawn(move || {
            for (method, path, response) in [
                ("POST", "/api/session", json!({"data":{"id":"ses_job"}})),
                (
                    "POST",
                    "/session/ses_job/prompt_async",
                    json!({"data":{"id":"msg_current"}}),
                ),
                (
                    "POST",
                    "/session/ses_job/abort",
                    json!({"interrupted":true}),
                ),
            ] {
                let request = commands.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(request.method, method);
                assert_eq!(request.path, path);
                if path.ends_with("prompt_async") {
                    worker_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                if path.ends_with("abort") {
                    assert_eq!(request.body.unwrap(), json!({"prompt":"msg_current"}));
                }
                replies
                    .send(super::super::Event::Reply(request.id, Ok(response)))
                    .unwrap();
            }
        });
        let input = AgentWorkerInput {
            settings: Value::Null,
            resume: None,
            session_name: None,
            directory: "/workspace".into(),
            writable_roots: vec![],
            skill: "/workspace/SKILL.md".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "Fixture".into(),
            },
        };
        let result = run_session(
            &mut server,
            Path::new("/workspace"),
            &input,
            &cancel,
            |_| Ok(()),
        );
        assert_eq!(result.unwrap_err(), "OpenCode session cancelled");
        worker.join().unwrap();
    });
}
