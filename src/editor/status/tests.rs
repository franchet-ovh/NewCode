use super::*;
use egui::text::{CCursor, CCursorRange};

#[test]
fn cursor_is_one_based_and_uses_characters_not_bytes() {
    for (text, offset, expected) in [
        ("", 0, (1, 1)),
        ("é🦀\n\t文", 2, (1, 3)),
        ("é🦀\n\t文", 3, (2, 1)),
        ("é🦀\n\t文", 5, (2, 3)),
        ("a\r\nb", 3, (2, 1)),
        ("a\n", 99, (2, 1)),
    ] {
        assert_eq!(cursor_position(text, offset), expected);
    }
}

#[test]
fn detects_observed_indentation_and_unknown_or_mixed_buffers() {
    for (text, expected) in [
        ("", "Indentation: unknown"),
        ("plain\n \n\t\n", "Indentation: unknown"),
        ("    a\n        b\n", "Spaces: 4"),
        ("  a\n    b\n      c", "Spaces: 2"),
        ("   a\n      b", "Spaces: 3"),
        ("\ta\n\t\tb", "Tabs"),
        ("\ta\n  b", "Mixed indentation"),
        (" \ta", "Mixed indentation"),
    ] {
        assert_eq!(indentation(text), expected);
    }
}

fn labels(app: &EditorApp, ctx: &egui::Context) -> Vec<String> {
    app.status_items(ctx)
        .into_iter()
        .map(|item| item.text)
        .collect()
}

#[test]
fn metadata_tracks_selection_navigation_cached_edits_and_document_lifecycle() {
    let ctx = egui::Context::default();
    let mut app = super::super::tests::test_app();
    let root = tempfile::tempdir().unwrap();
    let rust = root.path().join("a.rs");
    let ts = root.path().join("b.ts");
    std::fs::write(&rust, "é\n    value").unwrap();
    std::fs::write(&ts, "\tvalue").unwrap();
    std::fs::write(
        root.path().join(".editorconfig"),
        "root = true\n[*.ts]\nindent_style = tab\nindent_size = 8\ntab_width = 8\n",
    )
    .unwrap();
    app.dirty = false;
    app.open_files.clear();
    app.active_file = None;
    app.open_file(rust.clone());
    let mut state = egui::TextEdit::load_state(&ctx, app.editor_id()).unwrap_or_default();
    let mut selection = CCursorRange::one(CCursor::new(0));
    selection.primary = CCursor::new(4);
    state.cursor.set_char_range(Some(selection));
    egui::TextEdit::store_state(&ctx, app.editor_id(), state);
    assert!(labels(&app, &ctx).contains(&"Ln 2, Col 3".into()));
    assert!(labels(&app, &ctx).contains(&"Rust".into()));
    app.pending_editor_cursor = Some(1);
    assert!(labels(&app, &ctx).contains(&"Ln 1, Col 2".into()));
    let _ = crate::test_frame(&ctx, Default::default(), |root| {
        egui::CentralPanel::default().show(root, |ui| app.text_view(ui, &ctx));
    });
    assert!(labels(&app, &ctx).contains(&"Spaces: 4 · Tab: 4".into()));
    app.buffer = "\tunsaved".into();
    app.mark_modified();
    assert!(labels(&app, &ctx).contains(&"Spaces: 4 · Tab: 4".into()));
    app.open_file(ts.clone());
    app.refresh_indentation();
    assert!(labels(&app, &ctx).contains(&"TypeScript".into()));
    assert!(labels(&app, &ctx).contains(&"Tabs: 8 · Tab: 8".into()));
    app.activate_file(rust.clone());
    app.refresh_indentation();
    assert_eq!(app.buffer, "\tunsaved");
    assert!(labels(&app, &ctx).contains(&"Spaces: 4 · Tab: 4".into()));
    app.finish_close_file(ts);
    app.finish_close_file(rust);
    let labels = labels(&app, &ctx);
    assert!(
        !labels
            .iter()
            .any(|text| text.starts_with("Ln ") || text == "UTF-8" || text == "Rust")
    );
}

