//! Read-only image tabs and the shared native/browser canvas.
use super::EditorApp;
use eframe::egui;
use image::{ImageDecoder, ImageFormat, ImageReader};
use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{Cursor, Read},
    path::Path,
    sync::mpsc,
};

const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Svg,
    Raster(ImageFormat),
}

impl Format {
    pub(super) fn for_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "svg" => Some(Self::Svg),
            "png" => Some(Self::Raster(ImageFormat::Png)),
            "jpg" | "jpeg" => Some(Self::Raster(ImageFormat::Jpeg)),
            "gif" => Some(Self::Raster(ImageFormat::Gif)),
            "webp" => Some(Self::Raster(ImageFormat::WebP)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Transform {
    zoom: f32,
    offset: egui::Vec2,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            offset: egui::Vec2::ZERO,
        }
    }
}

impl Transform {
    fn zoom_at(&mut self, factor: f32, anchor: egui::Vec2) {
        let zoom = (self.zoom * factor).clamp(0.1, 32.0);
        self.offset = anchor + (self.offset - anchor) * (zoom / self.zoom);
        self.zoom = zoom;
    }
}

struct Tab {
    format: Format,
    transform: Transform,
}

type Decoded = Result<egui::ColorImage, String>;
type ImageKey = (egui::Id, u32);
type Displayed = (ImageKey, Result<egui::TextureHandle, String>);

struct Loading {
    // Invalidating this key lets the worker finish without publishing its result.
    key: Option<ImageKey>,
    result: mpsc::Receiver<Decoded>,
}

#[derive(Default)]
pub(super) struct Images {
    tabs: HashMap<egui::Id, Tab>,
    loading: Option<Loading>,
    displayed: Option<Displayed>,
}

impl Images {
    pub(super) fn register(&mut self, id: egui::Id, format: Format) {
        self.tabs.entry(id).or_insert(Tab {
            format,
            transform: Transform::default(),
        });
    }

    pub(super) fn format(&self, id: egui::Id) -> Option<Format> {
        self.tabs.get(&id).map(|tab| tab.format)
    }

    pub(super) fn forget(&mut self, id: egui::Id) {
        self.tabs.remove(&id);
        if let Some(loading) = &mut self.loading
            && loading.key.is_some_and(|(loading_id, _)| loading_id == id)
        {
            loading.key = None;
        }
        if self
            .displayed
            .as_ref()
            .is_some_and(|((displayed, _), _)| *displayed == id)
        {
            self.displayed = None;
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.displayed = None;
        if let Some(loading) = &mut self.loading {
            loading.key = None;
        }
    }

    fn poll(&mut self, key: ImageKey, ctx: &egui::Context) {
        if let Some(loading) = &self.loading {
            let result = match loading.result.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Disconnected) => Err("Image decoder stopped.".into()),
                Err(mpsc::TryRecvError::Empty) => return,
            };
            if loading.key == Some(key) {
                self.displayed = Some((
                    key,
                    result.map(|image| {
                        ctx.load_texture("image document", image, egui::TextureOptions::LINEAR)
                    }),
                ));
            }
            self.loading = None;
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, path: &Path, id: egui::Id) {
        let max_side = ui.input(|input| input.max_texture_side.clamp(1, MAX_SIDE as usize)) as u32;
        let key = (id, max_side);
        self.poll(key, ui.ctx());
        if let Some((displayed, result)) = &self.displayed
            && *displayed == key
        {
            match result {
                Ok(texture) => canvas(ui, texture, &mut self.tabs.get_mut(&id).unwrap().transform),
                Err(message) => {
                    ui.label(message);
                }
            }
            return;
        }

        if self.loading.is_none() {
            let (send, result) = mpsc::channel();
            let ctx = ui.ctx().clone();
            let path = path.to_path_buf();
            let format = self.tabs[&id].format;
            match std::thread::Builder::new()
                .name("image-decode".into())
                .spawn(move || {
                    let _ = send.send(decode(&path, format, max_side));
                    ctx.request_repaint();
                }) {
                Ok(_) => {
                    self.loading = Some(Loading {
                        key: Some(key),
                        result,
                    })
                }
                Err(error) => {
                    self.displayed =
                        Some((key, Err(format!("Could not start image decoder: {error}"))))
                }
            }
        }
        // Poll while loading as well, including if a worker unexpectedly exits.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        ui.label("Loading image…");
    }
}

