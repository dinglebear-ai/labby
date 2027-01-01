use super::*;

const UP: ServerHealth = ServerHealth::Up;
const DOWN: ServerHealth = ServerHealth::Down { reason: "timeout" };
const UNKNOWN: ServerHealth = ServerHealth::Unknown;

fn key() -> ServerKey {
    ("github".into(), None)
}

/// Both clocks run in seconds here, `wall` a million seconds ahead.
fn at(seconds: i64) -> Moment {
    Moment {
        mono: seconds * 1_000,
        wall: (1_000_000 + seconds) * 1_000,
    }
}

fn see(tracker: &mut Tracker, health: ServerHealth, seconds: i64) -> Option<Change> {
    tracker.observe(&key(), health, Duration::ZERO, at(seconds))
}

#[test]
fn an_outage_is_told_once_after_a_minute_and_so_is_the_return() {
    let mut tracker = Tracker::default();
    assert_eq!(see(&mut tracker, UP, 0), None);
    assert_eq!(see(&mut tracker, DOWN, 30), None);
    assert_eq!(see(&mut tracker, DOWN, 60), None);
    assert_eq!(
        see(&mut tracker, DOWN, 90),
        Some(Change::Down {
            reason: "timeout",
            since: at(30).wall
        })
    );
    for later in [120, 3_000, 90_000] {
        assert_eq!(see(&mut tracker, DOWN, later), None);
    }
    assert_eq!(see(&mut tracker, UP, 90_030), None);
    assert_eq!(
        see(&mut tracker, UP, 90_090),
        Some(Change::Up {
            down_since: at(30).wall
        })
    );
    assert_eq!(see(&mut tracker, UP, 90_120), None);
    assert_eq!(tracker.announced_down(), Vec::<(ServerKey, i64)>::new());
}

#[test]
fn a_short_drop_is_not_told() {
    let mut tracker = Tracker::default();
    assert_eq!(see(&mut tracker, DOWN, 0), None);
    assert_eq!(see(&mut tracker, UP, 30), None);
    assert_eq!(see(&mut tracker, UP, 3_000), None);
}

#[test]
fn another_reason_for_the_same_outage_does_not_restart_it() {
    let mut tracker = Tracker::default();
    see(&mut tracker, DOWN, 0);
    let other = ServerHealth::Down { reason: "dns" };
    assert_eq!(
        see(&mut tracker, other, 60),
        Some(Change::Down {
            reason: "dns",
            since: at(0).wall
        })
    );
}

#[test]
fn a_server_that_comes_and_goes_gives_one_alert_until_it_settles() {
    let mut tracker = Tracker::default();
    let mut told = Vec::new();
    // Half an hour of 30 seconds down, 90 seconds up.
    for second in (0..1_800).step_by(30) {
        let health = if second % 120 == 0 { DOWN } else { UP };
        told.extend(see(&mut tracker, health, second));
    }
    assert_eq!(
        told,
        [Change::Down {
            reason: UNSTABLE,
            since: at(240).wall
        }]
    );
    // It last dropped at 1,680 s. After 15 drops it has to hold half an hour.
    assert_eq!(see(&mut tracker, UP, 3_480), None);
    assert_eq!(
        see(&mut tracker, UP, 3_510),
        Some(Change::Up {
            down_since: at(240).wall
        })
    );
}

#[test]
fn old_drops_are_forgotten() {
    let mut tracker = Tracker::default();
    for drop in 0..3 {
        // Three drops, but ten minutes apart.
        assert_eq!(see(&mut tracker, DOWN, drop * 600), None);
        assert_eq!(see(&mut tracker, UP, drop * 600 + 30), None);
    }
    // More than an hour later an outage has the normal one-minute return.
    see(&mut tracker, DOWN, 9_000);
    assert!(see(&mut tracker, DOWN, 9_060).is_some());
    see(&mut tracker, UP, 9_090);
    assert!(see(&mut tracker, UP, 9_150).is_some());
}

#[test]
fn doubt_is_neither_an_outage_nor_a_return() {
    let mut tracker = Tracker::default();
    see(&mut tracker, UP, 0);
    assert_eq!(see(&mut tracker, UNKNOWN, 9_000), None);
    see(&mut tracker, DOWN, 9_030);
    // Neither comes from doubt. Each needs to be seen once the hold is over.
    assert_eq!(see(&mut tracker, UNKNOWN, 9_090), None);
    assert!(see(&mut tracker, DOWN, 9_120).is_some());
    see(&mut tracker, UP, 9_150);
    assert_eq!(see(&mut tracker, UNKNOWN, 9_240), None);
    assert_eq!(see(&mut tracker, DOWN, 9_270), None);
    assert_eq!(see(&mut tracker, UP, 9_300), None);
    assert!(see(&mut tracker, UP, 9_420).is_some());
}

