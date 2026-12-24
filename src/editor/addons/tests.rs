use super::super::tests::test_app;
use serde_json::json;

#[test]
fn addon_settings_preserve_state_and_are_saved_per_workspace() {
    let root = tempfile::tempdir().unwrap();
    let mut app = test_app();
    app.settings.workspace = Some(root.path().join("workspace-a"));
    app.settings_path = root.path().join("a/settings.toml");
    app.settings.addon_state.insert(
        "opencode".into(),
        json!({"autostart":false,"sessions":{"a":"session-a"}}),
    );
    app.settings
        .addon_state
        .insert("other".into(), json!({"keep":true}));
    app.save_addon_settings(
        "opencode",
        [("binary_path".into(), " /opt/custom tools/opencode ".into())].into(),
    )
    .unwrap();
    app.save_addon_settings(
        "codex",
        [("launch_security".into(), "workspace-write".into())].into(),
    )
    .unwrap();
    let read = || -> crate::settings::Settings {
        toml::from_str(&std::fs::read_to_string(&app.settings_path).unwrap()).unwrap()
    };
    let loaded = read();
    assert_eq!(
        loaded.addon_state["opencode"]["binary_path"],
        "/opt/custom tools/opencode"
    );
    assert_eq!(loaded.addon_state["opencode"]["autostart"], false);
    assert_eq!(loaded.addon_state["opencode"]["sessions"]["a"], "session-a");
    assert_eq!(loaded.addon_state["other"]["keep"], true);
    assert_eq!(
        loaded.addon_state["codex"]["launch_security"],
        "workspace-write"
    );
    // Saving another workspace leaves the first workspace's path intact.
    app.settings.workspace = Some(root.path().join("workspace-b"));
    app.settings_path = root.path().join("b/settings.toml");
    app.settings.addon_state.clear();
    app.save_addon_settings(
        "opencode",
        [("binary_path".into(), "/container/bin/opencode".into())].into(),
    )
    .unwrap();
    app.save_addon_settings(
        "codex",
        [("launch_security".into(), "no-approvals".into())].into(),
    )
    .unwrap();
    app.save_addon_settings("codex", [("launch_security".into(), String::new())].into())
        .unwrap();
    let b: crate::settings::Settings =
        toml::from_str(&std::fs::read_to_string(&app.settings_path).unwrap()).unwrap();
    assert!(b.addon_state["codex"].get("launch_security").is_none());
    let a: crate::settings::Settings =
        toml::from_str(&std::fs::read_to_string(root.path().join("a/settings.toml")).unwrap())
            .unwrap();
    assert_eq!(
        a.addon_state["opencode"]["binary_path"],
        "/opt/custom tools/opencode"
    );
    assert_eq!(a.addon_state["codex"]["launch_security"], "workspace-write");
    app.save_addon_settings("opencode", [("binary_path".into(), " ".into())].into())
        .unwrap();
    assert!(
        app.settings.addon_state["opencode"]
            .get("binary_path")
            .is_none()
    );
}

#[test]
fn agent_addon_parallelism_requires_and_persists_a_positive_integer() {
    let root = tempfile::tempdir().unwrap();
    let mut app = test_app();
    app.settings.workspace = Some(root.path().into());
    app.settings_path = root.path().join("settings.toml");
    app.settings
        .addon_state
        .insert("agents".into(), json!({"harness":"codex"}));
    let values = |value: &str| [("max_parallel_tasks".into(), value.into())].into();
    app.save_addon_settings("agents", values(" 3 ")).unwrap();
    for invalid in ["", "0", "-1", "1.5"] {
        assert!(app.save_addon_settings("agents", values(invalid)).is_err());
    }
    let saved: crate::settings::Settings =
        toml::from_str(&std::fs::read_to_string(&app.settings_path).unwrap()).unwrap();
    assert_eq!(
        saved.addon_state["agents"],
        json!({"harness":"codex","max_parallel_tasks":"3"})
    );
    assert_eq!(
        app.settings.addon_state["agents"],
        saved.addon_state["agents"]
    );
}

#[test]
fn failed_addon_settings_save_rolls_back_state_and_requires_a_workspace() {
    let root = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let values = || [("binary_path".into(), "/new/opencode".into())].into();
    assert!(
        app.save_addon_settings("opencode", values())
            .unwrap_err()
            .contains("workspace")
    );
    app.settings.workspace = Some(root.path().into());
    let blocker = root.path().join("file");
    std::fs::write(&blocker, "not a directory").unwrap();
    app.settings_path = blocker.join("settings.toml");
    assert!(app.save_addon_settings("opencode", values()).is_err());
    assert!(!app.settings.addon_state.contains_key("opencode"));
    app.settings.addon_state.insert(
        "opencode".into(),
        json!({"binary_path":"/old/opencode","autostart":false}),
    );
    let previous = app.settings.addon_state.clone();
    assert!(
        app.save_addon_settings("opencode", values())
            .unwrap_err()
            .contains("Cannot save addon settings")
    );
    assert_eq!(app.settings.addon_state, previous);
}

#[test]
fn addon_log_levels_save_per_editor_without_a_workspace_and_roll_back_on_failure() {
    let root = tempfile::tempdir().unwrap();
    let mut app = test_app();
    app.log_preferences_path = root.path().join("logging.toml");
    assert!(app.settings.workspace.is_none());

    app.save_addon_log_level("codex", Some(crate::logging::Level::Debug))
        .unwrap();
    let loaded = crate::logging::config::load(&app.log_preferences_path);
    assert_eq!(
        loaded.addons.get("codex"),
        Some(&crate::logging::Level::Debug)
    );
    assert_eq!(app.log_preferences, loaded);

    app.save_addon_log_level("codex", None).unwrap();
    let loaded = crate::logging::config::load(&app.log_preferences_path);
    assert!(!loaded.addons.contains_key("codex"));
    assert_eq!(app.log_preferences, loaded);

    let blocker = root.path().join("blocker");
    std::fs::write(&blocker, "not a directory").unwrap();
    app.log_preferences_path = blocker.join("logging.toml");
    app.log_preferences
        .addons
        .insert("opencode".into(), crate::logging::Level::Trace);
    let previous = app.log_preferences.clone();
    assert!(
        app.save_addon_log_level("opencode", Some(crate::logging::Level::Error))
            .unwrap_err()
            .contains("Cannot save addon log level")
    );
    assert_eq!(app.log_preferences, previous);
}
