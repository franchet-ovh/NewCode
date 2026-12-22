use super::*;
use serde_json::json;
#[test]
fn snapshots_are_scoped_and_legacy_session_files_are_preserved() {
    let root = tempfile::tempdir().unwrap();
    let mut context = Context {
        generation: 7,
        workspace: Some(root.path().join("workspace")),
        storage: root.path().into(),
        ..Default::default()
    };
    let legacy =
        json!({context.workspace.as_ref().unwrap().to_string_lossy().as_ref(): "session-a"});
    std::fs::write(
        context.storage.join("sessions.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    assert_eq!(load(&context), json!({"session":"session-a"}));
    let host_path = path(&context);
    accept(
        &host_path,
        7,
        &Message::notification(
            "state.changed",
            json!({"generation":6,"state":{"draft":"stale"}}),
        ),
    )
    .unwrap();
    assert!(!host_path.exists());
    accept(
        &host_path,
        7,
        &Message::notification(
            "state.changed",
            json!({"generation":7,"state":{"draft":"saved","session":"session-b"}}),
        ),
    )
    .unwrap();
    assert_eq!(load(&context)["draft"], "saved");
    context.runtime = Some(focus_addon_sdk::Runtime {
        host_workspace: root.path().into(),
        container_id: "first".into(),
        workspace_folder: "/workspace".into(),
        remote_user: None,
        workspace_storage: None,
    });
    let container_path = path(&context);
    assert_ne!(host_path, container_path);
    context.runtime.as_mut().unwrap().container_id = "replacement".into();
    assert_eq!(container_path, path(&context));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(context.storage.join("sessions.json")).unwrap()
        )
        .unwrap(),
        legacy
    );
}
