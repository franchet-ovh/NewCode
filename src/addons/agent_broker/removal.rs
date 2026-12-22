//! Guarded cleanup across addon and editor ownership boundaries.
use crate::addons::{container, packages, process, services};
use focus_addon_sdk::{AgentRecord, AgentSessionDeletion, Manifest};
use focus_addon_support::{
    agent::{self, Lease, issue_deletion, issue_key, job_id},
    runtime::Runtime,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use super::store::Store;

type Harnesses = BTreeMap<String, (PathBuf, Option<Arc<packages::Binding>>, Value)>;

#[cfg(test)]
fn remove_published(root: &Path, id: &str, workspace: Option<&Path>) -> Result<(), String> {
    remove_published_with(root, id, workspace, None)
}

pub(in crate::addons) fn remove_workspace_job(store: &Store, id: &str) -> Result<(), String> {
    store.refresh()?;
    remove_published_with(&store.root, id, Some(&store.workspace), Some(store))
}

fn remove_published_with(
    root: &Path,
    id: &str,
    workspace: Option<&Path>,
    store: Option<&Store>,
) -> Result<(), String> {
    let _lease = Lease::acquire(root, id, false)?;
    let directory = root.join("jobs").join(id);
    let record = read_record(root, id, store)?.ok_or("Unknown agent job")?;
    if record.id != id || record.status != "published" {
        return Err("Only published jobs can be removed".into());
    }
    let group = job_id(&record.owner, issue_key(&record.owner, &record.request.key));
    let deleting = if let Some(store) = store {
        store.deletion(&group)?.is_some()
    } else {
        issue_deletion(root, &record.owner, &record.request.key).exists()
    };
    if deleting {
        return Err("Issue deletion is pending in Agents".into());
    }
    Worktree::prepare(root, &record, workspace)?.remove(false)?;
    remove_artifacts(&directory)?;
    if let Some(store) = store {
        store.remove(&[id.into()], None)?;
    }
    Ok(())
}

#[cfg(test)]
fn delete_issue(
    root: &Path,
    id: &str,
    group: &str,
    workspace: Option<&Path>,
    harnesses: &Harnesses,
    pruning_sources: Option<&[Manifest]>,
    force: bool,
) -> Result<bool, String> {
    delete_issue_from(
        root,
        id,
        group,
        workspace,
        (harnesses, pruning_sources, force),
        None,
    )
}

pub(in crate::addons) fn delete_workspace_issue(
    store: &Store,
    runtime: Option<&crate::dev_container::Runtime>,
    id: &str,
    group: &str,
    harnesses: &Harnesses,
    pruning_sources: Option<&[Manifest]>,
    force: bool,
) -> Result<bool, String> {
    store.refresh()?;
    delete_issue_from(
        &store.root,
        id,
        group,
        Some(&store.workspace),
        (harnesses, pruning_sources, force),
        Some((store, runtime)),
    )
}

fn delete_issue_from(
    root: &Path,
    id: &str,
    group: &str,
    workspace: Option<&Path>,
    (harnesses, pruning_sources, force): (&Harnesses, Option<&[Manifest]>, bool),
    live: Option<(&Store, Option<&crate::dev_container::Runtime>)>,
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
        let (directory, pinned, settings) = harnesses.get(harness).ok_or_else(|| {
            format!("Install or update the {harness} addon to delete its saved sessions")
        })?;
        let binding = match pinned {
            Some(binding) => binding.clone(),
            None => Arc::new(packages::bind(directory)?),
        };
        let manifest = &binding.manifest;
        let cwd = if record.worktree.is_dir() {
            &record.worktree
        } else if record.workspace.is_dir() {
            &record.workspace
        } else {
            root
        };
        let attached = live.and_then(|(_, runtime)| runtime);
        let container_session = record
            .session_in_container
            .unwrap_or(record.container_worktree);
        let runtime = deletion_runtime(container_session, attached, &record.workspace)?;
        let command = if let Some(runtime) = runtime {
            let cwd = if record.container_worktree
                && agent::container_worktree_exists(runtime, &record.worktree, false)?
            {
                record.worktree.clone()
            } else {
                runtime
                    .container_path(cwd)
                    .or_else(|_| runtime.container_path(&record.workspace))?
            };
            container::session_deletion_command(manifest, runtime, &cwd).map_err(|error| {
                format!("Reconnect the job workspace Dev Container to delete its saved sessions: {error}")
            })?
        } else {
            let mut command = Command::new(binding.payload.join(&manifest.executable));
            command.arg("--agent-delete-sessions").current_dir(cwd);
            process::restrict_credentials(&mut command, manifest);
            command
        };
        let input = AgentSessionDeletion {
            settings: settings.clone(),
            sessions,
        };
        let input = serde_json::to_string(&input).map_err(|error| error.to_string())?;
        let output = focus_addon_support::agent::run(command, Some(input), None).result()?;
        if output.trim() != "Sessions deleted" {
            return Err(format!("{harness} did not confirm session deletion"));
        }
        Ok(())
    };
    delete_issue_records(
        root,
        id,
        group,
        workspace,
        force || pruning_sources.is_some(),
        should_delete,
        delete_sessions,
        live.map(|(store, _)| store),
    )
}

