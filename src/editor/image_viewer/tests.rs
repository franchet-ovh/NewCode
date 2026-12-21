use super::*;
use image::{DynamicImage, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
use std::fs;

#[test]
fn decodes_supported_formats_and_first_animation_frames() {
    let dir = tempfile::tempdir().unwrap();
    let red = RgbaImage::from_pixel(8, 4, Rgba([255, 0, 0, 255]));
    for (name, format) in [
        ("picture.PNG", ImageFormat::Png),
        ("picture.JpEg", ImageFormat::Jpeg),
        ("picture.WeBP", ImageFormat::WebP),
    ] {
        let path = dir.path().join(name);
        DynamicImage::ImageRgba8(red.clone())
            .save_with_format(&path, format)
            .unwrap();
        let image = decode(&path, Format::for_path(&path).unwrap(), 4).unwrap();
        assert_eq!(image.size, [4, 2]);
        assert!(image.pixels[0].r() > 245);
    }

    let path = dir.path().join("picture.GIF");
    GifEncoder::new(fs::File::create(&path).unwrap())
        .encode_frames([
            Frame::new(red),
            Frame::new(RgbaImage::from_pixel(8, 4, Rgba([0, 0, 255, 255]))),
        ])
        .unwrap();
    let image = decode(&path, Format::for_path(&path).unwrap(), MAX_SIDE).unwrap();
    assert_eq!(image.size, [8, 4]);
    assert_eq!(image.pixels[0], egui::Color32::RED);

    let path = dir.path().join("animated.webp");
    fs::write(&path, include_bytes!("animated.webp")).unwrap();
    let image = decode(&path, Format::for_path(&path).unwrap(), MAX_SIDE).unwrap();
    assert_eq!(image.size, [8, 4]);
    assert_eq!(image.pixels[0], egui::Color32::RED);

    let path = dir.path().join("picture.SvG");
    fs::write(&path, r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4" fill="red"/></svg>"#).unwrap();
    let image = decode(&path, Format::for_path(&path).unwrap(), 32).unwrap();
    assert_eq!(image.size, [32, 16]);
    assert_eq!(image.pixels[0], egui::Color32::RED);
}

#[test]
fn rejects_corrupt_files_and_size_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.gif");
    let format = Format::for_path(&path).unwrap();
    fs::write(&path, "broken").unwrap();
    assert!(decode(&path, format, MAX_SIDE).is_err());
    // A logical GIF canvas wider than the decoder limit, with no frame data.
    fs::write(&path, b"GIF89a\x01\x10\x02\x00\x00\x00\x00\x3b").unwrap();
    assert!(decode(&path, format, MAX_SIDE).is_err());
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_BYTES + 1).unwrap();
    assert!(
        decode(&path, format, MAX_SIDE)
            .unwrap_err()
            .contains("file limit")
    );
}

#[test]
fn image_tabs_protect_drafts_pin_restore_and_survive_disabling() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.PNG");
    let other = dir.path().join("second.webp");
    let source = dir.path().join("draft.txt");
    fs::write(&path, [0xff]).unwrap();
    fs::write(&other, [0xff]).unwrap();
    fs::write(&source, "on disk").unwrap();

    let mut app = super::super::tests::test_app();
    app.active_file = Some(source.clone());
    app.open_files = vec![source.clone()];
    app.buffer = "draft".into();
    assert!(!app.preview_file(path.clone()));
    assert_eq!(app.buffer, "draft");

    crate::addons::tests::add_image_viewer(&mut app.addons);
    assert!(app.preview_file(path.clone()));
    let discarded = app.editor_id();
    assert!(app.preview_file(other.clone()));
    assert!(app.images.format(discarded).is_none());
    assert!(app.preview_file(path.clone()));
    app.keep_preview(&path);
    assert!(app.preview_file(other.clone()));
    assert!(app.open_files.contains(&path));
    assert_eq!(app.unsaved_files[&source], "draft");
    assert!(!app.text_document_active());
    assert!(!app.save_document(&path));
    assert_eq!(fs::read(&path).unwrap(), [0xff]);
    assert!(app.activate_file(source.clone()));
    assert_eq!(app.buffer, "draft");
    assert!(app.dirty);

    let settings = crate::settings::Settings {
        open_files: vec![source, path.clone()],
        active_file: Some(path.clone()),
        ..Default::default()
    };
    let (files, active, buffer) = super::super::restore_open_files(&settings, true);
    assert!(files.contains(&path));
    assert_eq!(active.as_ref(), Some(&path));
    assert!(buffer.is_empty());
    assert!(app.activate_file(path.clone()));
    app.addons.suppressed.push("images".into());
    app.addons
        .apply_settings(&Default::default(), &Default::default());
    let ctx = egui::Context::default();
    let _ = crate::test_frame(&ctx, Default::default(), |ui| {
        assert!(app.image_document(ui));
        assert!(app.images.loading.is_none());
    });
    assert!(app.open_files.contains(&path));
    assert!(!app.text_document_active());
    app.close_file(path.clone());
    assert!(!app.open_files.contains(&path));
    assert!(app.unsaved_files.values().any(|text| text == "draft") || app.buffer == "draft");
}

#[test]
fn stale_decode_cannot_replace_the_active_image() {
    let ctx = egui::Context::default();
    let mut images = Images::default();
    let old = egui::Id::new("old");
    let current = egui::Id::new("current");
    for (active, invalidate) in [(current, false), (old, true)] {
        let (send, result) = mpsc::channel();
        images.loading = Some(Loading {
            key: Some((old, MAX_SIDE)),
            result,
        });
        if invalidate {
            images.invalidate();
        }
        send.send(Ok(egui::ColorImage::filled([1, 1], egui::Color32::RED)))
            .unwrap();
        images.poll((active, MAX_SIDE), &ctx);
        assert!(images.loading.is_none());
        assert!(images.displayed.is_none());
    }
}

#[test]
fn zoom_preserves_the_point_under_the_pointer() {
    let mut transform = Transform {
        zoom: 1.0,
        offset: egui::vec2(20.0, -30.0),
    };
    let pointer = egui::vec2(50.0, 60.0);
    let point = pointer - transform.offset;
    transform.zoom_at(2.0, pointer);
    assert_eq!(transform.offset + point * transform.zoom, pointer);
}
