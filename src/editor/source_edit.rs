//! Ordered input dispatch for the source editor widget.

use super::{
    EditorApp,
    column_selection::{ColumnEdit, ColumnSelection},
};
use crate::indentation::Action;
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, text::CCursorRange};
use std::sync::Arc;

type Layouter<'a> = dyn FnMut(&egui::Ui, &dyn egui::TextBuffer, f32) -> Arc<egui::Galley> + 'a;

struct SourceEdit<'a, 'b> {
    ui: &'a mut egui::Ui,
    width: f32,
    layouter: &'a mut Layouter<'b>,
}

enum Command<'a> {
    Indent(Action),
    Columns(ColumnEdit<'a>),
    Rectangle(egui::Vec2, egui::Pos2, bool),
    Restore { redo: bool },
    Copy,
    Escape,
    Collapse,
    Ignore,
}

/// Flush ordinary widget events before each editor command so input order is
/// preserved even when the presentation delivers several events in one frame.
pub(super) fn source_edit(
    app: &mut EditorApp,
    ui: &mut egui::Ui,
    width: f32,
    layouter: &mut Layouter<'_>,
) -> egui::text_edit::TextEditOutput {
    let ctx = ui.ctx().clone();
    let id = app.editor_id();
    let prior = ctx.read_response(id);
    let origin_id = id.with("source_galley_offset");
    let offset = ctx.data(|data| data.get_temp::<egui::Vec2>(origin_id));
    let position = ui.next_widget_position();
    let origin = position + offset.unwrap_or_default();
    let clip = ui.clip_rect();
    let hit_source = |pos| {
        clip.contains(pos)
            && prior.as_ref().is_some_and(|response| {
                response.enabled()
                    && response.interact_rect.contains(pos)
                    && ctx.layer_id_at(pos) == Some(response.layer_id)
            })
    };
    let mut editor = SourceEdit {
        ui,
        width,
        layouter,
    };
    let mut focused = ctx.memory(|m| m.has_focus(id));
    if app.columns.is_some()
        && ctx.memory(|m| m.focused().is_none() && m.had_focus_last_frame(id))
        && ctx.input(|i| i.key_pressed(Key::Escape))
    {
        ctx.memory_mut(|m| m.request_focus(id));
        focused = true;
    }
    if focused {
        // A programmatic focus request can precede installation of the widget's filter.
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
    let mut pending = Vec::new();
    let mut changed = false;
    let mut reveal_caret = false;
    for event in ctx.input_mut(|i| std::mem::take(&mut i.events)) {
        let command = match &event {
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers,
            } if modifiers.alt
                && modifiers.mac_cmd
                && !modifiers.ctrl
                && !modifiers.shift
                && offset.is_some()
                && hit_source(*pos) =>
            {
                Some(Command::Rectangle(*pos - origin, *pos, true))
            }
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                ..
            } => {
                app.column_drag = None;
                (app.columns.is_some() && hit_source(*pos)).then_some(Command::Collapse)
            }
            Event::PointerMoved(pos) if app.column_drag.is_some() => {
                Some(Command::Rectangle(app.column_drag.unwrap(), *pos, true))
            }
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                ..
            } if app.column_drag.is_some() => {
                Some(Command::Rectangle(app.column_drag.unwrap(), *pos, false))
            }
            Event::WindowFocused(false) => {
                app.column_drag = None;
                None
            }
            _ if focused => keyboard_command(&event, app.columns.is_some()),
            _ => None,
        };
        let Some(command) = command else {
            pending.push(event);
            continue;
        };
        if matches!(command, Command::Ignore) {
            continue;
        }
        if focused && !pending.is_empty() {
            changed |= editor.flush(app, std::mem::take(&mut pending));
        }
        match command {
            Command::Rectangle(anchor, end, dragging) => {
                if !focused {
                    ctx.memory_mut(|m| m.request_focus(id));
                    focused = true;
                }
                let galley = (editor.layouter)(editor.ui, &app.buffer, width);
                let columns = ColumnSelection::from_drag(&galley, anchor, end - origin);
                app.set_source_cursor(&ctx, columns.primary());
                app.columns = Some(columns);
                app.column_drag = dragging.then_some(anchor);
                if let Some(provider) = &mut app.addons.language {
                    provider.dismiss_completion();
                }
            }
            Command::Columns(edit) => {
                let edited = app.edit_columns(&ctx, edit);
                changed |= edited;
                reveal_caret |= edited;
            }
            Command::Indent(action) => {
                app.clear_columns();
                let galley = (editor.layouter)(editor.ui, &app.buffer, width);
                let range = app
                    .source_cursor(&ctx)
                    .unwrap_or(CCursorRange::one(galley.end()));
                let x = galley.pos_from_cursor(range.sorted_cursors()[0]).left();
                let space = editor.ui.fonts_mut(|f| {
                    f.glyph_width(&egui::TextStyle::Monospace.resolve(editor.ui.style()), ' ')
                });
                let column = (x / space).round().max(0.0) as usize;
                changed |= app.apply_indent_action(&ctx, action, Some(column));
            }
            Command::Restore { redo } => {
                app.feed_source_history(
                    ctx.input(|i| i.time),
                    app.source_cursor(&ctx).unwrap_or_default(),
                    None,
                );
                let restored = app.restore_source_edit(&ctx, redo);
                changed |= restored;
                reveal_caret |= restored;
            }
            Command::Copy => app.copy_selection(&ctx),
            Command::Escape => app.clear_columns(),
            Command::Collapse => {
                app.clear_columns();
                // The widget still handles the ordinary click or navigation key.
                pending.push(event);
            }
            Command::Ignore => unreachable!(),
        }
    }
    ctx.input_mut(|i| i.events = pending);
    let mut output = editor.widget(app);
    ctx.data_mut(|data| {
        data.insert_temp(
            origin_id,
            output.galley_pos - position - egui::vec2(output.galley.rect.left(), 0.0),
        )
    });
    if changed {
        output.response.mark_changed();
    }
    if reveal_caret && let Some(range) = output.cursor_range {
        let rect = output
            .galley
            .pos_from_cursor(range.primary)
            .translate(output.galley_pos.to_vec2());
        editor.ui.scroll_to_rect(rect, None);
    }
    output
}

