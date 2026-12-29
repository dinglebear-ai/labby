//! Reconnect replay and resend dedupe.
//!
//! Ported from go-ahp (MIT, github.com/gosuda/go-ahp) `host/ring.go` and the
//! dedupe window in `host/clients.go`.

use std::collections::{HashMap, VecDeque, hash_map::Entry};
use std::hash::BuildHasher as _;

/// The most recent accepted action envelopes, encoded, bounded by count and
/// by bytes. `floor` is the serverSeq at or below which the ring no longer
/// holds every accepted action, so a reconnect can tell whether replay is
/// complete or the client needs snapshots.
#[derive(Debug)]
pub(super) struct ReplayRing {
    max_count: usize,
    max_bytes: usize,
    entries: VecDeque<RingEntry>,
    bytes: usize,
    floor: u64,
    /// The serverSeq of the newest entry of each slot.
    slots: HashMap<String, u64>,
}

#[derive(Debug)]
struct RingEntry {
    seq: u64,
    channel: String,
    envelope: String,
    /// See [`ReplayRing::push_latest`].
    slot: Option<String>,
}

impl ReplayRing {
    pub(super) fn new(max_count: usize, max_bytes: usize) -> Self {
        Self {
            max_count,
            max_bytes,
            entries: VecDeque::new(),
            bytes: 0,
            floor: 0,
            slots: HashMap::new(),
        }
    }

    pub(super) fn push(&mut self, seq: u64, channel: &str, envelope: String) {
        self.add(seq, channel, envelope, None);
    }

    /// Keep an action that makes the one before it in `slot` needless: a client
    /// that missed both ends up the same with only this one.
    pub(super) fn push_latest(&mut self, seq: u64, channel: &str, envelope: String, slot: String) {
        let old = match self.slots.entry(slot.clone()) {
            Entry::Occupied(mut held) => Some(held.insert(seq)),
            Entry::Vacant(free) => {
                free.insert(seq);
                None
            }
        };
        let at = old.and_then(|old| self.entries.binary_search_by_key(&old, |e| e.seq).ok());
        if let Some(old) = at.and_then(|at| self.entries.remove(at)) {
            self.bytes -= old.envelope.len();
        }
        self.add(seq, channel, envelope, Some(slot));
    }

    fn add(&mut self, seq: u64, channel: &str, envelope: String, slot: Option<String>) {
        self.bytes += envelope.len();
        self.entries.push_back(RingEntry {
            seq,
            channel: channel.to_owned(),
            envelope,
            slot,
        });
        while !self.entries.is_empty()
            && (self.entries.len() > self.max_count || self.bytes > self.max_bytes)
        {
            if let Some(old) = self.entries.pop_front() {
                self.bytes -= old.envelope.len();
                self.floor = old.seq;
                if let Some(slot) = old.slot
                    && self.slots.get(&slot) == Some(&old.seq)
                {
                    self.slots.remove(&slot);
                }
            }
        }
    }

    /// Whether the ring holds every accepted action after `seq`.
    pub(super) const fn covers(&self, seq: u64) -> bool {
        seq >= self.floor
    }

    /// Encoded envelopes, in order, for the channels in `floors` whose
    /// serverSeq is after that channel's floor.
    pub(super) fn since(&self, floors: &HashMap<String, u64>) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| {
                floors
                    .get(&entry.channel)
                    .is_some_and(|floor| entry.seq > *floor)
            })
            .map(|entry| entry.envelope.clone())
            .collect()
    }
}

/// Recently accepted `clientSeq` values of one client, so a resend after a
/// reconnect is recognised instead of applied twice.
#[derive(Debug)]
pub(super) struct DedupeWindow {
    limit: usize,
    order: VecDeque<i64>,
    /// The content's hash and the serverSeq. Not the content: it can be long,
    /// or a password typed into a terminal.
    entries: HashMap<i64, (u64, u64)>,
    hasher: std::hash::RandomState,
}

impl DedupeWindow {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            order: VecDeque::new(),
            entries: HashMap::new(),
            hasher: std::hash::RandomState::new(),
        }
    }

    /// The serverSeq of an accepted action with the same `clientSeq` and
    /// the same channel and content (`key`).
    pub(super) fn lookup(&self, client_seq: i64, key: &str) -> Option<u64> {
        let key = self.hasher.hash_one(key);
        self.entries
            .get(&client_seq)
            .filter(|(seen, _)| *seen == key)
            .map(|(_, seq)| *seq)
    }

    pub(super) fn add(&mut self, client_seq: i64, key: &str, seq: u64) {
        let key = self.hasher.hash_one(key);
        if self.entries.insert(client_seq, (key, seq)).is_none() {
            self.order.push_back(client_seq);
        }
        while self.order.len() > self.limit {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
}
