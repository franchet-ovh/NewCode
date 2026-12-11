use super::*;

#[test]
fn parses_branch_tracking_without_human_readable_status() {
    for (ahead, behind) in [(0, 0), (3, 0), (0, 2), (3, 2)] {
        let (branch, state) = branch_status(format!("# branch.oid abcdef123456\0# branch.head feature/topic\0# branch.upstream origin/feature/topic\0# branch.ab +{ahead} -{behind}\0").as_bytes());
        assert_eq!(branch, "feature/topic");
        assert_eq!(state.upstream.as_deref(), Some("origin/feature/topic"));
        assert_eq!((state.ahead, state.behind), (ahead, behind));
        assert!(state.counts_known);
        assert!(!state.detached && !state.unborn);
    }
    let (_, missing_upstream) =
        branch_status(b"# branch.head main\0# branch.upstream origin/main\0");
    assert!(!missing_upstream.counts_known);
    let (branch, _) =
        branch_status(b"# branch.head main\0# branch.ab +0 -0\x001 file\n# branch.head fake\0");
    assert_eq!(branch, "main");
    let (branch, state) = branch_status(b"# branch.oid (initial)\0# branch.head main\0");
    assert_eq!(branch, "main");
    assert!(state.unborn);
    assert!(state.upstream.is_none());
    let (branch, state) = branch_status(b"# branch.oid abcdef123456\0# branch.head (detached)\0");
    assert_eq!(branch, "Detached HEAD (abcdef12)");
    assert!(state.detached);
}

#[test]
fn real_repository_reports_unborn_upstream_and_detached_head() {
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| git(root.path(), args).unwrap();
    run(&["init", "-q", "-b", "main"]);
    let initial = snapshot(root.path()).unwrap();
    assert_eq!(initial.branch, "main");
    assert!(initial.tracking.unborn);
    run(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    run(&["branch", "base"]);
    run(&["branch", "--set-upstream-to=base", "main"]);
    let tracked = snapshot(root.path()).unwrap();
    assert_eq!(tracked.tracking.upstream.as_deref(), Some("base"));
    assert_eq!((tracked.tracking.ahead, tracked.tracking.behind), (0, 0));
    run(&["checkout", "--detach", "-q"]);
    assert!(snapshot(root.path()).unwrap().tracking.detached);
}

pub(in crate::git_ui) fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_with(root, args, None)
}

pub(in crate::git_ui) fn snapshot(workspace: &Path) -> Result<Snapshot, String> {
    snapshot_with(workspace, None)
}
