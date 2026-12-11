use super::*;
#[test]
fn invalid_results_never_become_publishable() {
    let result = AgentResult {
        status: "unknown".into(),
        selection: None,
        summary: "done".into(),
        tests: vec![],
        title: String::new(),
        body: String::new(),
    };
    assert!(validate(result).is_err());
    assert_eq!(schema()["additionalProperties"], false);
}
#[test]
fn lifeline_child() {
    if std::env::var_os("FOCUS_AGENT_LIFELINE").is_some() {
        entrypoint(|| {
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }
}
#[test]
fn closing_the_owner_lifeline_terminates_the_worker() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "agent::tests::lifeline_child", "--nocapture"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut worker = Worker::spawn(command).unwrap();
    drop(worker._lifeline.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = worker.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        assert!(Instant::now() < deadline, "worker survived its owner");
        std::thread::sleep(Duration::from_millis(10));
    }
}
