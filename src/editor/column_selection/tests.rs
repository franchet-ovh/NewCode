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
                egui::CentralPanel::default().show(root, |ui| self.app.text_view(ui, &self.ctx));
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
