use super::test_app;
use crate::editor::mobile::{MobilePanel, is_compact};
use eframe::egui;

fn frame(
    app: &mut super::EditorApp,
    ctx: &egui::Context,
    size: egui::Vec2,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    crate::test_frame(
        ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |root| app.render(root),
    )
}

#[test]
fn every_mobile_panel_fits_portrait_landscape_and_keyboard_height() {
    for size in [
        egui::vec2(360.0, 640.0),
        egui::vec2(390.0, 844.0),
        egui::vec2(844.0, 390.0),
        egui::vec2(390.0, 300.0),
        egui::vec2(899.0, 640.0),
    ] {
        let ctx = egui::Context::default();
        crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        let mut app = test_app();
        for panel in [
            MobilePanel::Editor,
            MobilePanel::Explorer,
            MobilePanel::Search,
            MobilePanel::Git,
            MobilePanel::Terminal,
            MobilePanel::Logs,
            MobilePanel::Manager,
            MobilePanel::Settings,
        ] {
            app.select_mobile_panel(panel.clone(), &ctx);
            for _ in 0..3 {
                frame(&mut app, &ctx, size, vec![]);
                let used = ctx.globally_used_rect();
                assert!(
                    used.right() <= size.x + 1.0 && used.bottom() <= size.y + 1.0,
                    "{panel:?} overflows {size:?}: {used:?}"
                );
            }
        }
    }
    assert!(is_compact(899.0));
    assert!(!is_compact(900.0));
}

#[test]
fn switching_panels_and_resizing_preserves_unsaved_text_and_desktop_sizes() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let buffer = app.buffer.clone();
    let sizes = (
        app.settings.explorer_width,
        app.settings.right_width,
        app.settings.top_height,
    );
    for panel in [
        MobilePanel::Explorer,
        MobilePanel::Search,
        MobilePanel::Terminal,
        MobilePanel::Logs,
        MobilePanel::Manager,
        MobilePanel::Editor,
    ] {
        app.select_mobile_panel(panel, &ctx);
        frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    }
    assert_eq!(
        sizes,
        (
            app.settings.explorer_width,
            app.settings.right_width,
            app.settings.top_height
        )
    );
    let output = frame(&mut app, &ctx, egui::vec2(1440.0, 900.0), vec![]);
    assert!(
        text_position(&output, "println!").is_some(),
        "Desktop did not restore the document view"
    );
    frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
    assert_eq!(app.buffer, buffer);
    assert!(app.dirty);
}

#[test]
fn desktop_and_compact_layouts_open_addon_management_on_a_panel_request() {
    for size in [egui::vec2(1440.0, 900.0), egui::vec2(390.0, 844.0)] {
        let ctx = egui::Context::default();
        let mut app = test_app();
        frame(&mut app, &ctx, size, vec![]);
        app.sidebar_mode = crate::editor::SidebarMode::Addon;
        app.mobile.panel = Some(MobilePanel::LeftAddon("agents".into()));
        app.addons.open_manager();
        frame(&mut app, &ctx, size, vec![]);
        assert!(app.sidebar_mode == crate::editor::SidebarMode::AddonManager);
        if is_compact(size.x) {
            assert_eq!(app.mobile.panel, Some(MobilePanel::Manager));
        }
        assert!(!app.addons.take_manager_request());
    }
}

fn click(app: &mut super::EditorApp, ctx: &egui::Context, pos: egui::Pos2) {
    click_at_size(app, ctx, egui::vec2(390.0, 844.0), pos);
}

fn click_at_size(
    app: &mut super::EditorApp,
    ctx: &egui::Context,
    size: egui::Vec2,
    pos: egui::Pos2,
) {
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            size,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
        );
    }
}

