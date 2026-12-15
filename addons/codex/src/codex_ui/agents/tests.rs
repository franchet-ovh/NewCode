use super::*;
use std::time::Duration;

#[test]
fn recovery_requires_reported_quota_and_an_idle_thread() {
    use AgentRecoveryStatus::*;
    assert_eq!(quota_status(&json!({})), QuotaUnknown);
    assert_eq!(
        quota_status(&json!({
            "rateLimits": {"primary": {"usedPercent": 50}, "secondary": {"usedPercent": 100}}
        })),
        QuotaDepleted
    );
    assert_eq!(
        quota_status(&json!({
            "rateLimits": {"primary": {"usedPercent": 50}, "secondary": null}
        })),
        Ready
    );
    assert_eq!(
        quota_status(&json!({
            "rateLimitsByLimitId": {"codex": {"primary": {"usedPercent": 10}},
                "other": {"secondary": {"usedPercent": 100}}}
        })),
        QuotaDepleted
    );
    assert_eq!(
        thread_status(&json!({"thread": {"status": {"type": "active"}}})),
        SessionBusy
    );
    assert_eq!(
        thread_status(&json!({"thread": {"turns":[{"status":"inProgress"}]}})),
        SessionBusy
    );
    assert_eq!(
        thread_status(&json!({"thread": {"status": {"type": "idle"}}})),
        Ready
    );
    assert_eq!(thread_status(&json!({})), SessionUnknown);
}

fn start_command(mode: &str) -> AgentSessionCommand {
    AgentSessionCommand::Start {
        cwd: "/worktree".into(),
        input: Box::new(AgentWorkerInput {
            settings: Value::Null,
            resume: None,
            session_name: Some("#164 [open] Name new sessions".into()),
            directory: "/job".into(),
            writable_roots: vec!["/git".into()],
            skill: "/job/SKILL.md".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: focus_addon_sdk::AssistantSelection {
                    mode: mode.into(),
                    ..Default::default()
                },
                prompt: "Fix issue".into(),
            },
        }),
        skill_text: None,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn namespace_failure_stops_planning_before_opening_a_thread() {
    let (server, requests) = AppServer::capture_requests();
    let mut ui = CodexUi {
        server: Some(server),
        launch_security: LaunchSecurity::FullAccess,
        ..Default::default()
    };
    let ctx = egui::Context::default();
    ui.agent_session(
        "job".into(),
        start_command("plan"),
        Path::new("/job"),
        None,
        &ctx,
    )
    .unwrap();
    let check = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(check["method"], "command/exec");
    assert_eq!(check["params"]["sandboxPolicy"], json!({"type":"readOnly"}));
    let failure = "bwrap: Creating new namespace failed: Permission denied";
    assert!(
        ui.handle_agent_event(&json!({"id":check["id"], "result":{"exitCode":1,"stderr":failure}}))
    );
    let update = ui
        .agent_session(
            "job".into(),
            AgentSessionCommand::Poll,
            Path::new("/job"),
            None,
            &ctx,
        )
        .unwrap();
    assert_eq!(
        update.finished,
        Some(Err(format!("Codex sandbox check failed: {failure}")))
    );
    assert_eq!(update.events[0].diagnostic.as_deref(), Some(failure));
    assert!(requests.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn background_turn_uses_the_connected_server_and_only_interrupts_its_own_turn() {
    let (server, requests) = AppServer::capture_requests();
    let mut ui = CodexUi {
        server: Some(server),
        thread_id: Some("foreground".into()),
        turn_id: Some("foreground-turn".into()),
        ..Default::default()
    };
    let receive = || requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let command = start_command("build");
    let ctx = egui::Context::default();
    ui.agent_session("job".into(), command, Path::new("/job"), None, &ctx)
        .unwrap();
    if cfg!(target_os = "linux") {
        let check = receive();
        assert_eq!(check["method"], "command/exec");
        assert_eq!(check["params"]["sandboxPolicy"]["type"], "workspaceWrite");
        assert!(ui.handle_agent_event(&json!({"id":check["id"],"result":{"exitCode":0}})));
    }
    let open = receive();
    assert_eq!(open["method"], "thread/start");
    assert_eq!(open["params"]["cwd"], "/worktree");
    assert!(
        ui.handle_agent_event(&json!({"id":open["id"],"result":{"thread":{"id":"background"}}}))
    );
    let name = receive();
    assert_eq!(name["method"], "thread/name/set");
    assert_eq!(
        name["params"],
        json!({"threadId":"background","name":"#164 [open] Name new sessions"})
    );
    assert!(ui.handle_agent_event(&json!({"id":name["id"],"result":{}})));
    let start = receive();
    assert_eq!(start["method"], "turn/start");
    assert_eq!(start["params"]["threadId"], "background");
    assert_eq!(
        start["params"]["sandboxPolicy"]["writableRoots"],
        json!(["/git"])
    );
    assert_eq!(start["params"]["outputSchema"], schema());
    assert!(
        !ui.handle_agent_event(
            &json!({"method":"turn/started","params":{"threadId":"foreground"}})
        )
    );
    assert!(
        ui.handle_agent_event(
            &json!({"id":start["id"],"result":{"turn":{"id":"background-turn"}}})
        )
    );
    for turn in ["old-turn", "background-turn"] {
        assert!(ui.handle_agent_event(&json!({
            "method":"thread/tokenUsage/updated",
            "params":{"threadId":"background","turnId":turn,"tokenUsage":{
                "total":{"inputTokens":15,"outputTokens":5},
                "last":{"inputTokens":8,"outputTokens":0}
            }}
        })));
    }
    let update = ui
        .agent_session(
            "job".into(),
            AgentSessionCommand::Poll,
            Path::new("/job"),
            None,
            &ctx,
        )
        .unwrap();
    assert_eq!(update.events[0].session_id.as_deref(), Some("background"));
    let usage = update.events[1].usage.as_ref().unwrap();
    assert_eq!(usage.id.as_deref(), Some("background-turn"));
    assert_eq!(usage.tokens.input_tokens, Some(8));
    assert_eq!(usage.tokens.output_tokens, Some(0));
    assert_eq!(update.events.len(), 2);
    ui.agent_session(
        "job".into(),
        AgentSessionCommand::Cancel,
        Path::new("/job"),
        None,
        &ctx,
    )
    .unwrap();
    let interrupt = receive();
    assert_eq!(interrupt["method"], "turn/interrupt");
    assert_eq!(
        interrupt["params"],
        json!({"threadId":"background","turnId":"background-turn"})
    );
    assert_eq!(ui.thread_id.as_deref(), Some("foreground"));
    assert_eq!(ui.turn_id.as_deref(), Some("foreground-turn"));
}
