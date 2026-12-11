use super::*;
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
