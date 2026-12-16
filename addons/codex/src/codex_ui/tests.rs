mod issue;
mod plan;
mod reasoning;

use super::{
    CodexUi,
    catalog::{resolve_effort, startup_mode},
    messages::{Message, history_message},
    usage::usage_title,
};
use crate::ui_theme as theme;
use serde_json::{Value, json};

#[test]
fn thinking_levels_follow_model_capabilities() {
    let model = json!({"defaultReasoningEffort":"medium","supportedReasoningEfforts":[{"reasoningEffort":"medium"},{"reasoningEffort":"high"}]});
    assert_eq!(
        resolve_effort(Some(&model), Some("high")),
        Some("high".into())
    );
    assert_eq!(
        resolve_effort(Some(&model), Some("low")),
        Some("medium".into())
    );
    assert_eq!(resolve_effort(Some(&model), None), Some("medium".into()));
    assert_eq!(
        resolve_effort(Some(&json!({"supportedReasoningEfforts":[]})), Some("high")),
        None
    );
}

#[test]
fn startup_prefers_plan_then_first_available_mode() {
    let agent = json!({"name":"Agent","mode":"default"});
    let plan = json!({"name":"Plan","mode":"plan"});
    assert_eq!(startup_mode(&[agent.clone(), plan.clone()]), Some(plan));
    assert_eq!(
        startup_mode(&[agent.clone(), json!({"mode":"other"})]),
        Some(agent)
    );
    assert_eq!(startup_mode(&[]), None);
}

#[test]
fn long_messages_fit_narrow_panel() {
    let ctx = egui::Context::default();
    theme::apply(&ctx);
    ctx.style_mut_of(egui::Theme::Light, |style| {
        style.spacing.interact_size = egui::Vec2::splat(34.0);
        style.spacing.item_spacing = egui::Vec2::splat(8.0);
        style.spacing.button_padding = egui::vec2(10.0, 7.0);
        for (kind, size) in [
            (egui::TextStyle::Body, 14.0),
            (egui::TextStyle::Button, 12.0),
            (egui::TextStyle::Small, 11.0),
        ] {
            style
                .text_styles
                .insert(kind, egui::FontId::proportional(size));
        }
    });
    let mut codex = CodexUi {
        model: "long-model-name-".repeat(20),
        ..Default::default()
    };
    codex.messages.push(Message::new(
        "Codex",
        "long/path/without/spaces/".repeat(100),
    ));
    codex
        .messages
        .push(Message::new("Command", "command ".repeat(100)));
    codex.messages.push(Message::new(
        "Proposed plan",
        "A long proposed plan with several steps. ".repeat(60),
    ));
    for size in [
        egui::vec2(260.0, 420.0),
        egui::vec2(390.0, 600.0),
        egui::vec2(700.0, 800.0),
    ] {
        for busy in [false, true] {
            codex.busy = busy;
            for _ in 0..3 {
                let _ = crate::test_frame(
                    &ctx,
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::pos2(1188.0, 150.0),
                            size,
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        codex.show(ui, None, &ctx);
                        assert!(
                            ui.min_rect().right() <= ui.clip_rect().right() + 1.0,
                            "Codex content exceeds panel: {:?}",
                            ui.min_rect()
                        );
                        let composer_id = ui
                            .make_persistent_id("assistant_composer_area")
                            .with("codex_composer");
                        let composer = ctx
                            .data(|data| data.get_temp::<egui::Rect>(composer_id.with("viewport")))
                            .unwrap();
                        assert!(
                            composer.bottom() <= ui.clip_rect().bottom() + 1.0,
                            "Composer hidden below panel: {:?}",
                            composer
                        );
                        let footer = ctx
                            .data(|data| data.get_temp::<egui::Rect>(composer_id.with("footer")))
                            .unwrap();
                        assert!(
                            footer.bottom() <= ui.clip_rect().bottom() + 1.0,
                            "Footer {footer:?} clipped by {:?}",
                            ui.clip_rect()
                        );
                    },
                );
            }
        }
    }
}

#[test]
fn restores_user_and_command_history() {
    let user = history_message(&json!({"type":"userMessage","id":"u1","content":[{"type":"text","text":"Fix this"},{"type":"text","text":"Keep tests"}]})).unwrap();
    assert_eq!(user.text, "Fix this\nKeep tests");
    assert_eq!(user.kind, "You");
    let command = history_message(&json!({"type":"commandExecution","id":"c1","command":"cargo test","aggregatedOutput":"passed"})).unwrap();
    assert_eq!(command.id, "c1");
    assert_eq!(command.output, "passed");
    assert!(history_message(&json!({"type":"unknown"})).is_none());
}

