use super::test_app;
use crate::{
    editor::{EditorApp, SidebarMode, deletion::Deletion},
    ui_theme as theme,
};
use eframe::egui;
use std::fs;

#[test]
fn explorer_outline_jumps_to_nested_symbol_and_collapses_independently() {
    use crate::lsp::{Provider, SymbolStatus, protocol};
    use focus_addon_sdk::{Context, language::Start};
    use serde_json::json;
    use std::sync::Arc;

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let path = root.join("active.py");
    let other = root.join("other.py");
    fs::write(&path, "class Outer:\n    def saved(self): pass\n").unwrap();
    fs::write(&other, "other = 1\n").unwrap();
    let mut app = test_app();
    app.settings.workspace = Some(root);
    assert!(app.open_file(path.clone()));
    app.buffer = app.buffer.replace("saved", "renamed");
    app.mark_modified();
    let mut provider = Provider::new(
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
    provider.update(&path, 0, vec![(path.clone(), &app.buffer, true)]);
    let range = |line, start, end| json!({"start":{"line":line,"character":start},"end":{"line":line,"character":end}});
    let reply = json!([{"name":"Outer","kind":5,
        "range":{"start":{"line":0,"character":0},"end":{"line":2,"character":0}},
        "selectionRange":range(0,6,11),
        "children":[{"name":"renamed","kind":6,"range":range(1,4,27),"selectionRange":range(1,8,15)}]
    }]);
    provider.output.symbols = Arc::new(protocol::symbols(&reply, &app.buffer, "").unwrap());
    provider.output.symbol_status = SymbolStatus::Ready;
    app.addons.language = Some(provider);

    let ctx = egui::Context::default();
    theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let frame = |app: &mut EditorApp, events| {
        crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260.0, 500.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    app.explorer_panel(ui);
                });
            },
        )
    };
    let rect_for = |output: &egui::FullOutput, text: &str| {
        output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text.contains(text) => {
                Some(t.visual_bounding_rect())
            }
            _ => None,
        })
    };
    let click = |app: &mut EditorApp, pos| {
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
    frame(&mut app, vec![]);
    let output = frame(&mut app, vec![]);
    let header = rect_for(&output, "Outline").unwrap();
    let class = rect_for(&output, "Outer").unwrap();
    let method = rect_for(&output, "renamed").unwrap();
    let tree_row = ctx
        .read_response(egui::Id::new(("explorer_file_row", &other)))
        .unwrap()
        .rect;
    assert!(tree_row.bottom() <= header.top() && header.bottom() < class.top());
    assert!(method.left() > class.left() && method.top() > class.top());
    click(&mut app, method.center());
    assert_eq!(app.active_file.as_deref(), Some(path.as_path()));
    assert_eq!(app.pending_editor_cursor, app.buffer.find("renamed"));
    assert!(app.dirty && fs::read_to_string(&path).unwrap().contains("saved"));

    click(&mut app, header.center());
    let output = frame(&mut app, vec![]);
    assert!(rect_for(&output, "Outline").is_some());
    assert!(rect_for(&output, "renamed").is_none());
    let tree_row = ctx
        .read_response(egui::Id::new(("explorer_file_row", &other)))
        .unwrap()
        .rect;
    click(&mut app, tree_row.center());
    assert_eq!(app.active_file.as_deref(), Some(other.as_path()));
    assert_eq!(app.preview_file.as_deref(), Some(other.as_path()));
    assert!(app.unsaved_files[&path].contains("renamed"));

    let output = frame(&mut app, vec![]);
    click(&mut app, rect_for(&output, "Outline").unwrap().center());
    let output = frame(&mut app, vec![]);
    assert!(rect_for(&output, "No language server").is_some());
    let provider = app.addons.language.as_mut().unwrap();
    provider.update(&other, 0, vec![(other.clone(), &app.buffer, false)]);
    provider.output.symbol_status = SymbolStatus::Unsupported;
    let output = frame(&mut app, vec![]);
    assert!(rect_for(&output, "language server does not provide").is_some());
    app.addons.language.as_mut().unwrap().output.symbol_status = SymbolStatus::Ready;
    let output = frame(&mut app, vec![]);
    assert!(rect_for(&output, "No symbols found.").is_some());

    let uri = reqwest::Url::from_file_path(&path).unwrap().to_string();
    let reply = json!([{"name":"elsewhere","kind":6,"containerName":"Outer",
        "location":{"uri":uri,"range":range(1,8,15)}
    }]);
    app.addons.language.as_mut().unwrap().output.symbols =
        Arc::new(protocol::symbols(&reply, &app.buffer, "").unwrap());
    let output = frame(&mut app, vec![]);
    let link = rect_for(&output, "elsewhere · Outer").unwrap();
    click(&mut app, link.center());
    assert_eq!(app.active_file.as_deref(), Some(path.as_path()));
    assert_eq!(app.pending_editor_cursor, app.buffer.find("renamed"));
    assert!(app.dirty);
}

