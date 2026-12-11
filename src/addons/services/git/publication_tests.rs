use super::*;
#[test]
fn publication_rechecks_branch_and_validated_files_before_mutation() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path();
    let command = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(workspace)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    command(&["init", "-b", "job"]);
    command(&["config", "user.name", "Agent test"]);
    command(&["config", "user.email", "agent@example.test"]);
    std::fs::write(workspace.join("file"), "validated").unwrap();
    command(&["add", "."]);
    command(&["commit", "-m", "initial"]);
    let manifest = Manifest::default();
    let operation = GitOperation::PublishRebased {
        remote: "origin".into(),
        branch: "job".into(),
        base: "main".into(),
    };
    let reply = execute_for_branch(
        &manifest,
        workspace,
        None,
        operation.clone(),
        Some("other-branch"),
        None,
    );
    assert!(!reply.ok);
    assert!(reply.output.contains("branch changed"));
    let fingerprint = focus_addon_support::agent::worktree_fingerprint(workspace).unwrap();
    std::fs::write(workspace.join("file"), "changed after validation").unwrap();
    let reply = execute_for_branch(
        &manifest,
        workspace,
        None,
        operation,
        Some("job"),
        Some(&fingerprint),
    );
    assert!(!reply.ok);
    assert!(reply.output.contains("changed after validation"));
}

#[test]
fn repair_push_requires_the_exact_remote_head_and_a_fast_forward() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let remote = temp.path().join("remote.git");
    std::fs::create_dir(&repo).unwrap();
    let command = |args: &[&str]| git(&repo, None, args).unwrap().trim().to_owned();
    command(&["init", "-b", "job"]);
    command(&["config", "user.name", "Agent test"]);
    command(&["config", "user.email", "agent@example.test"]);
    command(&["commit", "--allow-empty", "-m", "root"]);
    let root = command(&["rev-parse", "HEAD"]);
    command(&["commit", "--allow-empty", "-m", "PR"]);
    let original = command(&["rev-parse", "HEAD"]);
    let remote_path = remote.to_str().unwrap();
    command(&["clone", "--bare", ".", remote_path]);
    command(&["remote", "add", "origin", remote_path]);
    command(&["commit", "--allow-empty", "-m", "repair"]);
    let repaired = command(&["rev-parse", "HEAD"]);
    let fingerprint = focus_addon_support::agent::worktree_fingerprint(&repo).unwrap();
    let push = |expected: &str| {
        execute_for_branch(
            &Manifest::default(),
            &repo,
            None,
            GitOperation::PushRepair {
                remote: "origin".into(),
                branch: "job".into(),
                expected: expected.into(),
                url: remote_path.into(),
            },
            Some("job"),
            Some(&fingerprint),
        )
    };
    let remote_ref = "refs/heads/job";
    let remote_head = || git(&remote, None, &["rev-parse", remote_ref]).unwrap();
    git(&remote, None, &["update-ref", remote_ref, &root]).unwrap();
    assert!(!push(&original).ok);
    assert_eq!(remote_head().trim(), root);
    git(&remote, None, &["update-ref", "-d", remote_ref]).unwrap();
    assert!(!push(&original).ok);
    assert!(git(&remote, None, &["rev-parse", "--verify", remote_ref]).is_err());
    git(&remote, None, &["update-ref", remote_ref, &original]).unwrap();
    let reply = push(&original);
    assert!(reply.ok, "{}", reply.output);
    assert_eq!(remote_head().trim(), repaired);
    command(&["reset", "--hard", &original]);
    let reply = push(&repaired);
    assert!(!reply.ok && reply.output.contains("fast-forward"));
    assert_eq!(remote_head().trim(), repaired);
}

#[test]
fn rebased_publication_handles_advanced_base_conflict_empty_range_and_push_rejection() {
    for scenario in ["success", "conflict", "empty", "rejection"] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path();
        let remote = workspace.join("remote.git");
        let repo = workspace.join("repo");
        std::fs::create_dir(&repo).unwrap();
        let command = |args: &[&str]| git(&repo, None, args).unwrap().trim().to_owned();
        let write = |path, data| std::fs::write(repo.join(path), data).unwrap();
        let commit = |message| {
            command(&["add", "--all"]);
            command(&["commit", "-m", message]);
        };
        command(&["init", "-b", "main"]);
        command(&["config", "user.name", "Agent test"]);
        command(&["config", "user.email", "agent@example.test"]);
        write("base", "initial");
        commit("initial");
        command(&["switch", "-c", "job"]);
        match scenario {
            "conflict" => write("base", "job"),
            "empty" => write("base", "advanced"),
            _ => write("job-file", "agent change"),
        }
        commit("agent changes");
        let original = command(&["rev-parse", "HEAD"]);
        command(&["switch", "main"]);
        write("base", "advanced");
        commit("advance base");
        let base = command(&["rev-parse", "HEAD"]);
        let remote_path = remote.to_str().unwrap();
        command(&["clone", "--bare", ".", remote_path]);
        if scenario != "rejection" {
            git(&remote, None, &["update-ref", "-d", "refs/heads/job"]).unwrap();
        }
        command(&["remote", "add", "origin", remote_path]);
        let worktree = workspace.join("worktree");
        command(&["worktree", "add", worktree.to_str().unwrap(), "job"]);
        let fingerprint = focus_addon_support::agent::worktree_fingerprint(&worktree).unwrap();
        let command = |args: &[&str]| git(&worktree, None, args).unwrap().trim().to_owned();

        let reply = execute_for_branch(
            &Manifest::default(),
            &worktree,
            None,
            GitOperation::PublishRebased {
                remote: "origin".into(),
                branch: "job".into(),
                base: "main".into(),
            },
            Some("job"),
            Some(&fingerprint),
        );
        assert_eq!(command(&["branch", "--show-current"]), "job");
        assert!(command(&["status", "--porcelain"]).is_empty());
        assert!(!git_state_exists(&worktree, REBASE_STATE).unwrap());
        let head = command(&["rev-parse", "HEAD"]);
        let pushed = git(&remote, None, &["rev-parse", "--verify", "refs/heads/job"]);
        match scenario {
            "success" => {
                assert!(reply.ok, "{}", reply.output);
                assert_eq!(command(&["rev-parse", "HEAD^"]), base);
                assert_eq!(pushed.unwrap().trim(), head);
            }
            "conflict" => {
                assert!(!reply.ok);
                assert_eq!(reply.code, focus_addon_sdk::AGENT_REBASE_CONFLICT);
                let conflict: focus_addon_sdk::AgentRebaseConflict =
                    serde_json::from_str(&reply.output).unwrap();
                assert_eq!(conflict.original_head, original);
                assert_eq!(conflict.base_commit, base);
                assert_eq!(head, original);
                assert_eq!(
                    std::fs::read_to_string(worktree.join("base")).unwrap(),
                    "job"
                );
                assert!(pushed.is_err());
            }
            "empty" => {
                assert!(
                    !reply.ok && reply.output.contains("No commits remain"),
                    "{}",
                    reply.output
                );
                assert_eq!(head, base);
                assert!(pushed.is_err());
            }
            "rejection" => {
                assert!(
                    !reply.ok && reply.output.contains("Could not push"),
                    "{}",
                    reply.output
                );
                assert_eq!(command(&["rev-parse", "HEAD^"]), base);
                assert_eq!(pushed.unwrap().trim(), original);
            }
            _ => unreachable!(),
        }
    }
}
