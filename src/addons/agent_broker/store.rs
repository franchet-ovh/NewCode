//! Editor-owned Agents records, serialized with ordinary workspace settings writes.
use focus_addon_sdk::{AgentRecord, Runtime};
use focus_addon_support::agent::{Lease, job_id};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(in crate::addons) struct Store {
    pub workspace: PathBuf,
    pub root: PathBuf,
    pub legacy: PathBuf,
    pub runtime: Option<Runtime>,
    settings: PathBuf,
}

impl Store {
    pub fn new(workspace: &Path, runtime: Option<Runtime>) -> Result<Self, String> {
        let workspace =
            crate::app_paths::workspace_path(workspace).map_err(|error| error.to_string())?;
        let directory =
            crate::app_paths::workspace_dir(&workspace).map_err(|error| error.to_string())?;
        Ok(Self {
            workspace,
            root: directory.join("agents"),
            legacy: crate::app_paths::agents().map_err(|error| error.to_string())?,
            runtime,
            settings: directory.join("settings.toml"),
        })
    }

    fn encode(&self, record: &AgentRecord) -> Result<String, String> {
        let mut data = serde_json::to_value(record).map_err(|error| error.to_string())?;
        let fields = data.as_object_mut().ok_or("Invalid Agents record")?;
        fields.remove("workspace");
        fields.remove("worktree_runtime");
        if record.worktree == self.root.join("worktrees").join(&record.id) {
            fields.remove("worktree");
            fields.insert("local_checkout".into(), Value::Bool(true));
        } else if record.worktree == self.legacy.join("worktrees").join(&record.id) {
            fields.remove("worktree");
            fields.insert("legacy_checkout".into(), Value::Bool(true));
        }
        serde_json::to_string(&data).map_err(|error| error.to_string())
    }

    fn decode(&self, id: &str, data: &str) -> Result<AgentRecord, String> {
        let mut data: Value = serde_json::from_str(data).map_err(|error| error.to_string())?;
        let fields = data.as_object_mut().ok_or("Invalid Agents record")?;
        let path_value =
            |path: &Path| serde_json::to_value(path).map_err(|error| error.to_string());
        fields.insert("workspace".into(), path_value(&self.workspace)?);
        if fields.get("local_checkout") == Some(&Value::Bool(true)) {
            fields.insert(
                "worktree".into(),
                path_value(&self.root.join("worktrees").join(id))?,
            );
        } else if fields.get("legacy_checkout") == Some(&Value::Bool(true)) {
            fields.insert(
                "worktree".into(),
                path_value(&self.legacy.join("worktrees").join(id))?,
            );
        }
        if fields.get("container_worktree") == Some(&Value::Bool(true)) {
            fields.insert(
                "worktree_runtime".into(),
                serde_json::to_value(&self.runtime).map_err(|error| error.to_string())?,
            );
        }
        let record: AgentRecord =
            serde_json::from_value(data).map_err(|error| error.to_string())?;
        if record.id != id || job_id(&record.owner, &record.request.key) != id {
            return Err("Workspace contains an invalid Agents job ID".into());
        }
        Ok(record)
    }

    pub fn list(&self) -> Result<Vec<AgentRecord>, String> {
        let settings = self.settings()?;
        let mut records = settings
            .agent_jobs
            .iter()
            .map(|(id, data)| self.decode(id, data).map(|record| (id.clone(), record)))
            .collect::<Result<std::collections::BTreeMap<_, _>, _>>()?;
        for group in settings.agent_deletions.values() {
            for mut record in self.decode_group(group)? {
                record.status = "deleting".into();
                record.message = "Issue deletion pending".into();
                records.insert(record.id.clone(), record);
            }
        }
        Ok(records.into_values().collect())
    }

    fn settings(&self) -> Result<crate::settings::Settings, String> {
        Ok(crate::settings::read_workspace_definition(&self.settings)?.unwrap_or_default())
    }

    pub fn read(&self, id: &str) -> Result<Option<AgentRecord>, String> {
        self.settings()?
            .agent_jobs
            .get(id)
            .map(|data| self.decode(id, data))
            .transpose()
    }

    fn decode_group(&self, records: &[String]) -> Result<Vec<AgentRecord>, String> {
        records
            .iter()
            .map(|data| {
                let value: Value = serde_json::from_str(data).map_err(|error| error.to_string())?;
                self.decode(
                    value["id"].as_str().ok_or("Missing deletion record ID")?,
                    data,
                )
            })
            .collect()
    }