#[test]
fn drawer_opens_selects_a_panel_and_dismisses_without_changing_documents() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let buffer = app.buffer.clone();
    frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    click(&mut app, &ctx, egui::pos2(40.0, 26.0));
    assert!(app.mobile.drawer_open);
    // Header and separator precede 44 px navigation rows, with 4 px spacing.
    frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    click(&mut app, &ctx, egui::pos2(100.0, 144.0));
    assert_eq!(app.mobile.panel, Some(MobilePanel::Explorer));
    assert!(!app.mobile.drawer_open);
    click(&mut app, &ctx, egui::pos2(40.0, 26.0));
    frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    click(&mut app, &ctx, egui::pos2(375.0, 400.0));
    assert!(!app.mobile.drawer_open);
    click(&mut app, &ctx, egui::pos2(40.0, 26.0));
    let output = frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    click(
        &mut app,
        &ctx,
        text_position(&output, "Addon Manager").unwrap(),
    );
    assert_eq!(app.mobile.panel, Some(MobilePanel::Manager));
    assert!(!app.mobile.drawer_open);
    assert_eq!(app.buffer, buffer);
}

#[test]
fn missing_addon_returns_to_editor_and_hidden_terminal_loses_focus() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    app.mobile.panel = Some(MobilePanel::RightAddon("removed".into()));
    let id = crate::editor::terminal_input::terminal_id();
    let widget = id.with("test_widget");
    ctx.data_mut(|data| {
        data.insert_temp(id.with("widget"), widget);
        data.insert_temp(id.with("rect"), egui::Rect::EVERYTHING);
    });
    ctx.memory_mut(|memory| memory.request_focus(widget));
    frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
    assert!(!ctx.memory(|memory| memory.has_focus(widget)));
    assert!(
        ctx.data(|data| data.get_temp::<egui::Rect>(id.with("rect")))
            .is_none()
    );
}

#[test]
fn opening_files_and_search_results_navigates_to_editor_without_losing_drafts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("new-file.txt");
    std::fs::write(&path, "first line\nsecond line\n").unwrap();
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let original = app.active_file.clone().unwrap();
    let draft = app.buffer.clone();
    frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    app.select_mobile_panel(MobilePanel::Explorer, &ctx);
    assert!(app.preview_file(path.clone()));
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
    assert_eq!(app.unsaved_files[&original], draft);
    app.select_mobile_panel(MobilePanel::Search, &ctx);
    app.open_search_result(path, 2);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
    assert_eq!(app.pending_editor_cursor, Some(11));
}

#[test]
fn empty_workspace_and_drawer_fit_short_screens_and_escape_closes_drawer() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    app.active_file = None;
    app.open_files.clear();
    let size = egui::vec2(360.0, 300.0);
    frame(&mut app, &ctx, size, vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Explorer));
    for panel in [MobilePanel::Editor, MobilePanel::Explorer, MobilePanel::Git] {
        app.select_mobile_panel(panel, &ctx);
        for _ in 0..3 {
            frame(&mut app, &ctx, size, vec![]);
        }
        assert!(ctx.globally_used_rect().right() <= size.x + 1.0);
        assert!(ctx.globally_used_rect().bottom() <= size.y + 1.0);
    }
    app.mobile.drawer_open = true;
    for _ in 0..3 {
        frame(&mut app, &ctx, size, vec![]);
    }
    assert!(ctx.globally_used_rect().bottom() <= size.y + 1.0);
    frame(
        &mut app,
        &ctx,
        size,
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
    );
    assert!(!app.mobile.drawer_open);
}

#[test]
fn hidden_terminal_keeps_processing_output_without_being_restarted() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let mut terminal =
        crate::terminal::Terminal::spawn("exec /bin/cat", None, ctx.clone()).unwrap();
    let output = terminal.capture_output(Box::new(std::io::sink()));
    let pid = terminal.process_id();
    app.terminals.push(Ok(terminal));
    for (panel, text) in [
        (MobilePanel::Editor, "hidden output"),
        (MobilePanel::Logs, "more output"),
    ] {
        app.select_mobile_panel(panel, &ctx);
        output.send(text.as_bytes().to_vec()).unwrap();
        frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
        let terminal = app.terminals[0].as_mut().unwrap();
        assert_eq!(terminal.process_id(), pid);
        assert!(terminal.view.visible_text().unwrap().contains(text));
    }
}

