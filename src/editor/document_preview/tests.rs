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
