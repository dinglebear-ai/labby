//! Questions a person answers on Labby's own page, because the app their agent
//! runs in could not show them.
//!
//! They live in memory only and end soon: a restart forgets them, and the agent
//! asks again. An answer counts once, for the very call it was asked about.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long a question waits for its answer, and a yes for the agent's retry.
const LIFETIME: Duration = Duration::from_mins(15);
const MAX_PER_PERSON: usize = 8;
const MAX_HELD: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalState {
    Waiting,
    Approved,
    Declined,
}

struct Approval {
    id: String,
    /// The only person who may see and answer it.
    person: String,
    /// Digest of the caller, the call and what it covers.
    binding: String,
    question: String,
    state: ApprovalState,
    ends: Instant,
}

/// What an agent's call finds.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The person said yes, and this call has used that up.
    Approved,
    Declined,
    Waiting {
        id: String,
        seconds: u64,
    },
    Full,
}

/// A question as its person sees it.
#[derive(Debug, serde::Serialize)]
pub(crate) struct ApprovalView {
    pub(crate) question: String,
    /// `waiting`, `approved` or `declined`.
    pub(crate) state: &'static str,
    pub(crate) expires_in_seconds: u64,
}

#[derive(Default)]
pub(crate) struct StashApprovals {
    held: Mutex<Vec<Approval>>,
}

impl StashApprovals {
    fn live(&self, now: Instant) -> MutexGuard<'_, Vec<Approval>> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.retain(|approval| approval.ends > now);
        held
    }

    /// The answer to this very call if there is one, or else the question it
    /// waits for, which is made only once.
    pub(crate) fn ask(&self, person: &str, binding: &str, question: &str) -> Asked {
        self.ask_at(Instant::now(), person, binding, question)
    }

    fn ask_at(&self, now: Instant, person: &str, binding: &str, question: &str) -> Asked {
        let mut held = self.live(now);
        if let Some(at) = held
            .iter()
            .position(|held| held.person == person && held.binding == binding)
        {
            return match held[at].state {
                ApprovalState::Waiting => Asked::Waiting {
                    id: held[at].id.clone(),
                    seconds: (held[at].ends - now).as_secs(),
                },
                ApprovalState::Approved => {
                    held.swap_remove(at);
                    Asked::Approved
                }
                ApprovalState::Declined => {
                    held.swap_remove(at);
                    Asked::Declined
                }
            };
        }
        let own = held.iter().filter(|held| held.person == person).count();
        let mut id = [0; 16];
        if own >= MAX_PER_PERSON || held.len() >= MAX_HELD || getrandom::fill(&mut id).is_err() {
            return Asked::Full;
        }
        let id = hex::encode(id);
        held.push(Approval {
            id: id.clone(),
            person: person.to_owned(),
            binding: binding.to_owned(),
            question: question.to_owned(),
            state: ApprovalState::Waiting,
            ends: now + LIFETIME,
        });
        Asked::Waiting {
            id,
            seconds: LIFETIME.as_secs(),
        }
    }

    /// Whether the person has answered this call and it has not used that up.
    pub(crate) fn answered(&self, person: &str, binding: &str) -> bool {
        self.live(Instant::now()).iter().any(|held| {
            held.person == person && held.binding == binding && held.state != ApprovalState::Waiting
        })
    }

    /// Forget the question about this call, answered or not.
    pub(crate) fn withdraw(&self, person: &str, binding: &str) {
        self.live(Instant::now())
            .retain(|held| held.person != person || held.binding != binding);
    }

    /// `None` also for a question that is someone else's.
    pub(crate) fn view(&self, person: &str, id: &str) -> Option<ApprovalView> {
        let now = Instant::now();
        self.live(now)
            .iter()
            .find(|held| held.person == person && held.id == id)
            .map(|held| view(held, now))
    }

    /// Answer a question that still waits. The first answer stays.
    pub(crate) fn answer(&self, person: &str, id: &str, yes: bool) -> Option<ApprovalView> {
        let now = Instant::now();
        let mut held = self.live(now);
        let held = held
            .iter_mut()
            .find(|held| held.person == person && held.id == id)?;
        if held.state == ApprovalState::Waiting {
            held.state = if yes {
                ApprovalState::Approved
            } else {
                ApprovalState::Declined
            };
            held.ends = now + LIFETIME;
        }
        Some(view(held, now))
    }
}

fn view(held: &Approval, now: Instant) -> ApprovalView {
    ApprovalView {
        question: held.question.clone(),
        state: match held.state {
            ApprovalState::Waiting => "waiting",
            ApprovalState::Approved => "approved",
            ApprovalState::Declined => "declined",
        },
        expires_in_seconds: (held.ends - now).as_secs(),
    }
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
