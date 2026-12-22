use super::*;
#[test]
fn legacy_project_storage_is_imported_without_project_edits() {
    let workspace = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let configuration = super::super::fallback_configuration(&Some(workspace.path().into()));
    let legacy = workspace.path().join(".devcontainer/mounted_files");
    fs::create_dir_all(legacy.join("codex")).unwrap();
    fs::write(legacy.join("codex/history"), "conversation").unwrap();
    fs::write(workspace.path().join(".gitignore"), "existing\n").unwrap();
    import_legacy(&configuration, root.path()).unwrap();
    import_legacy(&configuration, root.path()).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("codex/history")).unwrap(),
        "conversation"
    );
    assert!(legacy.join("codex/history").exists());
    assert_eq!(
        fs::read_to_string(workspace.path().join(".gitignore")).unwrap(),
        "existing\n"
    );
}

#[test]
fn conflicting_import_keeps_both_files_and_can_be_retried() {
    let workspace = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let configuration = super::super::fallback_configuration(&Some(workspace.path().into()));
    let legacy = workspace.path().join(".devcontainer/mounted_files");
    fs::create_dir_all(legacy.join("codex")).unwrap();
    fs::create_dir_all(root.path().join("codex")).unwrap();
    fs::write(legacy.join("codex/history"), "old").unwrap();
    fs::write(root.path().join("codex/history"), "new").unwrap();
    assert!(
        import_legacy(&configuration, root.path())
            .unwrap_err()
            .contains("Conflicting")
    );
    assert_eq!(
        fs::read_to_string(legacy.join("codex/history")).unwrap(),
        "old"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("codex/history")).unwrap(),
        "new"
    );
    assert!(!root.path().join(".legacy-imported").exists());
    fs::write(root.path().join("codex/history"), "old").unwrap();
    import_legacy(&configuration, root.path()).unwrap();
}

#[test]
fn host_backed_legacy_storage_is_imported_without_starting_container() {
    let workspace = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let configuration = super::super::fallback_configuration(&Some(workspace.path().into()));
    let legacy = workspace.path().join(".devcontainer/mounted_files");
    fs::create_dir_all(legacy.join("codex")).unwrap();
    fs::write(legacy.join("codex/history"), "conversation").unwrap();
    let mut operations = Vec::new();
    migrate(
        &configuration,
        root.path(),
        "stopped",
        |command, operation| {
            operations.push(operation.to_owned());
            match operation {
                "inspect previous container storage" => {
                    Ok(serde_json::to_vec(&serde_json::json!([{
                        "Type":"bind", "Source":legacy, "Destination":compose::persistence_target()
                    }]))
                    .unwrap())
                }
                "stop previous container for storage migration" => Ok(Vec::new()),
                "copy previous host-backed assistant data" => {
                    let staged = Path::new(command.get_args().last().unwrap());
                    fs::create_dir_all(staged.join("codex")).unwrap();
                    fs::write(staged.join("codex/history"), "conversation").unwrap();
                    Ok(Vec::new())
                }
                _ => panic!("unexpected operation: {operation}"),
            }
        },
    )
    .unwrap();
    assert_eq!(operations.len(), 3);
    assert_eq!(
        fs::read_to_string(root.path().join("codex/history")).unwrap(),
        "conversation"
    );
}

#[test]
fn failed_container_with_persisted_mount_needs_no_start_or_migration() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join(".devcontainer/mounted_files");
    fs::create_dir_all(&root).unwrap();
    let configuration = super::super::fallback_configuration(&Some(workspace.path().into()));
    for directories in [false, true] {
        if directories {
            fs::create_dir_all(root.join("codex")).unwrap();
        }
        let mut operations = Vec::new();
        migrate(&configuration, &root, "failed", |command, operation| {
            operations.push(operation.to_owned());
            assert_eq!(command.get_program(), "docker");
            assert_eq!(command.get_args().next().unwrap(), "inspect");
            Ok(serde_json::to_vec(&serde_json::json!([{
                "Type":"bind", "Source":root, "Destination":compose::persistence_target()
            }]))
            .unwrap())
        })
        .unwrap();
        assert_eq!(operations, ["inspect previous container storage"]);
        assert!(!root.join("share/opencode").exists());
    }
}