fn keyboard_command(event: &Event, columns: bool) -> Option<Command<'_>> {
    match event {
        Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) if columns => {
            Some(if text.is_empty() || text == "\n" || text == "\r" {
                Command::Ignore
            } else {
                Command::Columns(ColumnEdit::Insert(text))
            })
        }
        Event::Ime(_) if columns => Some(Command::Ignore),
        Event::Paste(text) if columns => Some(if text.is_empty() {
            Command::Ignore
        } else {
            Command::Columns(ColumnEdit::Insert(text))
        }),
        Event::Copy if columns => Some(Command::Copy),
        Event::Cut if columns => Some(Command::Columns(ColumnEdit::Cut)),
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            if (*key == Key::Z
                && modifiers.matches_logically(Modifiers::SHIFT | Modifiers::COMMAND))
                || (*key == Key::Y && modifiers.matches_logically(Modifiers::COMMAND))
            {
                return Some(Command::Restore { redo: true });
            }
            if *key == Key::Z && modifiers.matches_logically(Modifiers::COMMAND) {
                return Some(Command::Restore { redo: false });
            }
            if columns {
                match key {
                    Key::Escape => return Some(Command::Escape),
                    Key::Backspace => return Some(Command::Columns(ColumnEdit::Backspace)),
                    Key::Delete => return Some(Command::Columns(ColumnEdit::Delete)),
                    Key::Enter if modifiers.matches_logically(Modifiers::NONE) => {
                        return Some(Command::Columns(ColumnEdit::Insert("\n")));
                    }
                    Key::ArrowUp
                    | Key::ArrowDown
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown => return Some(Command::Collapse),
                    Key::A if modifiers.command => return Some(Command::Collapse),
                    Key::H
                    | Key::K
                    | Key::U
                    | Key::W
                    | Key::N
                    | Key::P
                    | Key::B
                    | Key::F
                    | Key::E
                    | Key::A
                        if modifiers.ctrl =>
                    {
                        return Some(Command::Collapse);
                    }
                    Key::Tab if modifiers.ctrl || modifiers.alt || modifiers.command => {
                        return Some(Command::Collapse);
                    }
                    _ => {}
                }
            }
            if !modifiers.ctrl && !modifiers.alt && !modifiers.command {
                let action = match key {
                    Key::Tab => Action::Tab {
                        backwards: modifiers.shift,
                    },
                    Key::Enter if !modifiers.shift => Action::Enter,
                    Key::Backspace if !modifiers.shift => Action::Backspace,
                    _ => return None,
                };
                return Some(Command::Indent(action));
            }
            None
        }
        _ => None,
    }
}

