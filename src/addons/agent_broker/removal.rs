//! Guarded cleanup across addon and editor ownership boundaries.
use crate::addons::{container, packages, process, services};
use focus_addon_sdk::{AgentRecord, AgentSessionDeletion, Manifest};
use focus_addon_support::agent::{Lease, issue_deletion, issue_key, job_id};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};

type Harnesses = BTreeMap<String, (PathBuf, Manifest)>;

pub(in crate::addons) fn remove_published(
    root: &Path,
    id: &str,
    workspace: Option<&Path>,
) -> Result<(), String> {
    let _lease = Lease::acquire(root, id, false)?;
    let directory = root.join("jobs").join(id);
    let record = read_record(&directory)?.ok_or("Unknown agent job")?;
    if record.id != id || record.status != "published" {
        return Err("Only published jobs can be removed".into());
    }
    if issue_deletion(root, &record.owner, &record.request.key).exists() {
        return Err("Issue deletion is pending in Agents".into());
    }
    Worktree::prepare(root, &record, workspace)?.remove(false)?;
    fs::remove_dir_all(directory).map_err(|error| error.to_string())
}

pub(in crate::addons) fn delete_issue(
    root: &Path,
    id: &str,
    group: &str,
    workspace: Option<&Path>,
    harnesses: &Harnesses,
    pruning_sources: Option<&[Manifest]>,
) -> Result<bool, String> {
    let should_delete = |record: &AgentRecord| {
        let Some(sources) = pruning_sources else {
            return Ok(true);
        };
        let manifest = sources
            .iter()
            .find(|manifest| manifest.id == record.owner)
            .ok_or("Issue provider unavailable")?;
        let key = issue_key(&record.owner, &record.request.key);
        match record.owner.as_str() {
            "github" => services::github_issue_closed(manifest, key),
            "gitlab" => services::gitlab_issue_closed(manifest, key),
            _ => Err("Unsupported issue provider".into()),
        }
    };
    let delete_sessions = |record: &AgentRecord, sessions| {
        let harness = &record.request.assistant;
        let (directory, manifest) = harnesses.get(harness).ok_or_else(|| {
            format!("Install or update the {harness} addon to delete its saved sessions")
        })?;
        let _package = packages::Lease::acquire(
            directory
                .parent()
                .ok_or("Missing addon installation directory")?,
            harness,
            true,
        )?;
        let cwd = if record.worktree.is_dir() {
            &record.worktree
        } else if record.workspace.is_dir() {
            &record.workspace
        } else {
            root
        };
        let runtime_file = root
            .join("jobs")
            .join(&record.id)
            .join("session-runtime.json");
        let runtime: Option<crate::dev_container::Runtime> = match fs::read(&runtime_file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string())?,
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        let command = if let Some(runtime) = &runtime {
            container::session_deletion_command(manifest, runtime, cwd).map_err(|error| {
                format!(
                    "Reconnect the original Dev Container to delete its saved sessions: {error}"
                )
            })?
        } else {
            let mut command = Command::new(directory.join(&manifest.executable));
            command.arg("--agent-delete-sessions").current_dir(cwd);
            process::restrict_credentials(&mut command, manifest);
            command
        };
        let source = record
            .workspace
            .is_dir()
            .then_some(record.workspace.as_path());
        let (mut settings, _) = crate::settings::load_workspace(source)?;
        let settings = settings.addon_state.remove(harness).unwrap_or(Value::Null);
        let input = AgentSessionDeletion { settings, sessions };
        let input = serde_json::to_string(&input).map_err(|error| error.to_string())?;
        let output = focus_addon_support::agent::run(command, Some(input), None).result()?;
        if output.trim() != "Sessions deleted" {
            return Err(format!("{harness} did not confirm session deletion"));
        }
        Ok(())
    };
    delete_issue_with(
        root,
        id,
        group,
        workspace,
        pruning_sources.is_some(),
        should_delete,
        delete_sessions,
    )
}

