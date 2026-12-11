use super::super::repository::snapshot;
struct Repo {
    root: PathBuf,
    _directory: tempfile::TempDir,
}
impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = Self {
            root: dir.path().to_path_buf(),
            _directory: dir,
        };
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            repo.run(&args);
        }
        repo
    }
    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.root.join(name), text).unwrap();
    }
    fn run(&self, args: &[&str]) {
        git_with(&self.root, args, None).unwrap();
    }
}
use super::*;
use std::time::Duration;

fn poll(state: &mut GitUi) {
    state.polling.due = None;
    state.schedule_poll(&egui::Context::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.polling.pending.is_some() {
        state.poll_metadata_reply();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(state.refresh_error.is_none(), "{:?}", state.refresh_error);
}
#[test]
fn scoped_poll_discovers_staged_paths_but_not_unrelated_worktree_changes() {
    let repo = Repo::new();
    repo.write("known", "initial\n");
    repo.write("unrelated", "initial\n");
    repo.run(&["add", "."]);
    repo.run(&["-c", "core.hooksPath=/dev/null", "commit", "-qm", "initial"]);
    repo.write("known", "modified\n");
    let mut state = GitUi {
        workspace: Some(repo.root.clone()),
        snapshot: Some(snapshot(&repo.root).unwrap()),
        ..Default::default()
    };
    poll(&mut state);
    let refreshed = state.refreshed;
    // Removing the git executable from PATH is unnecessary: an unchanged poll must not even apply a snapshot.
    poll(&mut state);
    assert_eq!(state.refreshed, refreshed);
    repo.write("unrelated", "external modification\n");
    repo.write("new", "untracked\n");
    repo.write("known", "modified again\n");
    poll(&mut state);
    assert_eq!(state.snapshot.as_ref().unwrap().files.len(), 1);
    repo.run(&["add", "unrelated"]);
    poll(&mut state);
    let files = &state.snapshot.as_ref().unwrap().files;
    assert!(
        files
            .iter()
            .any(|c| c.path == "unrelated" && c.index == 'M')
    );
    assert!(!files.iter().any(|c| c.path == "new"));
    assert!(
        snapshot(&repo.root)
            .unwrap()
            .files
            .iter()
            .any(|c| c.path == "new")
    );
    repo.write("known", "initial\n");
    poll(&mut state);
    assert!(
        !state
            .snapshot
            .as_ref()
            .unwrap()
            .files
            .iter()
            .any(|c| c.path == "known")
    );
}
#[test]
fn clean_repository_scope_stays_empty_until_explicit_discovery() {
    let repo = Repo::new();
    let mut state = GitUi {
        workspace: Some(repo.root.clone()),
        snapshot: Some(snapshot(&repo.root).unwrap()),
        ..Default::default()
    };
    repo.write("new", "untracked\n");
    poll(&mut state);
    poll(&mut state);
    assert!(state.snapshot.as_ref().unwrap().files.is_empty());
}
#[test]
fn retained_diff_refreshes_after_edits_deletion_index_and_head_changes() {
    use super::super::{
        actions::Action,
        fingerprint::FileVersion,
        model::{Selection, Side},
    };
    let repo = Repo::new();
    repo.write("file", "initial\n");
    repo.run(&["add", "."]);
    repo.run(&["-c", "core.hooksPath=/dev/null", "commit", "-qm", "initial"]);
    repo.write("file", "modified\n");
    let ctx = egui::Context::default();
    let mut state = GitUi {
        workspace: Some(repo.root.clone()),
        snapshot: Some(snapshot(&repo.root).unwrap()),
        refreshed: Some(Instant::now()),
        ..Default::default()
    };
    fn settle(state: &mut GitUi, ctx: &egui::Context) {
        state.reload_review(ctx);
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.review_request.is_some() {
            state.poll_reply();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    state.start(Action::Diff(Selection::new("file", Side::Working)), &ctx);
    settle(&mut state, &ctx);
    state.take_open_review_request();
    state.dismiss_diff();
    poll(&mut state);
    for text in [
        "another change\n",
        "initial\n",
        "changed after becoming clean\n",
    ] {
        repo.write("file", text);
        poll(&mut state);
        assert!(state.review_reload);
        settle(&mut state, &ctx);
        assert_eq!(
            state.diff.as_ref().unwrap().version,
            FileVersion::read(&repo.root, "file", None).unwrap()
        );
        assert!(!state.diff_active());
        assert!(!state.take_open_review_request());
    }
    repo.run(&["add", "file"]);
    poll(&mut state);
    settle(&mut state, &ctx);
    assert!(state.diff.as_ref().unwrap().original_staged);
    repo.run(&["-c", "core.hooksPath=/dev/null", "commit", "-qm", "updated"]);
    poll(&mut state);
    settle(&mut state, &ctx);
    assert!(state.diff.as_ref().unwrap().hunks.is_empty());
    std::fs::remove_file(repo.root.join("file")).unwrap();
    poll(&mut state);
    settle(&mut state, &ctx);
    assert_eq!(
        state.diff.as_ref().unwrap().version,
        FileVersion::read(&repo.root, "file", None).unwrap()
    );
    assert!(!state.diff.as_ref().unwrap().hunks.is_empty());
}
