use super::*;
#[test]
fn prompt_symbols_resolve_in_terminal_family_without_changing_ui_fonts() {
    let ctx = egui::Context::default();
    let definitions = discover();
    assert_eq!(
        definitions.families[&FontFamily::Monospace],
        FontDefinitions::default().families[&FontFamily::Monospace]
    );
    for ch in "✗➜─│".chars() {
        assert!(
            definitions.families[&font_id().family].iter().any(|name| {
                let data = &definitions.font_data[name];
                ttf_parser::Face::parse(data.font.as_ref(), data.index)
                    .is_ok_and(|font| font.glyph_index(ch).is_some())
            }),
            "missing prompt glyph {ch}"
        );
    }
    ctx.set_fonts(definitions);
    crate::test_frame(&ctx, Default::default(), |ui| {
        ui.fonts_mut(|fonts| {
            let text =
                fonts.layout_no_wrap("✗➜─│\u{10ffff}".into(), font_id(), egui::Color32::WHITE);
            let glyphs = &text.rows[0].glyphs;
            for glyph in &glyphs[..4] {
                assert_ne!(
                    glyph.uv_rect.min, glyphs[4].uv_rect.min,
                    "prompt symbol used replacement glyph"
                );
            }
        });
    })
    .drop_without_applying_deltas();
}
