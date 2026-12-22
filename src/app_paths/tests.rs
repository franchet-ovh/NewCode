use super::*;
#[test]
fn workspace_identity_is_canonical_and_beside_shared_assets() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::create_dir_all(a.join("nested")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let dir = workspace_dir(&a).unwrap();
    assert_eq!(dev_container(&a).unwrap(), dir.join("dev-container"));
    assert_eq!(
        dir.parent().unwrap(),
        data_root().unwrap().join("workspaces")
    );
    assert_ne!(dir, workspace_dir(&b).unwrap());
    assert_eq!(dir, workspace_dir(&a.join("nested/..")).unwrap());
    #[cfg(unix)]
    {
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&a, &alias).unwrap();
        assert_eq!(dir, workspace_dir(&alias).unwrap());
    }
}
