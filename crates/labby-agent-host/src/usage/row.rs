//! One stored piece of use, and what may be in it.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::counts::{MAX_COUNT, MAX_MODEL_NAME, MAX_MODELS, ModelUse};
use crate::{AgentHostError, Result};

/// Longest id, name or address in a row.
const MAX_TEXT: usize = 512;
/// The most money one turn can cost, in millionths of a dollar.
pub(super) const MAX_MICROS: i64 = 1_000_000_000_000;
/// How far ahead of this machine's clock a row may be.
const CLOCK_SKEW_MS: i64 = 24 * 60 * 60 * 1000;

/// How a turn stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    /// It runs.
    Open,
    /// It ended.
    Ended,
    /// Labby stopped while it ran, so some of its use may be missing.
    Interrupted,
    /// It turned out to be no turn of its own. Not counted anywhere.
    Void,
}

/// Why some or all of a turn's use is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// The agent did not say what it used.
    NotReported,
    /// The agent's counts made no sense.
    Unreadable,
}

macro_rules! as_text {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $name {
            pub(super) const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
            pub(super) fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}
as_text!(TurnState { Open => "open", Ended => "ended", Interrupted => "interrupted", Void => "void" });
as_text!(Problem { NotReported => "not_reported", Unreadable => "unreadable" });

/// What one turn used under one account so far. The Labby that ran the turn
/// writes it, and writes it again with a higher `rev` as the turn goes on, so
/// saving the same row twice changes nothing.
///
/// It holds counts and ids only, never a prompt, a reply, a title or a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRow {
    /// The installation id of the Labby that ran the turn.
    pub machine: String,
    /// Unique on that machine.
    pub id: String,
    /// Higher for each newer version of the row.
    pub rev: i64,
    /// The person whose chat it is.
    pub owner: String,
    /// The chat a person sees. A subagent's turns name the chat it works for.
    pub session: String,
    /// The conversation: `session`'s own or a subagent's.
    pub chat: String,
    /// The turn. `None` for work between turns.
    pub turn: Option<String>,
    /// The agent's own id of the last message it sent in the turn, once it is
    /// known. An agent that reads its history out again gives a turn a new
    /// `turn`, but the message keeps its id.
    #[serde(default)]
    pub message: Option<String>,
    /// Whether a subagent ran it.
    pub subagent: bool,
    /// The agent.
    pub provider: String,
    /// The account it ran under.
    pub account: Option<String>,
    /// The Labby that lent that account, when it is not `machine`'s own.
    pub account_home: Option<String>,
    /// The pool that account was in then.
    pub pool: Option<String>,
    /// When it started, in Unix milliseconds.
    pub started_ms: i64,
    /// When it last changed.
    pub updated_ms: i64,
    /// How it stands.
    pub state: TurnState,
    /// Why its use is not all known.
    pub problem: Option<Problem>,
    /// Its cost in millionths of a US dollar, as the agent estimates it.
    pub cost_micros: Option<i64>,
    /// Its tokens by model. Empty while none are known.
    pub models: Vec<ModelUse>,
}

impl UsageRow {
    /// Whether any tokens are known.
    pub(super) fn is_counted(&self) -> bool {
        self.models.iter().any(|model| model.counts.is_known())
    }

    /// Refuse a row that another machine could not have written in earnest.
    pub(super) fn check(&self, now_ms: i64) -> Result<()> {
        let refuse = |why: &str| {
            Err(AgentHostError::InvalidRequest(format!(
                "a usage row {why}, so none of these rows were saved"
            )))
        };
        let texts = [
            Some(&self.machine),
            Some(&self.id),
            Some(&self.owner),
            Some(&self.session),
            Some(&self.chat),
            Some(&self.provider),
            self.turn.as_ref(),
            self.message.as_ref(),
            self.account.as_ref(),
            self.account_home.as_ref(),
            self.pool.as_ref(),
        ];
        let is_text = |text: &&String| {
            !text.is_empty() && text.len() <= MAX_TEXT && !text.chars().any(char::is_control)
        };
        if !texts.iter().flatten().all(is_text) {
            return refuse("has an empty or overlong id");
        }
        let latest = now_ms.saturating_add(CLOCK_SKEW_MS);
        if self.started_ms <= 0 || self.updated_ms < self.started_ms {
            return refuse("has a time that cannot be right");
        }
        if self.updated_ms > latest {
            // Right again once the clocks are, so not refused for good.
            return Err(AgentHostError::Unavailable(
                "a usage row is from the future, so none of these rows were saved; check both machines' clocks"
                    .into(),
            ));
        }
        if self.rev < 1 || self.rev > i64::MAX / 2 {
            return refuse("has no valid revision");
        }
        if self
            .cost_micros
            .is_some_and(|cost| !(0..=MAX_MICROS).contains(&cost))
        {
            return refuse("has a cost that cannot be right");
        }
        let mut names = HashSet::new();
        let models_fit = self.models.len() <= MAX_MODELS
            && self.models.iter().all(|entry| {
                names.insert(entry.model.as_deref())
                    && entry
                        .model
                        .as_ref()
                        .is_none_or(|name| name.len() <= MAX_MODEL_NAME && is_text(&name))
                    && entry
                        .counts
                        .all()
                        .into_iter()
                        .flatten()
                        .all(|count| count <= MAX_COUNT)
            });
        if !models_fit {
            return refuse("has token counts that cannot be right");
        }
        Ok(())
    }
}
