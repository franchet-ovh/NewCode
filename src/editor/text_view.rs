//! Source text rendering, layout caching, gutter painting, and cursor scrolling.

use super::{EditorApp, search::highlight_find_matches};
use crate::{source_view::SourceGutter, syntax::colored_job, ui_theme as theme};
use eframe::egui::{
    self, FontId, TextStyle,
    text::{CCursor, CCursorRange},
};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct EditorLayoutCache {
    text: String,
    indentation: String,
    extension: String,
    query: String,
    active_match: Option<usize>,
    galley: Option<Arc<egui::Galley>>,
    colors: Option<theme::Colors>,
    font: Option<FontId>,
    text_options: Option<egui::epaint::text::TextOptions>,
    line_height: f32,
    tab_size: usize,
}

impl EditorLayoutCache {
    pub(super) fn indentation(&self, text: &str) -> String {
        if self.text == text && !self.indentation.is_empty() {
            self.indentation.clone()
        } else {
            super::status::indentation(text)
        }
    }
}

impl EditorApp {
    pub(super) fn text_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
        self.language_keys(ctx);
        let tab_size = self.indent_config().tab_size;
        let path = self.active_file.clone().unwrap();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let find_query = if self.find_open {
            self.find_query.clone()
        } else {
            String::new()
        };
        let find_active = self.find_active;
        let layout_cache = self.editor_layout_cache.clone();
        let extension = ext.to_string();
        let mut layouter = move |ui: &egui::Ui, text: &dyn egui::TextBuffer, _wrap_width: f32| {
            let source = text.as_str();
            let colors = theme::colors(ui);
            let font = TextStyle::Monospace.resolve(ui.style());
            let line_height = theme::metrics(ui).editor_line_height;
            // Glyph coordinates belong to the atlas built for these options.
            let text_options = ui.fonts(|fonts| *fonts.options());
            {
                let cached = layout_cache.lock().unwrap();
                if cached.text == source
                    && cached.extension == extension
                    && cached.query == find_query
                    && cached.active_match == find_active
                    && cached.colors == Some(colors)
                    && cached.font.as_ref() == Some(&font)
                    && cached.text_options == Some(text_options)
                    && cached.line_height == line_height
                    && cached.tab_size == tab_size
                {
                    if let Some(galley) = &cached.galley {
                        if galley.pixels_per_point == ui.ctx().pixels_per_point() {
                            return galley.clone();
                        }
                    }
                }
            }
            let mut job = colored_job(source, &extension, colors, font.clone());
            highlight_find_matches(&mut job, source, &find_query, find_active, colors);
            job.wrap.max_width = f32::INFINITY;
            job.first_row_min_height = line_height;
            for section in &mut job.sections {
                section.format.line_height = Some(line_height);
            }
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
            let space = ui.fonts_mut(|fonts| fonts.glyph_width(&font, ' '));
            let galley = super::tab_layout::tab_stops(galley, space * tab_size as f32);
            let mut cached = layout_cache.lock().unwrap();
            if cached.text != source || cached.indentation.is_empty() {
                cached.indentation = super::status::indentation(source);
            }
            cached.text = source.to_owned();
            cached.extension = extension.clone();
            cached.query = find_query.clone();
            cached.active_match = find_active;
            cached.galley = Some(galley.clone());
            cached.colors = Some(colors);
            cached.font = Some(font);
            cached.text_options = Some(text_options);
            cached.line_height = line_height;
            cached.tab_size = tab_size;
            galley
        };
        let editor_id = self.editor_id();
        let jump_cursor = self.pending_editor_cursor.take();
        if let Some(cursor) = jump_cursor {
            self.clear_columns();
            self.set_source_cursor(ctx, CCursorRange::one(CCursor::new(cursor)));
        }
        let metrics = theme::metrics(ui);
        let scroll_id = editor_id.with("source_scroll");
        let viewport_width = ui.available_width();
        let response = egui::ScrollArea::both()
            .id_salt(scroll_id)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(metrics.editor_top_padding);
                let colors = theme::colors(ui);
                let gutter = SourceGutter::new(
                    ui,
                    self.buffer.split('\n').count(),
                    metrics.editor_gutter_width,
                    metrics.editor_gutter_gap,
                    metrics.editor_line_height,
                );
                let text_width = gutter.source_width(viewport_width);
                let editor_galley = layouter(ui, &self.buffer, text_width);
                let response = ui
                    .horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gutter.gap;
                        let gutter_rect = gutter.reserve(ui, editor_id, editor_galley.size().y);
                        let source_clip = gutter.source_clip();
                        ui.set_clip_rect(source_clip);
                        let painter = ui.painter().clone();
                        // Reserve the background before the editor paints its text and overlays.
                        let current_line = painter.add(egui::Shape::Noop);
                        let edit =
                            super::source_edit::source_edit(self, ui, text_width, &mut layouter);
                        let cursor = edit.cursor_range.or_else(|| {
                            if self.find_open {
                                edit.state.cursor.char_range()
                            } else {
                                None
                            }
                        });
                        if let Some(cursor) = cursor {
                            let row = edit.galley.pos_from_cursor(cursor.primary);
                            let rect = egui::Rect::from_min_max(
                                egui::pos2(source_clip.left(), edit.galley_pos.y + row.top()),
                                egui::pos2(source_clip.right(), edit.galley_pos.y + row.bottom()),
                            )
                            .intersect(source_clip);
                            if rect.is_positive() {
                                painter.set(
                                    current_line,
                                    egui::Shape::rect_filled(
                                        rect,
                                        0.0,
                                        colors.editor.lerp_to_gamma(colors.selection, 0.3),
                                    ),
                                );
                            }
                        }
                        ui.set_clip_rect(gutter.viewport_clip);
                        gutter.paint(
                            ui,
                            gutter_rect,
                            &edit,
                            &self.buffer,
                            colors.editor,
                            colors.faint,
                        );
                        if let Some(cursor) = jump_cursor {
                            if !self.find_open {
                                edit.response.request_focus();
                            }
                            let mut target = edit
                                .galley
                                .pos_from_cursor(CCursor::new(cursor))
                                .translate(edit.galley_pos.to_vec2());
                            target.min.x -= gutter.horizontal_offset();
                            target.min.y -= metrics.editor_line_height * 4.0;
                            target.max.y -= metrics.editor_line_height * 4.0;
                            ui.scroll_to_rect(target, Some(egui::Align::TOP));
                        }
                        let cursor_id = editor_id.with("status_cursor");
                        let cursor = edit.cursor_range.map(|range| range.primary.index.0);
                        let changed = ui.ctx().data_mut(|data| {
                            let changed = data.get_temp::<Option<usize>>(cursor_id) != Some(cursor);
                            data.insert_temp(cursor_id, cursor);
                            changed
                        });
                        if changed {
                            ui.ctx().request_repaint();
                        }
                        self.paint_language_diagnostics(ui, &edit, gutter_rect, source_clip);
                        self.completion_ui(ui, &edit);
                        edit.response
                    })
                    .inner;
                ui.add_space(metrics.editor_bottom_padding);
                response
            });
        #[cfg(test)]
        ui.ctx()
            .data_mut(|data| data.insert_temp(editor_id.with("scroll_state_id"), response.id));
        let response = response.inner;
        if response.changed() {
            ui.ctx().request_repaint();
            self.mark_modified();
        }
        self.language_context_menu(&response);
    }
}
