use super::*;
use focus_addon_sdk::{Manifest, Setting};

#[test]
fn disabled_addon_settings_remain_editable_and_failed_drafts_can_be_retried() {
    let addon = Addon {
        binding: None,
        manifest: Manifest {
            id: "opencode".into(),
            settings: vec![Setting {
                key: "binary_path".into(),
                label: "OpenCode binary".into(),
                description: "Executable inside the active workspace runtime".into(),
                placeholder: "opencode".into(),
                options: Vec::new(),
            }],
            ..Default::default()
        },
        directory: Default::default(),
        storage: Default::default(),
        enabled: false,
        process: None,
        error: None,
        view: Default::default(),
        values: Default::default(),
        icon: None,
        working: false,
        incarnation: 0,
        surface: Default::default(),
        seed: serde_json::json!({"binary_path":"/old/opencode"}),
        status: String::new(),
    };
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut draft = Some(Draft::new(&addon, 1));
    draft
        .as_mut()
        .unwrap()
        .values
        .insert("binary_path".into(), "/container tools/opencode".into());
    draft
        .as_mut()
        .unwrap()
        .saved(Err("Cannot write settings".into()));
    let mut update = None;
    let frame = |draft: &mut Option<Draft>,
                 update: &mut Option<SettingsUpdate>,
                 events,
                 enabled,
                 generation| {
        crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 700.0),
                )),
                events,
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    if let Some(saved) = show(ui, draft, &addon, generation, enabled, true) {
                        *update = Some(saved);
                    }
                    assert!(ui.min_rect().right() <= 360.0);
                });
            },
        )
    };
    let output = frame(&mut draft, &mut update, vec![], true, 1);
    let text_pos = |output: &egui::FullOutput, label: &str| {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing text: {label}"))
    };
    text_pos(&output, "Cannot write settings");
    for enabled in [false, true] {
        let output = frame(&mut draft, &mut update, vec![], enabled, 1);
        let pos = text_pos(&output, "Save settings");
        for pressed in [true, false] {
            frame(
                &mut draft,
                &mut update,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        pressed,
                        button: egui::PointerButton::Primary,
                        modifiers: Default::default(),
                    },
                ],
                enabled,
                1,
            );
        }
        assert_eq!(update.is_some(), enabled);
    }
    assert_eq!(
        update.unwrap().values["binary_path"],
        "/container tools/opencode"
    );
    frame(&mut draft, &mut None, vec![], true, 2);
    assert_eq!(draft.unwrap().values["binary_path"], "/old/opencode");
    assert!(!addon.enabled);
}

#[test]
fn addon_log_level_ui_saves_inherit_and_explicit_choices() {
    let addon = Addon {
        binding: None,
        manifest: Manifest {
            id: "codex".into(),
            ..Default::default()
        },
        directory: Default::default(),
        storage: Default::default(),
        enabled: true,
        process: None,
        error: None,
        view: Default::default(),
        values: Default::default(),
        icon: None,
        working: false,
        incarnation: 0,
        surface: Default::default(),
        seed: Default::default(),
        status: String::new(),
    };
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let mut draft = None;
    let mut update = None;
    let render =
        |draft: &mut Option<LogLevelDraft>, update: &mut Option<SettingsUpdate>, events| {
            crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(360.0, 700.0),
                    )),
                    events,
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        if let Some(saved) = show_log_level(
                            ui,
                            draft,
                            &addon,
                            1,
                            Some(crate::logging::Level::Debug),
                            true,
                        ) {
                            *update = Some(saved);
                        }
                    });
                },
            )
        };
    let output = render(&mut draft, &mut update, vec![]);
    let find = |label: &str| {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
    };
    find("Logging").expect("logging card");
    find("Saved for this editor. Restart the addon to apply changes.").expect("restart guidance");
    let save = find("Save log level").expect("save button");
    for pressed in [true, false] {
        render(
            &mut draft,
            &mut update,
            vec![
                egui::Event::PointerMoved(save),
                egui::Event::PointerButton {
                    pos: save,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Default::default(),
                },
            ],
        );
    }
    assert_eq!(
        update.unwrap().log_level,
        Some(Some(crate::logging::Level::Debug))
    );

    let mut cleared = Some(LogLevelDraft::new(&addon, 1, None));
    let mut cleared_update = None;
    let output = render(&mut cleared, &mut cleared_update, vec![]);
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.contains("Use editor"))
    }));
    let save = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "Save log level" => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
        .unwrap();
    for pressed in [true, false] {
        render(
            &mut cleared,
            &mut cleared_update,
            vec![
                egui::Event::PointerMoved(save),
                egui::Event::PointerButton {
                    pos: save,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Default::default(),
                },
            ],
        );
    }
    assert_eq!(cleared_update.unwrap().log_level, Some(None));
}
