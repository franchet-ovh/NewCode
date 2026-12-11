use super::*;

#[test]
fn reload_replays_patched_textures_and_free_removes_them() {
    let ctx = egui::Context::default();
    ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.label("Texture test");
    })
    .drop_without_applying_deltas();
    let id = TextureId::Managed(7);
    let mut textures = Textures::default();
    textures.update(
        id,
        ImageDelta::full(
            ColorImage::filled([2, 2], egui::Color32::RED),
            TextureOptions::LINEAR,
        ),
    );
    textures.update(
        id,
        ImageDelta::partial(
            [1, 1],
            ColorImage::filled([1, 1], egui::Color32::BLUE),
            TextureOptions::NEAREST,
        ),
    );
    let replay = Frame::new(
        &ctx,
        egui::FullOutput {
            pixels_per_point: 1.0,
            ..Default::default()
        },
        &mut textures,
        true,
    );
    assert_eq!(replay.textures.len(), 1);
    let bytes = STANDARD.decode(&replay.textures[0].pixels).unwrap();
    assert_eq!(&bytes[12..], &egui::Color32::BLUE.to_array());
    assert_eq!(replay.textures[0].pos, None);
    assert_eq!(replay.textures[0].options, TextureOptions::NEAREST);
    let mut output = egui::FullOutput {
        pixels_per_point: 1.0,
        ..Default::default()
    };
    output.textures_delta.free.insert(id);
    let frame = Frame::new(&ctx, output, &mut textures, false);
    assert_eq!(frame.free, ["m7"]);
    assert!(textures.0.is_empty());
}

#[test]
fn frames_carry_appearance_for_native_and_browser_chrome() {
    let ctx = egui::Context::default();
    let mut textures = Textures::default();
    for appearance in [
        crate::ui_theme::Appearance::Light,
        crate::ui_theme::Appearance::Dark,
    ] {
        crate::ui_theme::apply(&ctx, appearance);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("Themed frame");
        });
        let frame = Frame::new(&ctx, output, &mut textures, false);
        assert_eq!(
            frame.dark_mode,
            appearance == crate::ui_theme::Appearance::Dark
        );
        let decoded: Frame = serde_json::from_value(serde_json::to_value(&frame).unwrap()).unwrap();
        assert_eq!(decoded.dark_mode, frame.dark_mode);
    }
}

#[test]
fn browser_input_preserves_unicode_shortcuts_and_display_scale() {
    let input: Input = serde_json::from_value(serde_json::json!({
        "size": [1440, 900], "pixels_per_point": 2, "focused": true,
        "events": [{"Text": "héllo 世界"}, {"ModifiersChanged": {
            "alt": false, "ctrl": true, "shift": false, "mac_cmd": false, "command": true
        }}]
    }))
    .unwrap();
    let raw = input.raw(10.0, 1.0).unwrap();
    assert_eq!(raw.events[0], egui::Event::Text("héllo 世界".into()));
    assert_eq!(raw.viewport().native_pixels_per_point, Some(2.0));
    assert_eq!(raw.screen_rect.unwrap().size(), egui::vec2(1440.0, 900.0));
    assert_eq!(raw.time, Some(10.0));
    let invalid = Input {
        size: [0.0, 900.0],
        pixels_per_point: 1.0,
        focused: true,
        events: vec![],
        epoch: None,
        is_mac: false,
    };
    assert!(invalid.raw(0.0, 1.0).is_err());
}
