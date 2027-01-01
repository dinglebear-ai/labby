#![forbid(unsafe_code)]
// unused_async_trait_impl is newer than Labby's MSRV. Allow unknown lint names
// first so older toolchains stay warning-clean while newer Clippy versions can
// suppress this intentional async-trait fixture pattern.
#![allow(unknown_lints)]
#![allow(clippy::result_large_err, clippy::unused_async_trait_impl)]

//! Client-neutral Code Mode JavaScript execution kernel.
//!
//! This crate owns the QuickJS sandbox runner, its parent-side
//! broker/driver, the result-shaping helpers, and the snippet engine. It is
//! injected with a tool source via the [`CodeModeHost`] trait, so any host (an
//! MCP proxy pool, a REST client, an in-memory stub) can run JS against its own
//! tools without the kernel learning what backs them.
//!
//! Vocabulary is deliberately host-source-neutral: a tool is an opaque `id`
//! (`<namespace>::<tool>`) plus JSON params; a tool descriptor is the neutral
//! [`CatalogDescriptor`]; the visibility filter is the neutral [`ToolScope`].
//! The only exception is the runner-reserved local `state`/`git` provider set:
//! those namespaces are not host upstream tools and are injected only for
//! unscoped admin/trusted-local callers. Scoped runs must not discover or
//! dispatch them.
//!
//! Runtime: QuickJS via a hardened subprocess (NOT Wasmtime). See
//! `CLAUDE.md` for the sandbox containment invariants.

pub mod error {
    //! Re-export of the shared `ToolError` so kernel modules use one path.
    pub use labby_runtime::error::ToolError;
}

pub mod approval;
mod artifact_access;
mod artifacts;
mod broker;
mod config;
mod discovery;
mod error_contract;
mod execute;
pub mod file_handles;
mod git;
pub mod host;
pub mod input;
mod js;
mod keeping;
pub mod labels;
mod local_provider;
mod mcp_helpers;
mod namespace_alias;
mod normalize;
mod pool;
mod preamble;
mod progress;
mod protocol;
pub mod recorder;
mod runner;
mod runner_backend;
mod runner_drive;
mod runner_exe;
mod runner_io;
mod schema;
mod shape;
pub mod snippet;
mod snippet_check;
mod state;
mod trace;
mod truncate;
/// Live TypeScript signature / `.d.ts` generator for Code Mode tool descriptors.
mod ts_signatures;
mod types;
mod upstream_content;
pub use upstream_content::omit_code_mode_upstream_content;
mod util;
mod wrapper;

#[cfg(test)]
mod tests_discovery;
#[cfg(test)]
mod tests_ids_schema;
#[cfg(test)]
mod tests_normalize;
#[cfg(test)]
mod tests_ts_signatures;

// ── Public surface ──────────────────────────────────────────────────────────

pub use artifacts::install_artifact_config_defaults;
pub use artifacts::read_receipted_artifact;

/// Effective host-neutral call and artifact budgets, after environment overrides.
#[must_use]
pub fn effective_storage_limits() -> serde_json::Value {
    serde_json::json!({
        "max_calls_per_run": config::max_calltool_per_run(),
        "calltool_result_max_bytes": config::calltool_result_max_bytes(),
        "artifact_max_bytes": artifacts::artifact_max_bytes(),
        "artifact_retention_runs": artifacts::artifact_retention_runs(),
        "artifact_max_store_bytes": artifacts::artifact_max_store_bytes(),
    })
}
pub(crate) use broker::lab_action_unknown_tool_hint;
pub use broker::{ArtifactSaved, CodeModeBroker};
pub use config::{MAX_SOURCE_BYTES, SERVICE, install_call_budget_config_defaults};
pub use discovery::{
    CodeModeDescribeResponse, CodeModeSearchHit, CodeModeSearchResponse,
    DESCRIBE_RESPONSE_MAX_BYTES, DESCRIPTION_MAX_BYTES, DTS_MAX_BYTES, QUERY_MAX_BYTES,
    SEARCH_RESPONSE_MAX_BYTES, SIGNATURE_MAX_BYTES, TAG_MAX_BYTES, TAGS_MAX, TARGET_MAX_BYTES,
    describe_visible_tool, search_visible_catalog_with_kinds, search_visible_tools,
};
/// Single source of truth for the discovery-catalog scope formulas. Hosts
/// recomputing the sandbox's scope-filtered entry set (e.g. a gateway's
/// `semantic_rank`) MUST use these rather than restating the formulas.
pub use error_contract::{
    CodeModeCallError, CodeModeErrorEvidence, CodeModeErrorOrigin, CodeModeRecoveryAction,
    CodeModeRecoveryAdvice, CodeModeSameArgumentsRetry, CodeModeSideEffectRisk,
    CodeModeToolSafetyHints,
};
pub use execute::{discovery_entry_visible, discovery_render_params, local_providers_allowed};
pub use host::{
    ArtifactSearchResult, CodeModeHost, ExecCtx, ResolvedSnippet, StepDecision, ToolCallOutcome,
    ToolsRender, WithheldTools, changes_resource,
};
pub use input::{
    ClockPause, CodeModeInputBroker, CodeModeInputError, CodeModeInputRequests,
    CodeModeInputResponses, LABBY_INPUT_KEY_PREFIX, OutsideWait, RunClock, RunInput, RunMark,
};
/// Re-export so hosts can name the config type from one crate path.
pub use keeping::{ArtifactToKeep, StashChoice};
pub use labby_runtime::CodeModeConfig;
pub use local_provider::LOCAL_PROVIDER_NAMESPACES;
pub use mcp_helpers::{CompletionQuery, EventPoll};
pub use namespace_alias::{
    NamespaceResolution, ambiguous_namespace_message, backtick_list, display_name,
    namespace_alias_key, resolve_namespace_alias, unknown_namespace_guidance,
};
pub use normalize::normalize_user_code;
pub use pool::{
    RunnerPool, RunnerSpawn, client_goes_first, goes_first, going_first, holding_runner,
    in_code_mode_run, kept_for_first,
};
pub use progress::{CallProgress, RunProgress};
/// Synchronous runner-subprocess entrypoint. Re-exported unchanged: the
/// consuming binary wires this into its hidden `internal code-mode-runner`
/// subcommand.
pub use runner::run_code_mode_runner_stdio;
pub use schema::validate_code_mode_params_against_schema;
pub use shape::CodeModeResultShapeMetadata;
pub use snippet_check::check_snippets_in_runner;
pub use trace::{code_mode_execute_trace, redact_trace_value};
pub use types::{
    A2uiSurface, CatalogDescriptor, CodeModeCaller, CodeModeCallerCapabilities,
    CodeModeCatalogKind, CodeModeExecutedCall, CodeModeExecutionError, CodeModeExecutionResponse,
    CodeModeExecutionSource, CodeModeHistory, CodeModeHistoryEntry, CodeModeHistoryKind,
    CodeModeHostContext, CodeModeProviderContext, CodeModeSnippetInputEntry, CodeModeSourceLookup,
    CodeModeSourceStore, CodeModeSurface, CodeModeToolAccess, CodeModeToolSafety, ToolScope,
    UiLink, destructive_permitted, namespaced_tool_id, split_namespaced_id,
};

mod response_artifacts;
