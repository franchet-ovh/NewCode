use super::*;
fn fixture() -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    Manager,
    Manifest,
    AgentRequest,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    let origin = root.join("origin.git");
    command(&root, &["init", "--bare", origin.to_str().unwrap()]).unwrap();
    command(&repo, &["init", "-b", "main"]).unwrap();
    command(&repo, &["config", "user.name", "Agent test"]).unwrap();
    command(&repo, &["config", "user.email", "agent@example.test"]).unwrap();
    fs::write(repo.join("file"), "base").unwrap();
    command(&repo, &["add", "."]).unwrap();
    command(&repo, &["commit", "-m", "initial"]).unwrap();
    command(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    )
    .unwrap();
    command(&repo, &["push", "origin", "main:refs/heads/ai/issue-1"]).unwrap();
    let worker = root.join("worker");
    fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"session_id\":\"session-1\"}' '{\"result\":{\"status\":\"ready\",\"summary\":\"fixture complete\",\"tests\":[\"fixture check\"],\"title\":\"Fix\",\"body\":\"Done\"}}'\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
    let mut manager = Manager::default();
    manager.load_from(root.join("agents")).unwrap();
    let manifest = Manifest {
        id: "github".into(),
        ..Default::default()
    };
    let request = AgentRequest {
        key: "owner/repo#1".into(),
        assistant: "fixture".into(),
        remote: "origin".into(),
        branch: "ai/issue-1".into(),
        session: focus_addon_sdk::AssistantSession {
            selection: Default::default(),
            prompt: "fix".into(),
        },
        skill: "fixture skill".into(),
        metadata: serde_json::json!({"title":"Issue 1"}),
        retry: false,
    };
    (temp, repo, worker, manager, manifest, request)
}
fn wait(manager: &mut Manager, id: &str) -> AgentRecord {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        manager.poll();
        let record = manager.records.get(id).unwrap();
        if !active(&record.status) {
            return record.clone();
        }
        assert!(
            Instant::now() < until,
            "Agent did not finish: {}",
            record.message
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn publication_rebase_checkpoint_resumes_the_original_session_and_retains_usage() {
    let (_temp, repo, worker, mut manager, manifest, request) = fixture();
    let root = manager.root.clone().unwrap();
    let ctx = egui::Context::default();
    let mut script = fs::read_to_string(&worker).unwrap();
    script.push_str(
        r#"printf '%s\n' '{"usage":{"id":"first","tokens":{"input_tokens":10,"output_tokens":0}}}' '{"usage":{"id":"first","tokens":{"input_tokens":20,"output_tokens":0}}}'
"#,
    );
    fs::write(&worker, script).unwrap();
    for file in ["first", "second"] {
        fs::write(repo.join(file), "original").unwrap();
    }
    command(&repo, &["add", "."]).unwrap();
    command(&repo, &["commit", "-m", "original files"]).unwrap();
    command(&repo, &["push", "origin", "main:refs/heads/ai/issue-1"]).unwrap();
    let job = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request,
            ctx.clone(),
        )
        .unwrap();
    let mut job = wait(&mut manager, &job.id);
    assert_eq!(job.status, "completed");
    for file in ["first", "second"] {
        fs::write(job.worktree.join(file), "agent").unwrap();
        command(&job.worktree, &["add", file]).unwrap();
        command(&job.worktree, &["commit", "-m", file]).unwrap();
        fs::write(repo.join(file), "base").unwrap();
    }
    command(&repo, &["add", "."]).unwrap();
    command(&repo, &["commit", "-m", "advance base"]).unwrap();
    let conflict = focus_addon_sdk::AgentRebaseConflict {
        original_head: command(&job.worktree, &["rev-parse", "HEAD"]).unwrap(),
        base_commit: command(&repo, &["rev-parse", "HEAD"]).unwrap(),
    };
    job.tree_fingerprint = Some(worktree_fingerprint(&job.worktree).unwrap());
    save(&root, &job).unwrap();
    manager.records.insert(job.id.clone(), job.clone());
    manager
        .update(
            "github",
            &job.id,
            "publishing".into(),
            "Publishing".into(),
            None,
            None,
        )
        .unwrap();
    manager
        .update(
            "github",
            &job.id,
            "completed".into(),
            "Waiting for Agents to resolve rebase conflicts".into(),
            None,
            Some(AgentCheckpoint::RebaseConflict {
                attempt: job.request.metadata["workflow_attempt"].as_u64().unwrap(),
                conflict: conflict.clone(),
            }),
        )
        .unwrap();
    let mut pending = manager.records[&job.id].clone();
    assert!(!manager.publishing.contains_key(&job.id));
    assert_eq!(pending.request.metadata["rebase_repair_attempts"], 1);
    drop(manager);
    let mut manager = Manager::default();
    manager.load_from(root).unwrap();
    fs::write(
            &worker,
            r#"#!/bin/sh
set -eu
case "$(cat)" in
    *session-1*) ;;
    *) exit 1 ;;
esac
test "$(git diff --name-only --diff-filter=U)" = first
printf 'base and agent' >first
git add first
GIT_EDITOR=true git rebase --continue || test "$(git diff --name-only --diff-filter=U)" = second
printf 'base and agent' >second
git add second
GIT_EDITOR=true git rebase --continue
printf '%s\n' '{"usage":{"id":"first","tokens":{"input_tokens":20,"output_tokens":0}}}' '{"usage":{"id":"second","tokens":{"input_tokens":30,"output_tokens":4}}}'
printf '%s\n' '{"result":{"status":"ready","summary":"Resolved and validated","tests":[],"title":"Fix","body":"Done"}}'
"#,
        ).unwrap();
    pending.request.retry = true;
    manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            pending.request.clone(),
            ctx.clone(),
        )
        .unwrap();
    let done = wait(&mut manager, &job.id);
    let counts = |attempt: usize| {
        assert_eq!(done.usage_attempts[attempt].len(), 1);
        *done.usage_attempts[attempt].values().next().unwrap()
    };
    assert_eq!(counts(0).input_tokens, Some(20));
    assert_eq!(counts(0).output_tokens, Some(0));
    assert_eq!(counts(1).input_tokens, Some(30));
    assert_eq!(counts(1).output_tokens, Some(4));

    let mut legacy = serde_json::to_value(&done).unwrap();
    legacy.as_object_mut().unwrap().remove("usage_attempts");
    assert!(
        serde_json::from_value::<AgentRecord>(legacy)
            .unwrap()
            .usage_attempts
            .is_empty()
    );
    assert_eq!(done.status, "completed", "{}", done.message);
    assert!(done.request.metadata["rebase_repair_pending"].is_null());
    assert_eq!(
        done.tree_fingerprint,
        Some(worktree_fingerprint(&done.worktree).unwrap())
    );
    for file in ["first", "second"] {
        assert_eq!(
            fs::read_to_string(done.worktree.join(file)).unwrap(),
            "base and agent"
        );
    }
    assert_eq!(
        command(&done.worktree, &["rev-parse", "HEAD~2"]).unwrap(),
        conflict.base_commit
    );
    let stale = manager
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            pending.request,
            ctx,
        )
        .unwrap();
    assert_eq!(stale.status, "completed");
}

