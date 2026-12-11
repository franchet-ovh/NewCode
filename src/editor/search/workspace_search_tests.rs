use super::*;

#[test]
fn matches_saved_text_and_skips_invalid_files_and_git_entries() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, bytes: &[u8]| fs::write(root.path().join(path), bytes).unwrap();
    fs::create_dir(root.path().join(".git")).unwrap();
    fs::create_dir(root.path().join("nested")).unwrap();
    write(".git/config", "ÉCHO".as_bytes());
    write("nested/.git", "ÉCHO".as_bytes());
    write("nested/z", "other\r\n  ÉCHO  \r\nother\nÉcho".as_bytes());
    write("invalid", b"\xc3\xa9cho\n\xff");
    let long_line = format!("{}ÉCHO", "界".repeat(PREVIEW_SIZE));
    write("a", long_line.as_bytes());

    let results = scan_workspace(
        &SearchRequest {
            root: root.path().to_owned(),
            query: "écho".into(),
        },
        &AtomicBool::new(false),
    );
    assert_eq!(results.len, 3);
    assert_eq!(results.files.len(), 2);
    let first = &results.files[0];
    assert_eq!(first.path, root.path().join("a"));
    assert_eq!(first.lines[0].0, 1);
    assert_eq!(first.lines[0].1.chars().count(), PREVIEW_SIZE);
    assert!(first.lines[0].1.ends_with('…'));
    assert_eq!(results.files[1].path, root.path().join("nested/z"));
    assert_eq!(
        results.files[1].lines,
        [(2, "ÉCHO".into()), (4, "Écho".into())]
    );
}

#[test]
fn pages_span_files_and_keep_original_line_numbers() {
    let root = tempfile::tempdir().unwrap();
    for (name, count) in [("a", 70), ("b", 131)] {
        fs::write(root.path().join(name), "other\nmatch\n".repeat(count)).unwrap();
    }
    let results = scan_workspace(
        &SearchRequest {
            root: root.path().to_owned(),
            query: "match".into(),
        },
        &AtomicBool::new(false),
    );

    assert_eq!(results.len.div_ceil(PAGE_SIZE), 3);
    let page: Vec<_> = results.page(0).collect();
    assert_eq!(
        page.iter()
            .map(|(_, lines)| lines.len())
            .collect::<Vec<_>>(),
        [70, 30]
    );
    let (path, lines) = results.page(1).next().unwrap();
    assert_eq!(path, root.path().join("b"));
    assert_eq!(lines.len(), PAGE_SIZE);
    assert_eq!((lines[0].0, lines[99].0), (62, 260));
    let (_, lines) = results.page(2).next().unwrap();
    assert_eq!(lines, [(262, "match".into())]);
    assert!(results.page(3).next().is_none());
}

fn inject_scan(search: &mut WorkspaceSearch) -> mpsc::Sender<SearchResults> {
    let (sender, result) = mpsc::channel();
    search.active = Some(SearchScan {
        cancelled: Arc::new(AtomicBool::new(false)),
        result,
        query: "old".into(),
    });
    sender
}

#[test]
fn replacement_waits_for_active_scan_and_discards_stale_completion() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().unwrap();
    let mut app = super::super::tests::test_app();
    app.settings.workspace = Some(root.path().to_owned());
    fs::write(root.path().join("file"), "intermediate\nlatest\n").unwrap();
    let sender = inject_scan(&mut app.workspace_search);

    for query in ["intermediate", "latest"] {
        app.search_query = query.into();
        app.search_workspace(&ctx);
        assert!(app.workspace_search.searching());
        assert!(
            app.workspace_search
                .active
                .as_ref()
                .unwrap()
                .cancelled
                .load(Ordering::Relaxed)
        );
        assert_eq!(app.workspace_search.pending.as_ref().unwrap().query, query);
    }
    assert!(app.workspace_search.poll(&ctx).is_none());
    sender.send(SearchResults::default()).unwrap();
    assert!(app.workspace_search.poll(&ctx).is_none());
    assert!(app.workspace_search.pending.is_none());
    assert_eq!(
        app.workspace_search.active.as_ref().unwrap().query,
        "latest"
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.workspace_search.searching() {
        assert!(
            std::time::Instant::now() < deadline,
            "search did not complete"
        );
        app.poll_workspace_search(&ctx);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let (_, lines) = app.workspace_search.results.page(0).next().unwrap();
    assert_eq!(lines, [(2, "latest".into())]);
}

#[test]
fn invalidation_discards_pending_work_and_worker_failure_clears_searching() {
    let ctx = egui::Context::default();
    let mut search = WorkspaceSearch::default();
    let sender = inject_scan(&mut search);
    search.pending = Some(SearchRequest {
        root: PathBuf::new(),
        query: "pending".into(),
    });
    search.results.len = 100;
    search.page = 1;
    search.invalidate();
    assert_eq!((search.results.len, search.page), (0, 0));
    assert!(!search.searching());
    sender.send(SearchResults::default()).unwrap();
    assert!(search.poll(&ctx).is_none());
    assert!(search.active.is_none());
    assert!(search.pending.is_none());

    let sender = inject_scan(&mut search);
    drop(sender);
    assert!(search.searching());
    assert_eq!(
        search.poll(&ctx).as_deref(),
        Some("Workspace search failed")
    );
    assert!(!search.searching());
}
