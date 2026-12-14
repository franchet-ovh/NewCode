use super::*;
#[test]
fn sources_clear_and_retention_are_independent() {
    let mut store = Store::default();
    for i in 0..10_005 {
        store.push(Entry {
            timestamp: String::new(),
            level: log::Level::Info,
            source: if i % 2 == 0 {
                Source::Git
            } else {
                Source::Addons
            },
            text: i.to_string(),
        });
    }
    assert_eq!(store.entries.len(), 10_000);
    assert_eq!(store.entries[0].text, "5");
    store.clear(Some(Source::Git));
    assert!(store.entries.iter().all(|e| e.source == Source::Addons));
    store.clear(None);
    assert_eq!(store.bytes, 0);
    assert_eq!(
        Source::from_target("focus_editor::dev_container::compose"),
        Source::DockerCompose
    );
    assert_eq!(
        Source::from_target("focus_editor::addons::example"),
        Source::Addons
    );
    assert_eq!(
        Source::from_target("focus_editor::addons::another"),
        Source::Addons
    );
    store.push(Entry {
        timestamp: String::new(),
        level: log::Level::Info,
        source: Source::Editor,
        text: "x".repeat(8 * 1024 * 1024 + 1),
    });
    assert!(store.entries.is_empty());
}
#[test]
fn diagnostic_counts_follow_retention_and_source_clear() {
    let mut store = Store::default();
    for (level, source) in [
        (log::Level::Error, Source::Git),
        (log::Level::Warn, Source::Editor),
        (log::Level::Info, Source::Editor),
    ] {
        store.push(Entry {
            timestamp: String::new(),
            level,
            source,
            text: "record".into(),
        });
    }
    assert_eq!((store.errors, store.warnings), (1, 1));
    for _ in 0..9_998 {
        store.push(Entry {
            timestamp: String::new(),
            level: log::Level::Info,
            source: Source::Editor,
            text: String::new(),
        });
    }
    assert_eq!((store.errors, store.warnings), (0, 1));
    store.clear(Some(Source::Git));
    assert_eq!((store.errors, store.warnings), (0, 1));
    store.clear(Some(Source::Editor));
    assert_eq!((store.errors, store.warnings), (0, 0));
    store.push(Entry {
        timestamp: String::new(),
        level: log::Level::Error,
        source: Source::Git,
        text: "x".repeat(8 * 1024 * 1024 + 1),
    });
    assert_eq!((store.errors, store.warnings), (0, 0));
}

#[test]
fn new_launch_replaces_file_without_interleaving_older_instance() {
    use std::io::Write;
    let root = std::env::temp_dir().join(format!("focus-log-file-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("launch.log");
    std::fs::write(&path, "old history").unwrap();
    let mut first = fresh_file(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    first.write_all(b"first").unwrap();
    let mut second = fresh_file(&path).unwrap();
    first.write_all(b"late old output").unwrap();
    second.write_all(b"second").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"second");
    std::fs::remove_dir_all(root).unwrap();
}