#[test]
fn usage_title_reports_remaining_quota_without_inventing_limits() {
    assert_eq!(
        usage_title(&json!({"rateLimits":{"primary":{"usedPercent":35}}})),
        "Usage / status · 65% remaining"
    );
    assert_eq!(usage_title(&Value::Null), "Usage / status");
}

#[test]
fn routes_streamed_items_without_duplicates_or_cross_thread_updates() {
    let mut codex = CodexUi {
        thread_id: Some("current".into()),
        ..Default::default()
    };
    let notification = |method: &str, mut params: Value| {
        params["threadId"] = json!("current");
        json!({"method":method,"params":params})
    };
    codex.handle_event(
        notification("turn/started", json!({"turn":{"id":"turn1"}})),
        None,
    );
    assert!(codex.busy);
    assert_eq!(codex.turn_id.as_deref(), Some("turn1"));
    codex.handle_event(json!({"method":"item/plan/delta","params":{"threadId":"other","itemId":"p1","delta":"ignore"}}), None);
    assert!(codex.messages.is_empty());
    codex.handle_event(
        notification(
            "item/started",
            json!({"item":{"id":"p1","type":"plan","text":""}}),
        ),
        None,
    );
    codex.handle_event(
        notification(
            "item/plan/delta",
            json!({"itemId":"p1","delta":"Draft plan"}),
        ),
        None,
    );
    assert_eq!(codex.messages[0].text, "Draft plan");
    codex.handle_event(
        notification(
            "item/completed",
            json!({"item":{"id":"p1","type":"plan","text":"Final plan"}}),
        ),
        None,
    );
    assert_eq!(codex.messages.len(), 1);
    assert_eq!(codex.messages[0].text, "Final plan");
    assert!(codex.messages[0].complete);
    codex.handle_event(
        notification(
            "item/reasoning/summaryTextDelta",
            json!({"itemId":"r1","delta":"Summary"}),
        ),
        None,
    );
    codex.handle_event(
        notification(
            "item/completed",
            json!({"item":{"id":"r1","type":"reasoning","summary":[]}}),
        ),
        None,
    );
    assert_eq!(codex.messages[1].text, "Summary");
    codex.handle_event(
        notification(
            "item/started",
            json!({"item":{"id":"skip","type":"unsupported"}}),
        ),
        None,
    );
    assert_eq!(codex.messages.len(), 2);
    codex.handle_event(
        notification(
            "thread/tokenUsage/updated",
            json!({
                "turnId":"turn1",
                "tokenUsage":{
                    "total":{"inputTokens":50,"outputTokens":6},
                    "last":{"inputTokens":12,"outputTokens":0}
                }
            }),
        ),
        None,
    );
    codex.handle_event(
        notification(
            "turn/completed",
            json!({"turn":{"id":"turn1","status":"completed"}}),
        ),
        None,
    );
    assert!(!codex.busy);
    assert!(codex.turn_id.is_none());
    assert_eq!(
        codex.messages.last().unwrap().text,
        "Plan ready · Input tokens: 12 · Output tokens: 0"
    );
}

#[test]
fn routes_responses_requests_and_shutdown_independently() {
    let mut codex = CodexUi::default();
    codex.requests.insert(7, "collaborationMode/list".into());
    let plan = json!({"name":"Plan","mode":"plan"});
    codex.handle_event(
        json!({"id":7,"result":{"data":[{"name":"Default","mode":"default"},plan.clone()]}}),
        None,
    );
    assert_eq!(codex.mode, Some(plan));
    assert!(codex.requests.is_empty());
    codex.handle_event(json!({"id":9,"method":"item/tool/requestUserInput","params":{"questions":[{"id":"choice","question":"Choose one"}]}}), None);
    assert_eq!(codex.pending.len(), 1);
    assert_eq!(codex.pending[0].id, json!(9));
    assert_eq!(codex.pending[0].prompt, "Choose one");
    assert_eq!(codex.pending[0].answer_key.as_deref(), Some("choice"));
    codex.busy = true;
    codex.requests.insert(10, "turn/start".into());
    codex.handle_event(json!({"id":10,"error":{"message":"Rejected"}}), None);
    assert!(!codex.busy);
    assert_eq!(codex.messages.last().unwrap().text, "Rejected");
    let status = codex.status.clone();
    codex.handle_event(json!({"_log":"debug output"}), None);
    assert_eq!(codex.status, status);
    codex.thread_id = Some("current".into());
    codex.turn_id = Some("turn1".into());
    codex.busy = true;
    codex.requests.insert(11, "account/rateLimits/read".into());
    codex.handle_event(json!({"_closed":true}), None);
    assert!(!codex.busy);
    assert!(codex.thread_id.is_none() && codex.turn_id.is_none());
    assert!(codex.pending.is_empty() && codex.requests.is_empty());
}

