use super::*;
#[test]
fn workspace_context_applies_binary_path_to_cached_ui_instances() {
    let ctx = egui::Context::default();
    let mut app = App::default();
    let context = |name: &str, binary: serde_json::Value| Context {
        workspace: Some(PathBuf::from(name)),
        state: serde_json::json!({"autostart":false,"binary_path":binary}),
        ..Default::default()
    };
    app.context(context("first", serde_json::json!("/first/opencode")), &ctx);
    assert_eq!(app.current.test_binary_path(), "/first/opencode");
    app.context(
        context("second", serde_json::json!("/container/opencode")),
        &ctx,
    );
    assert_eq!(app.current.test_binary_path(), "/container/opencode");
    app.context(
        context("first", serde_json::json!("/updated/opencode")),
        &ctx,
    );
    assert_eq!(app.current.test_binary_path(), "/updated/opencode");
    app.context(context("second", serde_json::Value::Null), &ctx);
    assert_eq!(app.current.test_binary_path(), "");
}

#[test]
fn workspace_changes_preserve_drafts_and_hidden_events_update_status() {
    let root = std::env::temp_dir().join(format!(
        "focus-opencode-addon-workspace-{}",
        std::process::id()
    ));
    let ctx = egui::Context::default();
    let mut app = App::default();
    let context = |name: &str| Context {
        workspace: Some(root.join(name)),
        storage: root.join("data"),
        state: serde_json::json!({"autostart":false}),
        ..Default::default()
    };
    app.context(context("first"), &ctx);
    let (ui, _requests, events) = opencode_ui::OpenCodeUi::test_connection();
    app.current = ui;
    events.send(opencode_server::Event::Data(serde_json::json!({"type":"permission.asked","properties":{"id":"permission","sessionID":"session1","permission":"edit"}}))).unwrap();
    app.tick(&ctx);
    assert_eq!(app.state(), "Waiting for you");
    app.context(context("second"), &ctx);
    assert_eq!(app.current.test_draft(), "");
    app.context(context("first"), &ctx);
    assert_eq!(app.current.test_draft(), "OpenCode draft");
    let _ = std::fs::remove_dir_all(root);
}
