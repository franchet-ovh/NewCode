use super::*;
#[test]
fn language_policy_enables_features_without_live_type_checks() {
    assert_eq!(settings("rust")["check"]["command"], "clippy");
    assert_eq!(settings("rust")["cachePriming"]["enable"], false);
    assert_eq!(
        settings("python")["pylsp"]["plugins"]["pylsp_mypy"]["live_mode"],
        false
    );
}
#[test]
fn command_override_does_not_install_dependencies() {
    let start = Start {
        generation: 0,
        session: 1,
        language: "rust".into(),
        context: Context::default(),
        command: Some("/custom/server".into()),
        args: vec![],
    };
    assert_eq!(
        provision(
            &start,
            &Arc::new(Mutex::new(io::stdout())),
            &AtomicBool::new(false)
        )
        .unwrap(),
        ("/custom/server".into(), vec![])
    );
}
#[test]
fn cancellation_reaps_a_tool_process_group() {
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = stop.clone();
    let started = Instant::now();
    let worker = thread::spawn(move || checked(Command::new("sh"), &["-c", "sleep 60"], &cancel));
    thread::sleep(Duration::from_millis(60));
    stop.store(true, Ordering::Release);
    assert!(worker.join().unwrap().is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
}
#[test]
fn provisioning_locks_are_exclusive_and_release_after_failure() {
    let path = std::env::temp_dir().join(format!(
        "focus-language-lock-{}-{}",
        std::process::id(),
        TOOL_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let first = InstallLock::acquire(&path, &AtomicBool::new(false)).unwrap();
    assert!(InstallLock::acquire(&path, &AtomicBool::new(true)).is_err());
    drop(first);
    assert!(InstallLock::acquire(&path, &AtomicBool::new(false)).is_ok());
    let _ = std::fs::remove_file(path);
}
#[test]
fn python_analysis_uses_an_absolute_runtime_interpreter() {
    let start = Start {
        generation: 0,
        session: 1,
        language: "python".into(),
        context: Context::default(),
        command: None,
        args: vec![],
    };
    let path = interpreter(&start, &AtomicBool::new(false)).unwrap();
    assert!(std::path::Path::new(&path).is_absolute());
}

#[test]
fn managed_python_tooling_uses_workspace_storage_without_querying_docker() {
    let mut context = Context {
        storage: "/host/workspaces/first/addon-data/lsp-python".into(),
        runtime: Some(focus_addon_sdk::Runtime {
            host_workspace: "/project".into(),
            container_id: "unavailable".into(),
            workspace_folder: "/work".into(),
            remote_user: None,
            workspace_storage: Some("/focus-editor-assistant-data".into()),
        }),
        ..Default::default()
    };
    let first = remote_storage(&context, &AtomicBool::new(false)).unwrap();
    assert_eq!(
        first,
        PathBuf::from("/focus-editor-assistant-data/addon-data/lsp-python")
    );
    context.runtime.as_mut().unwrap().container_id = "replacement".into();
    assert_eq!(
        remote_storage(&context, &AtomicBool::new(false)).unwrap(),
        first
    );
}