#[test]
fn resuming_a_session_applies_explicit_launch_security_overrides() {
    use crate::app_server::{AppServer, LaunchSecurity};

    for (mode, sandbox, approvals) in [
        (LaunchSecurity::UseConfig, Value::Null, Value::Null),
        (LaunchSecurity::NoApprovals, Value::Null, json!("never")),
        (
            LaunchSecurity::WorkspaceWrite,
            json!("workspace-write"),
            json!("never"),
        ),
        (
            LaunchSecurity::FullAccess,
            json!("danger-full-access"),
            json!("never"),
        ),
    ] {
        let (server, requests) = AppServer::capture_requests();
        let mut ui = CodexUi {
            server: Some(server),
            launch_security: mode,
            ..Default::default()
        };
        ui.open_thread(None, Some("saved"));
        let request = requests
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert_eq!(request["method"], "thread/resume");
        assert_eq!(request["params"]["threadId"], "saved");
        assert_eq!(request["params"]["sandbox"], sandbox);
        assert_eq!(request["params"]["approvalPolicy"], approvals);
    }
}

#[test]
fn provider_failure_is_inline_once_and_restored_from_history() {
    let notification = |method: &str, params: Value| json!({"method":method,"params":params});
    let mut codex = CodexUi {
        thread_id: Some("current".into()),
        turn_id: Some("turn".into()),
        busy: true,
        ..Default::default()
    };
    let error =
        json!({"message":"Provider unavailable, api_key=credential-value","details":"hidden"});
    for (thread, turn, retry) in [
        ("other", "turn", false),
        ("current", "old-turn", false),
        ("current", "turn", true),
    ] {
        codex.handle_event(
            notification(
                "error",
                json!({
                    "threadId":thread,"turnId":turn,"willRetry":retry,"error":error
                }),
            ),
            None,
        );
        assert!(codex.busy);
        assert!(codex.messages.is_empty());
    }
    let failure = notification(
        "error",
        json!({
            "threadId":"current","turnId":"turn","willRetry":false,"error":error
        }),
    );
    codex.handle_event(failure.clone(), None);
    assert!(!codex.busy);
    assert_eq!(
        codex.messages[0].text,
        "Provider unavailable, api_key=[redacted]"
    );
    let turn = json!({"id":"turn","status":"failed","error":error});
    let completion = notification("turn/completed", json!({"threadId":"current","turn":turn}));
    codex.handle_event(completion.clone(), None);
    codex.handle_event(completion, None);
    codex.handle_event(failure, None);
    assert_eq!(
        codex
            .messages
            .iter()
            .filter(|message| message.kind == "Error")
            .count(),
        1
    );
    assert!(codex.turn_id.is_none());

    codex.turn_id = Some("next-turn".into());
    codex.busy = true;
    codex.handle_event(
        notification(
            "turn/completed",
            json!({
                "threadId":"current","turn":{"id":"next-turn","status":"failed"}
            }),
        ),
        None,
    );
    assert_eq!(codex.messages.last().unwrap().text, "Codex response failed");
    codex.handle_event(
        notification(
            "error",
            json!({
                "threadId":"current","turnId":"next-turn","willRetry":false,"error":error
            }),
        ),
        None,
    );
    assert_eq!(
        codex.messages.last().unwrap().text,
        "Provider unavailable, api_key=[redacted]"
    );

    codex.requests.insert(99, "thread/resume".into());
    codex.handle_event(
        json!({"id":99,"result":{"thread":{
            "id":"current","turns":[turn,{"id":"empty","status":"failed"}]
        }}}),
        None,
    );
    assert_eq!(codex.messages.len(), 2);
    assert_eq!(
        codex.messages[0].text,
        "Provider unavailable, api_key=[redacted]"
    );
    assert_eq!(codex.messages[1].text, "Codex response failed");
}