impl SourceEdit<'_, '_> {
    fn flush(&mut self, app: &mut EditorApp, pending: Vec<Event>) -> bool {
        let ctx = self.ui.ctx().clone();
        ctx.input_mut(|i| i.events = pending);
        let mut child = self
            .ui
            .new_child(egui::UiBuilder::new().max_rect(self.ui.available_rect_before_wrap()));
        let layer = child.layer_id();
        let first = ctx.graphics_mut(|g| g.entry(layer).next_idx());
        let changed = SourceEdit {
            ui: &mut child,
            width: self.width,
            layouter: self.layouter,
        }
        .widget(app)
        .response
        .changed();
        ctx.graphics_mut(|g| {
            let list = g.entry(layer);
            let end = list.next_idx();
            for index in first.0..end.0 {
                list.reset_shape(egui::layers::ShapeIdx(index));
            }
        });
        ctx.input_mut(|i| i.events.clear());
        changed
    }

    fn widget(&mut self, app: &mut EditorApp) -> egui::text_edit::TextEditOutput {
        let ui = &mut *self.ui;
        let ctx = ui.ctx().clone();
        let id = app.editor_id();
        let time = ctx.input(|i| i.time);
        let focused = ctx.memory(|m| m.has_focus(id));
        let before = focused.then(|| {
            app.source_cursor(&ctx).unwrap_or_else(|| {
                CCursorRange::one(egui::text::CCursor::new(app.buffer.chars().count()))
            })
        });
        if let Some(cursor) = before {
            app.feed_source_history(time, cursor, None);
        }
        let columns = app.columns.is_some();
        let style = columns.then(|| ui.style().clone());
        let background = columns.then(|| ui.painter().add(egui::Shape::Noop));
        if columns {
            ui.visuals_mut().selection.bg_fill = egui::Color32::TRANSPARENT;
            ui.visuals_mut().text_cursor.stroke = egui::Stroke::NONE;
        }
        let mut output = focus_addon_support::ui_theme::multiline(&mut app.buffer)
            .id(id)
            .font(egui::TextStyle::Monospace)
            .desired_width(self.width)
            .desired_rows(1)
            .code_editor()
            .event_filter(egui::EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: columns,
            })
            .frame(egui::Frame::NONE)
            .layouter(self.layouter)
            .show(ui);
        // The source history owns undo across both ordinary and rectangular edits.
        output.state.clear_undoer();
        if let Some(style) = style {
            ui.set_style(style);
        }
        if let Some(columns) = &app.columns {
            let cursor = Some(columns.primary());
            output.cursor_range = cursor;
            output.state.cursor.set_char_range(cursor);
            if output.response.has_focus() {
                columns.paint(ui, &output, background.unwrap());
            }
        }
        output.state.clone().store(&ctx, id);
        if let Some(cursor) = output.cursor_range {
            app.feed_source_history(time, cursor, before);
        }
        output
    }
}