#[test]
fn blocked_planning_retains_sanitized_diagnostic_and_retry_clears_it() {
    let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
    request.session.selection.mode = "plan".into();
    fs::write(&worker, r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"diagnostic":"fatal: read-only file system (api_key=fixture-secret)"}' '{"result":{"status":"blocked","summary":"Repository inspection failed","tests":[],"title":"","body":""}}'
"#).unwrap();
    let ctx = egui::Context::default();
    let record = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            ctx.clone(),
        )
        .unwrap();
    let blocked = wait(&mut manager, &record.id);
    assert_eq!(blocked.status, "blocked");
    assert_eq!(blocked.message, "Repository inspection failed");
    let job_file = manager
        .root
        .as_ref()
        .unwrap()
        .join("jobs")
        .join(&record.id)
        .join("job.json");
    let saved: AgentRecord = serde_json::from_slice(&fs::read(job_file).unwrap()).unwrap();
    assert_eq!(
        saved.diagnostic.as_deref(),
        Some("fatal: read-only file system (api_key=[redacted]")
    );
    fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nexit 1\n").unwrap();
    request.retry = true;
    manager
        .start("github".into(), repo, manifest, worker, request, ctx)
        .unwrap();
    let failed = wait(&mut manager, &record.id);
    assert_eq!(failed.status, "blocked");
    assert!(failed.message.contains("worker exited"));
    assert!(failed.diagnostic.is_none());
}