pub(super) fn text_position(output: &egui::FullOutput, text: &str) -> Option<egui::Pos2> {
    output.shapes.iter().find_map(|clipped| {
        if let egui::Shape::Text(shape) = &clipped.shape {
            let pos = shape.pos + shape.galley.size() * 0.5;
            if shape.galley.job.text.contains(text) && clipped.clip_rect.contains(pos) {
                return Some(pos);
            }
        }
        None
    })
}

#[test]
fn source_control_opens_an_editor_diff_tab_and_returns_to_changes() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.name", "Test"],
        vec!["config", "user.email", "test@example.invalid"],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(workspace)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(workspace.join("mobile-change.txt"), "new content\n").unwrap();
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let draft = app.buffer.clone();
    app.settings.workspace = Some(workspace.to_path_buf());
    app.select_mobile_panel(MobilePanel::Git, &ctx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let position = loop {
        let output = frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
        if let Some(position) = text_position(&output, "mobile-change.txt") {
            break position;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Repository changes did not appear"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    click(&mut app, &ctx, position);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
    assert!(app.git_ui.diff_active());
    // Allow the tab strip to settle after revealing a tab beyond the viewport.
    for _ in 0..6 {
        frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    }
    let close = ctx
        .read_response(egui::Id::new("diff_tab").with("close"))
        .unwrap()
        .rect
        .center();
    assert!(close.x < 390.0);
    click(&mut app, &ctx, close);
    assert!(app.git_ui.diff_tab().is_none());
    app.select_mobile_panel(MobilePanel::Git, &ctx);
    frame(&mut app, &ctx, egui::vec2(390.0, 844.0), vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Git));
    assert_eq!(app.buffer, draft);
}

#[test]
fn touch_scrolling_the_short_drawer_does_not_activate_a_panel() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let size = egui::vec2(844.0, 342.0);
    frame(&mut app, &ctx, size, vec![]);
    app.mobile.drawer_open = true;
    for _ in 0..3 {
        frame(&mut app, &ctx, size, vec![]);
    }
    for (phase, y) in [
        (egui::TouchPhase::Start, 260.0),
        (egui::TouchPhase::Move, 210.0),
        (egui::TouchPhase::Move, 150.0),
        (egui::TouchPhase::End, 150.0),
    ] {
        let pos = egui::pos2(120.0, y);
        let mut events = vec![
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(0),
                id: egui::TouchId(1),
                phase,
                pos,
                force: None,
            },
            egui::Event::PointerMoved(pos),
        ];
        if matches!(phase, egui::TouchPhase::Start | egui::TouchPhase::End) {
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: phase == egui::TouchPhase::Start,
                modifiers: Default::default(),
            });
        }
        frame(&mut app, &ctx, size, events);
    }
    assert!(app.mobile.drawer_open);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
}

#[test]
fn addon_rows_are_visible_and_selectable_in_the_phone_drawer() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    app.mobile.drawer_open = true;
    let entries = vec![
        (
            "left-tool".into(),
            "Left Tool".into(),
            focus_addon_sdk::Panel::Left,
        ),
        (
            "right-tool".into(),
            "Right Tool".into(),
            focus_addon_sdk::Panel::Right,
        ),
    ];
    let mut draw = |events| {
        crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(390.0, 796.0),
                )),
                events,
                ..Default::default()
            },
            |_| app.mobile_drawer(&ctx, &entries),
        )
    };
    draw(vec![]);
    let output = draw(vec![]);
    assert!(text_position(&output, "Left Tool").is_some());
    let pos =
        text_position(&output, "Right Tool").expect("Addon row was clipped out of the drawer");
    for pressed in [true, false] {
        draw(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            },
        ]);
    }
    assert_eq!(
        app.mobile.panel,
        Some(MobilePanel::RightAddon("right-tool".into()))
    );
    assert!(!app.mobile.drawer_open);
}

