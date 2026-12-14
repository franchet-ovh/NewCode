//! Correct tab advances without expanding the source or its character indices.
use eframe::egui::{self, Galley};
use std::sync::Arc;

pub(super) fn tab_stops(galley: Arc<Galley>, stop: f32) -> Arc<Galley> {
    if !galley.job.text.contains('\t') || stop <= 0.0 {
        return galley;
    }
    let mut galley = (*galley).clone();
    let mut width = 0.0_f32;
    let mut bounds = egui::Rect::NOTHING;
    for placed in &mut galley.rows {
        let row = Arc::make_mut(&mut placed.row);
        let old_glyphs = row.glyphs.clone();
        let mut intervals = Vec::new();
        let mut shift = 0.0;
        for glyph in &mut row.glyphs {
            let old_x = glyph.pos.x;
            let old_width = glyph.advance_width;
            glyph.pos.x += shift;
            if glyph.chr == '\t' {
                let x = glyph.pos.x;
                // Tolerate pixel rounding at exact tab stops.
                let column = (x / stop + 0.0001).floor();
                glyph.advance_width = ((column + 1.0) * stop - x).max(0.0);
                intervals.push((
                    old_x,
                    old_x + old_width,
                    shift,
                    glyph.advance_width - old_width,
                ));
                shift += glyph.advance_width - old_width;
            }
        }
        let map_x = |x: f32| {
            let mut delta = 0.0;
            for &(start, end, before, change) in &intervals {
                if x < start {
                    break;
                }
                if x < end {
                    return x + before + change * (x - start) / (end - start);
                }
                delta = before + change;
            }
            x + delta
        };
        let vertices = &mut row.visuals.mesh.vertices;
        // Backgrounds and decorations span whitespace, so resize their geometry.
        for (index, vertex) in vertices.iter_mut().enumerate() {
            if !row.visuals.glyph_vertex_range.contains(&index) {
                vertex.pos.x = map_x(vertex.pos.x);
            }
        }
        // Translate glyph quads rather than distorting shaped glyphs or ligatures.
        for (old, new) in old_glyphs.iter().zip(&row.glyphs) {
            let first = old.first_vertex as usize;
            if !old.uv_rect.is_nothing()
                && first >= row.visuals.glyph_vertex_range.start
                && first
                    .checked_add(4)
                    .is_some_and(|end| end <= row.visuals.glyph_vertex_range.end)
            {
                for vertex in &mut vertices[first..first + 4] {
                    vertex.pos.x += new.pos.x - old.pos.x;
                }
            }
        }
        row.size.x = (row.size.x + shift).max(0.0);
        row.visuals.mesh_bounds = vertices.iter().fold(egui::Rect::NOTHING, |rect, v| {
            rect.union(egui::Rect::from_min_max(v.pos, v.pos))
        });
        bounds = bounds.union(row.visuals.mesh_bounds.translate(placed.pos.to_vec2()));
        width = width.max(placed.pos.x + row.size.x);
    }
    galley.rect.max.x = galley.rect.min.x + width;
    galley.mesh_bounds = bounds;
    Arc::new(galley)
}

#[cfg(test)]
mod tests;