#[test]
fn deletion_replies_keep_both_jobs_on_failure_and_clear_both_on_success() {
    let (_temp, repo, _worker, mut manager, _manifest, request) = fixture();
    let root = manager.root.clone().unwrap();
    let id = "a".repeat(64);
    let record = AgentRecord {
        id: id.clone(),
        owner: "github".into(),
        workspace: repo,
        worktree: root.join("worktrees").join(&id),
        worktree_runtime: None,
        container_worktree: false,
        session_in_container: None,
        request,
        status: "published".into(),
        message: "Published".into(),
        session_id: None,
        session_history: vec![],
        diagnostic: None,
        failure: None,
        result: None,
        pr_url: None,
        usage_attempts: vec![],
        tree_fingerprint: None,
    };
    save(&root, &record).unwrap();
    let mut plan = record.clone();
    plan.request.key.push_str(":plan");
    plan.id = services::job_id(&plan.owner, &plan.request.key);
    plan.worktree.clear();
    plan.status = "planned".into();
    save(&root, &plan).unwrap();
    let plan_id = plan.id.clone();
    manager.records.insert(plan_id.clone(), plan);
    manager.records.insert(id.clone(), record);
    let (sender, receiver) = mpsc::channel();
    manager
        .removing
        .insert(issue_group(&manager.records[&id]), receiver);
    sender
        .send(focus_addon_sdk::ServiceReply::error(
            "agent",
            "Worktree has local changes",
        ))
        .unwrap();
    manager.poll();
    assert!(manager.records.contains_key(&id));
    assert!(manager.records.contains_key(&plan_id));
    assert!(manager.error.as_ref().unwrap().contains("local changes"));
    let (sender, receiver) = mpsc::channel();
    manager
        .removing
        .insert(issue_group(&manager.records[&id]), receiver);
    sender
        .send(focus_addon_sdk::ServiceReply::success("Issue deleted"))
        .unwrap();
    manager.poll();
    assert!(!manager.records.contains_key(&id));
    assert!(!manager.records.contains_key(&plan_id));
    assert!(!manager.is_removing(&id));
    assert!(manager.error.is_none());
}

#[test]
fn startup_prune_snapshots_github_groups_and_refreshes_deleted_jobs() {
    let (_temp, repo, _worker, manager, _manifest, request) = fixture();
    let root = manager.root.clone().unwrap();
    let implementation = AgentRecord {
        id: services::job_id("github", &request.key),
        owner: "github".into(),
        workspace: repo,
        worktree: PathBuf::new(),
        worktree_runtime: None,
        container_worktree: false,
        session_in_container: None,
        request,
        status: "merged".into(),
        message: String::new(),
        session_id: None,
        session_history: vec![],
        diagnostic: None,
        failure: None,
        result: None,
        pr_url: None,
        usage_attempts: vec![],
        tree_fingerprint: None,
    };
    let mut plan = implementation.clone();
    plan.request.key.push_str(":plan");
    plan.id = services::job_id(&plan.owner, &plan.request.key);
    plan.status = "planned".into();
    let mut other = implementation.clone();
    other.owner = "other".into();
    other.id = services::job_id(&other.owner, &other.request.key);
    for record in [&implementation, &plan, &other] {
        save(&root, record).unwrap();
    }

    let mut restored = Manager::default();
    restored.load_from(root.clone()).unwrap();
    let (group, id) = restored.startup_issues.pop_first().unwrap();
    assert_eq!(group, implementation.id);
    assert!(id == implementation.id || id == plan.id);
    assert!(restored.startup_issues.is_empty());
    restored.poll();

    // A host reply can arrive after another editor has already requeued the issue.
    fs::remove_dir_all(root.join("jobs").join(&plan.id)).unwrap();
    let mut requeued = implementation.clone();
    requeued.status = "blocked".into();
    save(&root, &requeued).unwrap();
    let (sender, receiver) = mpsc::channel();
    restored.pruning = Some((implementation.request.key, receiver));
    sender.send(ServiceReply::success("Issue deleted")).unwrap();
    restored.poll();
    restored.poll();
    assert!(!restored.records.contains_key(&plan.id));
    assert_eq!(restored.records[&implementation.id].status, "blocked");
    assert!(restored.records.contains_key(&other.id));
    assert!(restored.startup_issues.is_empty());
}

