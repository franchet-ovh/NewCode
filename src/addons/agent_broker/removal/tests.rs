use super::*;
use std::path::PathBuf;
fn command(directory: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(directory)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}
fn save(root: &Path, record: &AgentRecord) -> Result<(), String> {
    let directory = root.join("jobs").join(&record.id);
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    fs::write(
        directory.join("job.json"),
        serde_json::to_vec(record).unwrap(),
    )
    .map_err(|e| e.to_string())
}
fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, AgentRecord) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap();
    let repo = path.join("repo");
    fs::create_dir(&repo).unwrap();
    command(&repo, &["init", "-b", "main"]).unwrap();
    command(&repo, &["config", "user.name", "Agent test"]).unwrap();
    command(&repo, &["config", "user.email", "agent@example.test"]).unwrap();
    fs::write(repo.join("file"), "base").unwrap();
    command(&repo, &["add", "."]).unwrap();
    command(&repo, &["commit", "-m", "initial"]).unwrap();
    let root = path.join("agents");
    let id = job_id("github", "owner/repo#1");
    fs::create_dir_all(root.join("worktrees")).unwrap();
    let worktree = root.join("worktrees").join(&id);
    command(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "ai/issue-1",
            worktree.to_str().unwrap(),
        ],
    )
    .unwrap();
    let record = AgentRecord {
        id,
        owner: "github".into(),
        workspace: repo.clone(),
        worktree,
        worktree_runtime: None,
        container_worktree: false,
        session_in_container: None,
        request: focus_addon_sdk::AgentRequest {
            key: "owner/repo#1".into(),
            assistant: "codex".into(),
            remote: "origin".into(),
            branch: "ai/issue-1".into(),
            session: focus_addon_sdk::AssistantSession {
                selection: Default::default(),
                prompt: "fixture".into(),
            },
            skill: String::new(),
            metadata: serde_json::Value::Null,
            retry: false,
        },
        status: "published".into(),
        message: "Published".into(),
        session_id: None,
        session_history: vec![],
        diagnostic: None,
        failure: None,
        result: None,
        pr_url: Some("https://example.test/pr/1".into()),
        usage_attempts: vec![],
        tree_fingerprint: None,
    };
    save(&root, &record).unwrap();
    (temp, repo, root, record)
}
fn isolated_removal_test(name: &str) -> bool {
    if std::env::var_os("FOCUS_REMOVAL_TEST").is_some() {
        return false;
    }
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("addons::agent_broker::removal::tests::{name}"),
            "--nocapture",
        ])
        .env("FOCUS_REMOVAL_TEST", "1")
        .env("FOCUS_TEST_DATA_HOME", root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

#[test]
fn issue_deletion_checks_both_jobs_and_resumes_after_partial_session_cleanup() {
    if isolated_removal_test(
        "issue_deletion_checks_both_jobs_and_resumes_after_partial_session_cleanup",
    ) {
        return;
    }
    let (_temp, repo, root, mut implementation) = fixture();
    implementation.session_id = Some("implementation".into());
    implementation.session_history = vec!["early-implementation".into()];
    let mut plan = implementation.clone();
    plan.request.key.push_str(":plan");
    plan.id = job_id(&plan.owner, &plan.request.key);
    plan.worktree.clear();
    plan.status = "planned".into();
    plan.session_history.clear();
    plan.session_id = Some("plan".into());
    let mut other = plan.clone();
    other.request.key = "owner/other#1:plan".into();
    other.id = job_id(&other.owner, &other.request.key);
    for job in [&implementation, &plan, &other] {
        save(&root, job).unwrap();
    }
    let group = &implementation.id;
    let workspace = crate::workspaces::remember(&implementation.worktree).unwrap();
    let blocked =
        |_: &AgentRecord, _: Vec<String>| panic!("preflight must precede session deletion");
    let marker = issue_deletion(&root, &plan.owner, &plan.request.key);
    assert!(
        !delete_issue_with(&root, &plan.id, group, None, true, |_| Ok(false), blocked).unwrap()
    );
    assert_eq!(
        delete_issue_with(
            &root,
            &plan.id,
            group,
            None,
            true,
            |_| Err("GitHub unavailable".into()),
            blocked
        )
        .unwrap_err(),
        "GitHub unavailable"
    );
    assert!(!marker.exists());
    assert!(implementation.worktree.exists());
    assert!(root.join("jobs").join(&plan.id).exists());
    assert!(root.join("jobs").join(&implementation.id).exists());

    let closed = |record: &AgentRecord| {
        assert_eq!(
            issue_key(&record.owner, &record.request.key),
            "owner/repo#1"
        );
        Ok(true)
    };
    let lease = Lease::acquire(&root, &implementation.id, false).unwrap();
    assert!(delete_issue_with(&root, &plan.id, group, None, false, closed, blocked).is_err());
    drop(lease);
    fs::write(implementation.worktree.join("file"), "unsaved work").unwrap();
    assert!(delete_issue_with(&root, &plan.id, group, None, false, closed, blocked).is_err());
    fs::write(implementation.worktree.join("file"), "base").unwrap();
    assert!(
        delete_issue_with(
            &root,
            &plan.id,
            group,
            Some(&implementation.worktree),
            true,
            closed,
            blocked
        )
        .is_err()
    );
    assert!(!marker.exists());

    let mut deleted = BTreeSet::new();
    let mut pending = Vec::new();
    let error = delete_issue_with(
        &root,
        &plan.id,
        group,
        None,
        false,
        closed,
        |_, sessions| {
            if deleted.is_empty() {
                deleted.extend(sessions);
                Ok(())
            } else {
                pending = sessions;
                Err("fixture provider unavailable".into())
            }
        },
    )
    .unwrap_err();
    assert_eq!(error, "fixture provider unavailable");
    assert!(marker.exists());
    assert!(implementation.worktree.exists());
    assert!(root.join("jobs").join(&plan.id).exists());
    assert!(root.join("jobs").join(&implementation.id).exists());

    fs::write(implementation.worktree.join("file"), "local edits").unwrap();
    fs::write(implementation.worktree.join("scratch"), "untracked").unwrap();
    assert!(
        delete_issue_with(
            &root,
            &implementation.id,
            group,
            None,
            true,
            closed,
            |_, sessions| {
                assert_eq!(sessions, pending);
                deleted.extend(sessions);
                Ok(())
            }
        )
        .unwrap()
    );
    assert_eq!(
        deleted,
        [
            "early-implementation".into(),
            "implementation".into(),
            "plan".into()
        ]
        .into()
    );
    assert!(!marker.exists());
    assert!(!root.join("jobs").join(&plan.id).exists());
    assert!(!root.join("jobs").join(&implementation.id).exists());
    assert!(root.join("jobs").join(&other.id).exists());
    assert!(!implementation.worktree.exists());
    assert!(!crate::workspaces::list().unwrap().contains(&workspace));
    command(&repo, &["rev-parse", "ai/issue-1"]).unwrap();
}

#[test]
fn force_issue_deletion_discards_local_files_but_respects_git_worktree_lock() {
    if isolated_removal_test(
        "force_issue_deletion_discards_local_files_but_respects_git_worktree_lock",
    ) {
        return;
    }
    let (_temp, repo, root, record) = fixture();
    let path = &record.worktree;
    let name = path.to_str().unwrap();
    let delete = |force| {
        delete_issue(
            &root,
            &record.id,
            &record.id,
            None,
            &Harnesses::new(),
            None,
            force,
        )
    };

    fs::write(repo.join(".git/info/exclude"), "ignored\n").unwrap();
    fs::write(path.join("ignored"), "ignored data").unwrap();
    assert!(delete(false).unwrap_err().contains("Save or move"));
    fs::write(path.join("file"), "tracked edit").unwrap();
    fs::write(path.join("scratch"), "untracked data").unwrap();

    command(&repo, &["worktree", "lock", name]).unwrap();
    assert!(
        delete(true)
            .unwrap_err()
            .contains("Unlock the issue worktree")
    );
    assert!(path.join("ignored").exists());
    command(&repo, &["worktree", "unlock", name]).unwrap();

    assert!(delete(true).unwrap());
    assert!(!path.exists());
    assert!(!root.join("jobs").join(&record.id).exists());
    command(&repo, &["rev-parse", &record.request.branch]).unwrap();
}

#[test]
fn deleting_a_planning_only_issue_needs_no_repository_or_harness_without_a_session() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (_fixture, _, _, mut plan) = fixture();
    plan.request.key.push_str(":plan");
    plan.id = job_id(&plan.owner, &plan.request.key);
    plan.worktree.clear();
    plan.status = "cancelled".into();
    save(root, &plan).unwrap();
    let group = job_id(&plan.owner, issue_key(&plan.owner, &plan.request.key));
    delete_issue_with(
        root,
        &plan.id,
        &group,
        None,
        false,
        |_| Ok(true),
        |_, _| panic!("there is no recorded session"),
    )
    .unwrap();
    assert!(!root.join("jobs").join(&plan.id).exists());
}

