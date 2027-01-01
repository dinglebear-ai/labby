use super::time_left;

#[test]
fn the_time_left_is_rounded_and_never_nothing() {
    for (seconds, said) in [
        (-5, "1 minute"),
        (59, "1 minute"),
        (600, "10 minutes"),
        (3_599, "1 hour"),
        (7_100, "2 hours"),
        (86_399, "1 day"),
        (604_799, "7 days"),
        (31_536_000, "365 days"),
    ] {
        assert_eq!(time_left(seconds), said, "{seconds}");
    }
}
