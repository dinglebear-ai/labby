//! What a reconnect replays, and which resends count as the same.

use super::*;

#[test]
fn ring_drops_oldest_and_raises_floor() {
    let mut ring = ReplayRing::new(2, 1 << 20);
    ring.push(1, "a", "one".into());
    ring.push(2, "a", "two".into());
    assert!(ring.covers(0));
    ring.push(3, "b", "three".into());
    assert!(!ring.covers(0));
    assert!(ring.covers(1));
    let floors = HashMap::from([("a".to_owned(), 1), ("b".to_owned(), 0)]);
    assert_eq!(ring.since(&floors), vec!["two", "three"]);
}

#[test]
fn only_the_latest_of_a_slot_is_kept() {
    let mut ring = ReplayRing::new(3, 1 << 20);
    let slot = || "a doing".to_owned();
    ring.push_latest(1, "a", "one".into(), slot());
    ring.push(2, "a", "two".into());
    ring.push_latest(3, "a", "three".into(), slot());
    ring.push_latest(4, "b", "four".into(), "b doing".into());
    // Nothing went that a client needs.
    assert!(ring.covers(0));
    let floors = HashMap::from([("a".to_owned(), 0)]);
    assert_eq!(ring.since(&floors), vec!["two", "three"]);
    for seq in 5..=100 {
        ring.push_latest(seq, "a", "x".into(), slot());
    }
    assert!(ring.covers(0));
    assert_eq!(ring.bytes, "twofourx".len());
    for seq in 101..=103 {
        ring.push(seq, "c", "y".into());
    }
    assert!(ring.slots.is_empty());
    assert_eq!(ring.bytes, 3);
}

#[test]
fn ring_is_bounded_by_bytes() {
    let mut ring = ReplayRing::new(100, 8);
    ring.push(1, "a", "12345".into());
    ring.push(2, "a", "12345".into());
    assert!(!ring.covers(0));
    assert_eq!(ring.since(&HashMap::from([("a".to_owned(), 0)])).len(), 1);
}

#[test]
fn dedupe_matches_only_same_content() {
    let mut window = DedupeWindow::new(2);
    window.add(1, "x", 10);
    assert_eq!(window.lookup(1, "x"), Some(10));
    assert_eq!(window.lookup(1, "y"), None);
    window.add(2, "y", 11);
    window.add(3, "z", 12);
    assert_eq!(window.lookup(1, "x"), None);
    assert_eq!(window.lookup(3, "z"), Some(12));
}