#[test]
fn compact_more_menu_uses_submenu_rows_and_preserves_edit_actions_in_both_themes() {
    let position = |output: &egui::FullOutput, label: &str| {
        output.shapes.iter().find_map(|clipped| {
            if let egui::Shape::Text(text) = &clipped.shape {
                let center = text.pos + text.galley.size() * 0.5;
                if text.galley.job.text == label && clipped.clip_rect.contains(center) {
                    return Some(center);
                }
            }
            None
        })
    };
    for (appearance, os) in [
        (
            crate::ui_theme::Appearance::Light,
            egui::os::OperatingSystem::Nix,
        ),
        (
            crate::ui_theme::Appearance::Dark,
            egui::os::OperatingSystem::Mac,
        ),
    ] {
        let ctx = egui::Context::default();
        ctx.set_os(os);
        crate::ui_theme::apply(&ctx, appearance);
        let mut app = test_app();
        let original = app.buffer.clone();
        let size = egui::vec2(390.0, 844.0);
        frame(&mut app, &ctx, size, vec![]);
        let output = frame(&mut app, &ctx, size, vec![]);
        let more = position(&output, "More").unwrap();
        click(&mut app, &ctx, more);
        frame(&mut app, &ctx, size, vec![]);
        let output = frame(&mut app, &ctx, size, vec![]);
        for label in ["Addons", "Updates"] {
            assert!(position(&output, label).is_none());
        }
        let edit = position(&output, "Edit").unwrap();
        click(&mut app, &ctx, edit);
        frame(&mut app, &ctx, size, vec![]);
        let output = frame(&mut app, &ctx, size, vec![]);
        let find = position(&output, "Find in File").expect("Edit submenu should offer Find");
        assert!(position(&output, "Indentation Settings…").is_none());
        for label in [
            "Save",
            "Copy",
            "Paste",
            "Select All",
            "Convert Indentation to Spaces",
            "Convert Indentation to Tabs",
        ] {
            assert!(position(&output, label).is_some(), "missing {label}");
        }
        for key in ["S", "C", "V", "A", "F"] {
            let ctrl = position(&output, &format!("Ctrl+{key}")).is_some();
            let command = position(&output, &format!("Cmd+{key}")).is_some()
                || position(&output, &format!("⌘{key}")).is_some();
            assert_eq!((ctrl, command), (!os.is_mac(), os.is_mac()), "key {key}");
        }
        assert!(ctx.globally_used_rect().right() <= size.x + 1.0);
        assert!(ctx.globally_used_rect().bottom() <= size.y + 1.0);
        click(&mut app, &ctx, find);
        assert!(app.find_open);
        assert_eq!(app.buffer, original);
        assert!(app.dirty);
        let output = frame(&mut app, &ctx, size, vec![]);
        assert!(position(&output, "Edit").is_none());
        assert!(position(&output, "Copy").is_none());
    }
}

