use super::*;
#[test]
fn cleanup_preserves_edits_and_head_changes_then_removes_only_the_owned_worktree() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let command = |directory: &Path, args: &[&str]| {
        let output = Command::new("git")
            .current_dir(directory)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    command(&repo, &["init", "-b", "main"]);
    command(&repo, &["config", "user.name", "Agent test"]);
    command(&repo, &["config", "user.email", "agent@example.test"]);
    std::fs::write(repo.join("file"), "base").unwrap();
    command(&repo, &["add", "."]);
    command(&repo, &["commit", "-m", "initial"]);
    let worktree = root.path().join("worktree");
    command(
        &repo,
        &["worktree", "add", "-b", "job", worktree.to_str().unwrap()],
    );
    let expected = command(&worktree, &["rev-parse", "HEAD"]);
    let fingerprint = focus_addon_support::agent::worktree_fingerprint(&worktree).unwrap();
    let manifest = Manifest::default();
    let remove = |expected| {
        execute_for_branch(
            &manifest,
            &worktree,
            None,
            GitOperation::RemoveWorktree { expected },
            Some("job"),
            Some(&fingerprint),
        )
    };
    std::fs::write(worktree.join("file"), "keep these edits").unwrap();
    assert!(!remove(expected.clone()).ok);
    std::fs::write(worktree.join("file"), "base").unwrap();
    assert!(!remove("changed-head".into()).ok);
    assert!(worktree.exists());
    let reply = remove(expected);
    assert!(reply.ok, "{}", reply.output);
    assert!(!worktree.exists());
    assert_eq!(command(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(std::fs::read_to_string(repo.join("file")).unwrap(), "base");
}
