//! Rectangular hit testing, painting, and batch edits in the source editor.

use super::EditorApp;
use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ColumnSelection {
    ranges: Vec<CCursorRange>,
    active: usize,
}

#[derive(Clone, Copy)]
pub(super) enum ColumnEdit<'a> {
    Insert(&'a str),
    Backspace,
    Delete,
    Cut,
}

impl ColumnSelection {
    pub(super) fn from_drag(galley: &egui::Galley, anchor: egui::Vec2, end: egui::Vec2) -> Self {
        let row_at = |y| {
            galley
                .layout_from_cursor(galley.cursor_from_pos(egui::vec2(0.0, y)))
                .row
        };
        let start = row_at(anchor.y);
        let finish = row_at(end.y);
        let first = start.min(finish);
        let mut offset = 0;
        let mut ranges = Vec::new();
        for (index, row) in galley.rows.iter().enumerate().take(start.max(finish) + 1) {
            if index >= first {
                let mut end_column = row.char_count_excluding_newline().0;
                if row.ends_with_newline && row.glyphs.last().is_some_and(|glyph| glyph.chr == '\r')
                {
                    end_column -= 1;
                }
                let cursor_at =
                    |x| CCursor::new(offset + row.char_at(x - row.pos.x).0.min(end_column));
                ranges.push(CCursorRange::two(cursor_at(anchor.x), cursor_at(end.x)));
            }
            offset += row.char_count_including_newline().0;
        }
        Self {
            ranges,
            active: finish - first,
        }
    }

    pub(super) fn primary(&self) -> CCursorRange {
        CCursorRange::one(self.ranges[self.active].primary)
    }