    pub fn deletion(&self, group: &str) -> Result<Option<Vec<AgentRecord>>, String> {
        self.settings()?
            .agent_deletions
            .get(group)
            .map(|records| self.decode_group(records))
            .transpose()
    }

    pub fn save_deletion(&self, group: &str, records: &[AgentRecord]) -> Result<(), String> {
        let records = records
            .iter()
            .map(|record| self.encode(record))
            .collect::<Result<Vec<_>, _>>()?;
        self.transaction(|settings| {
            settings.agent_deletions.insert(group.into(), records);
            Ok(())
        })
    }

    pub fn save(&self, record: &AgentRecord) -> Result<(), String> {
        self.save_current(record, || Ok(()))
    }

    pub fn save_current(
        &self,
        record: &AgentRecord,
        check_scope: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        self.save_record(record, false, check_scope)
    }

    pub fn save_worker(&self, record: &AgentRecord) -> Result<(), String> {
        self.save_record(record, true, || Ok(()))
    }

    fn save_record(
        &self,
        record: &AgentRecord,
        worker: bool,
        check_scope: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if record.workspace != self.workspace
            || record.id != job_id(&record.owner, &record.request.key)
        {
            return Err("Agents job does not belong to this workspace".into());
        }
        self.update(|jobs| {
            check_scope()?;
            if worker {
                let current = jobs.get(&record.id).ok_or("Agents job no longer exists")?;
                let current = self.decode(&record.id, current)?;
                if !matches!(current.status.as_str(), "preparing" | "running")
                    || current.request.metadata["workflow_attempt"]
                        != record.request.metadata["workflow_attempt"]
                {
                    return Err("Agents job already finished or was replaced".into());
                }
            }
            jobs.insert(record.id.clone(), self.encode(record)?);
            Ok(())
        })
    }

    pub fn remove(&self, ids: &[String], group: Option<&str>) -> Result<(), String> {
        self.transaction(|settings| {
            for id in ids {
                settings.agent_jobs.remove(id);
            }
            if let Some(group) = group {
                settings.agent_deletions.remove(group);
            }
            Ok(())
        })
    }

