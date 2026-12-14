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
        let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        events.send(Event::Data(json!({
            "type":"question.asked","properties":{"sessionID":"foreground","questions":[{"question":"Foreground?"}]}
        }))).unwrap();
        events
            .send(Event::Reply(request.id, Ok(json!([]))))
            .unwrap();
        let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        events.send(Event::Data(json!({
            "type":"question.v2.asked","properties":{"sessionID":"background","questions":[{"question":"Background?"}]}
        }))).unwrap();
        events
            .send(Event::Reply(request.id, Ok(json!([]))))
            .unwrap();
    });
    let path = "/session/background/message".to_owned();
    assert_eq!(
        request(&mut server, "GET", path.clone(), None, Some("background")).unwrap(),
        json!([])
    );
    assert_eq!(
        request(&mut server, "GET", path, None, Some("background")).unwrap_err(),
        "needs_input: - Background?"
    );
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
}
#[test]
fn malformed_results_and_unattended_questions_do_not_publish() {
    assert!(
        result(&json!([{"info":{"role":"assistant","structured":{"status":"ready"}}}])).is_err()
    );
    assert!(check_input(&json!({"type":"permission.asked"})).is_err());
    for kind in ["question.asked", "question.v2.asked"] {
        let event =
            json!({"type":kind,"properties":{"questions":[{"question":"Which platform?"}]}});
        assert_eq!(
            check_input(&event).unwrap_err(),
            "needs_input: - Which platform?"
        );
    }
    assert!(result(&json!([{"info":{"role":"assistant","structured":{"status":"ready","summary":"Done","tests":[],"title":"Fix","body":"Done"}}}])).unwrap().is_some());
}
