use super::*;
use std::{ffi::OsStr, path::Path};
#[test]
fn finder_paths_preserve_existing_priority_and_non_utf8_home() {
    use std::os::unix::ffi::OsStrExt;
    let home = Path::new(OsStr::from_bytes(b"/Users/test\xff"));
    let result = macos_path(Some(OsStr::new("/custom:/usr/local/bin")), Some(home)).unwrap();
    let paths: Vec<_> = std::env::split_paths(&result).collect();
    assert_eq!(paths[0], Path::new("/custom"));
    assert_eq!(paths[1], Path::new("/usr/local/bin"));
    assert!(paths.contains(&home.join(".local/bin")));
    assert!(paths.contains(&"/opt/homebrew/bin".into()));
    assert_eq!(
        paths
            .iter()
            .filter(|p| **p == Path::new("/usr/local/bin"))
            .count(),
        1
    );
    let defaults = macos_path(None, None).unwrap();
    assert!(std::env::split_paths(&defaults).any(|p| p == Path::new("/usr/bin")));
}