impl EditorApp {
    pub(super) fn is_image_tab(&self, path: &Path) -> bool {
        self.document_ids
            .get(path)
            .is_some_and(|id| self.images.format(*id).is_some())
    }

    pub(super) fn text_document_active(&self) -> bool {
        self.document_active()
            && self
                .active_file
                .as_deref()
                .is_some_and(|path| !self.is_image_tab(path))
    }

    pub(super) fn restore_image_tabs(&mut self) {
        self.images.invalidate();
        self.images.tabs.clear();
        if self.addons.image_viewer_enabled() {
            for (path, id) in &self.document_ids {
                if let Some(format) = Format::for_path(path) {
                    self.images.register(*id, format);
                }
            }
        }
    }

    pub(super) fn image_document(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(path) = self
            .active_file
            .as_deref()
            .filter(|path| self.is_image_tab(path))
        else {
            return false;
        };
        if self.addons.image_viewer_enabled() {
            self.images.show(ui, path, self.document_ids[path]);
        } else {
            self.images.invalidate();
            ui.label("Image unavailable. Enable the Images add-on to view it.");
        }
        true
    }
}

fn decode(path: &Path, format: Format, max_side: u32) -> Decoded {
    let byte_limit = match format {
        Format::Svg => super::document_preview::MAX_SVG_BYTES as u64,
        Format::Raster(_) => MAX_BYTES,
    };
    let read = |error| format!("Could not read image: {error}");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A named pipe with an image extension must not stall the decoder.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(read)?;
    let metadata = file.metadata().map_err(read)?;
    if !metadata.is_file() {
        return Err("The image must be a regular file.".into());
    }
    let too_large = || {
        format!(
            "Image exceeds the {} MiB file limit.",
            byte_limit / (1024 * 1024)
        )
    };
    if metadata.len() > byte_limit {
        return Err(too_large());
    }
    let mut data = Vec::new();
    file.take(byte_limit + 1)
        .read_to_end(&mut data)
        .map_err(read)?;
    if data.len() as u64 > byte_limit {
        return Err(too_large());
    }
    match format {
        Format::Svg => {
            let source =
                std::str::from_utf8(&data).map_err(|error| format!("Invalid SVG: {error}"))?;
            super::document_preview::rasterize_svg(source, max_side)
        }
        Format::Raster(format) => decode_raster(data, format, max_side),
    }
}

fn decode_raster(data: Vec<u8>, format: ImageFormat, max_side: u32) -> Decoded {
    let error = |error| format!("Could not decode image: {error}");
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(error)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > u64::from(MAX_PIXELS) {
        return Err("Image dimensions exceed the supported pixel limit.".into());
    }
    // The GIF and WebP decoders' still-image API returns the first frame.
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(error)?;
    if width.max(height) > max_side {
        image = image.resize(max_side, max_side, image::imageops::FilterType::Triangle);
    }
    let rgba = image.into_rgba8();
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

fn canvas(ui: &mut egui::Ui, texture: &egui::TextureHandle, transform: &mut Transform) {
    ui.horizontal(|ui| {
        if ui.button("Fit").clicked() {
            *transform = Transform::default();
        }
        ui.label(format!("{:.0}% of fit", transform.zoom * 100.0));
    });
    let (rect, response) = ui.allocate_exact_size(
        ui.available_size().max(egui::Vec2::ZERO),
        egui::Sense::drag(),
    );
    if !rect.is_positive() {
        return;
    }
    if response.dragged() {
        transform.offset += response.drag_delta();
    }
    if response.hovered() {
        let (scroll, pinch) = ui.input(|input| (input.smooth_scroll_delta.y, input.zoom_delta()));
        if let Some(pointer) = response.hover_pos() {
            transform.zoom_at(pinch * (scroll * 0.006).exp(), pointer - rect.center());
        }
    }
    response.on_hover_and_drag_cursor(egui::CursorIcon::Grab);
    let original = texture.size_vec2();
    let fit = (rect.width() / original.x).min(rect.height() / original.y);
    let image = egui::Rect::from_center_size(
        rect.center() + transform.offset,
        original * (fit * transform.zoom),
    );
    ui.painter().with_clip_rect(rect).image(
        texture.id(),
        image,
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

#[cfg(test)]
mod tests;
