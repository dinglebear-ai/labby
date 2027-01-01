//! When a server's ups and downs are worth telling.
//!
//! A server has to stay down for a minute before anyone hears of it, or drop
//! out three times in ten minutes. It then has to stay up before it counts as
//! back: a minute the first time, and twice as long for every further drop in
//! the last hour, up to half an hour. So a server that comes and goes gives
//! one alert, and another once it has settled.

use std::collections::{HashMap, VecDeque};

use std::time::Duration;

use labby_gateway::upstream::pool::ServerHealth;

pub(super) const UNSTABLE: &str = "unstable";

const HOLD_MS: i64 = 60_000;
const MAX_HOLD_MS: i64 = 30 * 60_000;
const REMEMBER_DROPS_MS: i64 = 60 * 60_000;
const UNSTABLE_WINDOW_MS: i64 = 10 * 60_000;
const UNSTABLE_DROPS: usize = 3;
const MAX_DROPS: usize = 16;
/// An outage longer than this ends without an alert.
const FORGET_MS: i64 = 7 * 24 * 60 * 60_000;

/// A server and, where each person has a connection of their own, whose.
pub(super) type ServerKey = (String, Option<String>);

/// The same moment on two clocks: `mono` measures how long something lasted,
/// `wall` says when it began.
#[derive(Clone, Copy, Debug)]
pub(super) struct Moment {
    pub mono: i64,
    pub wall: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Down { reason: &'static str, since: i64 },
    Up { down_since: i64 },
}

#[derive(Debug, Default)]
struct Server {
    /// Since when it was last announced as down, if nobody was told that it
    /// came back.
    announced_down: Option<i64>,
    /// What it has been since, and since when.
    seen: Option<(Seen, Moment)>,
    drops: VecDeque<i64>,
    /// The person's sign-in does not work, so asking again tells nothing.
    unobservable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Up,
    Down(&'static str),
}

#[derive(Debug, Default)]
pub(super) struct Tracker(HashMap<ServerKey, Server>);

impl Tracker {
    /// Start from the servers an earlier process had announced as down.
    pub fn restored(down: impl IntoIterator<Item = (ServerKey, i64)>) -> Self {
        Self(
            down.into_iter()
                .map(|(key, since)| {
                    let server = Server {
                        announced_down: Some(since),
                        ..Server::default()
                    };
                    (key, server)
                })
                .collect(),
        )
    }

    /// Servers announced as down and not yet as back.
    pub fn announced_down(&self) -> Vec<(ServerKey, i64)> {
        let mut down: Vec<_> = self
            .0
            .iter()
            .filter_map(|(key, server)| Some((key.clone(), server.announced_down?)))
            .collect();
        down.sort();
        down
    }

    /// Servers that do not answer, or did not when they were last announced,
    /// and that asking again can tell more about.
    pub fn in_doubt(&self) -> Vec<ServerKey> {
        self.0
            .iter()
            .filter(|(_, server)| {
                !server.unobservable
                    && (server.announced_down.is_some()
                        || matches!(server.seen, Some((Seen::Down(_), _))))
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Whether an announced outage goes on, as far as is known.
    pub fn still_down(&self, key: &ServerKey) -> bool {
        self.0.get(key).is_some_and(|server| {
            server.announced_down.is_some() && !matches!(server.seen, Some((Seen::Up, _)))
        })
    }

    /// Forget what no later alert depends on: people who no longer use a
    /// server that is fine, and outages nobody can be waiting on any more.
    pub fn tidy(&mut self, in_use: impl Fn(&ServerKey) -> bool, now: Moment) {
        self.0.retain(|key, server| match server.announced_down {
            // One that is still seen to be down would be announced anew.
            Some(since) => in_use(key) || now.wall - since < FORGET_MS,
            None => {
                in_use(key)
                    || matches!(server.seen, Some((Seen::Down(_), _)))
                    || server
                        .drops
                        .iter()
                        .any(|drop| now.mono - drop < REMEMBER_DROPS_MS)
            }
        });
    }

    /// Forget servers that were removed or turned off. That is not an outage.
    pub fn keep(&mut self, configured: impl Fn(&str) -> bool) {
        self.0.retain(|(server, _), _| configured(server));
    }

    /// Take in what is known of a server now. `age` is how old the newest
    /// evidence for it is. Only evidence from after the hold makes an alert:
    /// one failure seen again and again is still one failure.
    pub fn observe(
        &mut self,
        key: &ServerKey,
        health: ServerHealth,
        age: Duration,
        now: Moment,
    ) -> Option<Change> {
        let seen = match health {
            ServerHealth::Up => Seen::Up,
            ServerHealth::Down { reason } => Seen::Down(reason),
            // Nothing new, so nothing to tell. What was last seen still holds.
            ServerHealth::Unknown => return None,
            ServerHealth::SignInNeeded => {
                if let Some(server) = self.0.get_mut(key) {
                    server.seen = None;
                    server.unobservable = true;
                }
                return None;
            }
        };
        let server = self.0.entry(key.clone()).or_default();
        let age = i64::try_from(age.as_millis()).unwrap_or(i64::MAX);
        let evident = now.mono.saturating_sub(age);
        if let Some((before, since)) = server.seen
            && (before == Seen::Up) != (seen == Seen::Up)
            && evident < since.mono
        {
            // Left over from before the last change.
            return None;
        }
        server.unobservable = false;
        server
            .drops
            .retain(|drop| now.mono - drop < REMEMBER_DROPS_MS);
        let since = match server.seen {
            Some((Seen::Up, since)) if seen == Seen::Up => since,
            // Another reason for the same outage does not restart it.
            Some((Seen::Down(_), since)) if seen != Seen::Up => since,
            _ => {
                if seen != Seen::Up {
                    if server.drops.len() == MAX_DROPS {
                        server.drops.pop_front();
                    }
                    server.drops.push_back(now.mono);
                    Moment {
                        mono: evident,
                        wall: now.wall.saturating_sub(age),
                    }
                } else {
                    now
                }
            }
        };
        server.seen = Some((seen, since));
        let held = evident - since.mono;
        match (seen, server.announced_down) {
            (Seen::Down(reason), None) => {
                let drops = server
                    .drops
                    .iter()
                    .filter(|drop| now.mono - **drop < UNSTABLE_WINDOW_MS)
                    .count();
                let reason = if held >= HOLD_MS {
                    reason
                } else if drops >= UNSTABLE_DROPS {
                    UNSTABLE
                } else {
                    return None;
                };
                server.announced_down = Some(since.wall);
                Some(Change::Down {
                    reason,
                    since: since.wall,
                })
            }
            (Seen::Up, Some(down_since)) => {
                let doublings = server.drops.len().saturating_sub(1).min(5);
                if held < (HOLD_MS << doublings).min(MAX_HOLD_MS) {
                    return None;
                }
                server.announced_down = None;
                Some(Change::Up { down_since })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