#[test]
fn refresh_removes_jobs_deleted_by_another_editor() {
    let (_temp, repo, worker, mut manager, manifest, request) = fixture();
    let record = manager
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &record.id);
    while manager.owns(&done.id) {
        manager.poll();
        thread::sleep(Duration::from_millis(10));
    }
    let root = manager.root.clone().unwrap();
    let mut other = Manager::default();
    other.load_from(root.clone()).unwrap();
    fs::remove_dir_all(root.join("jobs").join(&done.id)).unwrap();
    other.poll();
    assert!(!other.records.contains_key(&done.id));
}
#[test]
fn isolated_jobs_preserve_checkout_and_deduplicate_and_resume() {
    let (temp, repo, worker, mut manager, manifest, mut request) = fixture();
    command(&repo, &["push", "origin", "main"]).unwrap();
    request.metadata["base"] = serde_json::json!("main");
    request.metadata["state"] = serde_json::json!("open");
    let capture = temp.path().join("input.json");
    let script = fs::read_to_string(&worker)
        .unwrap()
        .replace("cat >/dev/null", &format!("cat > '{}'", capture.display()));
    fs::write(&worker, script).unwrap();
    fs::write(repo.join("file"), "unsaved local work").unwrap();
    let record = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    let duplicate = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(record.id, duplicate.id);
    let done = wait(&mut manager, &record.id);
    assert_eq!(done.status, "completed", "{}", done.message);
    assert_eq!(done.session_id.as_deref(), Some("session-1"));
    let input: AgentWorkerInput = serde_json::from_slice(&fs::read(&capture).unwrap()).unwrap();
    assert_eq!(input.session_name.as_deref(), Some("#1 [open] Issue 1"));
    assert_eq!(
        command(&repo, &["branch", "--show-current"]).unwrap(),
        "main"
    );
    assert_eq!(
        fs::read_to_string(repo.join("file")).unwrap(),
        "unsaved local work"
    );
    assert_eq!(
        command(&done.worktree, &["branch", "--show-current"]).unwrap(),
        "ai/issue-1"
    );
    let fingerprint = done.tree_fingerprint.clone();
    fs::write(done.worktree.join("file"), "edited after validation").unwrap();
    assert_ne!(
        Some(worktree_fingerprint(&done.worktree).unwrap()),
        fingerprint
    );
    assert!(
        manager
            .git_workspace("other", &done.id, &GitOperation::Read { args: vec![] })
            .is_err()
    );
    assert!(
        manager
            .git_workspace(
                "github",
                &done.id,
                &GitOperation::Push {
                    remote: "other".into(),
                    branch: done.request.branch.clone()
                }
            )
            .is_err()
    );
    let publish = |remote: &str, branch: &str, base: &str| GitOperation::PublishRebased {
        remote: remote.into(),
        branch: branch.into(),
        base: base.into(),
    };
    let matching = publish("origin", &done.request.branch, "main");
    assert!(
        manager
            .git_workspace("github", &done.id, &matching)
            .is_err()
    );
    manager
        .update(
            "github",
            &done.id,
            "publishing".into(),
            "claimed".into(),
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        manager
            .git_workspace("github", &done.id, &matching)
            .unwrap(),
        done.worktree
    );
    for mismatch in [
        publish("other", &done.request.branch, "main"),
        publish("origin", "other", "main"),
        publish("origin", &done.request.branch, "other"),
    ] {
        assert!(
            manager
                .git_workspace("github", &done.id, &mismatch)
                .is_err()
        );
    }
    manager
        .update(
            "github",
            &done.id,
            "blocked".into(),
            "retry".into(),
            None,
            None,
        )
        .unwrap();
    request.metadata["state"] = serde_json::json!("closed");
    request.retry = true;
    let resumed = manager
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(resumed.session_id, done.session_id);
    assert_eq!(wait(&mut manager, &resumed.id).status, "completed");
    let input: AgentWorkerInput = serde_json::from_slice(&fs::read(&capture).unwrap()).unwrap();
    assert_eq!(input.resume.as_deref(), Some("session-1"));
    assert_eq!(input.session_name, None);
}
#[test]
fn stop_terminates_the_process_group_and_retains_the_worktree() {
    let (_temp, repo, worker, mut manager, manifest, request) = fixture();
    fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nsleep 60\n").unwrap();
    let record = manager
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while manager.records[&record.id].status != "running" {
        manager.poll();
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(10));
    }
    manager.cancel(&record.id);
    let stopped = wait(&mut manager, &record.id);
    assert_eq!(stopped.status, "cancelled");
    assert!(stopped.worktree.is_dir());
}
#[test]
fn interrupted_jobs_are_recovered_and_publication_is_exclusively_claimed() {
    let (_temp, repo, worker, mut manager, manifest, request) = fixture();
    let record = manager
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &record.id);
    while manager.running.contains_key(&done.id) {
        manager.poll();
        thread::sleep(Duration::from_millis(10));
    }
    let root = manager.root.clone().unwrap();
    let mut stale = done.clone();
    stale.status = "running".into();
    save(&root, &stale).unwrap();
    let mut restored = Manager::default();
    restored.load_from(root.clone()).unwrap();
    assert_eq!(restored.records[&done.id].status, "interrupted");
    save(&root, &done).unwrap();
    manager
        .update(
            "github",
            &done.id,
            "publishing".into(),
            "publishing".into(),
            None,
            None,
        )
        .unwrap();
    assert!(
        restored
            .update(
                "github",
                &done.id,
                "publishing".into(),
                "duplicate".into(),
                None,
                None,
            )
            .is_err()
    );
    manager
        .update(
            "github",
            &done.id,
            "published".into(),
            "published".into(),
            Some("https://github.com/owner/repo/pull/2".into()),
            None,
        )
        .unwrap();
    assert!(
        restored
            .update(
                "github",
                &done.id,
                "blocked".into(),
                "stale".into(),
                None,
                None
            )
            .is_err()
    );
}
#[test]
fn automatic_recovery_resumes_the_recorded_plan_once() {
    let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
    request.session.selection.mode = "plan".into();
    fs::write(&worker, r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"session_id":"session-1"}' '{"result":{"status":"blocked","summary":"Usage limit exceeded","tests":[],"title":"","body":""}}'
exit 1
"#).unwrap();
    let initial = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request,
            egui::Context::default(),
        )
        .unwrap();
    let blocked = wait(&mut manager, &initial.id);
    assert_eq!(blocked.failure, Some(AgentFailure::Quota));
    let root = manager.root.clone().unwrap();
    drop(manager);
    let mut manager = Manager::default();
    manager.load_from(root.clone()).unwrap();
    fs::write(
        &worker,
        r#"#!/bin/sh
cat >recovery-input
printf '%s\n' '{"result":{"status":"ready","summary":"Recovered","tests":[],"title":"Fix","body":"Plan"}}'
"#,
    )
    .unwrap();
    let mut request = blocked.request.clone();
    request.retry = true;
    request.metadata["auto_resume_attempt"] = serde_json::json!(crate::recovery::attempt(&blocked));
    let resumed = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &resumed.id);
    assert_eq!(done.status, "completed");
    assert_eq!(done.failure, None);
    let input: AgentWorkerInput =
        serde_json::from_slice(&fs::read(repo.join("recovery-input")).unwrap()).unwrap();
    assert_eq!(input.resume.as_deref(), Some("session-1"));
    let mut restarted = Manager::default();
    restarted.load_from(root).unwrap();
    let stale = restarted
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(stale.status, "completed");
    assert_eq!(
        crate::recovery::attempt(&stale),
        crate::recovery::attempt(&resumed)
    );
}