#[test]
fn problems_counts_include_all_files_and_ignore_the_pane_filter() {
    use crate::lsp;
    use focus_addon_sdk::language::Start;

    let ctx = egui::Context::default();
    let mut app = super::super::tests::test_app();
    let empty = "Problems: 0 errors, 0 warnings";
    assert!(labels(&app, &ctx).iter().any(|label| label == empty));
    let mut provider = lsp::Provider::new(
        "fixture".into(),
        1,
        Start {
            generation: 1,
            session: 1,
            language: "python".into(),
            context: Default::default(),
            command: None,
            args: vec![],
        },
    );
    for (path, severities) in [("a.py", [1, 2, 3]), ("b.py", [1, 4, 0])] {
        let path = std::path::PathBuf::from(path);
        provider.diagnostics.insert(
            path.clone(),
            severities
                .iter()
                .map(|&severity| lsp::Diagnostic {
                    path: path.clone(),
                    range: lsp::protocol::Range {
                        start: lsp::protocol::Position {
                            line: 0,
                            character: 0,
                        },
                        end: lsp::protocol::Position {
                            line: 0,
                            character: 1,
                        },
                    },
                    severity,
                    source: "fixture".into(),
                    message: "Reported problem".into(),
                    offsets: None,
                })
                .collect(),
        );
    }
    app.addons.language = Some(provider);
    app.navigation.problems_query = "no matching diagnostics".into();
    assert!(
        labels(&app, &ctx)
            .iter()
            .any(|label| label == "Problems: 2 errors, 1 warnings")
    );
    app.addons.language.as_mut().unwrap().diagnostics.clear();
    assert!(labels(&app, &ctx).iter().any(|label| label == empty));
}

fn text_rect(output: &egui::FullOutput, label: &str) -> Option<egui::Rect> {
    fn visit(shape: &egui::Shape, label: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(text) if text.galley.job.text.starts_with(label) => {
                Some(text.visual_bounding_rect())
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| visit(shape, label)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .rev()
        .find_map(|shape| visit(&shape.shape, label))
}

#[test]
fn status_fits_viewports_and_opens_problems_logs_and_git() {
    for width in [320.0, 600.0, 900.0, 1440.0] {
        let ctx = egui::Context::default();
        theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        let mut app = super::super::tests::test_app();
        app.status = "Saved /very/long/path/".repeat(30);
        app.active_file = Some("test.py".into());
        let mut frame = |events| {
            crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |root| {
                    app.status_bar(root);
                    assert!(
                        ctx.globally_used_rect().right() <= width + 1.0,
                        "status overflows at {width}: {:?}",
                        ctx.globally_used_rect()
                    );
                },
            )
        };
        let click = |pos| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let output = frame(vec![]);
        assert!(text_rect(&output, "Ln 1, Col 1").is_some());
        let center = |output: &egui::FullOutput, label: &str| {
            text_rect(output, label)
                .unwrap_or_else(|| panic!("missing status text at {width}: {label}"))
                .center()
        };
        let visible = text_rect(&output, "Problems:").is_some();
        if width == 320.0 {
            assert!(!visible);
        } else if width == 1440.0 {
            assert!(visible);
        }
        frame(click(center(&output, "More")));
        let output = frame(vec![]);
        frame(click(center(&output, "No workspace")));
        let mut output = frame(vec![]);
        if !visible {
            frame(click(center(&output, "More")));
            output = frame(vec![]);
        }
        frame(click(center(&output, "Problems:")));
        assert!(
            app.bottom_tab == Tab::Problems,
            "Problems navigation failed at width {width}"
        );
        assert!(
            app.sidebar_mode == SidebarMode::Git,
            "Git navigation failed at width {width}"
        );
        if width < mobile::BREAKPOINT {
            assert!(app.mobile.panel == Some(mobile::MobilePanel::Problems));
        }
    }
    // Navigation restores a useful log filter even after the viewer was filtered elsewhere.
    let ctx = egui::Context::default();
    let mut app = super::super::tests::test_app();
    app.logs.source = Some(session::Source::Git);
    app.status_action(Action::Logs, &ctx, true);
    assert!(app.logs.source.is_none());
    assert!(app.bottom_tab == Tab::Logs);
    assert!(app.mobile.panel == Some(mobile::MobilePanel::Logs));
}
