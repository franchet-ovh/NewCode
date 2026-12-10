use super::EditorApp;
use crate::{
    assistant_ui::content::{CommonMarkCache, markdown_body},
    ui_theme::{self as theme, Icon},
};
use eframe::egui;
use resvg::{tiny_skia, usvg};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, LazyLock, mpsc},
};

const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
const MAX_RASTER_SIDE: u32 = 4096;
const MAX_RASTER_PIXELS: u32 = 4_194_304;
const MIN_ZOOM_STEP: i32 = -4;
const MAX_ZOOM_STEP: i32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Markdown,
    Svg,
}

impl Format {
    fn for_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("svg") {
            Some(Self::Svg)
        } else if extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        {
            Some(Self::Markdown)
        } else {
            None
        }
    }
}

struct View {
    ui_id: egui::Id,
    format: Format,
    preview: bool,
    zoom_step: i32,
}

impl View {
    fn new(id: egui::Id, format: Format) -> Self {
        Self {
            ui_id: id.with("document_preview"),
            format,
            preview: format == Format::Svg,
            zoom_step: 0,
        }
    }
}

#[derive(Default)]
pub(super) struct Previews {
    views: HashMap<egui::Id, View>,
    markdown: CommonMarkCache,
    svg: SvgPreview,
}

impl Previews {
    pub(super) fn forget(&mut self, id: egui::Id) {
        self.views.remove(&id);
        self.invalidate_raster(id);
    }

    pub(super) fn reload(&mut self, old_id: egui::Id, new_id: egui::Id) {
        if let Some(view) = self.views.remove(&old_id) {
            self.views.insert(new_id, view);
        }
        self.invalidate_raster(old_id);
    }

    fn invalidate_raster(&mut self, id: egui::Id) {
        if self
            .svg
            .displayed
            .as_ref()
            .is_some_and(|(key, _)| key.id == id)
        {
            self.svg.displayed = None;
        }
    }

    pub(super) fn clear(&mut self) {
        self.views.clear();
        self.svg.displayed = None;
    }
}

impl EditorApp {
    /// Returns true when the preview occupies the document panel.
    pub(super) fn document_preview(&mut self, ui: &mut egui::Ui, opened_find: bool) -> bool {
        let Some(format) = self.active_file.as_deref().and_then(Format::for_path) else {
            return false;
        };
        let id = self.editor_id();
        let previews = &mut self.document_previews;
        let view = previews
            .views
            .entry(id)
            .or_insert_with(|| View::new(id, format));
        if view.format != format {
            *view = View::new(id, format);
        }
        let find_focused =
            ui.memory(|memory| memory.has_focus(egui::Id::new("find_in_file_query")));
        if opened_find || find_focused || self.pending_editor_cursor.is_some() {
            view.preview = false;
        }

        let mut fit = false;
        ui.scope_builder(egui::UiBuilder::new().id(view.ui_id), |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (icon, label) = if view.preview {
                            (Icon::Source, "Show source")
                        } else {
                            (Icon::Preview, "Show preview")
                        };
                        if theme::icon_button(ui, icon, label).clicked() {
                            view.preview = !view.preview;
                        }
                        if view.preview && format == Format::Svg {
                            fit = zoom_controls(ui, view);
                        }
                    });
                });
            if view.preview {
                match format {
                    Format::Markdown => {
                        egui::ScrollArea::both()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Frame::new().inner_margin(12).show(ui, |ui| {
                                    markdown_body(ui, &mut previews.markdown, &self.buffer);
                                });
                            });
                    }
                    Format::Svg => {
                        previews.svg.show(ui, id, &self.buffer, view.zoom_step, fit);
                    }
                }
            }
        });
        view.preview
    }
}

