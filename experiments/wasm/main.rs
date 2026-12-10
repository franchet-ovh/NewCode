#![cfg(target_arch = "wasm32")]

#[path = "../../src/source_view.rs"]
mod source_view;

use eframe::egui::{self, Color32, TextStyle};
use source_view::{SourceGutter, source_widget};
use wasm_bindgen::prelude::*;

const SAMPLE: &str = include_str!("sample.txt");
const BACKGROUND: Color32 = Color32::from_rgb(0xfc, 0xfd, 0xfe);
const TEXT: Color32 = Color32::from_rgb(0x26, 0x37, 0x46);
const GUTTER: Color32 = Color32::from_rgb(0x91, 0xa2, 0xae);
const LINE_HEIGHT: f32 = 21.0;

#[wasm_bindgen]
pub async fn start(canvas: web_sys::HtmlCanvasElement) -> Result<(), JsValue> {
    eframe::WebRunner::new()
        .start(
            canvas,
            eframe::WebOptions {
                renderer: eframe::Renderer::Glow,
                webgl_context_option: eframe::WebGlContextOption::WebGl2,
                ..Default::default()
            },
            Box::new(|cc| {
                cc.egui_ctx.set_theme(egui::Theme::Light);
                cc.egui_ctx.style_mut_of(egui::Theme::Light, |style| {
                    style
                        .text_styles
                        .insert(TextStyle::Monospace, egui::FontId::monospace(12.0));
                    style.visuals.override_text_color = Some(TEXT);
                    style.visuals.selection.bg_fill = Color32::from_rgb(0xdc, 0xe8, 0xf1);
                    style.visuals.text_cursor.blink = false;
                });
                Ok(Box::new(Demo {
                    buffer: SAMPLE.to_owned(),
                }))
            }),
        )
        .await
}

struct Demo {
    buffer: String,
}

impl eframe::App for Demo {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BACKGROUND))
            .show(ui, |ui| {
                let id = egui::Id::new("wasm_sample");
                let viewport_width = ui.available_width();
                egui::ScrollArea::both()
                    .id_salt(id.with("source_scroll"))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(15.0);
                        let gutter = SourceGutter::new(
                            ui,
                            self.buffer.split('\n').count(),
                            42.0,
                            8.0,
                            LINE_HEIGHT,
                        );
                        let width = gutter.source_width(viewport_width);
                        let mut layouter =
                            |ui: &egui::Ui, text: &dyn egui::TextBuffer, _width: f32| {
                                let mut job = egui::text::LayoutJob::single_section(
                                    text.as_str().to_owned(),
                                    egui::TextFormat {
                                        font_id: TextStyle::Monospace.resolve(ui.style()),
                                        color: TEXT,
                                        line_height: Some(LINE_HEIGHT),
                                        ..Default::default()
                                    },
                                );
                                job.first_row_min_height = LINE_HEIGHT;
                                ui.fonts_mut(|fonts| fonts.layout_job(job))
                            };
                        let text_height = layouter(ui, &self.buffer, width).size().y;
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = gutter.gap;
                            let rect = gutter.reserve(ui, id, text_height);
                            ui.set_clip_rect(gutter.source_clip());
                            let edit = source_widget(&mut self.buffer, id, width)
                                .layouter(&mut layouter)
                                .show(ui);
                            ui.set_clip_rect(gutter.viewport_clip);
                            gutter.paint(ui, rect, &edit, &self.buffer, BACKGROUND, GUTTER);
                        });
                        ui.add_space(24.0);
                    });
            });
    }
}
