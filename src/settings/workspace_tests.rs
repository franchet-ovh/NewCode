use super::*;
#[test]
fn editor_overrides_are_sparse_and_isolated_between_workspaces() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a/settings.toml");
    let b = root.path().join("b/settings.toml");
    let mut settings = Settings::default();
    settings.editor.file_types.insert(
        "rust".into(),
        crate::indentation::Overrides {
            tab_size: Some(6),
            insert_spaces: Some(false),
            ..Default::default()
        },
    );
    write_workspace(&a, &settings).unwrap();
    write_workspace(&b, &Settings::default()).unwrap();
    let loaded_a = load_workspace_file(root.path(), &a).unwrap();
    let loaded_b = load_workspace_file(root.path(), &b).unwrap();
    assert_eq!(loaded_a.editor.file_types["rust"].tab_size, Some(6));
    assert_eq!(
        loaded_a.editor.file_types["rust"].insert_spaces,
        Some(false)
    );
    assert!(loaded_a.editor.file_types["rust"].indent_size.is_none());
    assert!(loaded_b.editor.file_types.is_empty());
}
#[test]
fn plain_launch_has_no_workspace_or_restored_state() {
    let (settings, path) = load_workspace(None).unwrap();
    assert!(settings.workspace.is_none());
    assert!(settings.open_files.is_empty());
    assert!(settings.active_file.is_none());
    assert!(settings.addon_enabled.is_empty());
    assert!(path.as_os_str().is_empty());
}

#[test]
fn workspace_records_restore_independent_tabs_settings_and_addons() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let file_a = a.join("a.txt");
    let file_b = b.join("b.txt");
    std::fs::write(&file_a, "a").unwrap();
    std::fs::write(&file_b, "b").unwrap();
    let config_a = root.path().join("state-a/settings.toml");
    let config_b = root.path().join("state-b/settings.toml");
    for (workspace, file, path, enabled, width) in [
        (&a, &file_a, &config_a, true, 240.0),
        (&b, &file_b, &config_b, false, 350.0),
    ] {
        let settings = Settings {
            workspace: Some(workspace.clone()),
            session_workspace: Some(workspace.clone()),
            open_files: vec![file.clone()],
            active_file: Some(file.clone()),
            explorer_width: width,
            addon_enabled: [("codex".into(), enabled)].into(),
            addon_state: [("codex".into(), serde_json::json!({"test": enabled}))].into(),
            ..Default::default()
        };
        write_workspace(path, &settings).unwrap();
    }
    // Rewriting A must not alter B, even when both are open.
    let mut settings_a = load_workspace_file(&a, &config_a).unwrap();
    settings_a.right_command = "workspace A".into();
    write_workspace(&config_a, &settings_a).unwrap();
    let settings_b = load_workspace_file(&b, &config_b).unwrap();
    assert!(settings_a.addon_enabled["codex"]);
    assert!(!settings_b.addon_enabled["codex"]);
    assert_ne!(settings_a.addon_state, settings_b.addon_state);
    assert_eq!(settings_a.explorer_width, 240.0);
    assert_eq!(settings_b.explorer_width, 350.0);
    assert!(settings_b.right_command.is_empty());
    assert_eq!(settings_a.open_files, std::slice::from_ref(&file_a));
    assert_eq!(settings_a.active_file, Some(file_a));
    assert_eq!(settings_b.open_files, std::slice::from_ref(&file_b));
    assert_eq!(settings_b.active_file, Some(file_b));
}

#[test]
fn missing_and_invalid_workspace_settings_use_defaults() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("settings.toml");
    for contents in [None, Some("invalid [")] {
        if let Some(text) = contents {
            std::fs::write(&config, text).unwrap();
        }
        let settings = load_workspace_file(root.path(), &config).unwrap();
        assert_eq!(settings.workspace.as_deref(), Some(root.path()));
        assert!(settings.open_files.is_empty());
        assert!(settings.addon_enabled.is_empty());
        assert_eq!(settings.explorer_width, Settings::default().explorer_width);
    }
}

#[test]
fn obsolete_addon_keys_are_ignored_and_not_saved() {
    let settings: Settings = toml::from_str("codex_enabled = false\nselected_assistant = 'opencode'\ndisabled_addons = ['codex']\n[opencode_sessions]\n'/workspace' = 'session-42'\n").unwrap();
    assert!(settings.addon_enabled.is_empty());
    assert!(settings.selected_right_addon.is_none());
    assert!(settings.addon_state.is_empty());
    let text = toml::to_string(&settings).unwrap();
    for key in [
        "codex_enabled",
        "selected_assistant",
        "disabled_addons",
        "opencode_sessions",
    ] {
        assert!(!text.contains(key));
    }
}
