use super::*;
#[test]
fn ignore_is_idempotent_and_preserves_existing_contents() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join(".gitignore"), "existing").unwrap();
    ignore(root.path()).unwrap();
    ignore(root.path()).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join(".gitignore")).unwrap(),
        format!("existing\n{IGNORE}\n")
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
