use super::*;
use egui::text::CCursor;
#[test]
fn tabs_reach_stops_and_carets_hit_test_original_character_offsets() {
    let ctx = egui::Context::default();
    crate::test_frame(&ctx, Default::default(), |root| {
        egui::CentralPanel::default().show(root, |ui| {
            let font = egui::FontId::monospace(14.0);
            let space = ui.fonts_mut(|f| f.glyph_width(&font, ' '));
            for source in ["abcdef\tx", "ab\t\tz", "\t文\té\tz", "a\t\t", "a\tb\n\tc"] {
                let mut job = egui::text::LayoutJob::single_section(
                    source.into(),
                    egui::TextFormat {
                        font_id: font.clone(),
                        background: egui::Color32::DARK_GRAY,
                        ..Default::default()
                    },
                );
                job.wrap.max_width = f32::INFINITY;
                let original = ui.fonts_mut(|f| f.layout_job(job));
                for width in [4, 6, 8] {
                    let stop = width as f32 * space;
                    let galley = tab_stops(original.clone(), stop);
                    assert_eq!(galley.job.text, source);
                    assert_eq!(galley.rows.len(), original.rows.len());
                    let mut offset = 0;
                    for (placed, old_placed) in galley.rows.iter().zip(&original.rows) {
                        let row = &placed.row;
                        assert_eq!(row.glyphs.len(), old_placed.row.glyphs.len());
                        for (i, (glyph, old)) in
                            row.glyphs.iter().zip(&old_placed.row.glyphs).enumerate()
                        {
                            if glyph.chr == '\t' {
                                let expected = ((glyph.pos.x / stop + 0.0001).floor() + 1.0) * stop;
                                assert!((glyph.max_x() - expected).abs() < 0.01);
                                assert!(
                                    glyph.advance_width > 0.0 && glyph.advance_width <= stop + 0.01
                                );
                            }
                            if !old.uv_rect.is_nothing() {
                                let vertex = old.first_vertex as usize;
                                let before = old_placed.row.visuals.mesh.vertices[vertex].pos.x;
                                let after = row.visuals.mesh.vertices[vertex].pos.x;
                                assert!((after - before - (glyph.pos.x - old.pos.x)).abs() < 0.01);
                            }
                            let cursor = CCursor::new(offset + i);
                            let pos = galley.pos_from_cursor(cursor).center();
                            let found = galley.cursor_from_pos(pos.to_vec2());
                            assert_eq!(
                                found.index, cursor.index,
                                "source={source:?} width={width}"
                            );
                        }
                        offset += row.glyphs.len() + usize::from(placed.ends_with_newline);
                    }
                }
            }
        });
    });
}