    fn update(
        &self,
        update: impl FnOnce(&mut std::collections::BTreeMap<String, String>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.transaction(|settings| update(&mut settings.agent_jobs))
    }

    fn transaction(
        &self,
        update: impl FnOnce(&mut crate::settings::Settings) -> Result<(), String>,
    ) -> Result<(), String> {
        let _lock = crate::settings::workspace_lock(&self.settings)?;
        let mut document =
            crate::settings::read_workspace_definition::<toml::Table>(&self.settings)?
                .unwrap_or_default();
        let mut settings: crate::settings::Settings = toml::Value::Table(document.clone())
            .try_into()
            .map_err(|error: toml::de::Error| error.to_string())?;
        update(&mut settings)?;
        document.insert(
            "workspace".into(),
            toml::Value::try_from(&self.workspace).map_err(|error| error.to_string())?,
        );
        for (field, value) in [
            ("agent_jobs", toml::Value::try_from(settings.agent_jobs)),
            (
                "agent_deletions",
                toml::Value::try_from(settings.agent_deletions),
            ),
        ] {
            let value = value.map_err(|error| error.to_string())?;
            if value.as_table().is_some_and(toml::Table::is_empty) {
                document.remove(field);
            } else {
                document.insert(field.into(), value);
            }
        }
        crate::settings::write_workspace_definition(&self.settings, &document)
    }

    pub fn refresh(&self) -> Result<Vec<AgentRecord>, String> {
        self.migrate_deletions()?;
        let deferred = self.migrate()?;
        let mut records = self.list()?;
        for record in &mut records {
            if !matches!(record.status.as_str(), "preparing" | "running") {
                continue;
            }
            let Some(_lease) = Lease::try_acquire(&self.root, &record.id, false)? else {
                continue;
            };
            let Some(mut fresh) = self.read(&record.id)? else {
                continue;
            };
            if matches!(fresh.status.as_str(), "preparing" | "running") {
                fresh.status = "interrupted".into();
                fresh.message =
                    "The previous editor stopped. Worktree retained; retry explicitly.".into();
                self.save(&fresh)?;
            }
            *record = fresh;
        }
        let current: std::collections::BTreeSet<_> =
            records.iter().map(|record| record.id.clone()).collect();
        records.extend(
            deferred
                .into_iter()
                .filter(|record| !current.contains(&record.id)),
        );
        Ok(records)
    }

    fn is_legacy_job(&self, record: &AgentRecord) -> bool {
        record.id == job_id(&record.owner, &record.request.key)
            && record.workspace.canonicalize().ok().as_ref() == Some(&self.workspace)
    }

    fn import_context(&self, record: &mut AgentRecord) {
        record.workspace = self.workspace.clone();
        record.container_worktree |= record.worktree_runtime.is_some();
        let runtime_file = self
            .legacy
            .join("jobs")
            .join(&record.id)
            .join("session-runtime.json");
        record.session_in_container = fs::read(runtime_file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Option<Runtime>>(&bytes).ok())
            .map(|runtime| runtime.is_some())
            .or(record.session_in_container);
        record.worktree_runtime = self.runtime.clone().filter(|_| record.container_worktree);
    }

    fn migrate_deletions(&self) -> Result<(), String> {
        use focus_addon_support::agent::issue_key;
        let entries = match fs::read_dir(self.legacy.join("deletions")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.to_string()),
        };
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_file()
            {
                continue;
            }
            let name = entry.file_name();
            let Some(group) = name.to_str() else { continue };
            let path = entry.path();
            let read = || {
                fs::read(&path)
                    .ok()
                    .and_then(|data| serde_json::from_slice::<Vec<AgentRecord>>(&data).ok())
            };
            let matches = |records: &Vec<AgentRecord>| {
                !records.is_empty()
                    && records.iter().all(|record| {
                        self.is_legacy_job(record)
                            && job_id(&record.owner, issue_key(&record.owner, &record.request.key))
                                == group
                    })
            };
            if !read().as_ref().is_some_and(matches) {
                continue;
            }
            let Some(_group) = Lease::try_acquire(&self.legacy, &format!("delete-{group}"), false)?
            else {
                continue;
            };
            let Some(mut records) = read().filter(matches) else {
                continue;
            };
            let mut leases = Vec::new();
            for record in &mut records {
                let Some(legacy) = Lease::try_acquire(&self.legacy, &record.id, false)? else {
                    break;
                };
                let Some(current) = Lease::try_acquire(&self.root, &record.id, false)? else {
                    break;
                };
                leases.push((legacy, current));
                self.import_context(record);
            }
            if leases.len() != records.len() {
                continue;
            }
            if self.deletion(group)?.is_none() {
                self.save_deletion(group, &records)?;
            }
            fs::remove_file(path).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn migrate(&self) -> Result<Vec<AgentRecord>, String> {
        let mut deferred = Vec::new();
        let directories = match fs::read_dir(self.legacy.join("jobs")) {
            Ok(directories) => directories,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(deferred),
            Err(error) => return Err(error.to_string()),
        };
        for directory in directories {
            let directory = directory.map_err(|error| error.to_string())?;
            if !directory
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                continue;
            }
            let path = directory.path();
            let legacy_file = path.join("job.json");
            let read = || {
                fs::read(&legacy_file)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<AgentRecord>(&bytes).ok())
            };
            let matches = |record: &AgentRecord| {
                directory.file_name().to_str() == Some(&record.id) && self.is_legacy_job(record)
            };
            let Some(record) = read().filter(matches) else {
                continue;
            };
            let Some(_legacy) = Lease::try_acquire(&self.legacy, &record.id, false)? else {
                let mut record = record;
                self.import_context(&mut record);
                record.status = "running".into();
                record.message =
                    "Waiting for the previous Agents worker to release this job".into();
                deferred.push(record);
                continue;
            };
            let Some(mut record) = read().filter(matches) else {
                continue;
            };
            let Some(_current) = Lease::try_acquire(&self.root, &record.id, false)? else {
                continue;
            };
            self.import_context(&mut record);
            self.update(|jobs| {
                if !jobs.contains_key(&record.id) {
                    jobs.insert(record.id.clone(), self.encode(&record)?);
                }
                Ok(())
            })?;
            let destination = self.root.join("jobs").join(&record.id);
            fs::create_dir_all(&destination).map_err(|error| error.to_string())?;
            for artifact in fs::read_dir(&path).map_err(|error| error.to_string())? {
                let artifact = artifact.map_err(|error| error.to_string())?;
                let name = artifact.file_name();
                if name != "job.json"
                    && name != "session-runtime.json"
                    && !destination.join(&name).exists()
                {
                    fs::rename(artifact.path(), destination.join(name))
                        .map_err(|error| error.to_string())?;
                }
            }
            let runtime_file = path.join("session-runtime.json");
            if runtime_file.exists() {
                fs::remove_file(runtime_file).map_err(|error| error.to_string())?;
            }
            fs::remove_file(legacy_file).map_err(|error| error.to_string())?;
        }
        Ok(deferred)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use focus_addon_sdk::{AgentRequest, AssistantSession};