#[test]
fn one_failure_seen_again_and_again_is_still_one_failure() {
    let mut tracker = Tracker::default();
    for second in (0..600).step_by(30) {
        let age = Duration::from_secs(second + 1);
        let now = at(i64::try_from(second).unwrap());
        assert_eq!(tracker.observe(&key(), DOWN, age, now), None);
    }
    // The next attempt fails too.
    assert!(
        tracker
            .observe(&key(), DOWN, Duration::from_secs(5), at(600))
            .is_some()
    );
}

#[test]
fn an_old_failure_does_not_undo_a_later_answer() {
    let mut tracker = Tracker::default();
    for round in 0..4 {
        let start = round * 90;
        see(&mut tracker, UP, start);
        // The same failure from before the first answer shows through again.
        let age = Duration::from_secs(u64::try_from(start + 40).unwrap());
        assert_eq!(tracker.observe(&key(), DOWN, age, at(start + 30)), None);
    }
}

#[test]
fn a_sign_in_that_does_not_work_ends_what_is_known_of_the_server() {
    let mut tracker = Tracker::default();
    see(&mut tracker, DOWN, 0);
    assert_eq!(see(&mut tracker, ServerHealth::SignInNeeded, 30), None);
    assert_eq!(tracker.in_doubt(), Vec::<ServerKey>::new());
    assert_eq!(see(&mut tracker, DOWN, 90), None);
    assert!(see(&mut tracker, DOWN, 150).is_some());
    // Once told, the outage is not asked about in vain, nor taken back.
    see(&mut tracker, ServerHealth::SignInNeeded, 180);
    assert_eq!(tracker.in_doubt(), Vec::<ServerKey>::new());
    assert_eq!(tracker.announced_down().len(), 1);
    see(&mut tracker, UP, 3_600);
    assert!(see(&mut tracker, UP, 3_720).is_some());
}

#[test]
fn what_no_alert_depends_on_is_forgotten() {
    let mut tracker = Tracker::default();
    see(&mut tracker, UP, 0);
    tracker.tidy(|_| true, at(0));
    assert_eq!(tracker.0.len(), 1);
    tracker.tidy(|_| false, at(0));
    assert_eq!(tracker.0.len(), 0);
    let mut tracker = Tracker::restored([(key(), at(0).wall)]);
    tracker.tidy(|_| false, at(6 * 86_400));
    tracker.tidy(|_| true, at(8 * 86_400));
    assert_eq!(tracker.0.len(), 1);
    tracker.tidy(|_| false, at(8 * 86_400));
    assert_eq!(tracker.0.len(), 0);
}

#[test]
fn a_restart_neither_repeats_an_outage_nor_loses_the_return() {
    let down = [(key(), at(0).wall)];
    let mut tracker = Tracker::restored(down.clone());
    assert_eq!(tracker.announced_down(), down);
    assert_eq!(tracker.in_doubt(), [key()]);
    // Before the first connect nothing is known.
    assert_eq!(see(&mut tracker, UNKNOWN, 0), None);
    assert_eq!(see(&mut tracker, DOWN, 30), None);
    assert_eq!(see(&mut tracker, DOWN, 300), None);
    assert_eq!(see(&mut tracker, UP, 330), None);
    assert_eq!(
        see(&mut tracker, UP, 390),
        Some(Change::Up {
            down_since: at(0).wall
        })
    );
}

#[test]
fn a_removed_server_is_forgotten() {
    let mut tracker = Tracker::restored([(key(), 1)]);
    tracker.keep(|server| server != "github");
    assert_eq!(tracker.announced_down(), Vec::<(ServerKey, i64)>::new());
    assert_eq!(tracker.in_doubt(), Vec::<ServerKey>::new());
}

#[test]
fn each_persons_connection_is_its_own() {
    let mut tracker = Tracker::default();
    let ana = ("github".to_owned(), Some("ana".to_owned()));
    let ben = ("github".to_owned(), Some("ben".to_owned()));
    tracker.observe(&ana, DOWN, Duration::ZERO, at(0));
    tracker.observe(&ben, UP, Duration::ZERO, at(0));
    assert!(
        tracker
            .observe(&ana, DOWN, Duration::ZERO, at(60))
            .is_some()
    );
    assert_eq!(tracker.observe(&ben, UP, Duration::ZERO, at(60)), None);
    assert_eq!(tracker.announced_down(), [(ana, at(0).wall)]);
}
