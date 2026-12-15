use super::*;

struct Repo(tempfile::TempDir);

impl Repo {
    fn new() -> Self {
        let repo = Self(tempfile::tempdir().unwrap());
        repo.git(&["init", "-q"]);
        repo.git(&["config", "user.name", "Test"]);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo.git(&["config", "core.hooksPath", "/dev/null"]);
        for name in ["a", "b", "c"] {
            repo.write(name, "first\nsecond\nthird\n");
        }
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "base"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        String::from_utf8(git_with(self.0.path(), args, None).unwrap()).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.path().join(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.path().join(name)).unwrap()
    }

    fn latest(&self) -> Option<Stash> {
        Stash::latest(self.0.path(), None).unwrap()
    }

    fn apply(&self, action: WorktreeAction) -> Result<(), String> {
        action.apply(self.0.path(), None, &[])
    }
}

#[test]
fn restore_waits_for_confirmation_and_revalidates_the_index() {
    let repo = Repo::new();
    let ctx = egui::Context::default();
    let mut state = GitUi::default();
    state.sync_workspace(Some(repo.0.path()), None);
    repo.write("a", "edited\n");
    let snapshot = super::super::repository::snapshot(repo.0.path()).unwrap();
    assert!(
        snapshot
            .files
            .iter()
            .any(|change| change.path == "a" && change.worktree_file && change.can_restore())
    );
    state.worktree_confirmation = Some(WorktreeAction::Restore("a".into()));
    let _ = crate::test_frame(&ctx, Default::default(), |root| {
        state.confirm_worktree(root.ctx(), &[]);
    });
    assert!(state.worktree_confirmation.is_some());
    assert!(state.pending.is_none());
    assert_eq!(repo.read("a"), "edited\n");

    repo.git(&["add", "--", "a"]);
    repo.write("a", "working\n");
    assert!(
        repo.apply(state.worktree_confirmation.take().unwrap())
            .is_err()
    );
    assert_eq!(repo.read("a"), "working\n");
    assert_eq!(repo.git(&["show", ":a"]), "edited\n");

    repo.git(&["reset", "-q", "--", "a"]);
    let index = repo.git(&["ls-files", "--stage"]);
    repo.apply(WorktreeAction::Restore("a".into())).unwrap();
    assert_eq!(repo.read("a"), repo.git(&["show", "HEAD:a"]));
    assert_eq!(repo.git(&["ls-files", "--stage"]), index);
}

#[test]
fn stash_is_isolated_and_pop_restores_staging() {
    let repo = Repo::new();
    repo.write("a", "staged\nsecond\nthird\n");
    repo.write("b", "other staged\n");
    repo.git(&["add", "a", "b"]);
    repo.write("a", "staged\nsecond\nworking\n");
    repo.write("b", "other working\n");
    repo.write("c", "untouched\n");
    repo.write("untracked", "keep\n");

    repo.apply(WorktreeAction::Stash("a".into())).unwrap();
    assert_eq!(repo.read("a"), repo.git(&["show", "HEAD:a"]));
    assert_eq!(repo.git(&["show", ":a"]), repo.read("a"));
    assert_eq!(repo.read("b"), "other working\n");
    assert_eq!(repo.git(&["show", ":b"]), "other staged\n");
    assert_eq!(repo.read("c"), "untouched\n");
    assert_eq!(repo.read("untracked"), "keep\n");
    assert_eq!(repo.git(&["stash", "show", "--name-only"]), "a\n");
    assert_eq!(
        repo.git(&["diff", "--name-only", "stash@{0}^1", "stash@{0}^2"]),
        "a\n"
    );

    let stash = repo.latest().unwrap();
    assert!(
        repo.apply(WorktreeAction::Pop(stash.clone()))
            .unwrap_err()
            .contains("existing staged changes")
    );
    assert_eq!(repo.git(&["show", ":b"]), "other staged\n");
    assert_eq!(repo.latest(), Some(stash.clone()));
    repo.git(&["reset", "-q", "--", "b"]);
    repo.git(&["add", "-N", "--", "untracked"]);
    assert!(repo.apply(WorktreeAction::Pop(stash.clone())).is_err());
    assert_eq!(repo.latest(), Some(stash.clone()));
    repo.git(&["reset", "-q", "--", "untracked"]);
    repo.apply(WorktreeAction::Pop(stash)).unwrap();
    assert_eq!(repo.git(&["show", ":a"]), "staged\nsecond\nthird\n");
    assert_eq!(repo.read("a"), "staged\nsecond\nworking\n");
    assert_eq!(repo.read("b"), "other working\n");
    assert!(repo.latest().is_none());
}

#[test]
fn stash_preserves_a_staged_deletion() {
    let repo = Repo::new();
    repo.git(&["rm", "a"]);
    repo.apply(WorktreeAction::Stash("a".into())).unwrap();
    assert!(repo.0.path().join("a").exists());
    repo.apply(WorktreeAction::Pop(repo.latest().unwrap()))
        .unwrap();
    assert!(!repo.0.path().join("a").exists());
    assert_eq!(repo.git(&["diff", "--cached", "--name-status"]), "D\ta\n");
}

#[test]
fn pop_checks_latest_and_keeps_a_conflicted_stash() {
    let repo = Repo::new();
    repo.write("a", "stash\n");
    repo.apply(WorktreeAction::Stash("a".into())).unwrap();
    let older = repo.latest().unwrap();
    repo.write("b", "new stash\n");
    repo.apply(WorktreeAction::Stash("b".into())).unwrap();
    let latest = repo.latest();
    assert!(repo.apply(WorktreeAction::Pop(older.clone())).is_err());
    assert_eq!(repo.latest(), latest);
    repo.git(&["stash", "drop"]);
    repo.write("a", "branch\n");
    repo.git(&["commit", "-qam", "branch changes"]);

    let root = repo.0.path();
    let mut state = GitUi::default();
    state.sync_workspace(Some(root), None);
    state.apply_snapshot(super::super::repository::snapshot(root));
    state.start(
        Action::Worktree(WorktreeAction::Pop(older.clone()), vec![]),
        &Default::default(),
    );
    assert!(state.worktree_busy());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.worktree_busy() {
        assert!(
            std::time::Instant::now() < deadline,
            "Git worker did not finish"
        );
        state.poll_reply();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let notice = state.notice.unwrap();
    assert!(notice.error && notice.details.unwrap().contains("CONFLICT"));
    let snapshot = state.snapshot.unwrap();
    assert_eq!(snapshot.stash, Some(older));
    assert!(
        snapshot
            .files
            .iter()
            .any(super::super::repository::conflict)
    );
}

#[test]
fn worktree_actions_protect_unsaved_buffers() {
    let repo = Repo::new();
    let dirty = [repo.0.path().join("a")];
    repo.write("a", "saved change\n");
    for action in [
        WorktreeAction::Restore("a".into()),
        WorktreeAction::Stash("a".into()),
    ] {
        assert!(
            action
                .apply(repo.0.path(), None, &dirty)
                .unwrap_err()
                .contains("unsaved edits")
        );
    }
    assert_eq!(repo.read("a"), "saved change\n");
    assert!(repo.latest().is_none());
    repo.apply(WorktreeAction::Stash("a".into())).unwrap();
    let stash = repo.latest().unwrap();
    let pop = WorktreeAction::Pop(stash.clone());
    assert!(
        pop.apply(repo.0.path(), None, &dirty)
            .unwrap_err()
            .contains("unsaved edits")
    );
    assert_eq!(repo.latest(), Some(stash));
}
