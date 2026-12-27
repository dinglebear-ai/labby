//! What waits to be written to one client, in bytes.
//!
//! A message's text is shared by the queues of all clients it goes to, but it
//! counts in full for each: the last one to take it keeps it in memory.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

type Count = Arc<AtomicUsize>;

/// The bytes in one connection's queue.
#[derive(Debug, Default)]
pub(super) struct Backlog {
    /// Messages the host sends by itself, such as actions.
    news: Count,
    /// Such a message that is larger than all of them may be together.
    oversized: Count,
    /// Answers, snapshots among them.
    answers: Count,
}

impl Backlog {
    /// Count a message the host sends by itself. `None` when the client is too
    /// far behind for it: more than `most` bytes would wait. One message larger
    /// than that can wait beside the others, or no client could ever get it.
    pub(super) fn admit(&self, text: Arc<String>, most: usize) -> Option<Queued> {
        let bytes = text.len();
        // Messages are only added under the host's lock, so what is read here
        // can only have become less.
        let count = if bytes > most {
            (self.oversized.load(Ordering::Relaxed) == 0).then_some(&self.oversized)
        } else {
            (self.news.load(Ordering::Relaxed) + bytes <= most).then_some(&self.news)
        };
        count.map(|count| Queued::new(text, count))
    }

    /// Count an answer. The client asked for it, so it is never refused; the
    /// host takes no further request while [`Self::answers`] is above the limit.
    pub(super) fn answer(&self, text: Arc<String>) -> Queued {
        Queued::new(text, &self.answers)
    }

    /// The answers that wait, in bytes.
    pub(super) fn answers(&self) -> usize {
        self.answers.load(Ordering::Relaxed)
    }
}

/// A message in a connection's queue, counted until it leaves it.
#[derive(Debug)]
pub(super) struct Queued {
    text: Arc<String>,
    bytes: usize,
    count: Count,
}

impl Queued {
    fn new(text: Arc<String>, count: &Count) -> Self {
        let bytes = text.len();
        count.fetch_add(bytes, Ordering::Relaxed);
        Self {
            text,
            bytes,
            count: Arc::clone(count),
        }
    }

    /// The text to write, copied only while other clients still wait for it.
    pub(super) fn take(mut self) -> String {
        Arc::unwrap_or_clone(std::mem::take(&mut self.text))
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.count.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: usize) -> Arc<String> {
        Arc::new("x".repeat(bytes))
    }

    #[test]
    fn what_leaves_the_queue_makes_room() {
        let backlog = Backlog::default();
        let first = backlog.admit(text(6), 10).unwrap();
        let second = backlog.admit(text(4), 10).unwrap();
        assert!(backlog.admit(text(1), 10).is_none());
        assert_eq!(first.take().len(), 6);
        assert!(backlog.admit(text(6), 10).is_some());
        // Whether it was written or the connection is gone.
        drop(second);
        assert_eq!(backlog.news.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn one_message_above_the_limit_waits_beside_the_others() {
        let backlog = Backlog::default();
        let _small = backlog.admit(text(10), 10).unwrap();
        let large = backlog.admit(text(11), 10).unwrap();
        assert!(backlog.admit(text(11), 10).is_none());
        drop(large);
        assert!(backlog.admit(text(11), 10).is_some());
    }

    #[test]
    fn answers_do_not_count_as_falling_behind() {
        let backlog = Backlog::default();
        let answer = backlog.answer(text(100));
        assert_eq!(backlog.answers(), 100);
        assert!(backlog.admit(text(10), 10).is_some());
        drop(answer);
        assert_eq!(backlog.answers(), 0);
    }

    #[test]
    fn clients_share_one_text() {
        let (one, other) = (Backlog::default(), Backlog::default());
        let message = text(5);
        let first = one.admit(Arc::clone(&message), 10).unwrap();
        let second = other.admit(Arc::clone(&message), 10).unwrap();
        assert!(Arc::ptr_eq(&first.text, &second.text));
        drop(message);
        assert_eq!(first.take(), "xxxxx");
        assert_eq!(second.take(), "xxxxx");
    }
}