    fn store(base: &Path, name: &str) -> Store {
        let directory = base.join(name);
        fs::create_dir_all(&directory).unwrap();
        Store {
            workspace: directory.clone(),
            root: directory.join("agents"),
            legacy: base.join("legacy"),
            runtime: None,
            settings: directory.join("settings.toml"),
        }
    }

    fn job(store: &Store, status: &str) -> AgentRecord {
        AgentRecord {
            id: job_id("github", "issue-1"),
            owner: "github".into(),
            workspace: store.workspace.clone(),
            worktree: PathBuf::new(),
            worktree_runtime: None,
            container_worktree: false,
            session_in_container: None,
            request: AgentRequest {
                key: "issue-1".into(),
                assistant: "codex".into(),
                remote: "origin".into(),
                branch: "issue-1".into(),
                session: AssistantSession {
                    selection: Default::default(),
                    prompt: "Fix issue".into(),
                },
                skill: "solve-issue".into(),
                metadata: serde_json::json!({"title": "Issue", "labels": [null, "bug"]}),
                retry: false,
            },
            status: status.into(),
            message: String::new(),
            session_id: Some("session-1".into()),
            session_history: vec!["session-0".into()],
            diagnostic: None,
            failure: None,
            result: None,
            usage_attempts: Vec::new(),
            pr_url: None,
            tree_fingerprint: None,
        }
    }

