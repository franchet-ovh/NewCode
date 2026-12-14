use super::*;
#[test]
fn diagnostics_navigation_resets_filters_to_all_warnings_and_errors() {
    let mut logs = Logs {
        source: Some(Source::Git),
        query: "hidden".into(),
        level: log::Level::Error,
        follow: false,
    };
    logs.show_diagnostics();
    for level in [log::Level::Error, log::Level::Warn, log::Level::Info] {
        let entry = session::Entry {
            timestamp: String::new(),
            level,
            source: Source::Editor,
            text: "visible".into(),
        };
        assert_eq!(logs.matches(&entry, &logs.query), level <= log::Level::Warn);
    }
    assert!(logs.follow);
}

#[test]
fn source_severity_and_search_filters_combine() {
    let mut view = Logs::default();
    let entry = session::Entry {
        timestamp: "now".into(),
        level: log::Level::Warn,
        source: Source::DockerCompose,
        text: "Build failed".into(),
    };
    assert!(view.matches(&entry, "failed"));
    view.source = Some(Source::Git);
    assert!(!view.matches(&entry, ""));
    view.source = Some(Source::DockerCompose);
    view.level = log::Level::Error;
    assert!(!view.matches(&entry, ""));
    view.level = log::Level::Warn;
    assert!(view.matches(&entry, "build"));
    assert!(!view.matches(&entry, "absent"));
}
