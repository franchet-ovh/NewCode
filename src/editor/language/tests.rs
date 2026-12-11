use super::*;
use focus_addon_sdk::{Context, language::Start};
use serde_json::json;
use std::{fs, path::Path, sync::Arc};
fn fixture() -> (tempfile::TempDir, EditorApp, egui::Context) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap().join("a.py");
    fs::write(&path, "pr").unwrap();
    let mut app = super::super::tests::test_app();
    app.active_file = Some(path.clone());
    app.open_files = vec![path.clone()];
    app.buffer = "pr".into();
    app.dirty = false;
    let mut provider = lsp::Provider::new(
        "fixture".into(),
        1,
        Start {
            generation: 1,
            session: 1,
            language: "python".into(),
            context: Context::default(),
            command: None,
            args: vec![],
        },
    );
    provider.update(&path, 2, vec![(path.clone(), "pr".into(), false)]);
    app.addons.language = Some(provider);
    let ctx = egui::Context::default();
    theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    (root, app, ctx)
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
fn frame(app: &mut EditorApp, ctx: &egui::Context, events: Vec<egui::Event>) {
    crate::test_frame(
        ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 400.0),
            )),
            events,
            ..Default::default()
        },
        |root| {
            egui::CentralPanel::default().show(root, |ui| app.text_view(ui, ctx));
        },
    );
}
#[test]
fn formatting_has_one_undo_step_and_rejects_stale_edits() {
    let (_root, mut app, ctx) = fixture();
    let path = app.active_file.clone().unwrap();
    frame(&mut app, &ctx, vec![]);
    app.addons
        .language
        .as_mut()
        .unwrap()
        .changes
        .push_back(lsp::Edit {
            path: path.clone(),
            before: Arc::from("pr"),
            after: "print()".into(),
            cursor: 7,
        });
    app.apply_language_changes(&ctx);
    assert_eq!(app.buffer, "print()");
    assert!(app.dirty);
    assert_eq!(fs::read_to_string(&path).unwrap(), "pr");
    assert!(app.restore_source_edit(&ctx, false));
    assert_eq!(app.buffer, "pr");
    assert!(app.restore_source_edit(&ctx, true));
    app.addons
        .language
        .as_mut()
        .unwrap()
        .changes
        .push_back(lsp::Edit {
            path,
            before: Arc::from("pr"),
            after: "obsolete".into(),
            cursor: 0,
        });
    app.apply_language_changes(&ctx);
    assert_eq!(app.buffer, "print()");
}
#[test]
fn completion_keyboard_selection_acceptance_and_escape_preserve_text_input() {
    let (_root, mut app, ctx) = fixture();
    frame(&mut app, &ctx, vec![]);
    ctx.memory_mut(|m| m.request_focus(app.editor_id()));
    let mut state = egui::TextEdit::load_state(&ctx, app.editor_id()).unwrap();
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(2))));
    state.store(&ctx, app.editor_id());
    let provider = app.addons.language.as_mut().unwrap();
    for label in ["print", "property"] {
        provider.completions.push(lsp::Completion { label:label.into(),cursor:label.len(),edits:json!([{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":2}},"newText":label}]) });
    }
    frame(&mut app, &ctx, vec![key(egui::Key::ArrowDown)]);
    assert_eq!(app.addons.language.as_ref().unwrap().selected, 1);
    assert_eq!(app.buffer, "pr");
    frame(&mut app, &ctx, vec![key(egui::Key::Enter)]);
    assert_eq!(app.buffer, "property");
    assert!(!app.buffer.contains('\n'));
    assert!(app.addons.language.as_ref().unwrap().completions.is_empty());
    frame(&mut app, &ctx, vec![egui::Event::Text("x".into())]);
    assert_eq!(app.buffer, "propertyx");
    app.addons
        .language
        .as_mut()
        .unwrap()
        .completions
        .push(lsp::Completion {
            label: "ignored".into(),
            edits: json!([]),
            cursor: 0,
        });
    frame(&mut app, &ctx, vec![key(egui::Key::Escape)]);
    assert!(app.addons.language.as_ref().unwrap().completions.is_empty());
    assert_eq!(app.buffer, "propertyx");
}
#[test]
fn problems_fit_narrow_panels_and_click_opens_the_location() {
    let (root, mut app, ctx) = fixture();
    let path = root.path().join("b.py");
    fs::write(&path, "a\nbad\n").unwrap();
    app.addons.language.as_mut().unwrap().diagnostics.insert(
        path.clone(),
        vec![lsp::Diagnostic {
            path: path.clone(),
            range: lsp::protocol::Range {
                start: lsp::protocol::Position {
                    line: 1,
                    character: 1,
                },
                end: lsp::protocol::Position {
                    line: 1,
                    character: 3,
                },
            },
            severity: 1,
            source: "mypy".into(),
            message: "A long type mismatch message ".repeat(30),
            offsets: None,
        }],
    );
    let mut position = None;
    for width in [320.0, 1000.0] {
        let output = crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 300.0),
                )),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| app.problems_ui(ui));
                assert!(ctx.globally_used_rect().right() <= width + 1.0);
            },
        );
        position = output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text.starts_with("Error ") => {
                Some(t.visual_bounding_rect().left_center() + egui::vec2(20.0, 0.0))
            }
            _ => None,
        });
    }
    let pos = position.expect("Problems must show an error row");
    for pressed in [true, false] {
        crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 300.0),
                )),
                events: vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| app.problems_ui(ui));
            },
        );
    }
    assert_eq!(app.active_file.as_deref(), Some(Path::new(&path)));
    assert_eq!(app.pending_editor_cursor, Some(3));
}
#[test]
fn navigation_opens_an_existing_unsaved_tab_at_the_server_location() {
    let (root, mut app, ctx) = fixture();
    let original = app.active_file.clone().unwrap();
    let target = root.path().join("b.py");
    fs::write(&target, "saved\n").unwrap();
    app.open_file(target.clone());
    app.buffer = "# draft\nclass Greeter:\n    pass\n".into();
    app.mark_modified();
    app.activate_file(original.clone());
    app.buffer = "from b import Greeter\nGreeter()\n".into();
    app.mark_modified();

    app.addons.language.as_mut().unwrap().navigation = Some(lsp::NavigationResult {
        action: NavigationAction::Definition,
        locations: Ok(vec![lsp::Location {
            path: target.clone(),
            position: lsp::protocol::Position {
                line: 1,
                character: 6,
            },
        }]),
    });
    app.language_navigation_ui(&ctx);
    assert_eq!(app.open_files.len(), 2);
    assert_eq!(app.active_file.as_ref(), Some(&target));
    assert_eq!(app.pending_editor_cursor, Some(14));
    assert!(app.buffer.contains("class Greeter"));
    assert!(app.unsaved_files[&original].contains("Greeter()"));
    assert_eq!(fs::read_to_string(target).unwrap(), "saved\n");
}