fn delete_issue_with(
    root: &Path,
    id: &str,
    group: &str,
    workspace: Option<&Path>,
    force_worktree: bool,
    should_delete: impl FnOnce(&AgentRecord) -> Result<bool, String>,
    mut delete_sessions: impl FnMut(&AgentRecord, Vec<String>) -> Result<(), String>,
) -> Result<bool, String> {
    if !valid_job_id(id) || !valid_job_id(group) {
        return Err("Invalid agent job ID".into());
    }
    let jobs = root.join("jobs");
    let deletions = root.join("deletions");
    reject_symlink(&jobs)?;
    reject_symlink(&deletions)?;
    let journal = deletions.join(group);
    reject_symlink(&journal)?;

    // Start and publish also hold per-job leases. A group lease protects the journal
    // while discovering both job IDs, including when the selected job was already removed.
    let _issue = Lease::acquire(root, &format!("delete-{group}"), false)?;
    let saved: Option<Vec<AgentRecord>> = match fs::read(&journal) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|error| error.to_string())?),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    let selected = match &saved {
        Some(records) => records.iter().find(|r| r.id == id).cloned(),
        None => read_record(&jobs.join(id))?,
    }
    .filter(|r| r.id == id && job_id(&r.owner, &r.request.key) == id)
    .ok_or("Unknown agent job")?;
    let owner = &selected.owner;
    let key = issue_key(owner, &selected.request.key);
    if job_id(owner, key) != group {
        return Err("Agent job belongs to another issue".into());
    }
    let mut keys = vec![key.to_owned()];
    if focus_addon_sdk::ISSUE_PROVIDERS.contains(&owner.as_str()) {
        keys.push(format!("{key}:plan"));
    }
    let ids: BTreeMap<_, _> = keys
        .into_iter()
        .map(|key| (job_id(owner, &key), key))
        .collect();
    let _jobs = ids
        .keys()
        .map(|id| Lease::acquire(root, id, false))
        .collect::<Result<Vec<_>, _>>()?;
    let mut records = if let Some(records) = saved {
        records
    } else {
        let mut records = Vec::new();
        for id in ids.keys() {
            if let Some(record) = read_record(&jobs.join(id))? {
                if record.id != *id {
                    return Err("Agent job record has an invalid ID".into());
                }
                records.push(record);
            }
        }
        records
    };
    for record in &records {
        if record.owner != *owner || ids.get(&record.id) != Some(&record.request.key) {
            return Err("Agent job belongs to another issue".into());
        }
        if matches!(
            record.status.as_str(),
            "preparing" | "running" | "publishing" | "merging"
        ) {
            return Err(
                "Wait for the issue's running job or publication to finish before deleting it"
                    .into(),
            );
        }
    }
    // Both phases are locked and validated before the remote check. Keep the
    // leases through deletion so the result cannot apply to a newer job.
    let selected = records
        .iter()
        .find(|record| record.id == id)
        .ok_or("The selected job was already removed")?;
    if !should_delete(selected)? {
        return Ok(false);
    }

    let mut worktree = None;
    for record in &records {
        if !record.worktree.as_os_str().is_empty() {
            if worktree.is_some()
                || (focus_addon_sdk::ISSUE_PROVIDERS.contains(&owner.as_str())
                    && record.id != group)
            {
                return Err("Unexpected worktree for the issue".into());
            }
            let candidate = Worktree::prepare(root, record, workspace)?;
            if !force_worktree {
                candidate.check_clean()?;
            }
            worktree = Some(candidate);
        }
    }

    fs::create_dir_all(&deletions).map_err(|error| error.to_string())?;
    write_journal(&journal, &records)?;

    let mut deleted = BTreeSet::new();
    for index in 0..records.len() {
        let record = &records[index];
        let sessions: Vec<_> = record
            .session_ids()
            .filter(|id| deleted.insert((record.request.assistant.clone(), (*id).to_owned())))
            .map(str::to_owned)
            .collect();
        if !sessions.is_empty() {
            delete_sessions(record, sessions)?;
        }
        if record.session_ids().next().is_some() {
            records[index].session_id = None;
            records[index].session_history.clear();
            write_journal(&journal, &records)?;
        }
    }
    if let Some(worktree) = worktree {
        if !force_worktree {
            worktree.check_clean()?;
        }
        worktree.remove(force_worktree)?;
    }
    for record in records {
        let directory = jobs.join(record.id);
        reject_symlink(&directory)?;
        match fs::remove_dir_all(directory) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error.to_string()),
        }
    }
    fs::remove_file(journal).map_err(|error| error.to_string())?;
    Ok(true)
}

