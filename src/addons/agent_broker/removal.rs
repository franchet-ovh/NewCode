//! Guarded published-job cleanup across addon and editor ownership boundaries.
use crate::addons::services;
use focus_addon_sdk::AgentRecord;
use focus_addon_support::agent::Lease;
use std::{fs, path::Path, process::Command};

pub(in crate::addons) fn remove_published(
    root: &Path,
    id: &str,
    workspace: Option<&Path>,
) -> Result<(), String> {
    let _lease = Lease::acquire(root, id, false)?;
    let directory = root.join("jobs").join(id);
    let record: AgentRecord =
        serde_json::from_slice(&fs::read(directory.join("job.json")).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if record.id != id || record.status != "published" {
        return Err("Only published jobs can be removed".into());
    }
    if id.len() != 64
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || record.worktree != root.join("worktrees").join(id)
        || record
            .worktree
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        || root
            .join("worktrees")
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("Invalid agent worktree path".into());
    }
    // Git and the editor registry use canonical paths (notably /private/var on macOS).
    // Resolve the root rather than the worktree so retries also work after removal.
    let worktree = root
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join("worktrees")
        .join(id);
    if workspace.is_some_and(|path| path.starts_with(&worktree))
        || crate::browser::registry::records()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|editor| {
                editor
                    .workspace
                    .as_ref()
                    .is_some_and(|path| path.starts_with(&worktree))
            })
    {
        return Err("Close editors using this worktree before removing the job; save any unsaved changes first".into());
    }
    let _repository = crate::repository_jobs::acquire(&record.workspace)?;
    let _worktree = if worktree.exists() {
        Some(crate::repository_jobs::acquire(&worktree)?)
    } else {
        None
    };
    let git = |args: &[&str]| -> Result<String, String> {
        let mut command = Command::new("git");
        command.current_dir(&record.workspace).args(args);
        services::run_cancelled(command, None, None, None).result()
    };
    let path = worktree.to_str().ok_or("Unsupported worktree path")?;
    let registered = git(&["worktree", "list", "--porcelain", "-z"])?
        .split('\0')
        .any(|field| field.strip_prefix("worktree ") == Some(path));
    if registered {
        // Never force removal: Git protects local changes and locked worktrees.
        git(&["worktree", "remove", "--", path])?;
    } else if worktree.exists() {
        return Err("The job path is no longer a registered Git worktree; inspect it before removing this job".into());
    }
    crate::workspaces::forget(&worktree).map_err(|e| e.to_string())?;
    fs::remove_dir_all(directory).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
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
        let id = "a".repeat(64);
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
            result: None,
            pr_url: Some("https://example.test/pr/1".into()),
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
        if isolated_removal_test("published_job_removal_preserves_busy_open_and_modified_worktrees")
        {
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
}
