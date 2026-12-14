use super::*;

#[test]
fn sorting_uses_snapshot_after_filesystem_changes() {
    let root = tempfile::tempdir().unwrap();
    let mut entries = Vec::new();
    for (name, is_dir) in [
        ("z-folder", true),
        ("z-file", false),
        ("a-folder", true),
        ("a-file", false),
    ] {
        let path = root.path().join(name);
        if is_dir {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, "").unwrap();
        }
        entries.push(TreeEntry::snapshot(path));
    }
    // Replace one directory with a file and remove the other entirely.
    fs::remove_dir(root.path().join("z-folder")).unwrap();
    fs::write(root.path().join("z-folder"), "").unwrap();
    fs::remove_dir(root.path().join("a-folder")).unwrap();
    sort_entries(&mut entries);
    let names: Vec<_> = entries
        .iter()
        .map(|entry| entry.name.to_str().unwrap())
        .collect();
    assert_eq!(names, ["a-folder", "z-folder", "a-file", "z-file"]);
    assert!(entries[0].is_dir && entries[1].is_dir);
    assert!(!entries[2].is_dir && !entries[3].is_dir);
}

impl TreeEntry {
    fn snapshot(path: PathBuf) -> Self {
        Self {
            name: path.file_name().unwrap_or_default().to_os_string(),
            is_dir: path.is_dir(),
            path,
        }
    }
}
