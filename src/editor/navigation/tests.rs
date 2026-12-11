use super::*;
#[test]
fn breadcrumb_targets_are_paths_not_display_strings() {
    let parts = path_segments(Path::new("/work/src/main.rs"), Some(Path::new("/work")));
    assert_eq!(
        parts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(),
        ["work", "src", "main.rs"]
    );
    assert_eq!(parts[1].1, Path::new("/work/src"));
    let parts = path_segments(Path::new("/elsewhere/a.py"), Some(Path::new("/work")));
    assert_eq!(parts.last().unwrap().1, Path::new("/elsewhere/a.py"));
}
