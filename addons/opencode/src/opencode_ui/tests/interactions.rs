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