    pub(super) fn copied_text(&self, text: &str) -> Option<String> {
        if self.ranges.iter().all(CCursorRange::is_empty) {
            return None;
        }
        let offsets = char_offsets(text);
        Some(
            self.ranges
                .iter()
                .map(|range| {
                    let range = range.as_sorted_char_range();
                    &text[offsets[range.start.0]..offsets[range.end.0]]
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    fn edit(&mut self, text: &mut String, edit: ColumnEdit<'_>) {
        let offsets = char_offsets(text);
        let end = offsets.len() - 1;
        let replacement = match edit {
            ColumnEdit::Insert(text) => text,
            _ => "",
        };
        let inserted = replacement.chars().count();
        let mut targets: Vec<_> = self
            .ranges
            .iter()
            .enumerate()
            .map(|(index, range)| {
                let range = range.as_sorted_char_range();
                let (mut start, mut end_char) = (range.start.0, range.end.0);
                if start == end_char {
                    match edit {
                        ColumnEdit::Backspace => {
                            start = start.saturating_sub(1);
                            if start > 0 && &text[offsets[start - 1]..offsets[end_char]] == "\r\n" {
                                start -= 1;
                            }
                        }
                        ColumnEdit::Delete => {
                            end_char = (end_char + 1).min(end);
                            if end_char < end
                                && &text[offsets[start]..offsets[end_char + 1]] == "\r\n"
                            {
                                end_char += 1;
                            }
                        }
                        _ => {}
                    }
                }
                (start..end_char, index == self.active)
            })
            .collect();
        targets.sort_unstable_by_key(|(range, _)| (range.start, range.end));
        let mut merged: Vec<(Range<usize>, bool)> = Vec::with_capacity(targets.len());
        for (next, active) in targets {
            if let Some((previous, previous_active)) = merged.last_mut()
                && (previous.end > next.start || previous.start == next.start)
            {
                previous.end = previous.end.max(next.end);
                *previous_active |= active;
            } else {
                merged.push((next, active));
            }
        }
        // Walk from end to start using original byte offsets. Assemble the
        // result once so inserting at many carets never shifts the same tail repeatedly.
        let mut pieces = Vec::with_capacity(2 * merged.len() + 1);
        let mut tail = text.len();
        for (range, _) in merged.iter().rev() {
            pieces.push(&text[offsets[range.end]..tail]);
            pieces.push(replacement);
            tail = offsets[range.start];
        }
        pieces.push(&text[..tail]);
        *text = pieces.into_iter().rev().collect();
        self.ranges.clear();
        let (mut removed, mut added) = (0, 0);
        for (range, active) in merged {
            let cursor = CCursor::new(range.start - removed + added + inserted);
            if self.ranges.last().is_none_or(|last| last.primary != cursor) {
                self.ranges.push(CCursorRange::one(cursor));
            }
            if active {
                self.active = self.ranges.len() - 1;
            }
            removed += range.len();
            added += inserted;
        }
    }

    pub(super) fn paint(
        &self,
        ui: &egui::Ui,
        output: &egui::text_edit::TextEditOutput,
        background: egui::layers::ShapeIdx,
    ) {
        let galley = &output.galley;
        let origin = output.galley_pos.to_vec2() - egui::vec2(galley.rect.left(), 0.0);
        let painter = ui.painter();
        let visuals = ui.visuals();
        let mut spans = Vec::new();
        let mut ranges = self.ranges.iter().peekable();
        let mut offset = 0;
        let clip = ui.clip_rect();
        let focused = ui.input(|input| input.focused);
        // Ranges are in buffer order and each stays within one unwrapped row.
        for row in &galley.rows {
            let top = row.min_y() + origin.y;
            let bottom = row.max_y() + origin.y;
            if top > clip.bottom() || ranges.peek().is_none() {
                break;
            }
            let row_end = offset + row.char_count_excluding_newline().0;
            while let Some(range) = ranges.next_if(|range| range.primary.index.0 <= row_end) {
                if bottom < clip.top() {
                    continue;
                }
                let x = |cursor: CCursor| {
                    row.x_offset(egui::text::CharIndex(cursor.index.0 - offset))
                        + row.pos.x
                        + origin.x
                };
                let primary = x(range.primary);
                if !range.is_empty() {
                    let secondary = x(range.secondary);
                    let rect = egui::Rect::from_min_max(
                        egui::pos2(primary.min(secondary), top),
                        egui::pos2(primary.max(secondary), bottom),
                    );
                    spans.push(egui::Shape::rect_filled(
                        rect,
                        0.0,
                        visuals.selection.bg_fill,
                    ));
                }
                if focused {
                    painter.line_segment(
                        [egui::pos2(primary, top), egui::pos2(primary, bottom)],
                        visuals.text_cursor.stroke,
                    );
                }
            }
            offset += row.char_count_including_newline().0;
        }
        painter.set(background, egui::Shape::Vec(spans));
    }
}

fn char_offsets(text: &str) -> Vec<usize> {
    text.char_indices()
        .map(|(byte, _)| byte)
        .chain([text.len()])
        .collect()
}

impl EditorApp {
    pub(super) fn clear_columns(&mut self) {
        self.columns = None;
        self.column_drag = None;
    }

    pub(super) fn edit_columns(&mut self, ctx: &egui::Context, edit: ColumnEdit<'_>) -> bool {
        let columns = self.columns.as_mut().unwrap();
        if matches!(edit, ColumnEdit::Cut) {
            let Some(text) = columns.copied_text(&self.buffer) else {
                return false;
            };
            ctx.copy_text(text);
        }
        let before = self.buffer.clone();
        let before_columns = columns.clone();
        columns.edit(&mut self.buffer, edit);
        let after_cursor = columns.primary();
        self.column_drag = None;
        self.set_source_cursor(ctx, after_cursor);
        if self.buffer == before {
            return false;
        }
        self.record_source_edit(
            ctx.input(|input| input.time),
            before,
            before_columns.primary(),
            Some(before_columns),
            after_cursor,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor::tests::test_app, ui_theme};
    use egui::{Event, Key, Modifiers, PointerButton, Pos2};

    struct Harness {
        app: EditorApp,
        ctx: egui::Context,
        time: f64,
    }

    impl Harness {
        fn new(text: &str) -> Self {
            let ctx = egui::Context::default();
            ui_theme::apply(&ctx, ui_theme::Appearance::Light);
            let mut app = test_app();
            app.buffer = text.into();
            app.dirty = false;
            let mut harness = Self {
                app,
                ctx,
                time: 0.0,
            };
            harness.frame(vec![]);
            harness
        }

        fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.time += 0.1;
            crate::test_frame(
                &self.ctx,
                egui::RawInput {
                    time: Some(self.time),
                    focused: true,
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        egui::vec2(900.0, 600.0),
                    )),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default()
                        .show(root, |ui| self.app.text_view(ui, &self.ctx));
                },
            )
        }

        fn point(&self, column: f32, row: usize) -> Pos2 {
            let position = self
                .ctx
                .read_response(self.app.editor_id())
                .unwrap()
                .rect
                .min;
            let font = egui::TextStyle::Monospace.resolve(&self.ctx.global_style());
            let space = self.ctx.fonts_mut(|fonts| fonts.glyph_width(&font, ' '));
            let line = ui_theme::preset(ui_theme::Appearance::Light)
                .metrics
                .editor_line_height;
            position + egui::vec2(column * space, (row as f32 + 0.5) * line)
        }

        fn drag(&mut self, start: (f32, usize), end: (f32, usize)) -> egui::FullOutput {
            let start = self.point(start.0, start.1);
            let end = self.point(end.0, end.1);
            self.frame(vec![
                Event::PointerMoved(start),
                button(
                    start,
                    true,
                    Modifiers::ALT | Modifiers::MAC_CMD | Modifiers::COMMAND,
                ),
            ]);
            self.frame(vec![Event::PointerMoved(end)]);
            self.frame(vec![button(end, false, Modifiers::NONE)])
        }

        fn key(&mut self, key: Key, mods: Modifiers) {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: mods,
            }]);
        }
    }

    fn button(pos: Pos2, pressed: bool, modifiers: Modifiers) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers,
        }
    }

    #[test]
    fn rectangle_uses_rendered_tab_stops_and_clamps_short_and_empty_lines() {
        let mut h = Harness::new("abcd\nx\n\n\twxyz");
        let output = h.drag((5.2, 3), (2.4, 0));
        let columns = h.app.columns.as_ref().unwrap();
        assert_eq!(columns.active, 0);
        assert_eq!(
            columns.copied_text(&h.app.buffer).as_deref(),
            Some("cd\n\n\nw")
        );
        assert_eq!(columns.ranges.len(), 4);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Vec(spans) if spans.len() == 2 && spans.iter().all(|span| matches!(span, egui::Shape::Rect(_)))
        )));

        h.frame(vec![Event::Text("!".into())]);
        assert_eq!(h.app.buffer, "ab!\nx!\n!\n\t!xyz");
    }

    #[test]
    fn column_edits_batch_paste_and_restore_selections_on_undo_and_redo() {
        let mut h = Harness::new("abcd\nz\n\nwxyz");
        h.drag((2.0, 0), (2.0, 3));
        let original = h.app.columns.clone();
        assert_eq!(original.as_ref().unwrap().ranges.len(), 4);
        h.frame(vec![Event::Text("é".into()), Event::Paste("1\n2".into())]);
        assert_eq!(h.app.buffer, "abé1\n2cd\nzé1\n2\né1\n2\nwxé1\n2yz");
        let pasted = h.app.columns.clone();
        h.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(h.app.buffer, "abécd\nzé\né\nwxéyz");
        h.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(h.app.buffer, "abcd\nz\n\nwxyz");
        assert_eq!(h.app.columns, original);
        h.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        h.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(h.app.buffer, "abé1\n2cd\nzé1\n2\né1\n2\nwxé1\n2yz");
        assert_eq!(h.app.columns, pasted);

        let active = h.app.columns.as_ref().unwrap().primary();
        h.key(Key::Escape, Modifiers::NONE);
        assert!(h.app.columns.is_none());
        assert_eq!(h.app.source_cursor(&h.ctx), Some(active));
        h.frame(vec![Event::Text("!".into())]);
        assert_eq!(h.app.buffer, "abé1\n2cd\nzé1\n2\né1\n2\nwxé1\n2!yz");
    }

    #[test]
    fn backspace_and_delete_merge_coincident_carets_and_preserve_crlf_boundaries() {
        let mut h = Harness::new("q\r\n\r\nr");
        h.drag((0.2, 0), (0.2, 2));
        h.key(Key::Backspace, Modifiers::NONE);
        assert_eq!(h.app.buffer, "qr");
        assert_eq!(h.app.columns.as_ref().unwrap().ranges.len(), 2);
        h.key(Key::Delete, Modifiers::NONE);
        assert_eq!(h.app.buffer, "");
        assert_eq!(h.app.columns.as_ref().unwrap().ranges.len(), 1);
        h.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(h.app.buffer, "qr");
        h.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(h.app.buffer, "q\r\n\r\nr");
    }

    #[test]
    fn ordinary_drag_replaces_a_rectangle_with_one_contiguous_selection() {
        let mut h = Harness::new("abc\ndef\nghi");
        h.drag((1.0, 0), (2.0, 2));
        let start = h.point(0.2, 0);
        let end = h.point(0.2, 2);
        h.frame(vec![
            Event::PointerMoved(start),
            button(start, true, Modifiers::NONE),
        ]);
        h.frame(vec![Event::PointerMoved(end)]);
        h.frame(vec![button(end, false, Modifiers::NONE)]);
        assert!(h.app.columns.is_none());
        assert_eq!(
            h.app
                .source_cursor(&h.ctx)
                .unwrap()
                .slice_str(&h.app.buffer),
            "abc\ndef\n"
        );
        h.frame(vec![Event::Text("!".into())]);
        assert_eq!(h.app.buffer, "!ghi");
    }

    #[test]
    fn switching_documents_clears_columns_and_keeps_each_documents_history() {
        let files = tempfile::tempdir().unwrap();
        let first = files.path().join("first.txt");
        let second = files.path().join("second.txt");
        std::fs::write(&first, "ab\ncd").unwrap();
        std::fs::write(&second, "ef\ngh").unwrap();
        let mut h = Harness::new("");
        assert!(h.app.open_file(first.clone()));
        h.frame(vec![]);
        h.drag((1.0, 0), (1.0, 1));
        h.frame(vec![Event::Text("!".into())]);
        assert_eq!(h.app.buffer, "a!b\nc!d");
        assert!(h.app.open_file(second));
        assert!(h.app.columns.is_none());
        assert!(h.app.activate_file(first.clone()));
        assert!(h.app.columns.is_none());
        h.ctx
            .memory_mut(|memory| memory.request_focus(h.app.editor_id()));
        h.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(h.app.buffer, "ab\ncd");
        assert!(h.app.columns.is_some());

        std::fs::write(&first, "reloaded").unwrap();
        let version = crate::filesystem::DiskVersion::read(&first);
        h.app
            .resolve_disk_change(&first, &version, "Reload")
            .unwrap();
        assert_eq!(h.app.buffer, "reloaded");
        assert!(h.app.columns.is_none());
    }
}
