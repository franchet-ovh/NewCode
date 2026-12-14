use super::*;
#[test]
fn jitter_stays_within_one_second_bounds_and_varies() {
    let intervals: Vec<_> = (0..32).map(|_| poll_interval()).collect();
    assert!(
        intervals
            .iter()
            .all(|d| (Duration::from_millis(800)..=Duration::from_millis(1200)).contains(d))
    );
    assert!(intervals.iter().any(|d| d != &intervals[0]));
}
