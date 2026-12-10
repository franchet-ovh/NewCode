//! Text widget and line number gutter shared by the editor and the WASM experiment.

use eframe::egui::{self, Color32, TextStyle, text::CCursor};

pub(crate) fn source_widget(buffer: &mut String, id: egui::Id, width: f32) -> egui::TextEdit<'_> {
    egui::TextEdit::multiline(buffer)
        .margin(egui::Margin::symmetric(10, 8))
        .id(id)
        .font(TextStyle::Monospace)
        .desired_width(width)
        .desired_rows(1)
        .code_editor()
        .frame(egui::Frame::NONE)
}

pub(crate) struct SourceGutter {
    width: f32,
    pub(crate) gap: f32,
    line_height: f32,
    pub(crate) viewport_clip: egui::Rect,
}

impl SourceGutter {
    pub(crate) fn new(
        ui: &mut egui::Ui,
        line_count: usize,
        min_width: f32,
        gap: f32,
        line_height: f32,
    ) -> Self {
        let font = TextStyle::Monospace.resolve(ui.style());
        let digit_width = ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap("0".into(), font, Color32::PLACEHOLDER)
                .size()
                .x
        });
        Self {
            width: min_width.max(digit_width * line_count.to_string().len() as f32 + 24.0),
            gap,
            line_height,
            viewport_clip: ui.clip_rect(),
        }
    }

    pub(crate) fn horizontal_offset(&self) -> f32 {
        self.width + self.gap
    }

    pub(crate) fn source_width(&self, viewport_width: f32) -> f32 {
        (viewport_width - self.horizontal_offset()).max(1.0)
    }

    pub(crate) fn source_clip(&self) -> egui::Rect {
        egui::Rect::from_min_max(
            egui::pos2(
                self.viewport_clip.left() + self.horizontal_offset(),
                self.viewport_clip.top(),
            ),
            self.viewport_clip.max,
        )
    }

    pub(crate) fn reserve(&self, ui: &mut egui::Ui, id: egui::Id, text_height: f32) -> egui::Rect {
        let (allocated, _) = ui.allocate_exact_size(
            egui::vec2(self.width, text_height + self.line_height),
            egui::Sense::hover(),
        );
        // Keep the gutter at the viewport's left edge during horizontal scrolling.
        let rect = egui::Rect::from_min_size(
            egui::pos2(self.viewport_clip.left(), allocated.top()),
            allocated.size(),
        );
        ui.interact(rect, id.with("gutter"), egui::Sense::hover());
        rect
    }

    pub(crate) fn paint(
        &self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        edit: &egui::text_edit::TextEditOutput,
        buffer: &str,
        background: Color32,
        foreground: Color32,
    ) {
        let painter = ui
            .painter()
            .with_clip_rect(self.viewport_clip.intersect(rect));
        painter.rect_filled(rect, 0.0, background);
        let font = TextStyle::Monospace.resolve(ui.style());
        let mut char_offset = 0;
        for (index, line) in buffer.split('\n').enumerate() {
            let line_rect = edit.galley.pos_from_cursor(CCursor::new(char_offset));
            let line_y = edit.galley_pos.y + line_rect.top();
            if line_y + self.line_height >= self.viewport_clip.top()
                && line_y <= self.viewport_clip.bottom()
            {
                let mut job = egui::text::LayoutJob::single_section(
                    (index + 1).to_string(),
                    egui::TextFormat {
                        font_id: font.clone(),
                        color: foreground,
                        line_height: Some(self.line_height),
                        ..Default::default()
                    },
                );
                job.first_row_min_height = self.line_height;
                let number = ui.fonts_mut(|fonts| fonts.layout_job(job));
                painter.galley(
                    egui::pos2(rect.right() - 12.0 - number.size().x, line_y),
                    number,
                    foreground,
                );
            }
            char_offset += line.chars().count() + 1;
        }
    }
}