#[test]
fn settings_activity_survives_resizing_and_keeps_the_unsaved_document() {
    use crate::{editor::SidebarMode, ui_theme as theme};
    let ctx = egui::Context::default();
    theme::apply(&ctx, theme::Appearance::Light);
    let mut app = test_app();
    app.settings.explorer_width = 150.0;
    let tabs = app.open_files.clone();
    let buffer = app.buffer.clone();
    let desktop = egui::vec2(1280.0, 800.0);
    let compact = egui::vec2(390.0, 844.0);
    frame(&mut app, &ctx, desktop, vec![]);
    let width = theme::current(&ctx).metrics.activity_width;
    let rail = |row: f32| {
        egui::pos2(
            width / 2.0,
            theme::current(&ctx).metrics.toolbar_height + width * (row + 0.5),
        )
    };
    click_at_size(&mut app, &ctx, desktop, rail(3.0));
    assert!(app.sidebar_mode == SidebarMode::AddonManager);
    click_at_size(&mut app, &ctx, desktop, rail(4.0));
    assert!(app.sidebar_mode == SidebarMode::Settings);
    let output = frame(&mut app, &ctx, desktop, vec![]);
    assert!(text_position(&output, "Nord Light").is_some());
    assert!(text_position(&output, "Check for editor updates").is_some());
    assert!(text_position(&output, "println!").is_some());
    assert!(app.settings.explorer_width <= 151.0);

    let output = frame(&mut app, &ctx, compact, vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Settings));
    assert!(text_position(&output, "Nord Light").is_some());
    assert!(text_position(&output, "Check for editor updates").is_some());
    assert!(text_position(&output, "println!").is_none());
    let compact_focus = egui::Id::new("compact_settings_focus");
    ctx.memory_mut(|memory| memory.request_focus(compact_focus));
    let output = frame(&mut app, &ctx, desktop, vec![]);
    assert!(!ctx.memory(|memory| memory.has_focus(compact_focus)));
    assert!(app.sidebar_mode == SidebarMode::Settings);
    assert!(text_position(&output, "println!").is_some());

    click_at_size(&mut app, &ctx, desktop, rail(0.0));
    let output = frame(&mut app, &ctx, compact, vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
    click(&mut app, &ctx, text_position(&output, "Panels").unwrap());
    frame(&mut app, &ctx, compact, vec![]);
    let output = frame(&mut app, &ctx, compact, vec![]);
    click(&mut app, &ctx, text_position(&output, "Settings").unwrap());
    assert_eq!(app.mobile.panel, Some(MobilePanel::Settings));
    assert!(!app.mobile.drawer_open);
    let output = frame(&mut app, &ctx, compact, vec![]);
    click(
        &mut app,
        &ctx,
        text_position(&output, "Indentation settings…").unwrap(),
    );
    frame(&mut app, &ctx, compact, vec![]);
    let output = frame(&mut app, &ctx, compact, vec![]);
    assert!(text_position(&output, "Indentation Settings").is_some());
    for label in [
        "Convert Indentation to Spaces",
        "Convert Indentation to Tabs",
    ] {
        assert!(text_position(&output, label).is_some());
    }
    assert_eq!(app.open_files, tabs);
    assert_eq!(app.buffer, buffer);
    assert!(app.dirty);
}

#[test]
fn settings_appearance_persists_and_reports_write_failure() {
    use crate::ui_theme as theme;
    let directory = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    theme::apply(&ctx, theme::Appearance::Light);
    let size = egui::vec2(390.0, 844.0);
    let mut app = test_app();
    app.settings.workspace = Some(directory.path().to_path_buf());
    app.settings_path = directory.path().join("settings.toml");
    app.select_mobile_panel(MobilePanel::Settings, &ctx);
    let output = frame(&mut app, &ctx, size, vec![]);
    assert!(text_position(&output, "Glacier").is_none());
    click(
        &mut app,
        &ctx,
        text_position(&output, "Nord Light").unwrap(),
    );
    frame(&mut app, &ctx, size, vec![]);
    let output = frame(&mut app, &ctx, size, vec![]);
    for (_, label) in theme::APPEARANCE_PRESETS {
        assert!(text_position(&output, label).is_some());
    }
    let used = ctx.globally_used_rect();
    assert!(used.right() <= size.x && used.bottom() <= size.y);
    let pos = text_position(&output, "Glacier").unwrap();
    for (phase, pressed) in [
        (egui::TouchPhase::Start, true),
        (egui::TouchPhase::End, false),
    ] {
        frame(
            &mut app,
            &ctx,
            size,
            vec![
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(0),
                    id: egui::TouchId(1),
                    phase,
                    pos,
                    force: None,
                },
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
        );
    }
    assert_eq!(app.settings.appearance, theme::Appearance::Glacier);
    let reopened: crate::settings::Settings =
        toml::from_str(&std::fs::read_to_string(&app.settings_path).unwrap()).unwrap();
    assert_eq!(reopened.appearance, theme::Appearance::Glacier);

    app.settings_path = directory.path().to_path_buf();
    let output = frame(&mut app, &ctx, size, vec![]);
    click(&mut app, &ctx, text_position(&output, "Glacier").unwrap());
    frame(&mut app, &ctx, size, vec![]);
    let output = frame(&mut app, &ctx, size, vec![]);
    click(&mut app, &ctx, text_position(&output, "Linen").unwrap());
    assert_eq!(app.settings.appearance, theme::Appearance::Linen);
    assert!(app.status.starts_with("Could not save appearance"));

    let desktop = egui::vec2(1280.0, 800.0);
    let ctx = egui::Context::default();
    theme::apply(&ctx, reopened.appearance);
    let mut app = test_app();
    app.settings = reopened;
    app.settings_path = directory.path().join("settings.toml");
    app.select_mobile_panel(MobilePanel::Settings, &ctx);
    let mut active_label = "Glacier";
    for (appearance, label) in [
        (theme::Appearance::Dark, "Nord Dark"),
        (theme::Appearance::Light, "Nord Light"),
    ] {
        let output = frame(&mut app, &ctx, desktop, vec![]);
        assert!(text_position(&output, label).is_none());
        click_at_size(
            &mut app,
            &ctx,
            desktop,
            text_position(&output, active_label).unwrap(),
        );
        frame(&mut app, &ctx, desktop, vec![]);
        let output = frame(&mut app, &ctx, desktop, vec![]);
        click_at_size(
            &mut app,
            &ctx,
            desktop,
            text_position(&output, label).unwrap(),
        );
        assert_eq!(app.settings.appearance, appearance);
        active_label = label;
    }
}