fn write_journal(path: &Path, records: &[AgentRecord]) -> Result<(), String> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())
        .map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut file, records).map_err(|error| error.to_string())?;
    file.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    file.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<(), String> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_symlink() => {
            Err("Invalid agent data path (symbolic link)".into())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn read_record(directory: &Path) -> Result<Option<AgentRecord>, String> {
    reject_symlink(directory)?;
    let path = directory.join("job.json");
    reject_symlink(&path)?;
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn valid_job_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

struct Worktree {
    path: PathBuf,
    repository: PathBuf,
    registered: bool,
    _repository_lease: Option<crate::repository_jobs::Lease>,
    _worktree_lease: Option<crate::repository_jobs::Lease>,
}

impl Worktree {
    fn prepare(
        root: &Path,
        record: &AgentRecord,
        workspace: Option<&Path>,
    ) -> Result<Self, String> {
        let id = &record.id;
        let default_parent = root.join("worktrees");
        let parent = if record.worktree == default_parent.join(id) {
            default_parent
        } else {
            let common = git(
                &record.workspace,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let common = PathBuf::from(common.trim());
            if !common.starts_with(&record.workspace) || reject_symlink(&common).is_err() {
                return Err("Invalid agent worktree path".into());
            }
            common.join("focus-agent-worktrees")
        };
        if !valid_job_id(id)
            || record.worktree != parent.join(id)
            || reject_symlink(&record.worktree).is_err()
            || reject_symlink(&parent).is_err()
        {
            return Err("Invalid agent worktree path".into());
        }
        let path = if parent.exists() {
            parent
                .canonicalize()
                .map_err(|error| error.to_string())?
                .join(id)
        } else {
            record.worktree.clone()
        };
        if workspace.is_some_and(|workspace| workspace.starts_with(&path)) {
            return Err("Close editors using this worktree before removing the job; save any unsaved changes first".into());
        }
        Self::check_closed(&path)?;
        let repository = record.workspace.clone();
        let _repository_lease = if repository.exists() || path.exists() {
            Some(crate::repository_jobs::acquire(&repository)?)
        } else {
            None
        };
        let _worktree_lease = if path.exists() {
            Some(crate::repository_jobs::acquire(&path)?)
        } else {
            None
        };
        let name = path.to_str().ok_or("Unsupported worktree path")?;
        let listed = if _repository_lease.is_some() {
            git(&repository, &["worktree", "list", "--porcelain", "-z"])?
        } else {
            String::new()
        };
        let entry = listed.split("\0\0").find(|entry| {
            entry
                .split('\0')
                .next()
                .and_then(|field| field.strip_prefix("worktree "))
                == Some(name)
        });
        if entry.is_some_and(|entry| {
            entry
                .split('\0')
                .any(|field| field == "locked" || field.starts_with("locked "))
        }) {
            return Err("Unlock the issue worktree before removing it".into());
        }
        let registered = entry.is_some();
        if !registered && path.exists() {
            return Err("The job path is no longer a registered Git worktree; inspect it before removing this job".into());
        }
        Ok(Self {
            path,
            repository,
            registered,
            _repository_lease,
            _worktree_lease,
        })
    }
    fn check_closed(path: &Path) -> Result<(), String> {
        if crate::browser::registry::records()
            .map_err(|error| error.to_string())?
            .iter()
            .any(|editor| {
                editor
                    .workspace
                    .as_ref()
                    .is_some_and(|workspace| workspace.starts_with(path))
            })
        {
            return Err("Close editors using this worktree before removing the job; save any unsaved changes first".into());
        }
        Ok(())
    }

    fn check_clean(&self) -> Result<(), String> {
        reject_symlink(&self.path)?;
        if self.path.is_dir()
            && !git(
                &self.path,
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                    "--ignored=matching",
                ],
            )?
            .is_empty()
        {
            return Err("Save or move local worktree files before deleting the issue".into());
        }
        Ok(())
    }
    fn remove(self, force: bool) -> Result<(), String> {
        Self::check_closed(&self.path)?;
        if self.registered {
            let name = self.path.to_str().ok_or("Unsupported worktree path")?;
            let mut args = vec!["worktree", "remove"];
            if force {
                args.push("--force");
            }
            args.extend(["--", name]);
            git(&self.repository, &args)?;
        }
        crate::workspaces::forget(&self.path).map_err(|error| error.to_string())
    }
}

fn git(workspace: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.current_dir(workspace).args(args);
    services::run_cancelled(command, None, None, None).result()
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