// Container-backed sessions use the current attachment for the same workspace.
fn deletion_runtime<'a>(
    container_session: bool,
    attached: Option<&'a Runtime>,
    workspace: &Path,
) -> Result<Option<&'a Runtime>, String> {
    if !container_session {
        return Ok(None);
    }
    let validate = || {
        let runtime = attached.ok_or("No Dev Container is attached".to_owned())?;
        let workspace = workspace
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let attached_workspace = runtime
            .host_workspace
            .canonicalize()
            .map_err(|error| error.to_string())?;
        if workspace != attached_workspace {
            return Err("The attached Dev Container belongs to another workspace".into());
        }
        Ok(Some(runtime))
    };
    validate().map_err(|error: String| {
        format!("Reconnect the job workspace Dev Container to delete its saved sessions: {error}")
    })
}

#[cfg(test)]
fn delete_issue_with(
    root: &Path,
    id: &str,
    group: &str,
    workspace: Option<&Path>,
    force_worktree: bool,
    should_delete: impl FnOnce(&AgentRecord) -> Result<bool, String>,
    delete_sessions: impl FnMut(&AgentRecord, Vec<String>) -> Result<(), String>,
) -> Result<bool, String> {
    delete_issue_records(
        root,
        id,
        group,
        workspace,
        force_worktree,
        should_delete,
        delete_sessions,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn delete_issue_records(
    root: &Path,
    id: &str,
    group: &str,
    workspace: Option<&Path>,
    force_worktree: bool,
    should_delete: impl FnOnce(&AgentRecord) -> Result<bool, String>,
    mut delete_sessions: impl FnMut(&AgentRecord, Vec<String>) -> Result<(), String>,
    store: Option<&Store>,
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
    let saved: Option<Vec<AgentRecord>> = if let Some(store) = store {
        store.deletion(group)?
    } else {
        match fs::read(&journal) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|error| error.to_string())?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        }
    };
    let selected = match &saved {
        Some(records) => records.iter().find(|r| r.id == id).cloned(),
        None => read_record(root, id, store)?,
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
            if let Some(record) = read_record(root, id, store)? {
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
    let checkpoint = |records: &[AgentRecord]| {
        if let Some(store) = store {
            store.save_deletion(group, records)
        } else {
            write_journal(&journal, records)
        }
    };
    checkpoint(&records)?;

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
            checkpoint(&records)?;
        }
    }
    if let Some(worktree) = worktree {
        if !force_worktree {
            worktree.check_clean()?;
        }
        worktree.remove(force_worktree)?;
    }
    let ids: Vec<_> = records.into_iter().map(|record| record.id).collect();
    for id in &ids {
        remove_artifacts(&jobs.join(id))?;
    }
    if let Some(store) = store {
        store.remove(&ids, Some(group))?;
    }
    fs::remove_file(journal)
        .or_else(|error| {
            if error.kind() == ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })
        .map_err(|error| error.to_string())?;
    Ok(true)
}

