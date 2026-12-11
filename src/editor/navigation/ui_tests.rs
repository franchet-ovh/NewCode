use super::*;
fn input(width: f32, events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 500.0),
        )),
        events,
        ..Default::default()
    }
}
fn key(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}
fn symbols() -> lsp::Output {
    lsp::Output {
        symbol_status: lsp::SymbolStatus::Ready,
        symbols: Arc::new(vec![
            lsp::Symbol {
                name: "Outer".into(),
                kind: 5,
                scope: Some((0, 100)),
                target: lsp::protocol::SymbolTarget::Document(6),
                line: 1,
                parent: None,
                container: None,
            },
            lsp::Symbol {
                name: "method".into(),
                kind: 6,
                scope: Some((20, 80)),
                target: lsp::protocol::SymbolTarget::Document(24),
                line: 2,
                parent: Some(0),
                container: None,
            },
        ]),
        ..Default::default()
    }
}
#[test]
fn picker_filters_qualified_names_and_keyboard_selects_without_rebuilding_cache() {
    let ctx = egui::Context::default();
    theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut nav = Navigation::default();
    let output = symbols();
    let mut target = None;
    crate::test_frame(&ctx, input(500.0, vec![]), |root| {
        egui::CentralPanel::default().show(root, |ui| {
            target = symbol_picker(&mut nav, ui, &output);
        });
    });
    assert!(target.is_none());
    assert_eq!(nav.filtered.len(), 2);
    let cache = nav.filtered.as_ptr();
    crate::test_frame(
        &ctx,
        input(500.0, vec![key(egui::Key::ArrowDown)]),
        |root| {
            egui::CentralPanel::default().show(root, |ui| {
                target = symbol_picker(&mut nav, ui, &output);
            });
        },
    );
    assert_eq!(nav.filtered.as_ptr(), cache);
    assert_eq!(nav.selected, 1);
    crate::test_frame(&ctx, input(500.0, vec![key(egui::Key::Enter)]), |root| {
        egui::CentralPanel::default().show(root, |ui| {
            target = symbol_picker(&mut nav, ui, &output);
        });
    });
    assert_eq!(target, Some(24));
    nav.query = "outer › method".into();
    crate::test_frame(&ctx, input(500.0, vec![]), |root| {
        egui::CentralPanel::default().show(root, |ui| {
            symbol_picker(&mut nav, ui, &output);
        });
    });
    assert_eq!(nav.filtered.len(), 1);
    assert_eq!(nav.filtered[0].0, 1);
}
#[test]
fn breadcrumb_row_is_bounded_on_compact_and_desktop_widths() {
    for width in [320.0, 900.0] {
        let ctx = egui::Context::default();
        theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        let mut app = super::super::tests::test_app();
        app.settings.lsp.enabled = false;
        app.active_file = Some(PathBuf::from(format!(
            "/work/{}/main.py",
            "long-folder/".repeat(12)
        )));
        for _ in 0..3 {
            crate::test_frame(&ctx, input(width, vec![]), |root| {
                egui::CentralPanel::default()
                    .show(root, |ui| app.document_content(ui, false, true));
            });
        }
        let rect = ctx
            .data(|d| d.get_temp::<egui::Rect>(app.editor_id().with("breadcrumb_rect")))
            .unwrap();
        assert!(rect.right() <= width, "{rect:?}");
        assert!(
            rect.height()
                <= if width < 600.0 {
                    45.0
                } else {
                    crate::ui_theme::Metrics::default().control_height
                },
            "{rect:?}"
        );
        assert!(egui::TextEdit::load_state(&ctx, app.editor_id()).is_some());
    }
}