#[test]
fn published_job_removal_cleans_worktree_and_saved_workspace() {
    if isolated_removal_test("published_job_removal_cleans_worktree_and_saved_workspace") {
        return;
    }
    let (_temp, repo, root, record) = fixture();
    let other_workspace = crate::workspaces::remember(&repo).unwrap();
    let workspace = crate::workspaces::remember(&record.worktree).unwrap();
    let storage = crate::app_paths::workspace_dir(&record.worktree).unwrap();
    let settings = crate::settings::Settings {
        workspace: Some(workspace.path.clone()),
        addon_state: [("github".into(), serde_json::json!({"keep": true}))].into(),
        ..Default::default()
    };
    crate::settings::write_workspace(&storage.join("settings.toml"), &settings).unwrap();
    let saved_settings = fs::read(storage.join("settings.toml")).unwrap();
    // Legacy entries must not be reimported from settings after removal.
    fs::remove_file(storage.join("workspace.json")).unwrap();
    assert!(crate::workspaces::list().unwrap().contains(&workspace));
    fs::write(repo.join("file"), "keep foreground changes").unwrap();
    remove_published(&root, &record.id, Some(&repo)).unwrap();
    assert!(!root.join("jobs").join(&record.id).exists());
    assert!(!record.worktree.exists());
    assert!(
        !command(&repo, &["worktree", "list", "--porcelain"])
            .unwrap()
            .contains(record.worktree.to_str().unwrap())
    );
    assert!(
        command(
            &repo,
            &[
                "show-ref",
                "--verify",
                &format!("refs/heads/{}", record.request.branch)
            ]
        )
        .is_ok()
    );
    assert_eq!(
        fs::read_to_string(repo.join("file")).unwrap(),
        "keep foreground changes"
    );
    assert_eq!(crate::workspaces::list().unwrap(), vec![other_workspace]);
    assert_eq!(
        fs::read(storage.join("settings.toml")).unwrap(),
        saved_settings
    );
    assert!(!crate::workspaces::list().unwrap().contains(&workspace));
    // Explicitly opening the same path again restores its saved preferences.
    fs::create_dir(&record.worktree).unwrap();
    assert_eq!(
        crate::workspaces::remember(&record.worktree).unwrap(),
        workspace
    );
    assert!(crate::workspaces::list().unwrap().contains(&workspace));
}
#[test]
fn published_job_removal_preserves_busy_open_and_modified_worktrees() {
    if isolated_removal_test("published_job_removal_preserves_busy_open_and_modified_worktrees") {
        return;
    }
    let (_temp, repo, root, record) = fixture();
    let job = root.join("jobs").join(&record.id).join("job.json");
    let lease = Lease::acquire(&root, &record.id, false).unwrap();
    assert!(remove_published(&root, &record.id, None).is_err());
    drop(lease);
    let mut fresh = record.clone();
    fresh.status = "publishing".into();
    save(&root, &fresh).unwrap();
    assert!(
        remove_published(&root, &record.id, None)
            .unwrap_err()
            .contains("Only published")
    );
    fresh.status = "published".into();
    fresh.worktree = repo.clone();
    save(&root, &fresh).unwrap();
    assert!(
        remove_published(&root, &record.id, None)
            .unwrap_err()
            .contains("Invalid agent worktree")
    );
    save(&root, &record).unwrap();
    let moved = root.join("retained-worktree");
    fs::rename(&record.worktree, &moved).unwrap();
    std::os::unix::fs::symlink(&repo, &record.worktree).unwrap();
    assert!(
        remove_published(&root, &record.id, None)
            .unwrap_err()
            .contains("Invalid agent worktree")
    );
    assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "base");
    fs::remove_file(&record.worktree).unwrap();
    fs::rename(moved, &record.worktree).unwrap();
    assert!(
        remove_published(&root, &record.id, Some(&record.worktree))
            .unwrap_err()
            .contains("Close editors")
    );
    let registration = crate::browser::registry::Registration::new(
        "http://127.0.0.1:12345".into(),
        "fixture-token".into(),
        "native",
        Some(record.worktree.clone()),
    )
    .unwrap();
    assert!(
        remove_published(&root, &record.id, None)
            .unwrap_err()
            .contains("Close editors")
    );
    drop(registration);
    let git_lease = crate::repository_jobs::acquire(&record.worktree).unwrap();
    assert!(remove_published(&root, &record.id, None).is_err());
    drop(git_lease);
    fs::write(record.worktree.join("file"), "keep edits").unwrap();
    assert!(remove_published(&root, &record.id, None).is_err());
    assert!(job.exists());
    assert_eq!(
        fs::read_to_string(record.worktree.join("file")).unwrap(),
        "keep edits"
    );
    fs::write(record.worktree.join("file"), "base").unwrap();
    fs::write(record.worktree.join("untracked"), "keep untracked").unwrap();
    assert!(remove_published(&root, &record.id, None).is_err());
    assert!(record.worktree.join("untracked").exists());
    fs::remove_file(record.worktree.join("untracked")).unwrap();
    command(
        &repo,
        &["worktree", "lock", record.worktree.to_str().unwrap()],
    )
    .unwrap();
    assert!(remove_published(&root, &record.id, None).is_err());
    assert!(job.exists());
    command(
        &repo,
        &["worktree", "unlock", record.worktree.to_str().unwrap()],
    )
    .unwrap();
    // Cleanup can be retried if the worktree was already removed externally.
    command(
        &repo,
        &["worktree", "remove", record.worktree.to_str().unwrap()],
    )
    .unwrap();
    fs::create_dir(&record.worktree).unwrap();
    fs::write(record.worktree.join("keep"), "unrelated directory").unwrap();
    assert!(
        remove_published(&root, &record.id, None)
            .unwrap_err()
            .contains("no longer a registered")
    );
    assert_eq!(
        fs::read_to_string(record.worktree.join("keep")).unwrap(),
        "unrelated directory"
    );
    fs::remove_file(record.worktree.join("keep")).unwrap();
    fs::remove_dir(&record.worktree).unwrap();
    remove_published(&root, &record.id, None).unwrap();
    assert!(!job.exists());
}