#[test]
fn github_reply_resumes_the_recorded_plan_once_after_restart() {
    let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
    request.session.selection.mode = "plan".into();
    let initial = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request,
            egui::Context::default(),
        )
        .unwrap();
    let mut waiting = wait(&mut manager, &initial.id);
    let attempt = waiting.request.metadata["workflow_attempt"]
        .as_u64()
        .unwrap();
    waiting.status = "needs_input".into();
    waiting.result.as_mut().unwrap().status = "needs_input".into();
    let root = manager.root.clone().unwrap();
    save(&root, &waiting).unwrap();
    manager.records.insert(waiting.id.clone(), waiting.clone());
    let update = |manager: &mut Manager, status: &str, checkpoint| {
        manager.update(
            "github",
            &waiting.id,
            status.into(),
            status.into(),
            None,
            Some(checkpoint),
        )
    };
    update(
        &mut manager,
        "publishing",
        AgentCheckpoint::ClaimQuestion { attempt },
    )
    .unwrap();
    update(
        &mut manager,
        "needs_input",
        AgentCheckpoint::Question { attempt, id: 20 },
    )
    .unwrap();
    update(
        &mut manager,
        "needs_input",
        AgentCheckpoint::Reply {
            attempt,
            question_id: 20,
            id: 23,
            body: "Support Linux".into(),
        },
    )
    .unwrap();
    assert!(
        update(
            &mut manager,
            "needs_input",
            AgentCheckpoint::Reply {
                attempt,
                question_id: 20,
                id: 24,
                body: "Do something else".into(),
            }
        )
        .is_err()
    );

    let mut manager = Manager::default();
    manager.load_from(root.clone()).unwrap();
    let mut request = manager.records[&waiting.id].request.clone();
    request.retry = true;
    request.metadata["resume_reply_id"] = serde_json::json!(23);
    let resumed = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(resumed.id, waiting.id);
    assert_eq!(resumed.session_id, waiting.session_id);
    assert!(resumed.request.session.prompt.ends_with("Support Linux"));
    assert!(resumed.request.metadata["workflow_reply"].is_null());
    assert_eq!(resumed.request.metadata["workflow_resumed_from"], 23);
    let done = wait(&mut manager, &resumed.id);
    assert_eq!(done.status, "completed");

    let mut restarted = Manager::default();
    restarted.load_from(root).unwrap();
    let duplicate = restarted
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(duplicate.status, "completed");
    assert_eq!(
        duplicate.request.metadata["workflow_attempt"],
        resumed.request.metadata["workflow_attempt"]
    );
    assert!(
        duplicate.request.metadata["workflow_attempt"]
            .as_u64()
            .unwrap()
            > attempt
    );
}

