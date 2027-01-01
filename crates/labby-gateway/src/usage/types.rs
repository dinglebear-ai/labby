//! Types shared between the usage-telemetry writer (`UpstreamPool`) and the
//! query/aggregation side (`gateway.usage.*` actions).

use std::time::{SystemTime, UNIX_EPOCH};

/// `capability` for a proxied upstream tool call (the column default).
pub const CAPABILITY_TOOLS: &str = "tools";
/// `capability` for a skill Labby served: `skill.get`, `skill.read` (its
/// SKILL.md) or `skill.file.read` (a supporting file).
pub const CAPABILITY_SKILLS: &str = "skills";
/// `capability` for a saved snippet: `snippet.run` (a full `snippets.exec`
/// run, timed end to end) or `snippet.call` (resolved for `codemode.run`
/// inside a Code Mode script, timed for the resolve only).
pub const CAPABILITY_SNIPPETS: &str = "snippets";
/// `upstream_name` for capabilities Labby serves itself, such as snippets and
/// its bundled skills. Matches the reserved first-party skill origin.
pub const LABBY_ORIGIN: &str = "labby";
/// `tool_name` for a skill or snippet lookup that resolved nothing. The
/// requested name is caller input, so it is not stored: recording it would
/// let any caller mint unbounded distinct names.
pub const UNRESOLVED_NAME: &str = "(unresolved)";

/// One recorded call proxied through the gateway's `UpstreamPool`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamCallRecord {
    /// Unix seconds when the call finished (success or failure).
    pub ts_unix: i64,
    pub upstream_name: String,
    pub tool_name: String,
    pub capability: String,
    pub operation: String,
    pub subject_scoped: bool,
    /// Inbound redacted actor tag for new records; legacy rows retain their original meaning.
    pub actor: String,
    pub attribution: Option<labby_runtime::usage_actor::UsageAttribution>,
    /// `"ok"` | `"tool_error"` | `"upstream_error"` | `"timeout"` | `"response_too_large"` | `"upstream_connect_error"`.
    pub outcome: String,
    pub elapsed_ms: i64,
    pub response_bytes: Option<i64>,
}

impl UpstreamCallRecord {
    /// A record stamped with the current time and the inbound caller's
    /// attribution. The upstream OAuth subject is never persisted, not even
    /// as a digest: low-entropy provider identifiers would stay guessable.
    /// `subject_scoped` keeps the operational fact without the identity.
    /// Callers fill in the call identity and outcome.
    #[must_use]
    pub fn attributed_now() -> Self {
        let actor = labby_runtime::usage_actor::current();
        let mut attribution = labby_runtime::usage_actor::attribution().unwrap_or_default();
        attribution.inbound_actor.clone_from(&actor);
        attribution.upstream_subject_tag = None;
        Self {
            ts_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            upstream_name: String::new(),
            tool_name: String::new(),
            capability: CAPABILITY_TOOLS.to_string(),
            operation: String::new(),
            subject_scoped: false,
            actor: actor.unwrap_or_else(|| "unattributed".to_string()),
            attribution: Some(attribution),
            outcome: String::new(),
            elapsed_ms: 0,
            response_bytes: None,
        }
    }
}
