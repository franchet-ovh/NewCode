//! Undo history for the source editor, including rectangular selections.

use super::{EditorApp, column_selection::ColumnSelection};
use eframe::egui::{self, text::CCursorRange, util::undoer::Undoer};
use std::sync::Arc;

#[derive(Clone, Default)]
struct Selection {
    primary: CCursorRange,
    columns: Option<ColumnSelection>,
}

#[derive(Clone)]
struct Snapshot {
    text: Arc<str>,
    selection: Selection,
    // A user can move the selection between edits without changing the text.
    before_edit: Option<Selection>,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

#[derive(Default)]
pub(super) struct SourceHistory {
    undoer: Undoer<Snapshot>,
    current: Option<Snapshot>,
}

impl EditorApp {
    pub(super) fn source_cursor(&self, ctx: &egui::Context) -> Option<CCursorRange> {
        egui::TextEdit::load_state(ctx, self.editor_id())
            .and_then(|state| state.cursor.char_range())
    }

    pub(super) fn set_source_cursor(&self, ctx: &egui::Context, range: CCursorRange) {
        let id = self.editor_id();
        let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
        state.cursor.set_char_range(Some(range));
        state.store(ctx, id);
    }

    pub(super) fn feed_source_history(
        &mut self,
        time: f64,
        cursor: CCursorRange,
        before_widget: Option<CCursorRange>,
    ) {
        let id = self.editor_id();
        let history = self.source_history.entry(id).or_default();
        if history
            .current
            .as_ref()
            .is_none_or(|point| *point.text != self.buffer)
        {
            let before_edit = if history.undoer.is_in_flux() {
                history
                    .current
                    .as_ref()
                    .and_then(|point| point.before_edit.clone())
            } else {
                before_widget.map(|primary| Selection {
                    primary,
                    columns: None,
                })
            };
            history.current = Some(Snapshot {
                text: Arc::from(self.buffer.as_str()),
                selection: Selection {
                    primary: cursor,
                    columns: None,
                },
                before_edit,
            });
        }
        history
            .undoer
            .feed_state(time, history.current.as_ref().unwrap());
    }

    pub(super) fn record_source_edit(
        &mut self,
        time: f64,
        before: String,
        before_cursor: CCursorRange,
        before_columns: Option<ColumnSelection>,
        after_cursor: CCursorRange,
    ) {
        let id = self.editor_id();
        let history = self.source_history.entry(id).or_default();
        let before_selection = Selection {
            primary: before_cursor,
            columns: before_columns,
        };
        let previous = history
            .current
            .take()
            .filter(|point| *point.text == before)
            .unwrap_or_else(|| Snapshot {
                text: Arc::from(before),
                selection: before_selection.clone(),
                before_edit: None,
            });
        history.undoer.add_undo(&previous);
        let after = Snapshot {
            text: Arc::from(self.buffer.as_str()),
            selection: Selection {
                primary: after_cursor,
                columns: self.columns.clone(),
            },
            before_edit: Some(before_selection),
        };
        history.undoer.feed_state(time, &after);
        history.undoer.add_undo(&after);
        history.current = Some(after);
    }

    pub(super) fn restore_source_edit(&mut self, ctx: &egui::Context, redo: bool) -> bool {
        let id = self.editor_id();
        let Some(history) = self.source_history.get_mut(&id) else {
            return false;
        };
        let Some(current) = history.current.as_ref() else {
            return false;
        };
        let point = if redo {
            history.undoer.redo(current)
        } else {
            history.undoer.undo(current)
        };
        let Some(point) = point.cloned() else {
            return false;
        };
        let selection = if redo {
            None
        } else {
            current.before_edit.as_ref()
        }
        .unwrap_or(&point.selection)
        .clone();
        self.buffer = point.text.to_string();
        history.current = Some(point);
        self.columns = selection.columns;
        self.column_drag = None;
        self.set_source_cursor(ctx, selection.primary);
        true
    }
}
