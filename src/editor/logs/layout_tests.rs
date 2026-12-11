use super::*;
#[test]
fn log_controls_fit_narrow_and_wide_panels() {
    for width in [320.0, 1000.0] {
        let ctx = egui::Context::default();
        let mut logs = Logs::default();
        let _ = crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 300.0),
                )),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| logs.ui(ui));
                assert!(
                    ctx.globally_used_rect().right() <= width + 1.0,
                    "controls overflow at {width}: {:?}",
                    ctx.globally_used_rect()
                );
            },
        );
    }
}