#[test]
fn folder_context_menu_opens_delete_confirmation_when_closed_or_open() {
    let root = std::env::temp_dir().join(format!(
        "focus-folder-menu-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let folder = root.join("folder");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("child.txt"), "keep").unwrap();
    for expanded in [false, true] {
        let ctx = egui::Context::default();
        theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        let mut app = test_app();
        let frame = |app: &mut EditorApp, events: Vec<egui::Event>| {
            let _ = crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |root_ui| {
                    egui::CentralPanel::default().show(root_ui, |ui| {
                        let id = ui.make_persistent_id(("folder", &folder));
                        let mut state =
                            egui::collapsing_header::CollapsingState::load_with_default_open(
                                &ctx, id, false,
                            );
                        state.set_open(expanded);
                        state.store(&ctx);
                        app.tree(ui, &root);
                    });
                    app.deletion_dialog(&ctx);
                },
            );
        };
        let click = |app: &mut EditorApp, pos: egui::Pos2, button| {
            frame(
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            frame(
                app,
                vec![egui::Event::PointerButton {
                    pos,
                    button,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            frame(app, vec![]);
        };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        let row = ctx
            .read_response(egui::Id::new(("explorer_folder_name", &folder)))
            .unwrap()
            .rect;
        click(&mut app, row.center(), egui::PointerButton::Secondary);
        // read_response reads the previous pass. Allow the popup sizing pass
        // to settle before clicking its final position beside the full-width row.
        frame(&mut app, vec![]);
        let delete = ctx
            .read_response(egui::Id::new(("explorer_delete_action", folder.as_path())))
            .expect("Folder context menu must offer Delete")
            .rect;
        click(&mut app, delete.center(), egui::PointerButton::Primary);
        assert_eq!(app.deletion.as_ref().map(|d| &d.path), Some(&folder));
        assert!(
            folder.join("child.txt").exists(),
            "Choosing Delete must only open confirmation"
        );
        frame(
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(app.deletion.is_none());
        assert!(folder.join("child.txt").exists());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn deletion_confirmation_cancels_and_preserves_symlink_targets() {
    let root = std::env::temp_dir().join(format!(
        "focus-delete-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let file = root.join("file.txt");
    fs::write(&file, "saved").unwrap();
    let mut app = test_app();
    app.active_file = Some(file.clone());
    app.open_files = vec![file.clone()];
    app.buffer = "unsaved".into();
    let ctx = egui::Context::default();
    theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let frame = |app: &mut EditorApp, events: Vec<egui::Event>| {
        let _ = crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| app.deletion_dialog(&ctx),
        );
    };
    app.deletion = Some(Deletion {
        path: file.clone(),
        error: String::new(),
        needs_focus: true,
    });
    frame(&mut app, vec![]);
    assert!(file.exists(), "Opening confirmation must not delete");
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&mut app, vec![key(egui::Key::Enter)]);
    assert!(file.exists(), "Enter must not confirm destructive action");
    if app.deletion.is_none() {
        app.deletion = Some(Deletion {
            path: file.clone(),
            error: String::new(),
            needs_focus: true,
        });
        frame(&mut app, vec![]);
    }
    frame(&mut app, vec![key(egui::Key::Escape)]);
    assert!(app.deletion.is_none());
    assert_eq!(app.buffer, "unsaved");
    assert!(app.confirm_delete(&root.join("missing")).is_err());
    assert_eq!(app.open_files, vec![file.clone()]);
    app.confirm_delete(&file).unwrap();
    assert!(!file.exists());
    assert!(app.active_file.is_none() && app.open_files.is_empty());
    assert!(!app.dirty);
    let target = root.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep.txt"), "keep").unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    app.confirm_delete(&link).unwrap();
    assert!(!link.exists());
    assert_eq!(fs::read_to_string(target.join("keep.txt")).unwrap(), "keep");
    app.open_files = vec![target.join("keep.txt")];
    app.active_file = app.open_files.first().cloned();
    app.confirm_delete(&target).unwrap();
    assert!(!target.exists());
    assert!(app.open_files.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn inline_creation_submits_cancels_and_never_overwrites() {
    let root = std::env::temp_dir().join(format!(
        "focus-inline-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let ctx = egui::Context::default();
    theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    app.settings.workspace = Some(root.clone());
    app.active_file = None;
    let frame = |app: &mut EditorApp, events: Vec<egui::Event>| {
        let _ = crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                events,
                ..Default::default()
            },
            |root_ui| app.render(root_ui),
        );
    };
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for is_dir in [false, true] {
        let name = if is_dir {
            "new folder"
        } else {
            ".new file.txt"
        };
        app.create_entry(is_dir);
        let id = app.creation.as_ref().unwrap().id();
        frame(&mut app, vec![]);
        assert!(ctx.memory(|m| m.has_focus(id)));
        frame(&mut app, vec![egui::Event::Text(name.into())]);
        assert!(!root.join(name).exists());
        frame(&mut app, vec![key(egui::Key::Enter)]);
        assert!(app.creation.is_none());
        assert_eq!(root.join(name).is_dir(), is_dir);
        assert!(root.join(name).exists());
    }
    let nested = root.join("nested").join("deep");
    fs::create_dir_all(&nested).unwrap();
    let displayed = nested.join("displayed.rs");
    fs::write(&displayed, "// open file").unwrap();
    app.active_file = Some(displayed);
    for is_dir in [false, true] {
        app.create_entry(is_dir);
        assert_eq!(
            app.creation.as_ref().unwrap().parent,
            nested.canonicalize().unwrap()
        );
        let id = app.creation.as_ref().unwrap().id();
        for _ in 0..4 {
            frame(&mut app, vec![]);
        }
        assert!(
            ctx.memory(|m| m.has_focus(id)),
            "Nested creation must reveal and focus its row"
        );
        let name = if is_dir {
            "beside-folder"
        } else {
            "beside.txt"
        };
        frame(&mut app, vec![egui::Event::Text(name.into())]);
        frame(&mut app, vec![key(egui::Key::Enter)]);
        assert!(nested.join(name).exists());
        assert!(!root.join(name).exists());
    }
    app.settings.workspace = Some(root.join("new folder"));
    app.create_entry(false);
    let id = app.creation.as_ref().unwrap().id();
    frame(&mut app, vec![]);
    assert!(
        ctx.memory(|m| m.has_focus(id)),
        "Outside-workspace creation must remain visible"
    );
    frame(&mut app, vec![egui::Event::Text("outside.txt".into())]);
    frame(&mut app, vec![key(egui::Key::Enter)]);
    assert!(nested.join("outside.txt").is_file());
    app.active_file = None;
    app.settings.workspace = Some(root.clone());
    for cancel_with_escape in [true, false] {
        app.create_entry(false);
        frame(&mut app, vec![]);
        frame(&mut app, vec![egui::Event::Text("cancelled.txt".into())]);
        if cancel_with_escape {
            frame(&mut app, vec![key(egui::Key::Escape)]);
        } else {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("main_editor_text")));
            frame(&mut app, vec![]);
        }
        assert!(app.creation.is_none());
        assert!(!root.join("cancelled.txt").exists());
    }
    fs::write(root.join("existing.txt"), "keep me").unwrap();
    app.create_entry(false);
    frame(&mut app, vec![]);
    frame(&mut app, vec![egui::Event::Text("existing.txt".into())]);
    frame(&mut app, vec![key(egui::Key::Enter)]);
    assert!(!app.creation.as_ref().unwrap().error.is_empty());
    assert_eq!(
        fs::read_to_string(root.join("existing.txt")).unwrap(),
        "keep me"
    );
    for name in ["", ".", "..", "../escape", "a/b", "bad\0name", "a\\b"] {
        app.creation.as_mut().unwrap().name = name.into();
        assert!(app.creation.as_ref().unwrap().create().is_err());
    }
    app.sidebar_mode = SidebarMode::Search;
    frame(&mut app, vec![]);
    assert!(app.creation.is_none());
    app.sidebar_mode = SidebarMode::Explorer;
    app.create_entry(false);
    app.settings.workspace = None;
    frame(&mut app, vec![]);
    assert!(app.creation.is_none());
    fs::remove_dir_all(root).unwrap();
}

/// Also used under strace to measure filesystem calls during repeated repaints.
#[test]
fn idle_explorer_repaints() {
    let directory = tempfile::Builder::new()
        .prefix("focus-explorer-io-")
        .tempdir()
        .unwrap();
    for index in 0..32 {
        fs::write(directory.path().join(format!("file-{index}.txt")), "text").unwrap();
    }
    let ctx = egui::Context::default();
    let mut app = test_app();
    app.open_files.clear();
    app.active_file = None;
    for _ in 0..120 {
        let _ = crate::test_frame(&ctx, egui::RawInput::default(), |ui| {
            app.tree(ui, directory.path());
        });
    }
}

#[test]
fn explorer_keeps_cached_listing_until_reload() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("initial.txt"), "text").unwrap();
    let ctx = egui::Context::default();
    let mut app = test_app();
    let draw = |app: &mut EditorApp| {
        let _ = crate::test_frame(&ctx, egui::RawInput::default(), |ui| {
            app.tree(ui, directory.path())
        });
    };
    draw(&mut app);
    fs::write(directory.path().join("external.txt"), "text").unwrap();
    draw(&mut app);
    assert_eq!(app.explorer_cache[directory.path()].len(), 1);
    app.explorer_cache.clear();
    draw(&mut app);
    assert_eq!(app.explorer_cache[directory.path()].len(), 2);
}

#[test]
fn explorer_git_badge_is_inside_the_preview_row() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    let path = root.join("untracked.txt");
    fs::write(&path, "text\n").unwrap();
    let ctx = egui::Context::default();
    theme::apply(&ctx, theme::Appearance::Light);
    let mut app = test_app();
    app.settings.workspace = Some(root.clone());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.git_ui.explorer_decoration(&path).is_none() {
        app.git_ui.background_tick(Some(&root), None, &ctx);
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let draw = |app: &mut EditorApp, events| {
        crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260.0, 500.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| app.sidebar_content(ui));
            },
        )
    };
    let output = draw(&mut app, vec![]);
    let badge = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "N" => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .expect("untracked badge");
    let row = ctx
        .read_response(egui::Id::new(("explorer_file_row", &path)))
        .unwrap();
    assert!(row.rect.contains(badge));
    for pressed in [true, false] {
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(badge),
                egui::Event::PointerButton {
                    pos: badge,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    assert_eq!(app.preview_file.as_deref(), Some(path.as_path()));
}
