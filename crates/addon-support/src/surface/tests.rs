use super::*;
#[test]
fn host_theme_round_trips_and_is_applied_without_resetting_surface_state() {
    use crate::ui_theme::{self, Theme};
    let ctx = egui::Context::default();
    ui_theme::apply(&ctx);
    let mut theme = Theme::from_style((*ctx.global_style()).clone());
    theme.colors.accent = egui::Color32::from_rgb(17, 93, 147);
    theme.colors.raised = egui::Color32::from_rgb(241, 232, 219);
    theme.style.visuals.window_corner_radius = egui::CornerRadius::same(2);
    theme.style.spacing.interact_size.y = 25.0;
    let id = egui::Id::new("persistent_draft");
    let mut draft = "keep this draft".to_owned();
    for sequence in [1, 2] {
        if sequence == 2 {
            theme.colors.accent = egui::Color32::from_rgb(141, 51, 97);
            theme.style.spacing.interact_size.y = 29.0;
        }
        let input = Input {
            generation: 1,
            sequence,
            pixels_per_point: 1.0,
            theme: Some(theme.clone()),
            input: egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                ..Default::default()
            },
        };
        let encoded = serde_json::to_value(&input).unwrap();
        let decoded: Input = serde_json::from_value(encoded).unwrap();
        assert_eq!(
            serde_json::to_value(decoded.theme.as_ref().unwrap()).unwrap(),
            serde_json::to_value(&theme).unwrap()
        );
        let frame = render(&ctx, decoded, "Ready".into(), |ui| {
            assert_eq!(ui_theme::colors(ui).raised, theme.colors.raised);
            assert_eq!(
                ui.spacing().interact_size.y,
                theme.style.spacing.interact_size.y
            );
            assert_eq!(
                ui.visuals().window_corner_radius,
                egui::CornerRadius::same(2)
            );
            ui.add(crate::ui_theme::singleline(&mut draft).id(id));
            ui_theme::action_button(
                ui,
                ui_theme::Icon::Send,
                "Send",
                focus_addon_sdk::ButtonRole::Primary,
            );
        });
        assert!(
            frame
                .meshes
                .iter()
                .any(|(_, mesh)| mesh.vertices.iter().any(|v| v.color == theme.colors.accent))
        );
        assert_eq!(draft, "keep this draft");
        if sequence == 1 {
            ctx.memory_mut(|memory| memory.request_focus(id));
        } else {
            assert!(ctx.memory(|memory| memory.has_focus(id)));
        }
    }
}

#[test]
fn older_surface_input_without_theme_remains_supported() {
    let encoded = serde_json::json!({
        "generation": 1, "sequence": 1, "pixels_per_point": 1.0,
        "input": egui::RawInput::default(),
    });
    let input: Input = serde_json::from_value(encoded).unwrap();
    assert!(input.theme.is_none());
}

#[test]
fn textures_preserve_premultiplied_pixels() {
    let image = egui::ColorImage::new(
        [2, 1],
        vec![
            egui::Color32::from_rgba_premultiplied(10, 20, 30, 50),
            egui::Color32::WHITE,
        ],
    );
    let texture = Texture::encode(
        TextureId::Managed(0),
        ImageDelta::full(image.clone(), TextureOptions::LINEAR),
    );
    assert_eq!(texture.decode().unwrap().pixels, image.pixels);
}
