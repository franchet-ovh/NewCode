use super::*;
#[test]
fn session_failure_reports_provider_message() {
    let error = json!({"name":"APIError","data":{"message":"Provider rejected the credentials"}});
    let event = json!({"type":"session.error","properties":{"error":error}});
    assert_eq!(
        check_input(&event).unwrap_err(),
        "Provider rejected the credentials"
    );
    let messages = json!([{"info":{"role":"assistant","error":error}}]);
    assert_eq!(
        result(&messages).unwrap_err(),
        "Provider rejected the credentials"
    );
}

#[test]
fn background_requests_ignore_questions_from_other_sessions() {
    let (mut server, requests, events) = Server::capture();
    let server_thread = std::thread::spawn(move || {
        for (path, response) in [
            ("/session/background/message", Ok(json!([]))),
            ("/session/background/prompt_async", Ok(Value::Null)),
            ("/permission", Err("OpenCode HTTP 404 Not Found".into())),
            ("/question", Ok(json!([]))),
        ] {
            let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(request.path, path);
            if path == "/session/background/message" {
                events
                    .send(Event::Data(json!({
                        "type":"question.asked","properties":{
                            "sessionID":"foreground","questions":[{"question":"Foreground?"}]
                        }
                    })))
                    .unwrap();
            }
            if path == "/question" {
                events.send(Event::Data(json!({
                    "type":"question.asked","properties":{
                        "sessionID":"background","questions":[{"question":"Retry after HTTP 404?"}]
                    }
                }))).unwrap();
            }
            events.send(Event::Reply(request.id, response)).unwrap();
        }
    });
    let result = run_turn(
        &mut server,
        "background",
        json!({}),
        &Default::default(),
        &mut |_| Ok(()),
    );
    assert_eq!(result.unwrap_err(), "needs_input: - Retry after HTTP 404?");
    server_thread.join().unwrap();
}

#[test]
fn adapter_uses_shared_schema_and_maps_provider_choices() {
    let input = AgentWorkerInput {
        session_name: None,
        settings: Value::Null,
        resume: None,
        directory: "/tmp/job".into(),
        writable_roots: vec![],
        skill: "/tmp/skill".into(),
        session: focus_addon_sdk::AssistantSession {
            selection: focus_addon_sdk::AssistantSelection {
                model: json!(["provider", "model"]).to_string(),
                mode: "build".into(),
                reasoning: Some("high".into()),
            },
            prompt: "Fix issue".into(),
        },
    };
    let body = prompt_body(&input).unwrap();
    assert_eq!(
        body["model"],
        json!({"providerID":"provider","modelID":"model"})
    );
    assert_eq!(body["format"]["schema"], schema());
    assert_eq!(body["variant"], "high");

    let mut input = input;
    input.session.selection.mode = "plan".into();
    let options = session_options(&input, &input.directory);
    let permissions = options["permission"].as_array().unwrap();
    assert!(
        !permissions
            .iter()
            .any(|rule| rule["permission"] == "question")
    );
    for tool in ["edit", "write", "bash", "task"] {
        assert!(permissions.contains(&json!({"permission":tool,"pattern":"*","action":"deny"})));
    }
}
#[test]
fn malformed_results_and_unattended_questions_do_not_publish() {
    assert!(
        result(&json!([{"info":{"role":"assistant","time":{"completed":1},"structured":{"status":"ready"}}}])).is_err()
    );
    assert!(check_input(&json!({"type":"permission.asked"})).is_err());
    for kind in ["question.asked", "question.v2.asked"] {
        let event = json!({"type":kind,"properties":{"questions":[
            {"question":"Which platform?","options":[
                {"label":"Linux","description":"Run in the container"},{"label":"macOS"}
            ]},
            {"question":"Which version?"}
        ]}});
        assert_eq!(
            check_input(&event).unwrap_err(),
            "needs_input: - Which platform?\n  - Linux (Run in the container)\n  - macOS\n- Which version?"
        );
    }
    assert!(result(&json!([{"info":{"role":"assistant","time":{"completed":1},"structured":{"status":"ready","summary":"Done","tests":[],"title":"Fix","body":"Done"}}}])).unwrap().is_some());
}

#[test]
fn completed_usage_is_scoped_to_the_new_prompt_on_resume() {
    let messages = json!([
        {"info":{"id":"old-prompt","role":"user"}},
        {"info":{"id":"old-reply","role":"assistant","parentID":"old-prompt",
            "time":{"completed":1},"tokens":{"input":999,"output":999}}},
        {"info":{"id":"new-prompt","role":"user"}},
        {"info":{"id":"late-reply","role":"assistant","parentID":"old-prompt",
            "time":{"completed":2},"tokens":{"input":900,"output":900}}},
        {"info":{"id":"tool-step","role":"assistant","parentID":"new-prompt",
            "time":{"completed":3},"tokens":{"input":8,"cache":{"read":4,"write":2},"output":0}}},
        {"info":{"id":"running","role":"assistant","parentID":"new-prompt",
            "tokens":{"input":0,"output":0}}},
        {"info":{"id":"no-usage","role":"assistant","parentID":"new-prompt","time":{"completed":4}}}
    ]);
    let mut last = messages.clone();
    last[5]["info"]["time"]["completed"] = json!(5);
    last[5]["info"]["structured"] = json!({
        "status":"ready","summary":"Done","tests":[],"title":"Fix","body":"Done"
    });
    let old_messages = json!([messages[0], messages[1]]);
    let (mut server, requests, replies) = Server::capture();
    let scripted = std::thread::spawn(move || {
        for (path, response) in [
            ("/session/background/message", old_messages),
            ("/session/background/prompt_async", Value::Null),
            ("/permission", json!([])),
            ("/question", json!([])),
            ("/session/background/message", messages),
            ("/permission", json!([])),
            ("/question", json!([])),
            ("/session/background/message", last),
        ] {
            let request = requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(request.path, path);
            replies
                .send(Event::Reply(request.id, Ok(response)))
                .unwrap();
        }
    });
    let mut events = Vec::new();
    run_turn(
        &mut server,
        "background",
        json!({}),
        &Default::default(),
        &mut |event| {
            events.push(event);
            Ok(())
        },
    )
    .unwrap();
    scripted.join().unwrap();

    let usage: Vec<_> = events
        .iter()
        .filter_map(|event| event.usage.as_ref())
        .collect();
    assert_eq!(usage.len(), 3);
    assert_eq!(usage[0].id.as_deref(), Some("tool-step"));
    assert_eq!(usage[0].tokens.input_tokens, Some(14));
    assert_eq!(usage[0].tokens.output_tokens, Some(0));
    assert_eq!(usage[1].id.as_deref(), Some("no-usage"));
    assert_eq!(usage[1].tokens, AgentTokenUsage::default());
    assert_eq!(usage[2].id.as_deref(), Some("running"));
    assert_eq!(
        events.last().unwrap().result.as_ref().unwrap().status,
        "ready"
    );
}
