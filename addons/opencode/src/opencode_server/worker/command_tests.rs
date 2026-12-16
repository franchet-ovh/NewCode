use super::*;

#[test]
fn startup_recognizes_v1_and_reports_v2_without_waiting_for_a_timeout() {
    assert_eq!(
        startup_endpoint("opencode server listening on http://127.0.0.1:12345"),
        Some(Ok("http://127.0.0.1:12345".into()))
    );
    assert!(
        startup_endpoint("server listening on http://127.0.0.1:12345")
            .unwrap()
            .unwrap_err()
            .contains("OpenCode 2")
    );
    assert_eq!(startup_endpoint("unrelated startup output"), None);
}

#[test]
fn executable_is_local_to_the_addon_workspace_and_literal() {
    let cwd = std::path::Path::new("/workspace/project");
    assert_eq!(executable(cwd, ""), "opencode");
    assert_eq!(
        executable(cwd, " ./tools/opencode "),
        "/workspace/project/./tools/opencode"
    );
    let program = "/container tools/opencode; echo $HOME";
    let command = server_command(cwd, program);
    assert_eq!(command.get_program(), program);
    assert_eq!(command.get_current_dir(), Some(cwd));
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["serve", "--hostname", "127.0.0.1", "--port", "0"]
    );
}
