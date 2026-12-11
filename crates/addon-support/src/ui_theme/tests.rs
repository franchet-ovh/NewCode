use super::*;

#[test]
fn older_theme_metrics_receive_layout_defaults() {
    let metrics: Metrics = serde_json::from_value(serde_json::json!({
        "activity_width": 48.0, "tab_height": 34.0, "toolbar_height": 42.0,
        "status_height": 25.0, "message_border_width": 2.0,
    }))
    .unwrap();
    assert_eq!(metrics.activity_width, 48.0);
    assert_eq!(metrics.editor_line_height, 21.0);
    assert_eq!(metrics.editor_gutter_width, 42.0);
    assert_eq!(metrics.tree_row_height, 26.0);
}

#[test]
fn icon_button_supports_keyboard_activation_and_disabled_state() {
    let ctx = egui::Context::default();
    apply(&ctx);
    let mut button_id = egui::Id::NULL;
    let mut clicked = false;
    let mut frame = |enabled: bool, events: Vec<egui::Event>| {
        let _ = crate::test_frame(
            &ctx,
            egui::RawInput {
                events,
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let response = ui
                        .add_enabled_ui(enabled, |ui| {
                            action_button(ui, Icon::Save, "Save", ButtonRole::Primary)
                        })
                        .inner;
                    button_id = response.id;
                    clicked = response.clicked();
                });
            },
        );
        (button_id, clicked)
    };
    let (id, _) = frame(true, vec![]);
    ctx.memory_mut(|m| m.request_focus(id));
    let enter = || egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    assert!(
        frame(true, vec![enter()]).1,
        "Custom icon buttons must remain keyboard-accessible"
    );
    assert!(
        !frame(false, vec![enter()]).1,
        "Disabled actions must not activate"
    );
}
