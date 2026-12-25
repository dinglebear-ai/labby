//! Tells whether the other side of an agent host's socket is still there.
//!
//! A phone that loses its network or a laptop that sleeps does not close its
//! socket. So each side asks every [`PING_EVERY`], and one that has said
//! nothing for [`SILENT_FOR`] is gone. Anything it says counts, not only the
//! answer to a ping.
//!
//! A ping waits behind the messages sent before it. So that a client on a slow
//! network is not taken for one that left, whoever still has a large message to
//! take gets the time that [`SLOWEST`] needs for it on top. Each ping carries
//! how much was sent before it, and its answer brings that back.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at, timeout_at};

use super::SERVICE;

/// How often each side of an open connection is asked whether it is there.
pub const PING_EVERY: Duration = Duration::from_secs(20);
/// How long a connection may be silent before it counts as lost.
pub const SILENT_FOR: Duration = Duration::from_mins(1);
/// The slowest network that a large message is waited for on, in bytes a second.
const SLOWEST: u64 = 8 << 10;

/// When to ping. The first is due after [`PING_EVERY`], and those that a slow
/// message held up are not made up for.
pub fn pings() -> Interval {
    let mut pings = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    pings
}

/// One side of a connection, from the other's view.
#[derive(Debug, Default)]
pub struct Pulse(Mutex<Counts>);

/// All in bytes of text since the connection opened.
#[derive(Debug, Default)]
struct Counts {
    /// Handed to the socket.
    sent: u64,
    /// Taken by the other side for certain.
    taken: u64,
    /// Sent before the first ping without an answer.
    asked: Option<u64>,
}

impl Pulse {
    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `text` goes to the other side now. Say so before the socket gets it.
    pub fn sends(&self, text: &str) {
        self.counts().sent += text.len() as u64;
    }

    /// What the ping that goes out now carries.
    pub fn ping(&self) -> Vec<u8> {
        let mut counts = self.counts();
        let sent = counts.sent;
        counts.asked.get_or_insert(sent);
        sent.to_be_bytes().into()
    }

    /// The other side answered a ping.
    pub fn pong(&self, carried: &[u8]) {
        let mut counts = self.counts();
        let Ok(taken) = carried.try_into().map(u64::from_be_bytes) else {
            return;
        };
        if (counts.taken..=counts.sent).contains(&taken) {
            counts.taken = taken;
            counts.asked = counts.asked.filter(|asked| *asked > taken);
        }
    }

    /// How long the other side may take to say something. What was sent after a
    /// ping holds its answer up no longer, however much that is.
    fn patience(&self) -> Duration {
        let counts = self.counts();
        let before = counts.asked.unwrap_or(counts.sent) - counts.taken;
        SILENT_FOR + Duration::from_secs(before / SLOWEST)
    }

    /// Wait for `next`, the next thing the other side says. `None` when it is
    /// gone. Time in which nobody listens does not count against it.
    pub async fn hear<T>(&self, next: impl Future<Output = T>) -> Option<T> {
        let since = Instant::now();
        tokio::pin!(next);
        loop {
            // More to take can be sent meanwhile.
            let until = since + self.patience();
            if let Ok(said) = timeout_at(until, &mut next).await {
                return Some(said);
            }
            if since + self.patience() <= until {
                tracing::info!(
                    service = SERVICE,
                    event = "connection.silent",
                    seconds = since.elapsed().as_secs(),
                    "the other side of a connection said nothing, so it counts as lost"
                );
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn silence(pulse: &Pulse) -> Duration {
        let since = Instant::now();
        assert_eq!(pulse.hear(std::future::pending::<()>()).await, None);
        since.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn silence_ends_a_connection() {
        let pulse = Pulse::default();
        assert_eq!(pulse.hear(async { 1 }).await, Some(1));
        let late = tokio::time::sleep(PING_EVERY * 5 / 2);
        assert_eq!(pulse.hear(late).await, Some(()));
        assert_eq!(silence(&pulse).await, SILENT_FOR);
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_still_to_take_gives_time_until_it_is_taken() {
        let pulse = Pulse::default();
        let text = "x".repeat(usize::try_from(SLOWEST).unwrap() * 100);
        let more = Duration::from_secs(100);
        let first = pulse.ping();
        // Sent while somebody listens already.
        let sends = async {
            tokio::time::sleep(PING_EVERY).await;
            pulse.pong(&first);
            pulse.sends(&text);
        };
        let ((), took) = tokio::join!(sends, silence(&pulse));
        assert_eq!(took, SILENT_FOR + more);

        // More after the ping changes nothing.
        let second = pulse.ping();
        pulse.sends(&text);
        pulse.ping();
        assert_eq!(silence(&pulse).await, SILENT_FOR + more);
        // An answer to the first of them leaves what came after it.
        pulse.pong(&second);
        assert_eq!(silence(&pulse).await, SILENT_FOR + more);
        pulse.pong(&pulse.ping());
        assert_eq!(silence(&pulse).await, SILENT_FOR);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_to_nothing_is_no_answer() {
        let pulse = Pulse::default();
        pulse.sends(&"x".repeat(usize::try_from(SLOWEST).unwrap() * 10));
        let late = pulse.ping();
        pulse.pong(&late);
        for odd in [&b""[..], b"1", &[0; 8], &[255; 8], &[0; 125]] {
            pulse.pong(odd);
            assert_eq!(silence(&pulse).await, SILENT_FOR, "{odd:?}");
        }
    }
}
