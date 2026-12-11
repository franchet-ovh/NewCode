use super::*;
#[test]
fn pending_launch_survives_restart_and_prevents_duplicates() {
    if std::env::var_os("FOCUS_PENDING_TEST").is_none() {
        let root = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "server::workspaces::tests::pending_launch_survives_restart_and_prevents_duplicates", "--nocapture"])
            .env("FOCUS_PENDING_TEST", "1").env("FOCUS_TEST_DATA_HOME", root.path().join("data"))
            .env("XDG_DATA_HOME", root.path().join("data")).output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::workspaces::remember(root.path()).unwrap();
    let state = State::new().unwrap();
    let path = state.claim_path(&workspace.id);
    registry::write_private(
        &path,
        &Launch {
            pid: std::process::id(),
            started: now().saturating_sub(31),
            error: None,
        },
    )
    .unwrap();
    drop(state);
    let recovered = State::new().unwrap();
    let catalog = recovered.catalog(&[]).unwrap();
    assert_eq!(catalog[0]["state"], "failed");
    assert_eq!(catalog[0]["launching"], true);
    assert_eq!(recovered.start(workspace.clone(), &[]).unwrap().0, 202);
    assert!(registry::records().unwrap().is_empty());
    registry::write_private(
        &path,
        &Launch {
            pid: i32::MAX as u32,
            started: now(),
            error: None,
        },
    )
    .unwrap();
    drop(recovered);
    let recovered = State::new().unwrap();
    assert_eq!(recovered.catalog(&[]).unwrap()[0]["state"], "stopped");
    assert!(!path.exists());
}
