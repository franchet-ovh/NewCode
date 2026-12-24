use super::*;

#[test]
fn preferences_round_trip_and_missing_or_invalid_files_use_defaults() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings/logging.toml");
    assert_eq!(load(&path), Preferences::default());

    let preferences = Preferences {
        editor: Some(Level::Debug),
        addons: BTreeMap::from([
            ("codex".into(), Level::Trace),
            ("opencode".into(), Level::Off),
        ]),
    };
    write(&path, &preferences).unwrap();
    assert_eq!(load(&path), preferences);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("editor = \"debug\""));
    assert!(text.contains("[addons]"));
    assert!(text.contains("codex = \"trace\""));

    std::fs::write(&path, "editor = 'verbose'\n").unwrap();
    assert_eq!(load(&path), Preferences::default());
}

#[test]
fn levels_map_to_filters_and_gate_records_independently() {
    for level in Level::ALL {
        assert_eq!(Level::from_filter(level.filter()), level);
        assert_eq!(level.allows(log::Level::Error), level != Level::Off);
    }
    assert!(Level::Info.allows(log::Level::Info));
    assert!(!Level::Info.allows(log::Level::Debug));
    assert!(Level::Trace.allows(log::Level::Trace));
    assert!(!Level::Warn.allows(log::Level::Info));
    assert!(!Level::Off.allows(log::Level::Error));
    assert_eq!(Level::most_verbose(Level::Warn, Level::Debug), Level::Debug);
    assert_eq!(
        Level::most_verbose(Level::Trace, Level::Error),
        Level::Trace
    );
}
