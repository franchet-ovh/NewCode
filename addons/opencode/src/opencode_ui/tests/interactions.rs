use super::*;
fn frame(ui: &mut OpenCodeUi, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    crate::test_frame(
        ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(200.0, 750.0),
            )),
            events,
            ..Default::default()
        },
        |root| {
            egui::CentralPanel::default().show(root, |panel| ui.show(panel, ctx));
        },
    )
}
fn click(ui: &mut OpenCodeUi, ctx: &egui::Context, label: &str) {
    let output = frame(ui, ctx, vec![]);
    let pos = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::epaint::Shape::Text(text) if text.galley.job.text == label => {
                let center = text.pos + text.galley.size() * 0.5;
                shape.clip_rect.contains(center).then_some(center)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("Missing button {label}"));
    for pressed in [true, false] {
        frame(
            ui,
            ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
}
#[test]
fn command_permissions_are_visible_above_a_long_transcript_in_a_narrow_panel() {
    let ctx = egui::Context::default();
    let (mut ui, rx, tx) = connected();
    for index in 0..30 {
        ui.merge_message(
            json!({"id":index.to_string(),"role":"user"}),
            vec![json!({"id":"part","type":"text","text":"Earlier conversation"})],
        );
    }
    for _ in 0..3 {
        frame(&mut ui, &ctx, vec![]);
    }

    ui.event(json!({"type":"permission.v2.asked","data":{
        "sessionID":"other","id":"per_approve","action":"bash","resources":["other-session.sh"]
    }}));
    let long_pattern = "./scripts/run-checks.sh ".repeat(40);
    for (id, label, decision, v2) in [
        ("per_approve", "Allow once", "once", false),
        ("per_always", "Always allow", "always", true),
        ("per_deny", "Deny", "reject", true),
    ] {
        let command = "./scripts/run-checks.sh --with-a-long-option";
        let event = if v2 {
            json!({"type":"permission.v2.asked","data":{
                "sessionID":"session1","id":id,"action":"bash","resources":[long_pattern],
                "metadata":{"command":command}
            }})
        } else {
            json!({"type":"permission.asked","properties":{
                "sessionID":"session1","id":id,"permission":"bash","patterns":[long_pattern],
                "metadata":{"command":command}
            }})
        };
        tx.send(crate::opencode_server::Event::Data(event.clone()))
            .unwrap();
        ui.process_events(); // No rendering while the panel is hidden.
        assert_eq!(ui.state(), "Waiting for you");
        let output = frame(&mut ui, &ctx, vec![]);
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::epaint::Shape::Text(text)
                if text.galley.job.text == command
                && text.galley.rows.len() > 1
                && shape.clip_rect.contains(text.pos + text.galley.size() * 0.5))
        }));
        assert!(!output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::epaint::Shape::Text(text)
                if text.galley.job.text == "other-session.sh")
        }));
        click(&mut ui, &ctx, label);
        let request = rx.try_recv().unwrap();
        let prefix = if v2 { "/api/session/session1" } else { "" };
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, format!("{prefix}/permission/{id}/reply"));
        assert_eq!(request.body.unwrap(), json!({"reply":decision}));

        click(&mut ui, &ctx, label);
        assert!(rx.try_recv().is_err());
        ui.reply(
            request.id,
            Ok(if v2 { Value::Null } else { Value::Bool(true) }),
        );
        ui.event(event);
        assert!(!ui.has_permissions());
    }
}

