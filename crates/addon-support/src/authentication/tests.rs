use super::*;
#[test]
fn authentication_transfer_is_private_and_preserves_other_files() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("focus-addon-auth-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("keep.txt"), "existing addon data").unwrap();
    let mut child = Command::new("sh")
        .args(["-c", &write_script("$FOCUS_TEST_AUTH_DIR")])
        .env("FOCUS_TEST_AUTH_DIR", &root)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"token":"fixture"}"#)
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(root.join("auth.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::read_to_string(root.join("keep.txt")).unwrap(),
        "existing addon data"
    );
    std::fs::remove_dir_all(root).unwrap();
}
