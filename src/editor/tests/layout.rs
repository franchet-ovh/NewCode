use super::test_app;
use crate::{editor::SidebarMode, ui_theme as theme};
use eframe::egui;

#[test]
fn addon_manager_is_the_fourth_activity_and_preserves_file_tabs() {
    let ctx = egui::Context::default();
    theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    let files = app.open_files.clone();
    let buffer = app.buffer.clone();
    for (y, expected) in [(173.0, SidebarMode::AddonManager)] {
        let mut frame = |events: Vec<egui::Event>| {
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
                |ui| app.activity_bar(ui),
            );
        };
        frame(vec![]);
        for pressed in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(egui::pos2(24.0, y)),
                egui::Event::PointerButton {
                    pos: egui::pos2(24.0, y),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ]);
        }
        assert!(app.sidebar_mode == expected, "Unexpected activity at y={y}");
        assert_eq!(app.open_files, files);
        assert_eq!(app.buffer, buffer);
    }
}

#[test]
fn themed_window_fits_compact_and_standard_sizes() {
    let ctx = egui::Context::default();
    theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut app = test_app();
    for size in [egui::vec2(900.0, 600.0), egui::vec2(1440.0, 900.0)] {
        for sidebar in [
            SidebarMode::Explorer,
            SidebarMode::Search,
            SidebarMode::Git,
            SidebarMode::AddonManager,
            SidebarMode::Settings,
        ] {
            app.sidebar_mode = sidebar;
            for _ in 0..3 {
                let _ = crate::test_frame(
                    &ctx,
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |root| {
                        app.render(root);
                        assert!(
                            ctx.globally_used_rect().right() <= size.x + 1.0,
                            "Window overflows horizontally: {:?}",
                            ctx.globally_used_rect()
                        );
                        assert!(
                            ctx.globally_used_rect().bottom() <= size.y + 1.0,
                            "Window overflows vertically: {:?}",
                            ctx.globally_used_rect()
                        );
                    },
                );
            }
        }
    }
}

#[test]
fn native_title_tracks_workspace_changes_without_redundant_commands() {
    let ctx = egui::Context::default();
    let mut app = test_app();
    for (workspace, expected) in [
        (Some("/projects/first"), Some("Focus Editor — first")),
        (Some("/projects/first"), None),
        (Some("/projects/second"), Some("Focus Editor — second")),
        (None, Some("Focus Editor")),
    ] {
        app.settings.workspace = workspace.map(Into::into);
        let output = crate::test_frame(&ctx, Default::default(), |root| {
            app.update_window_title(root.ctx())
        });
        let titles: Vec<_> = output
            .viewport_output
            .values()
            .flat_map(|viewport| viewport.commands.iter())
            .filter_map(|command| match command {
                egui::ViewportCommand::Title(title) => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(titles, expected.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn status_bar_reserves_its_full_height_and_keeps_text_visible() {
    for appearance in [theme::Appearance::Light, theme::Appearance::Dark] {
        let ctx = egui::Context::default();
        theme::apply(&ctx, appearance);
        let mut app = test_app();
        for size in [
            egui::vec2(1440.0, 759.0),
            egui::vec2(900.0, 600.0),
            egui::vec2(390.0, 300.0),
        ] {
            for _ in 0..3 {
                let output = crate::test_frame(
                    &ctx,
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |root| {
                        app.toolbar(root);
                        app.status_bar(root);
                        assert!(
                            root.available_rect_before_wrap().bottom()
                                <= size.y - theme::metrics(root).status_height + 1.0,
                            "Status bar did not reserve its full height: {:?}",
                            root.available_rect_before_wrap()
                        );
                    },
                );
                let mut found = false;
                for shape in &output.shapes {
                    if let egui::Shape::Text(text) = &shape.shape
                        && text.galley.job.text == "More"
                    {
                        found = true;
                        let rect = text.visual_bounding_rect();
                        assert!(
                            shape.clip_rect.expand(1.0).contains_rect(rect),
                            "Status text {rect:?} clipped by {:?}",
                            shape.clip_rect
                        );
                        assert!(rect.bottom() <= size.y);
                    }
                }
                assert!(found, "Missing status overflow control");
            }
        }
    }
}

#[test]
fn glacier_appearance_keeps_activity_icons_visible_in_each_state() {
    let ctx = egui::Context::default();
    theme::apply(&ctx, theme::Appearance::Glacier);
    let colors = theme::palette(&ctx);
    let mut button = egui::Rect::NOTHING;
    for (selected, hovered, expected_foreground) in [
        (false, false, colors.activity_text),
        (true, false, colors.text),
        (false, true, colors.text),
    ] {
        let input = egui::RawInput {
            events: hovered
                .then(|| egui::Event::PointerMoved(button.center()))
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let output = crate::test_frame(&ctx, input, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                button = theme::nav_button(ui, theme::Icon::Folder, selected, "Explorer").rect;
            });
        });
        let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
        assert!(primitives.iter().any(|primitive| {
            matches!(&primitive.primitive, egui::epaint::Primitive::Mesh(mesh)
                if mesh.vertices.iter().any(|vertex| vertex.color == expected_foreground))
        }));
    }
}

#[test]
fn editor_log_level_persists_for_the_next_launch_without_changing_this_one() {
    let root = tempfile::tempdir().unwrap();
    let mut app = test_app();
    app.log_preferences_path = root.path().join("logging.toml");
    let active = crate::logging::editor_level();
    let ctx = egui::Context::default();
    app.save_editor_log_level(&ctx, Some(crate::logging::Level::Debug));
    assert_eq!(
        app.log_preferences.editor,
        Some(crate::logging::Level::Debug)
    );
    assert_eq!(
        crate::logging::config::load(&app.log_preferences_path).editor,
        Some(crate::logging::Level::Debug)
    );
    assert_eq!(crate::logging::editor_level(), active);
    assert!(app.status.contains("Restart the editor"));

    let blocker = root.path().join("blocker");
    std::fs::write(&blocker, "not a directory").unwrap();
    app.log_preferences_path = blocker.join("logging.toml");
    let previous = app.log_preferences.clone();
    app.save_editor_log_level(&ctx, Some(crate::logging::Level::Warn));
    assert_eq!(app.log_preferences, previous);
    assert!(app.status.contains("Could not save editor log level"));
}
