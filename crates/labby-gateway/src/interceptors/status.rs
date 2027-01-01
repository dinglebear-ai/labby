//! What each listed interceptor has done since Labby started. No payloads.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use labby_runtime::mcp_extensions::interceptors::{InterceptorHook, InterceptorMode};
use serde::Serialize;

use super::wire::InterceptorKind;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct InterceptorCounts {
    pub runs: u64,
    /// Calls it refused, or would have refused in audit mode.
    pub refused: u64,
    /// Payloads it changed, or would have changed in audit mode.
    pub changed: u64,
    /// Runs that failed or timed out.
    pub failed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Refused,
    Changed,
}

#[derive(Debug, Default)]
pub struct InterceptorTally(Mutex<HashMap<(String, String), InterceptorCounts>>);

impl InterceptorTally {
    fn update(&self, server: &str, name: &str, change: impl FnOnce(&mut InterceptorCounts)) {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        change(
            counts
                .entry((server.to_owned(), name.to_owned()))
                .or_default(),
        );
    }

    pub fn finished(&self, server: &str, name: &str, outcome: Outcome) {
        self.update(server, name, |counts| {
            counts.runs += 1;
            match outcome {
                Outcome::Passed => {}
                Outcome::Refused => counts.refused += 1,
                Outcome::Changed => counts.changed += 1,
            }
        });
    }

    pub fn failed(&self, server: &str, name: &str, reason: &str) {
        self.update(server, name, |counts| {
            counts.runs += 1;
            counts.failed += 1;
            counts.last_failure = Some(reason.to_owned());
        });
    }

    #[must_use]
    pub fn get(&self, server: &str, name: &str) -> InterceptorCounts {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(server.to_owned(), name.to_owned()))
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct InterceptorsStatus {
    pub enabled: bool,
    pub spec_revision: &'static str,
    /// Events Labby runs interceptors for.
    pub supported_events: [&'static str; 3],
    pub interceptors: Vec<InterceptorStatus>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct InterceptorStatus {
    pub server: String,
    pub name: String,
    pub usable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<InterceptorKind>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<InterceptorHook>,
    /// Events it asks for that Labby does not run it on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unsupported_events: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only_servers: Option<std::collections::BTreeSet<String>>,
    /// Names in `only_servers` that no connected server has.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown_servers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<InterceptorMode>,
    /// Whether calls go on when it fails.
    pub fail_open: bool,
    pub counts: InterceptorCounts,
}