#[test]
fn opt_in_panels_switch_from_the_rail_and_retain_the_view_across_resize() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    app.settings.layout = crate::settings::Layout::Panels;
    let desktop = egui::vec2(1280.0, 800.0);
    let phone = egui::vec2(390.0, 700.0);
    let draft = app.buffer.clone();
    let output = frame(&mut app, &ctx, desktop, vec![]);
    let status = text_position(&output, "Unsaved changes").unwrap();
    assert!(status.x > 40.0);
    let outline = text_position(&output, "Hide outline").unwrap();
    click_at_size(&mut app, &ctx, desktop, outline);
    let output = frame(&mut app, &ctx, desktop, vec![]);
    assert!(text_position(&output, "Show outline").is_some());
    assert!(text_position(&output, "File outline").is_none());

    let metrics = crate::ui_theme::current(&ctx).metrics;
    let rail = |row: f32| {
        egui::pos2(
            metrics.activity_width / 2.0,
            metrics.toolbar_height + 32.0 + metrics.activity_width * (row + 0.5),
        )
    };
    click_at_size(&mut app, &ctx, desktop, rail(7.0));
    assert_eq!(app.mobile.panel, Some(MobilePanel::Settings));
    let output = frame(&mut app, &ctx, phone, vec![]);
    assert!(text_position(&output, "Nord Light").is_some());
    assert!(text_position(&output, "Check for editor updates").is_some());
    assert!(text_position(&output, "println!").is_none());
    assert!(!app.mobile.drawer_open);

    app.select_mobile_panel(MobilePanel::Harness, &ctx);
    let output = frame(&mut app, &ctx, desktop, vec![]);
    assert!(text_position(&output, "Open Addon Manager").is_some());
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("show_dev_container_logs"), true));
    frame(&mut app, &ctx, desktop, vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Logs));
    assert_eq!(
        app.logs.source,
        Some(crate::logging::session::Source::DevContainer)
    );
    app.select_mobile_panel(MobilePanel::RightAddon("unavailable".into()), &ctx);
    let output = frame(&mut app, &ctx, phone, vec![]);
    assert_eq!(app.mobile.panel, Some(MobilePanel::Editor));
    assert!(text_position(&output, "println!").is_some());
    assert_eq!(app.buffer, draft);
    assert!(app.dirty);
}

