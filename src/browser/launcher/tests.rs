use super::*;

#[test]
fn discovery_requires_an_executable_browser_and_supports_app_bundles() {
    let root = tempfile::tempdir().unwrap();
    let chromium = root.path().join("chromium");
    std::fs::write(&chromium, "fixture").unwrap();
    std::fs::set_permissions(&chromium, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(discover(Some(root.path().as_os_str()), &[]).is_err());
    std::fs::set_permissions(&chromium, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        discover(Some(root.path().as_os_str()), &[]).unwrap(),
        chromium
    );
    assert_eq!(
        discover(None, std::slice::from_ref(&chromium)).unwrap(),
        chromium
    );
}

#[test]
fn windows_have_isolated_profiles_and_cleanup_their_owned_processes() {
    let root = tempfile::tempdir().unwrap();
    let program = root.path().join("browser with spaces");
    std::fs::write(
        &program,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\nexec sleep 30\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let one = AppWindow::spawn(&program, "http://127.0.0.1:1234/#test-secret").unwrap();
    let two = AppWindow::spawn(&program, "http://127.0.0.1:1235/#test-secret").unwrap();
    let first = one.profile.as_ref().unwrap().path().to_owned();
    let second = two.profile.as_ref().unwrap().path().to_owned();
    assert_ne!(first, second);
    assert_eq!(
        first.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let arguments = loop {
        if let Ok(args) =
            std::fs::read_to_string(program.with_file_name("browser with spaces.args"))
            && args.contains("--disable-background-mode")
        {
            break args;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(arguments.contains("--app=http://127.0.0.1:"));
    assert!(arguments.contains("--user-data-dir="));
    assert!(!arguments.contains("--no-sandbox"));
    assert!(!arguments.contains("--disable-web-security"));
    let pid = one.child.id();
    drop(one);
    assert!(!first.exists());
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
    assert!(second.exists());
    drop(two);
    assert!(!second.exists());
}

#[test]
fn startup_failure_diagnostics_exclude_session_credentials() {
    let root = tempfile::tempdir().unwrap();
    let program = root.path().join("failed-browser");
    std::fs::write(
        &program,
        "#!/bin/sh\nprintf 'sandbox failed: %s\\n' \"$1\" >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut window =
        AppWindow::spawn(&program, "http://127.0.0.1:1234/#private-credential").unwrap();
    let status = loop {
        if let Some(status) = window.poll().unwrap() {
            break status;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while window.diagnostics.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "Missing browser startup diagnostic"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let error = window.exit_error(status).to_string();
    assert!(error.contains("--ui"));
    assert!(error.contains("sandbox failed"));
    assert!(!error.contains("private-credential"));
}