#[test]
fn f12_shortcuts_use_the_editor_focus_and_report_unavailable_actions() {
    let (_root, mut app, ctx) = fixture();
    frame(&mut app, &ctx, vec![]);
    let shortcut = |modifiers| {
        [true, false]
            .map(|pressed| egui::Event::Key {
                key: egui::Key::F12,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            })
            .to_vec()
    };
    let previous = app.status.clone();
    frame(&mut app, &ctx, shortcut(egui::Modifiers::NONE));
    assert_eq!(app.status, previous);

    ctx.memory_mut(|m| m.request_focus(app.editor_id()));
    for (action, modifiers, _) in NAVIGATION_ACTIONS {
        frame(&mut app, &ctx, shortcut(modifiers));
        assert!(
            app.status.starts_with(action.label()),
            "Shortcut for {} left status at {:?}",
            action.label(),
            app.status
        );
        assert!(app.status.contains("language addon"));
    }
}

#[test]
fn legacy_commands_migrate_without_overwriting_explicit_addon_settings() {
    let (_root, mut app, ctx) = fixture();
    app.settings.lsp.rust.command = "/custom/rust".into();
    app.settings.lsp.python.command = "/legacy/python".into();
    app.settings.lsp.servers.insert(
        "lsp-python".into(),
        lsp::ServerConfig {
            command: "/explicit/python".into(),
            args: vec![],
        },
    );
    app.update_navigation(&ctx);
    assert_eq!(app.settings.lsp.servers["lsp-rust"].command, "/custom/rust");
    assert_eq!(
        app.settings.lsp.servers["lsp-python"].command,
        "/explicit/python"
    );
    assert!(app.addons.language.is_none());
}
