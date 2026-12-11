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
mod tests;