#[test]
fn session_cleanup_uses_only_a_compatible_current_attachment() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let other = temp.path().join("other");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&other).unwrap();
    let saved = Runtime {
        host_workspace: workspace.clone(),
        container_id: "old-container-A".into(),
        workspace_folder: "/workspace".into(),
        remote_user: None,
        workspace_storage: None,
    };
    let current = Runtime {
        container_id: "rebuilt-container-B".into(),
        ..saved.clone()
    };
    let selected = deletion_runtime(true, Some(&current), &workspace)
        .unwrap()
        .unwrap();
    assert_eq!(selected.container_id, "rebuilt-container-B");
    let args: Vec<_> = selected
        .command("cleanup")
        .get_args()
        .map(|arg| arg.to_owned())
        .collect();
    assert!(args.contains(&std::ffi::OsString::from("rebuilt-container-B")));
    assert!(!args.contains(&std::ffi::OsString::from("old-container-A")));
    assert!(
        deletion_runtime(true, None, &workspace)
            .unwrap_err()
            .contains("Reconnect")
    );
    let unrelated = Runtime {
        host_workspace: other.clone(),
        ..current.clone()
    };
    assert!(deletion_runtime(true, Some(&unrelated), &workspace).is_err());
    assert!(selected.container_path(&other).is_err());
    assert!(
        deletion_runtime(false, Some(&unrelated), &workspace)
            .unwrap()
            .is_none()
    );
    assert!(deletion_runtime(false, None, &workspace).unwrap().is_none());
}

#[test]
fn workspace_issue_deletion_clears_the_metadata_and_keeps_the_branch() {
    if isolated_removal_test("workspace_issue_deletion_clears_the_metadata_and_keeps_the_branch") {
        return;
    }
    let (_temp, repo, _, mut record) = fixture();
    let store = Store::new(&repo, None).unwrap();
    let path = store.root.join("worktrees").join(&record.id);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    command(
        &repo,
        &[
            "worktree",
            "move",
            record.worktree.to_str().unwrap(),
            path.to_str().unwrap(),
        ],
    )
    .unwrap();
    record.worktree = path.clone();
    store.save(&record).unwrap();
    assert!(
        delete_workspace_issue(
            &store,
            None,
            &record.id,
            &record.id,
            &Harnesses::new(),
            None,
            false,
        )
        .unwrap()
    );
    assert!(store.read(&record.id).unwrap().is_none());
    assert!(store.deletion(&record.id).unwrap().is_none());
    assert!(!path.exists());
    assert!(command(&repo, &["rev-parse", &record.request.branch]).is_ok());
}
