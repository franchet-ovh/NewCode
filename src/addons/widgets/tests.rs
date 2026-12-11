use super::*;
#[test]
fn badge_colors_choose_contrasting_text_and_themed_fallback() {
    let ctx = egui::Context::default();
    crate::test_frame(&ctx, Default::default(), |ui| {
        for (rgb, foreground) in [
            ([240, 240, 240], egui::Color32::BLACK),
            ([19, 32, 58], egui::Color32::WHITE),
            ([0, 0, 255], egui::Color32::WHITE),
        ] {
            assert_eq!(
                badge_colors(ui, Some(rgb)),
                (foreground, egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]))
            );
        }
        let colors = theme::colors(ui);
        assert_eq!(badge_colors(ui, None), (colors.text, colors.hover));
    });
}

#[test]
fn dependent_select_defaults_update_without_losing_branch_edits() {
    let mut values = BTreeMap::from([
        ("branch".into(), Value::String("my-edited-branch".into())),
        ("reasoning".into(), Value::String(String::new())),
    ]);
    sync_selections(
        &[Widget::Row {
            layout: Default::default(),
            children: vec![Widget::Select {
                id: "reasoning".into(),
                label: "Reasoning".into(),
                value: "high".into(),
                options: vec![("high".into(), "High".into())],
                on_change: Some("options".into()),
            }],
        }],
        &mut values,
    );
    assert_eq!(values["reasoning"], "high");
    assert_eq!(values["branch"], "my-edited-branch");
}
#[test]
fn reactive_input_delivers_latest_edit_after_busy_update() {
    let ctx = egui::Context::default();
    crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
    let widgets =
        [Widget::input("query", "Filter", "old").input_options("Search…", "", Some("filter"))];
    let mut values = BTreeMap::from([
        ("query".into(), Value::String("latest edit".into())),
        ("branch".into(), Value::String("keep-me".into())),
    ]);
    let mut cache = CommonMarkCache::default();
    for busy in [true, false] {
        let mut action = None;
        crate::test_frame(&ctx, Default::default(), |root| {
            egui::CentralPanel::default().show(root, |ui| {
                render(ui, &widgets, &mut values, &mut cache, &mut action, busy)
            });
        });
        assert_eq!(action.as_deref(), if busy { None } else { Some("filter") });
        assert_eq!(values["branch"], "keep-me");
    }
}

#[test]
fn grouped_forms_and_navigation_fit_narrow_panels() {
    let widgets = [
        Widget::row(
            RowLayout::Card,
            vec![
                Widget::heading("Issue branch"),
                Widget::row(
                    RowLayout::Columns,
                    vec![
                        Widget::input("branch", "Branch name", "issue-75"),
                        Widget::input("base", "Base branch", "main"),
                    ],
                ),
                Widget::Input {
                    id: "body".into(),
                    label: "Description".into(),
                    value: "Long draft line\n".repeat(300),
                    multiline: true,
                    options: Default::default(),
                },
                Widget::button("start", "Create issue branch and checkout")
                    .styled(focus_addon_sdk::ButtonRole::Primary),
            ],
        ),
        Widget::Button {
            id: "item:75".into(),
            label: "A long issue title that should wrap within the panel".into(),
            enabled: true,
            style: focus_addon_sdk::ButtonStyle {
                selected: true,
                description: "#75 · selected issue".into(),
                badges: ["bug".into(), "very-long-label-".repeat(12), "docs".into()]
                    .into_iter()
                    .map(|text| focus_addon_sdk::Badge { text, color: None })
                    .collect(),
                ..Default::default()
            },
        },
    ];
    for width in [150.0, 320.0, 700.0] {
        let ctx = egui::Context::default();
        crate::ui_theme::apply(&ctx, crate::ui_theme::Appearance::Dark);
        let mut values = BTreeMap::new();
        let mut cache = CommonMarkCache::default();
        crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 900.0),
                )),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let mut action = None;
                    render(ui, &widgets, &mut values, &mut cache, &mut action, false);
                    assert!(
                        ui.min_rect().bottom() <= 900.0,
                        "Long text areas must scroll within the panel"
                    );
                    assert!(
                        ui.min_rect().right() <= width,
                        "{width}: {:?}",
                        ui.min_rect()
                    );
                });
            },
        );
        assert_eq!(values["branch"], "issue-75");
        assert_eq!(values["body"], "Long draft line\n".repeat(300));
    }
}