#[test]
fn planning_uses_existing_checkout_without_creating_or_fetching_a_branch() {
    let (temp, repo, worker, mut manager, manifest, mut request) = fixture();
    fs::write(repo.join("file"), "user edits").unwrap();
    request.session.selection.mode = "plan".into();
    request.branch.clear();
    request.remote = "nonexistent".into();
    request.key.push_str(":plan");
    request.metadata =
        serde_json::json!({"state": "open", "title": format!("  {}  ", "é".repeat(49))});
    let capture = temp.path().join("input.json");
    let script = fs::read_to_string(&worker)
        .unwrap()
        .replace("cat >/dev/null", &format!("cat > '{}'", capture.display()));
    fs::write(&worker, script).unwrap();
    let record = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &record.id);
    assert_eq!(done.status, "completed", "{}", done.message);
    assert!(done.worktree.as_os_str().is_empty());
    assert!(!temp.path().join("agents/worktrees").exists());
    assert!(done.tree_fingerprint.is_none());
    let input: AgentWorkerInput = serde_json::from_slice(&fs::read(capture).unwrap()).unwrap();
    assert_eq!(input.session.selection.mode, "plan");
    assert_eq!(
        input.session_name,
        Some(format!("#1 [open] {}…", "é".repeat(47)))
    );
    assert_eq!(
        command(&repo, &["branch", "--show-current"]).unwrap(),
        "main"
    );
    assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "user edits");
}
#[test]
fn queue_lease_serializes_different_issues_across_editor_instances() {
    let (_temp, repo, worker, mut manager, manifest, request) = fixture();
    let mut second = Manager::default();
    second.load_from(manager.root.clone().unwrap()).unwrap();
    fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nsleep 60\n").unwrap();
    let running = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    let mut another = request;
    another.key.push_str("-other");
    another.session.selection.mode = "plan".into();
    assert!(
        second
            .start(
                "github".into(),
                repo,
                manifest,
                worker,
                another,
                egui::Context::default()
            )
            .is_err()
    );
    assert!(second.records.is_empty());
    manager.cancel(&running.id);
    assert_eq!(wait(&mut manager, &running.id).status, "cancelled");
}
#[test]
fn live_limit_changes_preserve_active_jobs_and_release_their_own_slots() {
    let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
    request.session.selection.mode = "plan".into();
    fs::write(&worker, "#!/bin/sh\ncat >/dev/null\nsleep 60\n").unwrap();
    let mut start = |manager: &mut Manager, key: &str| {
        request.key = key.into();
        manager.start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
    };
    let first = start(&mut manager, "first").unwrap();
    assert!(start(&mut manager, "second").is_err());
    manager.environment.max_parallel_tasks = std::num::NonZeroUsize::new(2);
    let second = start(&mut manager, "second").unwrap();
    assert!(start(&mut manager, "third").is_err());

    manager.environment.max_parallel_tasks = std::num::NonZeroUsize::new(1);
    assert!(start(&mut manager, "third").is_err());
    manager.cancel(&second.id);
    assert_eq!(wait(&mut manager, &second.id).status, "cancelled");
    assert!(active(&manager.records[&first.id].status));
    assert!(start(&mut manager, "third").is_err());

    manager.cancel(&first.id);
    assert_eq!(wait(&mut manager, &first.id).status, "cancelled");
    let third = start(&mut manager, "third").unwrap();
    manager.cancel(&third.id);
    assert_eq!(wait(&mut manager, &third.id).status, "cancelled");
}

#[test]
fn worker_slots_are_shared_across_editors_after_decreasing_the_limit() {
    let root = tempfile::tempdir().unwrap();
    let first = reserve_worker(root.path(), 2).unwrap();
    let second = reserve_worker(root.path(), 2).unwrap();
    drop(first);
    assert!(reserve_worker(root.path(), 1).is_err());
    drop(second);
    assert!(reserve_worker(root.path(), 1).is_ok());
}

#[test]
fn failed_worker_launch_returns_its_slot() {
    let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
    request.session.selection.mode = "plan".into();
    let failed = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.with_extension("missing"),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(wait(&mut manager, &failed.id).status, "blocked");
    request.key.push_str("-next");
    let next = manager
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(wait(&mut manager, &next.id).status, "completed");
}