#[test]
fn question_buttons_use_the_matching_protocol_path() {
    let ctx = egui::Context::default();
    let (mut ui, rx, _) = connected();
    ui.questions.push(json!({"id":"q","_v2":true,"sessionID":"session1","questions":[{"header":"Choose","question":"Choose a color","options":[{"label":"Blue","description":"A color"}],"multiple":false}]}));
    click(&mut ui, &ctx, "Blue");
    click(&mut ui, &ctx, "Submit answer");
    let request = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
    assert_eq!(request.path, "/api/session/session1/question/q/reply");
    assert_eq!(request.body.unwrap()["answers"], json!([["Blue"]]));
    ui.reply(request.id, Ok(Value::Bool(true)));
    assert!(ui.questions.is_empty());
    assert_eq!(ui.current_answers().len(), 1);
}
#[test]
fn composer_cycles_agents_and_ctrl_enter_submits_once() {
    let ctx = egui::Context::default();
    let (mut ui, rx, _) = connected();
    ui.input = "hello".into();
    let mut id = egui::Id::NULL;
    let draw = |ui: &mut OpenCodeUi, events: Vec<egui::Event>, id: &mut egui::Id| {
        let _ = crate::test_frame(
            &ctx,
            egui::RawInput {
                events,
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |panel| {
                    *id = panel.make_persistent_id("opencode_composer");
                    ui.composer(panel);
                });
            },
        );
    };
    draw(&mut ui, vec![], &mut id);
    ctx.memory_mut(|m| m.request_focus(id));
    draw(&mut ui, vec![], &mut id);
    let key = |key, modifiers| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    };
    draw(
        &mut ui,
        vec![key(egui::Key::Tab, egui::Modifiers::NONE)],
        &mut id,
    );
    assert_eq!(ui.agent, "build");
    draw(
        &mut ui,
        vec![key(egui::Key::Tab, egui::Modifiers::SHIFT)],
        &mut id,
    );
    assert_eq!(ui.agent, "plan");
    draw(
        &mut ui,
        vec![key(egui::Key::Enter, egui::Modifiers::CTRL)],
        &mut id,
    );
    let request = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
    assert_eq!(request.body.unwrap()["parts"][0]["text"], "hello");
    draw(&mut ui, vec![], &mut id);
    assert!(rx.try_recv().is_err());
    ui.reply(request.id, Ok(Value::Null));
    assert!(ui.input.is_empty());
}
#[test]
fn go_button_selects_build_and_preserves_unsent_draft() {
    let ctx = egui::Context::default();
    let (mut ui, rx, _) = connected();
    ui.input = "draft".into();
    ui.merge_message(
        json!({"id":"plan","role":"assistant","agent":"plan","time":{"created":1,"completed":2}}),
        vec![json!({"id":"text","type":"text","text":"A completed plan"})],
    );
    click(&mut ui, &ctx, "Go");
    let request = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
    assert_eq!(request.body.unwrap()["agent"], "build");
    assert_eq!(ui.input, "draft");
}

