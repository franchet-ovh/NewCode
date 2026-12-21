use super::*;

#[test]
fn cancelled_or_changed_workspace_discards_attachment_results() {
    let mut app = super::super::tests::test_app();
    let ctx = egui::Context::default();
    app.attachment_ui.open = true;
    app.attachment_ui.origin = Some(PathBuf::from("old-workspace"));
    let (tx, rx) = mpsc::channel();
    app.attachment_ui.resolving = Some(rx);
    tx.send(Err("stale failure".into())).unwrap();
    app.poll_attachment(&ctx);
    assert!(!app.attachment_ui.open);
    assert!(app.attachment_ui.resolving.is_none());
    assert!(app.dev_container.runtime().is_none());
}

#[test]
fn dialog_supports_manual_entry_and_survives_listing_failure() {
    let mut app = super::super::tests::test_app();
    let ctx = egui::Context::default();
    app.attachment_ui.open = true;
    let (tx, rx) = mpsc::channel();
    app.attachment_ui.listing = Some(rx);
    tx.send(Err("Docker is unavailable".into())).unwrap();
    app.poll_attachment(&ctx);
    assert!(app.attachment_ui.open);
    assert!(
        app.attachment_ui
            .error
            .as_ref()
            .unwrap()
            .contains("unavailable")
    );
    for size in [egui::vec2(360.0, 640.0), egui::vec2(1000.0, 700.0)] {
        let _ = crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            },
            |_| app.attach_dialog(&ctx),
        );
    }
    app.attachment_ui.name = "typed-container".into();
    app.attachment_ui.folder = "/workspace".into();
    assert!(
        Request {
            container: app.attachment_ui.name.clone(),
            folder: app.attachment_ui.folder.clone().into()
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn histories_do_not_fall_back_to_local_tabs_and_skip_missing_files() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "content").unwrap();
    let settings = Settings {
        open_files: vec![file.clone()],
        active_file: Some(file.clone()),
        ..Default::default()
    };
    let history = root.path().join("tabs.json");
    assert!(
        tab_settings(&settings, Some(&history))
            .unwrap()
            .open_files
            .is_empty()
    );
    write_tabs(
        &history,
        &[file.clone(), root.path().join("missing")],
        Some(file.clone()),
    )
    .unwrap();
    let restored = tab_settings(&settings, Some(&history)).unwrap();
    assert_eq!(
        super::super::persistence::restore_open_files(&restored, false).0,
        [file]
    );
    assert_eq!(settings.open_files.len(), 1);
}
