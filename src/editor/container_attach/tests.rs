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
fn dialog_fields_remain_editable_across_listing_results() {
    for size in [egui::vec2(360.0, 640.0), egui::vec2(1000.0, 700.0)] {
        let mut app = super::super::tests::test_app();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        app.attachment_ui.open = true;
        let (tx, rx) = mpsc::channel();
        app.attachment_ui.listing = Some(rx);

        let frame = |app: &mut EditorApp, events| {
            crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |_| {
                    app.poll_attachment(&ctx);
                    app.attach_dialog(&ctx);
                },
            )
        };
        let click_field = |app: &mut EditorApp, placeholder| {
            let tree = frame(app, vec![]).platform_output.accesskit_update.unwrap();
            let bounds = tree
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.role() == egui::accesskit::Role::TextInput
                        && node.placeholder().unwrap_or_default() == placeholder)
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap();
            let pos = egui::pos2(
                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                ((bounds.y0 + bounds.y1) / 2.0) as f32,
            );
            for pressed in [true, false] {
                frame(
                    app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        let type_text = |app: &mut EditorApp, text: &str| {
            frame(app, vec![egui::Event::Text(text.into())]);
        };

        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        click_field(&mut app, "/workspaces/project");
        type_text(&mut app, "/workspaces");
        assert_eq!(app.attachment_ui.folder, "/workspaces");

        tx.send(Ok(vec!["running-container".into()])).unwrap();
        frame(&mut app, vec![]);
        assert_eq!(app.attachment_ui.containers, ["running-container"]);
        type_text(&mut app, "/project");
        assert_eq!(app.attachment_ui.folder, "/workspaces/project");

        let (tx, rx) = mpsc::channel();
        app.attachment_ui.listing = Some(rx);
        frame(&mut app, vec![]);
        tx.send(Err("Docker is unavailable".into())).unwrap();
        frame(&mut app, vec![]);
        assert_eq!(
            app.attachment_ui.error.as_deref(),
            Some("Docker is unavailable")
        );
        type_text(&mut app, "/src");
        assert_eq!(app.attachment_ui.folder, "/workspaces/project/src");

        click_field(&mut app, "");
        type_text(&mut app, "typed-container");
        assert_eq!(app.attachment_ui.name, "typed-container");
        assert!(
            Request {
                container: app.attachment_ui.name.clone(),
                folder: app.attachment_ui.folder.clone().into(),
            }
            .validate()
            .is_ok()
        );
    }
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
