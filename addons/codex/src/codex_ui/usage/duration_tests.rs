use super::duration_label;

#[test]
fn formats_minutes_hours_and_days_at_boundaries() {
    for (minutes, expected) in [
        (0, "0 min"),
        (119, "119 min"),
        (120, "120 min"),
        (121, "2h 01m"),
        (300, "5h 00m"),
        (1440, "24h 00m"),
        (1441, "1d 0:01"),
        (1590, "1d 2:30"),
        (10080, "7d 0:00"),
    ] {
        assert_eq!(duration_label(minutes), expected);
    }
}