#[test]
fn cleanup_requires_the_publication_claim() {
    let (_temp, repo, worker, mut manager, manifest, request) = fixture();
    let record = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &record.id);
    let expected = command(&done.worktree, &["rev-parse", "HEAD"]).unwrap();
    let operation = GitOperation::RemoveWorktree {
        expected: expected.clone(),
    };
    assert!(
        manager
            .git_workspace("github", &done.id, &operation)
            .is_err()
    );
    assert!(done.worktree.exists());
    assert_eq!(
        command(&repo, &["branch", "--show-current"]).unwrap(),
        "main"
    );
}

#[test]
fn repair_keeps_the_original_workspace_and_pr_after_workspace_switch() {
    let (temp, repo, worker, mut manager, manifest, request) = fixture();
    let record = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &record.id);
    while manager.running.contains_key(&done.id) {
        manager.poll();
        thread::sleep(Duration::from_millis(10));
    }
    manager
        .update(
            "github",
            &record.id,
            "published".into(),
            "published".into(),
            Some("pr-url".into()),
            None,
        )
        .unwrap();
    let mut request = request;
    request.retry = true;
    request.metadata["repair"] = serde_json::json!(true);
    request.metadata["repair_prepared"] = serde_json::json!(true);
    let unrelated = temp.path().join("other-workspace");
    fs::create_dir(&unrelated).unwrap();
    let repair = manager
        .start(
            "github".into(),
            unrelated,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    assert_eq!(repair.workspace, repo);
    assert_eq!(repair.pr_url.as_deref(), Some("pr-url"));
    assert_eq!(wait(&mut manager, &repair.id).status, "completed");
}
#[test]
fn adopted_repair_prepares_the_pr_branches_and_retains_its_link() {
    let (_temp, repo, worker, mut manager, manifest, mut request) = fixture();
    let head = command(&repo, &["rev-parse", "HEAD"]).unwrap();
    command(
        &repo,
        &["push", "origin", "HEAD:refs/heads/contributor-fix"],
    )
    .unwrap();
    fs::write(repo.join("release.txt"), "base update").unwrap();
    command(&repo, &["add", "release.txt"]).unwrap();
    command(&repo, &["commit", "-m", "release update"]).unwrap();
    command(&repo, &["push", "origin", "HEAD:refs/heads/release"]).unwrap();
    let base = command(&repo, &["rev-parse", "HEAD"]).unwrap();
    request.branch = "contributor-fix".into();
    request.metadata = serde_json::json!({
        "base":"release","repair":true,"expected_head":head,
        "pr_url":"https://github.com/owner/repo/pull/42"
    });
    let started = manager
        .start(
            "github".into(),
            repo,
            manifest,
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &started.id);
    assert_eq!(done.status, "completed", "{}", done.message);
    assert_eq!(
        done.pr_url.as_deref(),
        Some("https://github.com/owner/repo/pull/42")
    );
    assert_eq!(
        command(&done.worktree, &["rev-parse", "HEAD"]).unwrap(),
        head
    );
    assert_eq!(
        command(&done.worktree, &["rev-parse", "MERGE_HEAD"]).unwrap(),
        base
    );
}

#[test]
fn repair_merges_the_latest_base_and_publishes_a_resolved_merge_commit() {
    let (_temp, repo, worker, mut manager, manifest, request) = fixture();
    let record = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            egui::Context::default(),
        )
        .unwrap();
    let done = wait(&mut manager, &record.id);
    while manager.running.contains_key(&done.id) {
        manager.poll();
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(done.worktree.join("file"), "issue change\n").unwrap();
    command(&done.worktree, &["add", "file"]).unwrap();
    command(&done.worktree, &["commit", "-m", "issue change"]).unwrap();
    command(&done.worktree, &["push", "origin", "HEAD"]).unwrap();
    let head = command(&done.worktree, &["rev-parse", "HEAD"]).unwrap();
    fs::write(repo.join("file"), "base change\n").unwrap();
    command(&repo, &["add", "file"]).unwrap();
    command(&repo, &["commit", "-m", "base change"]).unwrap();
    command(&repo, &["push", "origin", "main"]).unwrap();
    manager
        .update(
            "github",
            &record.id,
            "published".into(),
            "published".into(),
            Some("pr-url".into()),
            None,
        )
        .unwrap();
    let script = fs::read_to_string(&worker).unwrap().replace(
        "cat >/dev/null",
        "cat >/dev/null\ntest -n \"$(git ls-files -u)\" || exit 7\nprintf 'issue change\\n' > file",
    );
    fs::write(&worker, script).unwrap();
    let mut request = request;
    request.retry = true;
    request.metadata["base"] = serde_json::json!("main");
    request.metadata["repair"] = serde_json::json!(true);
    request.metadata["expected_head"] = serde_json::json!(head);
    let repair = manager
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker,
            request,
            egui::Context::default(),
        )
        .unwrap();
    let repaired = wait(&mut manager, &repair.id);
    assert_eq!(repaired.status, "completed", "{}", repaired.message);
    assert_eq!(repaired.request.metadata["repair_prepared"], true);
    assert_eq!(
        fs::read_to_string(repaired.worktree.join("file")).unwrap(),
        "issue change\n"
    );
    assert_eq!(
        Some(worktree_fingerprint(&repaired.worktree).unwrap()),
        repaired.tree_fingerprint
    );
    command(&repaired.worktree, &["add", "--all"]).unwrap();
    command(&repaired.worktree, &["commit", "-m", "Resolve conflict"]).unwrap();
    assert_eq!(
        command(
            &repaired.worktree,
            &["rev-list", "--parents", "-n", "1", "HEAD"]
        )
        .unwrap()
        .split_whitespace()
        .count(),
        3
    );
    assert_eq!(
        fs::read_to_string(repo.join("file")).unwrap(),
        "base change\n"
    );
    assert_eq!(
        command(&repo, &["branch", "--show-current"]).unwrap(),
        "main"
    );
}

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

