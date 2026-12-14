use super::*;

#[test]
fn presentation_repaints_do_not_resubmit_input_but_events_and_view_changes_do() {
    let mut tracker = InputTracker::default();
    let mut input = Input {
        size: [1200.0, 800.0],
        pixels_per_point: 1.0,
        focused: true,
        events: vec![],
        epoch: Some(2),
        is_mac: false,
    };
    assert!(tracker.changed(&input));
    assert!(!tracker.changed(&input));
    input.events.push(egui::Event::Text("a".into()));
    assert!(tracker.changed(&input));
    assert!(tracker.changed(&input)); // Repeated text must not be deduplicated.
    input.events.clear();
    assert!(!tracker.changed(&input));
    input.size[0] = 1000.0;
    assert!(tracker.changed(&input));
    input.pixels_per_point = 2.0;
    assert!(tracker.changed(&input));
    input.focused = false;
    assert!(tracker.changed(&input));
    input.epoch = Some(3);
    assert!(tracker.changed(&input));
    input.epoch = None;
    assert!(tracker.changed(&input));
    assert!(!tracker.changed(&input));
}
