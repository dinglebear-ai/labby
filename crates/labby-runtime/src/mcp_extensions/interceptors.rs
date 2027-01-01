//! Settings for MCP interceptors (SEP-2624, experimental).
//!
//! Labby is the invoker: it calls interceptors that a connected server hosts.
//! Nothing runs unless the feature is on and the interceptor is listed here, so
//! connecting a server never lets it see or change other servers' traffic.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Time one interceptor gets when its entry names none.
pub const DEFAULT_INTERCEPTOR_TIMEOUT_MS: u64 = 5_000;
/// Time all validators and mutators of one phase get together.
pub const DEFAULT_INTERCEPTORS_TOTAL_TIMEOUT_MS: u64 = 15_000;
/// Longest timeout either setting accepts.
pub const MAX_INTERCEPTOR_TIMEOUT_MS: u64 = 120_000;
/// Most interceptors that may be listed.
pub const MAX_INTERCEPTORS: usize = 64;
/// Name of Labby's own tools, prompts and resources in `only_servers`.
pub const LABBY_TARGET: &str = "labby";

/// `[mcp.extensions.interceptors]`: off by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InterceptorsConfig {
    /// Run the interceptors listed in `use`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Deadline for all validators and mutators of one phase of one call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_timeout_ms: Option<u64>,
    /// The interceptors to run.
    #[serde(rename = "use", skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<InterceptorUse>,
}

/// One interceptor and the policy it runs under. An unset policy field keeps
/// what the interceptor declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterceptorUse {
    /// Connected server that hosts the interceptor.
    pub server: String,
    /// The interceptor's name on that server.
    pub name: String,
    /// Servers whose calls it covers; `labby` is Labby's own tools, prompts
    /// and resources. Unset covers everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_servers: Option<BTreeSet<String>>,
    /// `active`, or `audit` to run it without letting it block or change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<InterceptorMode>,
    /// Let the call go on when the interceptor fails or times out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_open: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Order among mutators; lower runs first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<InterceptorPriority>,
    /// Fewer events than the interceptor declares. Never more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Vec<InterceptorHook>>,
    /// Passed to the interceptor with every call. Not for secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum InterceptorMode {
    Active,
    Audit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum InterceptorPhase {
    Request,
    Response,
}

/// One number for both phases, or one per phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InterceptorPriority {
    Both(i32),
    PerPhase {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<i32>,
    },
}

impl InterceptorPriority {
    #[must_use]
    pub fn for_phase(self, phase: InterceptorPhase) -> i32 {
        match (self, phase) {
            (Self::Both(value), _) => value,
            (Self::PerPhase { request, .. }, InterceptorPhase::Request) => request.unwrap_or(0),
            (Self::PerPhase { response, .. }, InterceptorPhase::Response) => response.unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InterceptorHook {
    pub events: Vec<String>,
    pub phase: InterceptorPhase,
}

impl InterceptorHook {
    /// Whether this hook covers `event` in `phase`. `*` covers every event.
    #[must_use]
    pub fn covers(&self, event: &str, phase: InterceptorPhase) -> bool {
        self.phase == phase && self.events.iter().any(|own| own == "*" || own == event)
    }
}

impl InterceptorsConfig {
    /// Whether any interceptor could run.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled == Some(true) && !self.entries.is_empty()
    }

    #[must_use]
    pub fn total_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.total_timeout_ms
                .unwrap_or(DEFAULT_INTERCEPTORS_TOTAL_TIMEOUT_MS),
        )
    }

    /// Checks what the file alone can show. Whether the server hosts the
    /// interceptor is only known once it is connected.
    ///
    /// # Errors
    /// The setting and what is wrong with it.
    pub fn validate(&self) -> Result<(), (&'static str, String)> {
        check_timeout(
            "mcp.extensions.interceptors.total_timeout_ms",
            self.total_timeout_ms,
        )?;
        if self.entries.len() > MAX_INTERCEPTORS {
            return Err((
                "mcp.extensions.interceptors.use",
                format!("at most {MAX_INTERCEPTORS} interceptors can be listed"),
            ));
        }
        let mut seen = BTreeSet::new();
        for entry in &self.entries {
            if entry.server.trim().is_empty() || entry.name.trim().is_empty() {
                return Err((
                    "mcp.extensions.interceptors.use",
                    "every interceptor needs a server and a name".to_owned(),
                ));
            }
            if !seen.insert((&entry.server, &entry.name)) {
                return Err((
                    "mcp.extensions.interceptors.use",
                    format!(
                        "interceptor `{}` of server `{}` is listed twice",
                        entry.name, entry.server
                    ),
                ));
            }
            check_timeout(
                "mcp.extensions.interceptors.use.timeout_ms",
                entry.timeout_ms,
            )?;
            if entry.only_servers.as_ref().is_some_and(BTreeSet::is_empty) {
                return Err((
                    "mcp.extensions.interceptors.use.only_servers",
                    format!(
                        "interceptor `{}` covers no server; leave only_servers out to cover all",
                        entry.name
                    ),
                ));
            }
            if entry
                .hooks
                .as_ref()
                .is_some_and(|hooks| hooks.iter().all(|hook| hook.events.is_empty()))
            {
                return Err((
                    "mcp.extensions.interceptors.use.hooks",
                    format!(
                        "interceptor `{}` has hooks that name no event; leave hooks out to keep its own",
                        entry.name
                    ),
                ));
            }
        }
        Ok(())
    }
}

fn check_timeout(setting: &'static str, value: Option<u64>) -> Result<(), (&'static str, String)> {
    match value {
        Some(value) if !(1..=MAX_INTERCEPTOR_TIMEOUT_MS).contains(&value) => Err((
            setting,
            format!("must be between 1 and {MAX_INTERCEPTOR_TIMEOUT_MS} ms"),
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
