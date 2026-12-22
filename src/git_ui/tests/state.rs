use super::super::{
    actions::{Action, CommitOutcome, MutationReply, Pending, RefreshReply, Reply, Ticket},
    model::{ExplorerDecoration, Group, Selection, Side},
    presentation::Notice,
    repository::{Change, snapshot},
    review::{DiffView, ReviewStatus},
};
use super::{super::*, review::Repo};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn pending<T>(ticket: Ticket) -> (mpsc::Sender<T>, Pending<T>) {
    let (tx, rx) = mpsc::channel();
    (
        tx,
        Pending {
            ticket,
            rx,
            started: Instant::now(),
            foreground: false,
        },
    )
}
fn wait(state: &mut GitUi) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.pending.is_some() || state.review_request.is_some() || state.refresh.is_some() {
        state.poll_reply();
        assert!(Instant::now() < deadline, "Git worker did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn initial() -> (Repo, GitUi) {
    let repo = Repo::new();
    repo.write("file", "original\n");
    repo.run(&["add", "."]);
    repo.run(&["-c", "core.hooksPath=/dev/null", "commit", "-qm", "initial"]);
    repo.write("file", "modified\n");
    let state = GitUi {
        workspace: Some(repo.0.clone()),
        snapshot: Some(snapshot(&repo.0).unwrap()),
        refreshed: Some(Instant::now()),
        ..Default::default()
    };
    (repo, state)
}

#[test]
fn amend_prefills_the_full_message_and_works_without_staging_on_detached_head() {
    let (repo, mut state) = initial();
    repo.run(&["restore", "file"]);
    repo.run(&[
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--amend",
        "-qm",
        "Title\n\nBody line\nSecond line",
    ]);
    repo.run(&["checkout", "--detach", "HEAD"]);
    let previous_head = repo.run(&["rev-parse", "HEAD"]);
    let previous_tree = repo.run(&["rev-parse", "HEAD^{tree}"]);
    state.apply_snapshot(snapshot(&repo.0));
    state.commit = "Ordinary draft".into();
    let ctx = egui::Context::default();
    state.open_amend(&ctx);
    wait(&mut state);
    assert_eq!(
        state.amend.as_ref().unwrap().message,
        "Title\n\nBody line\nSecond line\n"
    );
    assert!(state.commit_blocker().is_none());
    state.amend.as_mut().unwrap().message = "Revised title\n\nRevised body".into();
    state.submit_commit(&ctx);
    state.external_change();
    wait(&mut state);
    state.schedule_refresh(&ctx, false);
    wait(&mut state);
    assert_ne!(repo.run(&["rev-parse", "HEAD"]), previous_head);
    assert_eq!(repo.run(&["rev-parse", "HEAD^{tree}"]), previous_tree);
    assert_eq!(
        repo.run(&["log", "-1", "--format=format:%B"]),
        b"Revised title\n\nRevised body\n"
    );
    assert_eq!(repo.run(&["rev-list", "--count", "HEAD"]), b"1\n");
    assert!(state.amend.is_none());
    assert_eq!(state.commit, "Ordinary draft");
    assert_eq!(state.notice.unwrap().title, "Commit amended");
}

#[test]
fn amend_uses_the_current_index_and_preserves_unstaged_edits() {
    let (repo, mut state) = initial();
    let ctx = egui::Context::default();
    state.open_amend(&ctx);
    wait(&mut state);
    repo.run(&["add", "file"]);
    repo.write("file", "unstaged\n");
    state.submit_commit(&ctx);
    wait(&mut state);
    assert_eq!(repo.run(&["show", "HEAD:file"]), b"modified\n");
    assert_eq!(std::fs::read(repo.0.join("file")).unwrap(), b"unstaged\n");
    let snapshot = state.snapshot.as_ref().unwrap();
    assert_eq!(snapshot.staged_count(), 0);
    assert_eq!(snapshot.group(Group::Changes).len(), 1);
    assert!(state.amend.is_none());
}

#[test]
fn unborn_branch_disables_amend_and_allows_ordinary_commit() {
    let repo = Repo::new();
    let ctx = egui::Context::default();
    repo.write("file", "staged\n");
    repo.run(&["add", "file"]);
    let mut state = GitUi {
        workspace: Some(repo.0.clone()),
        snapshot: Some(snapshot(&repo.0).unwrap()),
        commit: "First commit".into(),
        ..Default::default()
    };
    assert_eq!(state.amend_blocker(), Some("No commit to amend"));
    state.open_amend(&ctx);
    assert!(!state.busy());
    assert!(state.amend.is_none());
    state.submit_commit(&ctx);
    wait(&mut state);
    assert_eq!(repo.run(&["log", "-1", "--format=%s"]), b"First commit\n");
    assert!(state.commit.is_empty());
    assert!(state.amend_blocker().is_none());
}

#[test]
fn changed_head_or_branch_rejects_amend_and_preserves_the_draft() {
    let new_commit = [
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--allow-empty",
        "-qm",
        "External commit",
    ];
    for change in [&new_commit[..], &["checkout", "-qb", "same-commit"]] {
        let (repo, mut state) = initial();
        let ctx = egui::Context::default();
        state.open_amend(&ctx);
        wait(&mut state);
        state.amend.as_mut().unwrap().message = "Keep this draft".into();
        repo.run(change);
        let head = repo.run(&["rev-parse", "HEAD"]);
        state.submit_commit(&ctx);
        wait(&mut state);
        assert_eq!(repo.run(&["rev-parse", "HEAD"]), head);
        assert_eq!(state.amend.unwrap().message, "Keep this draft");
        assert_eq!(
            state.notice.unwrap().title,
            "HEAD changed. Reopen Amend Commit."
        );
    }
}

#[test]
fn failed_git_amend_preserves_the_draft_for_retry() {
    use std::os::unix::fs::PermissionsExt;

    let (repo, mut state) = initial();
    let ctx = egui::Context::default();
    repo.run(&["config", "core.hooksPath", ".git/hooks"]);
    let hook = ".git/hooks/pre-commit";
    repo.write(
        hook,
        "#!/bin/sh\necho 'test hook rejected amend' >&2\nexit 1\n",
    );
    std::fs::set_permissions(repo.0.join(hook), std::fs::Permissions::from_mode(0o755)).unwrap();
    let head = repo.run(&["rev-parse", "HEAD"]);
    state.open_amend(&ctx);
    wait(&mut state);
    state.amend.as_mut().unwrap().message = "Retry this message".into();
    state.submit_commit(&ctx);
    wait(&mut state);
    assert_eq!(repo.run(&["rev-parse", "HEAD"]), head);
    assert_eq!(state.amend.as_ref().unwrap().message, "Retry this message");
    let notice = state.notice.as_ref().unwrap();
    assert!(notice.error);
    assert!(
        notice
            .details
            .as_ref()
            .unwrap()
            .contains("test hook rejected amend")
    );
    std::fs::remove_file(repo.0.join(hook)).unwrap();
    state.submit_commit(&ctx);
    wait(&mut state);
    assert_eq!(
        repo.run(&["log", "-1", "--format=%s"]),
        b"Retry this message\n"
    );
    assert!(state.amend.is_none());
}

#[test]
fn one_model_classifies_partial_new_renamed_deleted_and_conflicted_files() {
    let (_, mut state) = initial();
    state.snapshot.as_mut().unwrap().files = vec![
        Change {
            path: "partial".into(),
            old: None,
            index: 'M',
            work: 'M',
            worktree_file: true,
        },
        Change {
            path: "new".into(),
            old: None,
            index: '?',
            work: '?',
            worktree_file: true,
        },
        Change {
            path: "renamed".into(),
            old: Some("old".into()),
            index: 'R',
            work: ' ',
            worktree_file: true,
        },
        Change {
            path: "deleted".into(),
            old: None,
            index: ' ',
            work: 'D',
            worktree_file: true,
        },
        Change {
            path: "conflict".into(),
            old: None,
            index: 'U',
            work: 'U',
            worktree_file: true,
        },
    ];
    let snapshot = state.snapshot.as_ref().unwrap();
    assert_eq!(snapshot.group(Group::Staged).len(), 2);
    assert_eq!(
        snapshot
            .group(Group::Changes)
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["deleted", "partial"]
    );
    assert_eq!(snapshot.group(Group::Conflicts).len(), 1);
    assert_eq!(
        snapshot
            .group(Group::Untracked)
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["new"]
    );
    assert_eq!(snapshot.files[1].status(Side::Working), "New");
    assert_eq!(snapshot.files[2].paths(), ["renamed", "old"]);
    assert_eq!(
        ExplorerDecoration::from_change(&snapshot.files[4]).letter,
        'U'
    );
    assert_eq!(
        state.commit_blocker(),
        Some("Resolve conflicts before committing")
    );
}

#[test]
fn explorer_discovers_changes_and_uses_workspace_paths_and_status_precedence() {
    let repo = Repo::new();
    let workspace = repo.0.join("nested");
    std::fs::create_dir(&workspace).unwrap();
    repo.write("nested/old", "rename me\n");
    repo.write("nested/clean", "keep me\n");
    repo.write("nested/.gitignore", "ignored\n");
    repo.run(&["add", "."]);
    repo.run(&["-c", "core.hooksPath=/dev/null", "commit", "-qm", "initial"]);
    repo.run(&["mv", "nested/old", "nested/renamed"]);
    repo.write("nested/partial", "stage me\n");
    repo.run(&["add", "nested/partial"]);
    repo.write("nested/partial", "changed after staging\n");
    repo.write("nested/ignored", "ignored\n");

    let ctx = egui::Context::default();
    let mut state = GitUi::default();
    state.sync_workspace(Some(&workspace), None);
    state.explorer_visible(&ctx, false);
    assert!(state.refresh.is_some());
    wait(&mut state);
    assert!(state.take_explorer_changed());
    assert_eq!(
        state
            .explorer_decoration(&workspace.join("renamed"))
            .unwrap()
            .letter,
        'R'
    );
    assert_eq!(
        state
            .explorer_decoration(&workspace.join("partial"))
            .unwrap()
            .letter,
        'M'
    );
    for path in ["old", "clean", "ignored", "new"] {
        assert!(state.explorer_decoration(&workspace.join(path)).is_none());
    }

    repo.write("nested/new", "external addition\n");
    repo.run(&["rm", "--cached", "nested/clean"]);
    state.last_discovery = Some(Instant::now() - Duration::from_secs(3));
    state.explorer_visible(&ctx, false);
    wait(&mut state);
    for path in ["new", "clean"] {
        assert_eq!(
            state
                .explorer_decoration(&workspace.join(path))
                .unwrap()
                .letter,
            'N'
        );
    }
    assert!(state.take_explorer_changed());

    repo.run(&["add", "nested/new"]);
    state.explorer_visible(&ctx, true);
    wait(&mut state);
    assert_eq!(
        state
            .explorer_decoration(&workspace.join("new"))
            .unwrap()
            .scope(),
        " (staged)"
    );

    let runtime = crate::dev_container::Runtime {
        host_workspace: workspace.clone(),
        workspace_folder: "/workspace".into(),
        container_id: "another-backend".into(),
        remote_user: None,
        workspace_storage: None,
    };
    state.sync_workspace(Some(&workspace), Some(&runtime));
    assert!(state.explorer_decoration(&workspace.join("new")).is_none());
}

#[test]
fn unchanged_refresh_retains_snapshot_and_does_not_block_committing() {
    let (_repo, mut state) = initial();
    state.snapshot.as_mut().unwrap().files[0].index = 'M';
    state.commit = "Draft".into();
    let before = state.snapshot.as_ref().unwrap().files.as_ptr();
    let (tx, request) = pending(state.ticket());
    state.refresh = Some(request);
    assert!(!state.busy());
    assert!(state.commit_blocker().is_none());
    let snapshot = state.snapshot.clone().unwrap();
    tx.send(RefreshReply {
        snapshot: Ok(snapshot),
        invalidation: None,
    })
    .unwrap();
    state.poll_reply();
    assert_eq!(state.snapshot.as_ref().unwrap().files.as_ptr(), before);
    assert_eq!(state.commit, "Draft");
}

#[test]
fn mutation_supersedes_status_and_late_results_cannot_roll_back_the_index() {
    let (repo, mut state) = initial();
    let stale_ticket = state.ticket();
    let stale_snapshot = state.snapshot.clone().unwrap();
    let (tx, request) = pending(state.ticket());
    state.refresh = Some(request);
    state.start(
        Action::Index {
            paths: vec!["file".into()],
            stage: true,
        },
        &egui::Context::default(),
    );
    assert!(
        tx.send(RefreshReply {
            snapshot: Ok(stale_snapshot.clone()),
            invalidation: None
        })
        .is_err()
    );
    wait(&mut state);
    assert_eq!(state.snapshot.as_ref().unwrap().staged_count(), 1);
    let (tx, request) = pending(stale_ticket);
    state.refresh = Some(request);
    tx.send(RefreshReply {
        snapshot: Ok(stale_snapshot),
        invalidation: None,
    })
    .unwrap();
    state.poll_reply();
    assert_eq!(state.snapshot.as_ref().unwrap().staged_count(), 1);
    assert_eq!(repo.run(&["show", ":file"]), b"modified\n");
}

#[test]
fn switching_repository_rejects_old_status_and_review_replies() {
    let (repo, mut state) = initial();
    let old = state.ticket();
    let stale_snapshot = state.snapshot.clone().unwrap();
    let view = DiffView::load(&repo.0, "file", false, 1, None, None).unwrap();
    let next = Repo::new();
    state.sync_workspace(Some(&next.0), None);
    let (tx, request) = pending(old);
    state.refresh = Some(request);
    tx.send(RefreshReply {
        snapshot: Ok(stale_snapshot),
        invalidation: None,
    })
    .unwrap();
    let (tx, request) = pending(old);
    state.review_request = Some(request);
    tx.send(Ok(view)).unwrap();
    state.poll_reply();
    assert!(state.snapshot.is_none());
    assert!(state.diff.is_none());
    assert_eq!(state.workspace.as_ref(), Some(&next.0));
}

#[test]
fn refreshing_failure_retains_data_and_retry_is_coalesced() {
    let (_repo, mut state) = initial();
    let before = state.snapshot.clone().unwrap();
    let (tx, request) = pending(state.ticket());
    state.refresh = Some(request);
    state.schedule_refresh(&egui::Context::default(), true);
    state.schedule_refresh(&egui::Context::default(), true);
    assert!(!state.refresh_requested);
    tx.send(RefreshReply {
        snapshot: Err("Temporary read failure".into()),
        invalidation: None,
    })
    .unwrap();
    state.poll_reply();
    assert_eq!(state.snapshot.as_ref(), Some(&before));
    assert!(state.notice.as_ref().unwrap().error);
    assert!(!state.busy());
}

#[test]
fn commit_completion_preserves_a_new_draft_and_failed_actions_keep_the_old_one() {
    let (_repo, mut state) = initial();
    state.commit = "Next draft".into();
    let (tx, request) = pending(state.ticket());
    state.pending = Some(request);
    tx.send(Reply::Mutation(Box::new(MutationReply {
        snapshot: Ok(state.snapshot.clone().unwrap()),
        notice: Notice::success("Commit created"),
        committed: Some(CommitOutcome::Created("Submitted draft".into())),
        diff: None,
    })))
    .unwrap();
    state.poll_reply();
    assert_eq!(state.commit, "Next draft");
    let (tx, request) = pending(state.ticket());
    state.pending = Some(request);
    tx.send(Reply::Mutation(Box::new(MutationReply {
        snapshot: Ok(state.snapshot.clone().unwrap()),
        notice: Notice::error("Could not create commit", "hook rejected it"),
        committed: None,
        diff: None,
    })))
    .unwrap();
    state.poll_reply();
    assert_eq!(state.commit, "Next draft");
}

#[test]
fn selecting_a_new_file_cancels_the_old_diff_load() {
    let (repo, mut state) = initial();
    repo.write("second", "new file\n");
    let (tx, request) = pending(state.ticket());
    state.review_request = Some(request);
    let view = DiffView::load(&repo.0, "file", false, 0, None, None).unwrap();
    state.start(
        Action::Diff(Selection::new("second", Side::Working)),
        &egui::Context::default(),
    );
    assert!(tx.send(Ok(view)).is_err());
    assert!(matches!(state.review_status, ReviewStatus::Loading));
    wait(&mut state);
    assert_eq!(state.diff.as_ref().unwrap().path, "second");
    assert!(
        state
            .diff
            .as_ref()
            .unwrap()
            .notice
            .as_ref()
            .unwrap()
            .contains("untracked")
    );
}

#[test]
fn status_loads_without_opening_source_control_and_handles_failure_and_switch() {
    let repo = Repo::new();
    let ctx = egui::Context::default();
    let mut state = GitUi::default();
    state.background_tick(Some(&repo.0), None, &ctx);
    assert!(state.refresh.is_some());
    wait(&mut state);
    assert!(state.snapshot.is_some());
    let (label, details) = state.status_summary();
    assert!(label.starts_with("⑂ "));
    assert!(details.contains("No commits yet"));

    let (tx, request) = pending(state.ticket());
    state.refresh = Some(request);
    tx.send(RefreshReply {
        snapshot: Err("test refresh failed".into()),
        invalidation: None,
    })
    .unwrap();
    state.poll_reply();
    let (label, details) = state.status_summary();
    assert!(label.contains("Stale"));
    assert!(details.contains("test refresh failed"));

    // A valid old result must not populate the new workspace's status.
    let (tx, request) = pending(state.ticket());
    state.refresh = Some(request);
    tx.send(RefreshReply {
        snapshot: Ok(snapshot(&repo.0).unwrap()),
        invalidation: None,
    })
    .unwrap();
    let next = Repo::new();
    state.sync_workspace(Some(&next.0), None);
    state.poll_reply();
    assert!(state.snapshot.is_none());
    assert!(state.refresh_error.is_none());
    assert_eq!(state.status_summary().0, "Git loading…");
    state.background_tick(Some(&next.0), None, &ctx);
    wait(&mut state);
    assert_eq!(state.snapshot.as_ref().unwrap().root, next.0);
}

#[test]
fn unavailable_status_exposes_worker_error_without_inventing_a_branch() {
    let mut state = GitUi {
        workspace: Some("/test/non-repository".into()),
        ..Default::default()
    };
    let (tx, request) = pending(state.ticket());
    state.refresh = Some(request);
    tx.send(RefreshReply {
        snapshot: Err("not a repository".into()),
        invalidation: None,
    })
    .unwrap();
    state.poll_reply();
    assert_eq!(
        state.status_summary(),
        ("Git unavailable".into(), "not a repository".into())
    );
}

#[test]
fn diff_tab_is_recycled_and_closing_discards_pending_results() {
    let (repo, mut state) = initial();
    let ctx = egui::Context::default();
    state.start(Action::Diff(Selection::new("file", Side::Working)), &ctx);
    assert!(state.diff_active());
    assert_eq!(
        state.diff_tab().unwrap().0,
        std::path::PathBuf::from("file")
    );
    wait(&mut state);
    state.dismiss_diff();
    assert!(!state.diff_active());
    assert!(state.diff_tab().is_some());
    state.activate_diff();
    assert!(state.diff_active());

    repo.write("second", "new\n");
    state.start(Action::Diff(Selection::new("second", Side::Working)), &ctx);
    assert_eq!(
        state.diff_tab().unwrap().0,
        std::path::PathBuf::from("second")
    );
    let obsolete = state.review_generation;
    state.close_diff();
    wait(&mut state);
    state.accept_review(super::super::review::ReviewUpdate::Loaded(Box::new(
        DiffView::load(&repo.0, "second", false, obsolete, None, None).unwrap(),
    )));
    assert!(state.diff_tab().is_none());
    assert!(state.diff.is_none());
    assert!(!state.take_open_review_request());
}

#[test]
fn saved_changes_and_whole_file_staging_reload_without_activating_diff() {
    let (repo, mut state) = initial();
    let ctx = egui::Context::default();
    state.start(Action::Diff(Selection::new("file", Side::Working)), &ctx);
    wait(&mut state);
    state.take_open_review_request();
    state.dismiss_diff();
    repo.write("file", "saved again\n");
    state.external_change();
    state.reload_review(&ctx);
    let generation = state.review_generation;
    state.reload_review(&ctx);
    assert_eq!(state.review_generation, generation, "reloads must coalesce");
    wait(&mut state);
    assert_eq!(
        state.diff.as_ref().unwrap().version,
        super::super::fingerprint::FileVersion::read(&repo.0, "file", None).unwrap()
    );
    assert!(!state.diff_active());
    assert!(!state.take_open_review_request());

    state.start(
        Action::Index {
            paths: vec!["file".into()],
            stage: true,
        },
        &ctx,
    );
    wait(&mut state);
    assert!(state.review_reload);
    state.reload_review(&ctx);
    wait(&mut state);
    assert!(state.diff.as_ref().unwrap().original_staged);
    assert!(!state.diff_active());
}

#[test]
fn load_races_retry_after_a_delay_but_other_errors_wait_for_changes() {
    let (_repo, mut state) = initial();
    let ctx = egui::Context::default();
    state.diff_target = Some(Selection::new("file", Side::Working));
    let (tx, request) = pending(state.ticket());
    state.review_request = Some(request);
    tx.send(Err("The file changed while loading its diff.".into()))
        .unwrap();
    state.poll_reply();
    state.reload_review(&ctx);
    assert!(state.review_request.is_none());
    assert!(state.review_reload);
    state.review_retry_after = Some(Instant::now());
    state.reload_review(&ctx);
    assert!(state.review_request.is_some());
    wait(&mut state);
    let (tx, request) = pending(state.ticket());
    state.review_request = Some(request);
    tx.send(Err("Permission denied".into())).unwrap();
    state.poll_reply();
    state.reload_review(&ctx);
    assert!(state.review_request.is_none());
    assert!(!state.review_reload);
}
