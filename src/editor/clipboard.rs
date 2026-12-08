//! Clipboard commands for the active document.
use super::EditorApp;
use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
};
impl EditorApp {
    pub(super) fn copy_selection(&mut self, ctx: &egui::Context) {
        log::debug!("Copy selection requested");
        let selection = if let Some(columns) = &self.columns {
            columns.copied_text(&self.buffer)
        } else {
            self.source_cursor(ctx)
                .filter(|range| !range.is_empty())
                .map(|range| range.slice_str(&self.buffer).to_owned())
        };
        let Some(copied) = selection else {
            self.status = "Select text in the editor to copy".into();
            return;
        };
        ctx.copy_text(copied);
        self.status = "Copied selection".into();
    }

    pub(super) fn paste_from_clipboard(&mut self, ctx: &egui::Context) {
        log::debug!("Clipboard paste requested");
        ctx.memory_mut(|memory| memory.request_focus(self.editor_id()));
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        self.status = "Paste requested".into();
    }

    pub(super) fn select_all(&mut self, ctx: &egui::Context) {
        let id = self.editor_id();
        self.clear_columns();
        self.set_source_cursor(
            ctx,
            CCursorRange::two(CCursor::new(0), CCursor::new(self.buffer.chars().count())),
        );
        ctx.memory_mut(|memory| memory.request_focus(id));
    }
}