#[test]
fn legacy_or_other_workspace_storage_still_requires_successful_migration() {
    let workspace = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let configuration = super::super::fallback_configuration(&Some(workspace.path().into()));
    for mounts in [
        serde_json::json!([]),
        serde_json::json!([{"Type":"bind", "Source":other.path(),
            "Destination":compose::persistence_target()}]),
        serde_json::json!([{"Type":"volume", "Source":workspace.path(),
            "Destination":compose::persistence_target()}]),
    ] {
        let mut operations = Vec::new();
        let error = migrate(
            &configuration,
            workspace.path(),
            "legacy",
            |_, operation| {
                operations.push(operation.to_owned());
                if operation == "inspect previous container storage" {
                    Ok(serde_json::to_vec(&mounts).unwrap())
                } else {
                    Err("previous container cannot start".into())
                }
            },
        )
        .unwrap_err();
        assert_eq!(error, "previous container cannot start");
        assert_eq!(
            operations,
            [
                "inspect previous container storage",
                "start previous container for migration"
            ]
        );
    }
}

#[test]
fn legacy_data_is_copied_without_overwriting_existing_data() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::create_dir(root.join("codex")).unwrap();
    fs::write(root.join("codex/history"), "preserved").unwrap();
    let configuration = super::super::fallback_configuration(&Some(root.into()));
    let mut operations = Vec::new();
    migrate(&configuration, root, "legacy", |command, operation| {
        operations.push(operation.to_owned());
        match operation {
            "inspect previous container storage" => Ok(b"[]".to_vec()),
            "resolve previous assistant data" => Ok(b"/home/user/.local/share/opencode".to_vec()),
            "migrate assistant data" => {
                let destination = Path::new(command.get_args().last().unwrap());
                fs::write(destination.join("history"), "migrated").unwrap();
                Ok(Vec::new())
            }
            "start previous container for migration" => Ok(Vec::new()),
            _ => panic!("unexpected operation: {operation}"),
        }
    })
    .unwrap();
    assert_eq!(
        fs::read_to_string(root.join("codex/history")).unwrap(),
        "preserved"
    );
    assert_eq!(
        fs::read_to_string(root.join("share/opencode/history")).unwrap(),
        "migrated"
    );
    assert_eq!(
        operations
            .iter()
            .filter(|op| *op == "migrate assistant data")
            .count(),
        1
    );
}

#[test]
fn failed_inspection_does_not_start_the_previous_container() {
    let workspace = tempfile::tempdir().unwrap();
    let configuration = super::super::fallback_configuration(&Some(workspace.path().into()));
    for response in [
        Err("inspection failed".into()),
        Ok(b"invalid JSON".to_vec()),
    ] {
        let mut response = Some(response);
        let mut calls = 0;
        assert!(
            migrate(&configuration, workspace.path(), "failed", |_, _| {
                calls += 1;
                response.take().unwrap()
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }
}

#[cfg(unix)]
#[test]
fn migration_failure_preserves_source_and_never_follows_links() {
    use std::os::unix::fs::symlink;
    let workspace = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let configuration = super::super::fallback_configuration(&Some(workspace.path().into()));
    let legacy = workspace.path().join(".devcontainer/mounted_files");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("history"), "conversation").unwrap();
    symlink("history", legacy.join("link")).unwrap();
    assert!(import_legacy(&configuration, root.path()).is_err());
    assert!(!root.path().join(".legacy-imported").exists());
    assert!(legacy.join("history").is_file());
    fs::remove_file(legacy.join("link")).unwrap();
    import_legacy(&configuration, root.path()).unwrap();
    let external = tempfile::tempdir().unwrap();
    symlink(external.path(), root.path().join("linked")).unwrap();
    assert!(import_tree(&legacy, &root.path().join("linked")).is_err());
    assert!(!external.path().join("history").exists());
}

#[cfg(unix)]
#[test]
fn migrated_credentials_are_private_and_tooling_remains_executable() {
    use std::os::unix::fs::PermissionsExt;
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    for (name, mode) in [("auth.json", 0o644), ("tool", 0o755)] {
        fs::write(source.path().join(name), "fixture").unwrap();
        fs::set_permissions(source.path().join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    import_tree(source.path(), destination.path()).unwrap();
    for (name, mode) in [("auth.json", 0o600), ("tool", 0o700)] {
        assert_eq!(
            fs::metadata(destination.path().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            mode
        );
    }
}