#[test]
fn container_fingerprint_matches_host_fingerprint_for_publishable_files() {
    let (_temp, repo, ..) = fixture();
    fs::remove_file(repo.join("file")).unwrap();
    fs::write(repo.join(".gitignore"), "ignored\n").unwrap();
    fs::write(repo.join("ignored"), "ignored").unwrap();
    fs::write(repo.join("new file\n"), b"\x00binary").unwrap();
    std::os::unix::fs::symlink("missing target", repo.join("link")).unwrap();

    let script = include_str!("../../../../crates/addon-support/src/agent_fingerprint.py");
    let fingerprint = || {
        let output = Command::new("python3")
            .args(["-I", "-c", script])
            .arg(&repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let before = fingerprint();
    assert_eq!(before, worktree_fingerprint(&repo).unwrap());
    command(&repo, &["add", "--all"]).unwrap();
    command(&repo, &["commit", "-m", "Agent change"]).unwrap();
    // Staging removes the deleted entry from the index. Match the host after
    // that transition and confirm edits are still detected.
    let committed = fingerprint();
    assert_eq!(committed, worktree_fingerprint(&repo).unwrap());
    fs::write(repo.join("new file\n"), "edited").unwrap();
    assert_ne!(committed, fingerprint());
}

#[test]
fn switching_workspaces_preserves_the_originating_worker() {
    use crate::{App, Panel};
    let (temp, repo, worker, manager, manifest, mut request) = fixture();
    let script = fs::read_to_string(&worker).unwrap();
    let marker = temp.path().join("finish");
    assert!(!marker.to_string_lossy().contains('\''));
    fs::write(
        &worker,
        format!(
            "#!/bin/sh\nwhile [ ! -f '{}' ]; do sleep 0.05; done\n{script}",
            marker.display()
        ),
    )
    .unwrap();
    request.session.selection.mode = "plan".into();
    let ctx = egui::Context::default();
    let first_root = manager.root.clone().unwrap();
    let mut app = App {
        jobs: manager,
        ..Default::default()
    };
    app.jobs.environment.root = first_root.clone();
    let job = app
        .jobs
        .start(
            "github".into(),
            repo.clone(),
            manifest.clone(),
            worker.clone(),
            request.clone(),
            ctx.clone(),
        )
        .unwrap();
    app.context(
        focus_addon_sdk::Context {
            workspace: Some(temp.path().join("other")),
            ..Default::default()
        },
        &ctx,
    );
    app.environment(focus_addon_sdk::AgentEnvironment {
        root: first_root.clone(),
        workspace_root: Some(temp.path().join("other-agents")),
        ..Default::default()
    })
    .unwrap();
    assert!(app.jobs.records.is_empty());
    assert!(app.other_jobs[&first_root].owns(&job.id));
    let blocked = app
        .jobs
        .start(
            "github".into(),
            temp.path().to_path_buf(),
            manifest,
            worker,
            request,
            ctx.clone(),
        )
        .unwrap_err();
    assert!(admission_busy(&blocked));
    fs::write(marker, "").unwrap();
    app.context(
        focus_addon_sdk::Context {
            workspace: Some(repo),
            ..Default::default()
        },
        &ctx,
    );
    app.environment(focus_addon_sdk::AgentEnvironment {
        root: first_root,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(wait(&mut app.jobs, &job.id).status, "completed");
    assert!(
        app.jobs.records[&job.id]
            .session_ids()
            .any(|id| id == "session-1")
    );
}
