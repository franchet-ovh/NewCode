use super::*;
#[test]
fn next_startup_executes_new_binary_with_original_context() {
    const CHILD: &str = "FOCUS_UPDATE_TEST_TRANSACTION";
    if let Some(directory) = std::env::var_os(CHILD) {
        let directory = std::path::PathBuf::from(directory);
        let pending = install::load(&directory).unwrap().unwrap();
        let executable = pending.entries[0].target.clone();
        let _lock = install::Lock::acquire(&directory).unwrap();
        activate(&directory, pending, &executable).unwrap();
        panic!("exec should replace the process");
    }
    let root = tempfile::tempdir().unwrap();
    let (directory, targets) = install::tests::fixture(root.path());
    install::prepare(
        &directory,
        targets,
        false,
        &install::tests::archive(root.path(), "9.0.0"),
        "9.0.0",
    )
    .unwrap();
    let output = root.path().join("output");
    let args = [
        "--exact",
        "updates::tests::next_startup_executes_new_binary_with_original_context",
        "--nocapture",
    ];
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(args)
        .current_dir(root.path())
        .env(CHILD, &directory)
        .env("FOCUS_UPDATE_TEST_INHERITED", "preserved")
        .env("FOCUS_UPDATE_TEST_OUTPUT", &output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let contents = std::fs::read_to_string(output).unwrap();
    assert_eq!(
        contents,
        format!(
            "{}\npreserved\n{}\n",
            root.path().canonicalize().unwrap().display(),
            args.join("\n")
        )
    );
    let pending = install::load(&directory).unwrap().unwrap();
    assert!(pending.phase == install::Phase::Applied);
    // The next entrypoint cleans the completed transaction without reinstalling.
    activate(&directory, pending, Path::new("unused")).unwrap();
    assert!(install::load(&directory).unwrap().is_none());
}