    #[test]
    fn editor_saves_and_job_updates_preserve_each_others_state() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path(), "a");
        let b = store(dir.path(), "b");
        let mut job = job(&a, "completed");
        job.worktree = a.root.join("worktrees").join(&job.id);
        let stale_settings = crate::settings::Settings {
            right_width: 395.,
            ..Default::default()
        };
        std::thread::scope(|scope| {
            let edit = scope.spawn(|| {
                for _ in 0..10 {
                    crate::settings::write_workspace(&a.settings, &stale_settings).unwrap();
                }
            });
            for _ in 0..10 {
                a.save(&job).unwrap();
            }
            edit.join().unwrap();
        });
        let saved = a.read(&job.id).unwrap().unwrap();
        assert_eq!(saved.worktree, job.worktree);
        assert_eq!(saved.request.metadata, job.request.metadata);
        assert_eq!(saved.session_history, job.session_history);
        assert_eq!(a.settings().unwrap().right_width, 395.);
        assert!(b.list().unwrap().is_empty());
        assert!(b.save(&job).is_err());
    }

    #[test]
    fn container_runtime_is_taken_from_the_current_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = store(dir.path(), "a");
        let mut job = job(&a, "completed");
        job.container_worktree = true;
        job.session_in_container = Some(true);
        job.worktree = "/home/user/.local/share/focus-editor/agents/worktrees"
            .parse::<PathBuf>()
            .unwrap()
            .join(&job.id);
        let original = Runtime {
            host_workspace: a.workspace.clone(),
            container_id: "old-container".into(),
            workspace_folder: "/work".into(),
            remote_user: Some("user".into()),
            workspace_storage: None,
        };
        job.worktree_runtime = Some(original.clone());
        a.save(&job).unwrap();
        let persisted = fs::read_to_string(&a.settings).unwrap();
        assert!(!persisted.contains("old-container"));
        assert!(!persisted.contains("worktree_runtime"));
        assert!(!persisted.contains("host_workspace"));
        assert!(a.read(&job.id).unwrap().unwrap().worktree_runtime.is_none());
        let attached = Runtime {
            container_id: "new-container".into(),
            ..original
        };
        a.runtime = Some(attached.clone());
        assert_eq!(
            a.read(&job.id).unwrap().unwrap().worktree_runtime,
            Some(attached)
        );
    }

    #[test]
    fn migration_defers_active_workers_and_retries_failed_writes() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path(), "a");
        let b = store(dir.path(), "b");
        let job = job(&a, "running");
        let directory = a.legacy.join("jobs").join(&job.id);
        let file = directory.join("job.json");
        fs::create_dir_all(&directory).unwrap();
        fs::write(&file, serde_json::to_vec(&job).unwrap()).unwrap();
        fs::write(directory.join("output.log"), "worker output").unwrap();

        let worker = Lease::acquire(&a.legacy, &job.id, false).unwrap();
        assert!(b.refresh().unwrap().is_empty());
        assert_eq!(a.refresh().unwrap()[0].status, "running");
        assert!(a.list().unwrap().is_empty());
        assert!(file.is_file());
        drop(worker);

        fs::write(&a.settings, "invalid = [").unwrap();
        assert!(a.refresh().is_err());
        assert!(file.is_file());
        fs::remove_file(&a.settings).unwrap();

        let recovered = a.refresh().unwrap();
        assert_eq!(recovered[0].id, job.id);
        assert_eq!(recovered[0].status, "interrupted");
        assert!(!file.exists());
        assert_eq!(
            fs::read_to_string(a.root.join("jobs").join(&job.id).join("output.log")).unwrap(),
            "worker output"
        );
        assert_eq!(a.refresh().unwrap().len(), 1);
    }

    #[test]
    fn running_job_is_recovered_only_after_its_lock_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path(), "a");
        let job = job(&a, "running");
        let lease = Lease::acquire(&a.root, &job.id, false).unwrap();
        a.save(&job).unwrap();
        assert_eq!(a.refresh().unwrap()[0].status, "running");
        drop(lease);
        assert_eq!(a.refresh().unwrap()[0].status, "interrupted");
    }

    #[test]
    fn deletion_progress_is_reloaded_and_removed_with_the_job() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path(), "a");
        let mut job = job(&a, "completed");
        a.save(&job).unwrap();
        job.session_id = None;
        job.session_history.clear();
        a.save_deletion(&job.id, std::slice::from_ref(&job))
            .unwrap();
        let pending = a.list().unwrap();
        assert_eq!(pending[0].status, "deleting");
        assert!(pending[0].session_ids().next().is_none());
        a.remove(std::slice::from_ref(&job.id), Some(&job.id))
            .unwrap();
        assert!(a.list().unwrap().is_empty());
        assert!(a.deletion(&job.id).unwrap().is_none());
    }
    #[test]
    fn stale_workspace_save_leaves_the_record_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path(), "a");
        let mut record = job(&a, "completed");
        a.save(&record).unwrap();
        record.status = "publishing".into();
        assert!(
            a.save_current(&record, || Err("Workspace changed".into()))
                .is_err()
        );
        assert_eq!(a.read(&record.id).unwrap().unwrap().status, "completed");
    }

    #[test]
    fn late_worker_cannot_overwrite_a_replacement_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path(), "a");
        let mut first = job(&a, "running");
        first.request.metadata["workflow_attempt"] = 1.into();
        a.save(&first).unwrap();
        let mut replacement = first.clone();
        replacement.request.metadata["workflow_attempt"] = 2.into();
        a.save(&replacement).unwrap();

        first.status = "completed".into();
        assert!(a.save_worker(&first).is_err());
        assert_eq!(a.read(&replacement.id).unwrap().unwrap().status, "running");
        replacement.status = "completed".into();
        a.save_worker(&replacement).unwrap();
        assert_eq!(
            a.read(&replacement.id).unwrap().unwrap().status,
            "completed"
        );
    }

    #[test]
    fn migration_retains_a_partially_completed_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let a = store(dir.path(), "a");
        let mut record = job(&a, "published");
        let old_job = a.legacy.join("jobs").join(&record.id);
        let old_journal = a.legacy.join("deletions").join(&record.id);
        fs::create_dir_all(&old_job).unwrap();
        fs::create_dir_all(old_journal.parent().unwrap()).unwrap();
        fs::write(
            old_job.join("job.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        record.session_id = None;
        record.session_history.clear();
        fs::write(&old_journal, serde_json::to_vec(&[&record]).unwrap()).unwrap();
        let records = a.refresh().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, "deleting");
        assert!(records[0].session_ids().next().is_none());
        assert!(!old_journal.exists());
        assert_eq!(a.refresh().unwrap()[0].status, "deleting");
    }
}