#[test]
fn settings_layout_switches_both_ways_and_keeps_settings_open() {
    use crate::settings::{Layout, Settings};
    for size in [egui::vec2(1280.0, 800.0), egui::vec2(390.0, 844.0)] {
        let directory = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        let mut app = test_app();
        app.settings.workspace = Some(directory.path().to_path_buf());
        let settings_path = directory.path().join("settings.toml");
        app.settings_path = settings_path.clone();
        let buffer = app.buffer.clone();
        let tabs = app.open_files.clone();
        app.select_mobile_panel(MobilePanel::Settings, &ctx);
        for (current, next) in [
            (Layout::Normal, Layout::Panels),
            (Layout::Panels, Layout::Normal),
        ] {
            let output = frame(&mut app, &ctx, size, vec![]);
            click_at_size(
                &mut app,
                &ctx,
                size,
                text_position(&output, current.label()).unwrap(),
            );
            frame(&mut app, &ctx, size, vec![]);
            let output = frame(&mut app, &ctx, size, vec![]);
            let option = output
                .shapes
                .iter()
                .find_map(|clipped| {
                    let egui::Shape::Text(shape) = &clipped.shape else {
                        return None;
                    };
                    let pos = shape.pos + shape.galley.size() * 0.5;
                    (shape.galley.job.text == next.label() && clipped.clip_rect.contains(pos))
                        .then_some(pos)
                })
                .unwrap();
            click_at_size(&mut app, &ctx, size, option);
            assert_eq!(app.settings.layout, next);
            assert_eq!(app.panels, current == Layout::Panels);
            let output = frame(&mut app, &ctx, size, vec![]);
            assert_eq!(app.panels, next == Layout::Panels);
            assert_eq!(app.mobile.was_compact, is_compact(size.x) || app.panels);
            assert!(app.sidebar_mode == super::SidebarMode::Settings);
            assert!(text_position(&output, "Layout").is_some());
            assert!(text_position(&output, next.label()).is_some());
            assert_eq!(app.buffer, buffer);
            assert_eq!(app.open_files, tabs);
            assert!(app.dirty);
            if next == Layout::Panels {
                let reopened: Settings =
                    toml::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
                assert_eq!(reopened.layout, next);
                app.settings_path = directory.path().to_path_buf();
            } else {
                assert!(app.status.starts_with("Could not save layout"));
            }
        }
    }
}

#[test]
fn switching_single_pane_layouts_clears_input_before_routing() {
    use crate::{editor::terminal_input, settings::Layout};
    let size = egui::vec2(390.0, 844.0);
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let terminal_session =
        crate::terminal::Terminal::spawn("exec /bin/cat", None, ctx.clone()).unwrap();
    let pid = terminal_session.process_id();
    app.terminals.push(Ok(terminal_session));
    app.select_mobile_panel(MobilePanel::Terminal, &ctx);
    frame(&mut app, &ctx, size, vec![]);
    let terminal = terminal_input::terminal_id();
    let focused = egui::Id::new("old_terminal_widget");
    for layout in [Layout::Panels, Layout::Normal] {
        assert!(app.mobile.was_compact);
        ctx.memory_mut(|memory| memory.request_focus(focused));
        ctx.data_mut(|data| {
            data.insert_temp(terminal.with("widget"), focused);
            data.insert_temp(terminal.with("rect"), rect);
        });
        app.mobile.drawer_open = layout == Layout::Normal;
        app.select_layout(&ctx, layout);
        let mut raw = egui::RawInput {
            screen_rect: Some(rect),
            events: vec![egui::Event::Text("keep in host".into())],
            ..Default::default()
        };
        eframe::App::raw_input_hook(&mut app, &ctx, &mut raw);
        assert!(app.single_panel_layout(size.x));
        assert!(!app.mobile.drawer_open);
        assert!(
            matches!(raw.events.as_slice(), [egui::Event::Text(text)] if text == "keep in host")
        );
        assert_eq!(app.terminals[0].as_ref().unwrap().process_id(), pid);
        assert_eq!(app.mobile.panel, Some(MobilePanel::Terminal));
        assert!(!ctx.memory(|memory| memory.has_focus(focused)));
        assert!(ctx.data(|data| data.get_temp::<egui::Rect>(terminal.with("rect")).is_none()));
    }
}