fn remove_artifacts(directory: &Path) -> Result<(), String> {
    reject_symlink(directory)?;
    match fs::remove_dir_all(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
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

fn read_record(
    root: &Path,
    id: &str,
    store: Option<&Store>,
) -> Result<Option<AgentRecord>, String> {
    if let Some(store) = store {
        return store.read(id);
    }
    let directory = root.join("jobs").join(id);
    reject_symlink(&directory)?;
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
    runtime: Option<Runtime>,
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
        if record.container_worktree && record.worktree_runtime.is_none() {
            return Err("Attach a Dev Container to remove the retained worktree".into());
        }
        if let Some(runtime) = &record.worktree_runtime {
            let runtime = Runtime::from(runtime.clone());
            let path = &record.worktree;
            if !valid_job_id(id)
                || runtime.host_workspace != record.workspace
                || (agent::container_worktree_path(
                    &runtime,
                    &agent::container_checkout_id(root, id)?,
                )? != *path
                    && agent::container_worktree_path(&runtime, id)? != *path)
            {
                return Err("Invalid container agent worktree path or runtime".into());
            }
            let lease = crate::repository_jobs::acquire(&record.workspace)?;
            let common = git(
                &record.workspace,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let expected = runtime.container_path(Path::new(common.trim_end_matches('\n')))?;
            let common = container_git(
                &runtime,
                &runtime.workspace_folder,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            if Path::new(common.trim_end_matches('\n')) != expected {
                return Err("The container's shared Git metadata is unavailable".into());
            }
            let exists = agent::container_worktree_exists(&runtime, path, false)?;
            let listing = container_git(
                &runtime,
                &runtime.workspace_folder,
                &["worktree", "list", "--porcelain", "-z"],
            )?;
            let entry = agent::registered_worktree(&listing, path);
            if let Some(entry) = entry {
                for field in entry
                    .split('\0')
                    .filter(|field| field.starts_with("locked"))
                {
                    if field.strip_prefix("locked ") != Some(agent::CONTAINER_WORKTREE_LOCK) {
                        return Err("Unlock the issue worktree before removing it".into());
                    }
                }
            } else if exists {
                return Err("The container path is no longer a registered Git worktree".into());
            }
            if exists {
                let top = container_git(&runtime, path, &["rev-parse", "--show-toplevel"])?;
                let common = container_git(
                    &runtime,
                    path,
                    &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                )?;
                if Path::new(top.trim_end_matches('\n')) != path
                    || Path::new(common.trim_end_matches('\n')) != expected
                {
                    return Err(
                        "The container worktree no longer belongs to the shared repository".into(),
                    );
                }
            }
            return Ok(Self {
                path: path.clone(),
                repository: record.workspace.clone(),
                registered: entry.is_some(),
                runtime: Some(runtime),
                _repository_lease: Some(lease),
                _worktree_lease: None,
            });
        }
        let default_parent = root.join("worktrees");
        let parent = if record.worktree == default_parent.join(id) {
            default_parent
        } else if let Ok(legacy) = crate::app_paths::agents()
            && record.worktree == legacy.join("worktrees").join(id)
        {
            legacy.join("worktrees")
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
            runtime: None,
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
        let args = [
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
            "--ignored=matching",
        ];
        let status = if let Some(runtime) = &self.runtime {
            if agent::container_worktree_exists(runtime, &self.path, false)? {
                container_git(runtime, &self.path, &args)?
            } else {
                String::new()
            }
        } else {
            reject_symlink(&self.path)?;
            if self.path.is_dir() {
                git(&self.path, &args)?
            } else {
                String::new()
            }
        };
        if !status.is_empty() {
            return Err("Save or move local worktree files before deleting the issue".into());
        }
        Ok(())
    }
    fn remove(self, force: bool) -> Result<(), String> {
        if let Some(runtime) = &self.runtime {
            if !force {
                self.check_clean()?;
            }
            if self.registered {
                agent::remove_container_worktree(runtime, &self.path, force)?;
            } else if agent::container_worktree_exists(runtime, &self.path, false)? {
                return Err("The container worktree path appeared during deletion".into());
            }
            return Ok(());
        }
        reject_symlink(&self.path)?;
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

fn container_git(runtime: &Runtime, workspace: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = agent::worktree_git_command(workspace, Some(runtime));
    command.args(args);
    services::run_cancelled(command, None, None, None).result()
}

fn git(workspace: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.current_dir(workspace).args(args);
    services::run_cancelled(command, None, None, None).result()
}

#[cfg(test)]
mod tests;