#[test]
fn legacy_answer_retries_then_stays_between_the_tool_and_later_reply() {
    let ctx = egui::Context::default();
    ctx.all_styles_mut(|style| style.animation_time = 0.0);
    let (mut ui, rx, _) = connected();
    ui.merge_message(
        json!({"id":"first","role":"assistant","time":{"created":1}}),
        vec![
            json!({"id":"intro","type":"text","text":"Earlier transcript"}),
            json!({"id":"tool","type":"tool","tool":"question","callID":"call"}),
        ],
    );
    let asked = json!({"type":"question.asked","properties":{
        "sessionID":"session1","id":"q","tool":{"messageID":"first","callID":"call"},
        "questions":[{"header":"Color choice","question":"Which color?","options":[{"label":"Blue"}]}]
    }});
    ui.event(asked.clone());

    let y = |output: &egui::FullOutput, label: &str| {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::epaint::Shape::Text(text) if text.galley.job.text == label => Some(text.pos.y),
            _ => None,
        })
    };
    let output = frame(&mut ui, &ctx, vec![]);
    assert!(y(&output, "Earlier transcript").unwrap() < y(&output, "Which color?").unwrap());
    assert!(y(&output, "Which color?").unwrap() > 450.0);
    click(&mut ui, &ctx, "Blue");
    click(&mut ui, &ctx, "Submit answer");
    let request = rx.try_recv().unwrap();
    assert_eq!(request.path, "/question/q/reply");
    ui.reply(request.id, Err("request failed".into()));
    assert!(ui.current_answers().is_empty());
    click(&mut ui, &ctx, "Submit answer");
    let retry = rx.try_recv().unwrap();
    assert_eq!(request.body, retry.body);

    ui.event(
        json!({"type":"question.replied","properties":{"sessionID":"session1","requestID":"q"}}),
    );
    assert!(ui.questions.is_empty());
    assert_eq!(ui.current_answers().len(), 1);
    ui.reply(retry.id, Ok(Value::Bool(true)));
    ui.event(asked.clone());
    assert!(ui.questions.is_empty());
    assert_eq!(ui.current_answers().len(), 1);
    ui.merge_message(
        json!({"id":"later","role":"assistant","time":{"created":2}}),
        vec![json!({"id":"reply","type":"text","text":"Later reply"})],
    );
    let output = frame(&mut ui, &ctx, vec![]);
    assert!(y(&output, "Color choice").unwrap() < y(&output, "Later reply").unwrap());
    assert!(y(&output, "Which color?").is_none());
    assert!(y(&output, "Submit answer").is_none());
    click(&mut ui, &ctx, "Color choice");
    let output = frame(&mut ui, &ctx, vec![]);
    assert!(y(&output, "Which color?").is_some());
    assert!(y(&output, "Blue").is_some());
    assert!(y(&output, "Submit answer").is_none());

    ui.select_session(Some("other".into()));
    assert!(ui.current_answers().is_empty());
    ui.event(
        json!({"type":"question.asked","properties":{"sessionID":"other","id":"q","questions":[]}}),
    );
    assert_eq!(ui.questions.len(), 1);
    ui.event(
        json!({"type":"question.rejected","properties":{"sessionID":"other","requestID":"q"}}),
    );
    assert!(ui.current_answers().is_empty());
    ui.select_session(Some("session1".into()));
    assert_eq!(ui.current_answers().len(), 1);
}

#[test]
fn v2_form_answer_survives_refresh_and_dismissal_creates_no_entry() {
    let ctx = egui::Context::default();
    let (mut ui, _, _) = connected();
    let (server, rx, _tx) = Server::capture_as(Protocol::V2);
    ui.server = Some(server);
    let form = json!({"id":"form","sessionID":"session1","title":"Deployment",
        "fields":[{"key":"confirm","title":"Continue?","type":"boolean","required":true}]});
    ui.questions.push(form.clone());
    ui.merge_message(
        json!({"id":"before","role":"assistant","time":{"created":1}}),
        vec![],
    );
    click(&mut ui, &ctx, "Yes");
    click(&mut ui, &ctx, "Submit answer");
    let request = rx.try_recv().unwrap();
    assert_eq!(request.path, "/api/session/session1/form/form/reply");
    assert_eq!(request.body, Some(json!({"answer":{"confirm":true}})));

    ui.request(
        Operation::Questions,
        "GET",
        "/api/session/session1/form".into(),
        None,
    );
    ui.reply(rx.try_recv().unwrap().id, Ok(json!({"data":[]})));
    assert!(ui.questions.is_empty());
    ui.merge_message(
        json!({"id":"after","role":"assistant","time":{"created":2}}),
        vec![],
    );
    ui.event(json!({"type":"form.replied","data":{"form":form}}));
    let refresh = rx.try_recv().unwrap();
    assert_eq!(ui.current_answers().len(), 1);
    ui.reply(request.id, Ok(Value::Null));
    ui.reply(refresh.id, Ok(json!({"data":[form]})));
    assert!(ui.questions.is_empty());
    assert_eq!(ui.current_answers().len(), 1);
    assert_eq!(ui.current_answers()[0].position(&ui.messages), (1, None));

    ui.questions
        .push(json!({"id":"dismiss","sessionID":"session1","title":"Another form","fields":[]}));
    click(&mut ui, &ctx, "Dismiss");
    let dismiss = rx.try_recv().unwrap();
    assert_eq!(dismiss.method, "DELETE");
    ui.reply(dismiss.id, Ok(Value::Null));
    assert!(ui.questions.is_empty());
    assert_eq!(ui.current_answers().len(), 1);
}