fn zoom_controls(ui: &mut egui::Ui, view: &mut View) -> bool {
    if ui
        .add_enabled(
            view.zoom_step > MIN_ZOOM_STEP,
            egui::Button::new("Zoom out"),
        )
        .clicked()
    {
        view.zoom_step -= 1;
    }
    if ui
        .add_enabled(view.zoom_step < MAX_ZOOM_STEP, egui::Button::new("Zoom in"))
        .clicked()
    {
        view.zoom_step += 1;
    }
    let fit = ui
        .button("Fit")
        .on_hover_text("Fit drawing to panel")
        .clicked();
    if fit {
        view.zoom_step = 0;
    }
    ui.label(format!(
        "{:.0}% of fit",
        100.0 * zoom_factor(view.zoom_step)
    ));
    fit
}

fn zoom_factor(step: i32) -> f32 {
    1.25_f32.powi(step)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scale {
    width_px: u32,
    height_px: u32,
    zoom_step: i32,
}

struct RenderKey {
    id: egui::Id,
    source: String,
    scale: Scale,
}

impl RenderKey {
    fn matches(&self, id: egui::Id, source: &str, scale: Scale) -> bool {
        self.id == id && self.scale == scale && self.source == source
    }
}

struct Drawing {
    image: egui::ColorImage,
    size_px: egui::Vec2,
}

struct Raster {
    texture: egui::TextureHandle,
    size_px: egui::Vec2,
}

type RenderResult = (RenderKey, Result<Drawing, String>);

#[derive(Default)]
struct SvgPreview {
    pending: Option<mpsc::Receiver<RenderResult>>,
    displayed: Option<(RenderKey, Result<Raster, String>)>,
}

impl SvgPreview {
    fn show(&mut self, ui: &mut egui::Ui, id: egui::Id, source: &str, zoom_step: i32, fit: bool) {
        let pixels_per_point = ui.pixels_per_point();
        let panel = (ui.available_size() - egui::Vec2::splat(1.0)) * pixels_per_point;
        let scale = Scale {
            width_px: panel.x.max(1.0) as u32,
            height_px: panel.y.max(1.0) as u32,
            zoom_step,
        };
        let mut scroll = egui::ScrollArea::both()
            .id_salt("drawing")
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource::ALL);
        if fit {
            scroll = scroll.scroll_offset(egui::Vec2::ZERO);
        }
        if source.len() > MAX_SVG_BYTES {
            self.displayed = None;
            ui.label("SVG preview is limited to 2 MiB of source.");
            return;
        }

        self.poll(ui.ctx(), id, source, scale);
        if let Some((key, result)) = &self.displayed
            && key.matches(id, source, scale)
        {
            match result {
                Ok(raster) => {
                    let size = raster.size_px / pixels_per_point;
                    scroll.show(ui, |ui| {
                        ui.image((raster.texture.id(), size));
                    });
                }
                Err(error) => {
                    ui.label(error);
                }
            }
            return;
        }
        self.displayed = None;

        if self.pending.is_none() {
            let key = RenderKey {
                id,
                source: source.to_owned(),
                scale,
            };
            let (send, receive) = mpsc::channel();
            let context = ui.ctx().clone();
            let worker = std::thread::Builder::new()
                .name("svg-preview".into())
                .spawn(move || {
                    let drawing = std::panic::catch_unwind(|| render_svg(&key.source, key.scale))
                        .unwrap_or_else(|_| Err("The SVG renderer stopped unexpectedly.".into()));
                    let _ = send.send((key, drawing));
                    context.request_repaint();
                });
            match worker {
                Ok(_) => self.pending = Some(receive),
                Err(error) => {
                    ui.label(format!("Could not start SVG preview: {error}"));
                    return;
                }
            }
        }
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Rendering SVG…");
        });
    }

    fn poll(&mut self, ctx: &egui::Context, id: egui::Id, source: &str, scale: Scale) {
        let Some(receiver) = &self.pending else {
            return;
        };
        match receiver.try_recv() {
            Ok((key, result)) => {
                self.pending = None;
                if key.matches(id, source, scale) {
                    self.displayed = Some((
                        key,
                        result.map(|drawing| Raster {
                            texture: ctx.load_texture(
                                "SVG preview",
                                drawing.image,
                                egui::TextureOptions::LINEAR,
                            ),
                            size_px: drawing.size_px,
                        }),
                    ));
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
        }
    }
}

fn embedded_image(data: Arc<Vec<u8>>) -> Option<usvg::ImageKind> {
    use imagesize::ImageType;
    // Bound the decoded image before handing it to resvg. Recursive SVG images
    // are excluded so their rendering cannot multiply these resource limits.
    let size = imagesize::blob_size(&data).ok()?;
    if size.width.max(size.height) > MAX_RASTER_SIDE as usize
        || size.width.saturating_mul(size.height) > MAX_RASTER_PIXELS as usize
    {
        return None;
    }
    match imagesize::image_type(&data).ok()? {
        ImageType::Jpeg => Some(usvg::ImageKind::JPEG(data)),
        ImageType::Png => Some(usvg::ImageKind::PNG(data)),
        ImageType::Gif => Some(usvg::ImageKind::GIF(data)),
        ImageType::Webp => Some(usvg::ImageKind::WEBP(data)),
        _ => None,
    }
}

fn render_svg(source: &str, scale: Scale) -> Result<Drawing, String> {
    if source.len() > MAX_SVG_BYTES {
        return Err("SVG preview is limited to 2 MiB of source.".into());
    }
    static FONTS: LazyLock<usvg::FontdbResolver> = LazyLock::new(usvg::FontdbResolver::system);
    let options = usvg::Options {
        max_depth: 128,
        ..Default::default()
    };
    let resolvers = usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, data, _, _| embedded_image(data)),
            resolve_string: Box::new(|_, _, _| None),
        },
        font: &*FONTS,
    };
    let tree = usvg::Tree::from_str(source, &options, &resolvers)
        .map_err(|error| format!("Could not render SVG: {error}"))?;
    let width = f64::from(tree.size().width());
    let height = f64::from(tree.size().height());
    // Use f64 for size calculations so extreme SVG dimensions cannot overflow the fit.
    let fit = (f64::from(scale.width_px) / width).min(f64::from(scale.height_px) / height);
    let display_scale = fit * f64::from(zoom_factor(scale.zoom_step));
    let display_width = width * display_scale;
    let display_height = height * display_scale;

    let raster_factor = 1.0_f64
        .min(f64::from(MAX_RASTER_SIDE) / display_width.max(display_height))
        .min((f64::from(MAX_RASTER_PIXELS) / (display_width * display_height)).sqrt());
    let raster_width = (display_width * raster_factor).floor().max(1.0) as u32;
    let raster_height = (display_height * raster_factor).floor().max(1.0) as u32;
    let raster_scale = (display_scale * raster_factor) as f32;
    if !raster_scale.is_finite() || raster_scale == 0.0 {
        return Err("SVG dimensions are outside the supported range.".into());
    }
    let mut pixmap = tiny_skia::Pixmap::new(raster_width, raster_height)
        .ok_or("Could not allocate the SVG preview.")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(raster_scale, raster_scale),
        &mut pixmap.as_mut(),
    );
    Ok(Drawing {
        image: egui::ColorImage::from_rgba_premultiplied(
            [raster_width as usize, raster_height as usize],
            pixmap.data(),
        ),
        size_px: egui::vec2(display_width as f32, display_height as f32),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIT: Scale = Scale {
        width_px: 200,
        height_px: 100,
        zoom_step: 0,
    };
    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
        <rect width="40" height="20" fill="red"/>
    </svg>"#;

    #[test]
    fn routes_supported_extensions_case_insensitively() {
        for (path, expected) in [
            ("diagram.SvG", Some(Format::Svg)),
            ("readme.MD", Some(Format::Markdown)),
            ("readme.Markdown", Some(Format::Markdown)),
            ("svg.txt", None),
            ("markdown", None),
        ] {
            assert_eq!(Format::for_path(Path::new(path)), expected);
        }
        assert!(View::new(egui::Id::NULL, Format::Svg).preview);
        assert!(!View::new(egui::Id::NULL, Format::Markdown).preview);
    }

    #[test]
    fn preview_toggle_renders_unsaved_markdown_and_keeps_source() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.md");
        std::fs::write(&path, "# On disk").unwrap();
        let mut app = super::super::tests::test_app();
        assert!(app.open_file(path.clone()));
        let context = egui::Context::default();
        let mut showing = false;
        let mut frame = |app: &mut EditorApp, click: bool| {
            let at = egui::pos2(16.0, 14.0);
            let events = if click {
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            } else {
                vec![egui::Event::PointerMoved(at)]
            };
            let output = crate::test_frame(
                &context,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400., 300.),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| showing = app.document_preview(ui, false),
            );
            (showing, output)
        };

        assert!(!frame(&mut app, false).0);
        app.buffer = "# Unsaved heading".into();
        app.mark_modified();
        let (showing, output) = frame(&mut app, true);
        assert!(showing);
        fn contains_heading(shape: &egui::Shape) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text == "Unsaved heading",
                egui::Shape::Vec(shapes) => shapes.iter().any(contains_heading),
                _ => false,
            }
        }
        assert!(
            output
                .shapes
                .iter()
                .any(|shape| contains_heading(&shape.shape))
        );
        assert!(!frame(&mut app, true).0);
        assert!(app.dirty);
        assert_eq!(app.buffer, "# Unsaved heading");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "# On disk");
    }

    #[test]
    fn svg_fits_and_zoom_rasterization_stays_bounded() {
        let fitted = render_svg(SVG, FIT).unwrap();
        assert_eq!(fitted.size_px, egui::vec2(200., 100.));
        assert_eq!(fitted.image.pixels[0], egui::Color32::RED);

        let huge = SVG.replace("40\"", "400000\"").replace("20\"", "200000\"");
        let scale = Scale {
            width_px: 4096,
            height_px: 4096,
            zoom_step: MAX_ZOOM_STEP,
        };
        let zoomed = render_svg(&huge, scale).unwrap();
        assert!(zoomed.size_px.x > scale.width_px as f32);
        assert_eq!(zoomed.size_px.x / zoomed.size_px.y, 2.);
        let [width, height] = zoomed.image.size;
        assert!(width.max(height) <= MAX_RASTER_SIDE as usize);
        assert!(width * height <= MAX_RASTER_PIXELS as usize);
    }

    #[test]
    fn svg_rejects_malformed_and_oversized_source() {
        assert!(render_svg("<svg", FIT).is_err());
        let oversized = " ".repeat(MAX_SVG_BYTES + 1);
        assert!(matches!(render_svg(&oversized, FIT), Err(error) if error.contains("2 MiB")));
    }

    #[test]
    fn svg_preview_ignores_external_image_references() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("image.svg");
        std::fs::write(&file, SVG).unwrap();
        let source = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
            <image href="{}" width="40" height="20"/>
        </svg>"#,
            file.display()
        );
        let image = render_svg(&source, FIT).unwrap().image;
        assert!(
            image
                .pixels
                .iter()
                .all(|pixel| *pixel == egui::Color32::TRANSPARENT)
        );
    }

    #[test]
    fn svg_worker_discards_results_for_previous_tab_buffer_or_scale() {
        let context = egui::Context::default();
        let id = egui::Id::new("active-svg");
        for (completed_id, completed_source, completed_scale) in [
            (egui::Id::new("inactive-svg"), SVG, FIT),
            (id, "old buffer", FIT),
            (
                id,
                SVG,
                Scale {
                    zoom_step: 1,
                    ..FIT
                },
            ),
        ] {
            let (send, receive) = mpsc::channel();
            send.send((
                RenderKey {
                    id: completed_id,
                    source: completed_source.into(),
                    scale: completed_scale,
                },
                Err("stale render error".into()),
            ))
            .unwrap();
            let mut preview = SvgPreview {
                pending: Some(receive),
                ..Default::default()
            };
            preview.poll(&context, id, SVG, FIT);
            assert!(preview.displayed.is_none());
            assert!(preview.pending.is_none());
        }
    }
}
