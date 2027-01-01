use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::gateway::types::GatewayEnrichmentProvider;
use crate::upstream::types::UpstreamRuntimeOwner;
use labby_runtime::gateway_config::{
    CodeModeConfig, CodeModeResultShapePolicy, CodeModeSearchKind, CodeModeSearchSource,
    GatewayLoadoutConfig, ProtectedMcpRouteConfig, UpstreamConfig, UpstreamOauthConfig,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayRuntimeOwnerParams {
    pub surface: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub raw: Option<String>,
}

impl From<GatewayRuntimeOwnerParams> for UpstreamRuntimeOwner {
    fn from(value: GatewayRuntimeOwnerParams) -> Self {
        Self {
            surface: value.surface,
            subject: value.subject,
            request_id: value.request_id,
            session_id: value.session_id,
            client_name: value.client_name,
            raw: value.raw,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GatewayNameParams {
    pub name: String,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerParams>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GatewayImportTombstoneParams {
    pub name: String,
    #[serde(default)]
    pub source_client: Option<String>,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default)]
    pub transport_fingerprint: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerParams>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GatewayClientConfigParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LoadoutNameParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LoadoutSpecParams {
    pub loadout: GatewayLoadoutConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LoadoutUpdateParams {
    pub name: String,
    pub loadout: GatewayLoadoutConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayLoadoutPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub upstreams: Option<Vec<String>>,
    #[serde(default)]
    pub services: Option<Vec<String>>,
    /// Absent leaves the list alone; `null` holds every skill again.
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub skills: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub snippets: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub files: Option<Option<Vec<String>>>,
    #[serde(default)]
    pub expose_code_mode: Option<bool>,
    #[serde(default)]
    pub expose_tools: Option<bool>,
    #[serde(default)]
    pub expose_resources: Option<bool>,
    #[serde(default)]
    pub expose_prompts: Option<bool>,
    #[serde(default)]
    pub expose_skills: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LoadoutPatchParams {
    pub name: String,
    pub patch: GatewayLoadoutPatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProtectedRouteNameParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProtectedRouteSpecParams {
    pub route: ProtectedMcpRouteConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProtectedRouteUpdateParams {
    pub name: String,
    pub route: ProtectedMcpRouteConfig,
    #[serde(default)]
    pub preserve_project_id: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ServerIdParams {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ServiceConfigGetParams {
    pub service: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ServiceConfigSetParams {
    pub service: String,
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayTestParams {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub spec: Option<UpstreamConfig>,
}

/// Desired route change committed with an upstream add/update under one lease.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GatewayProtectedRouteMutation {
    Upsert {
        #[serde(default)]
        name: Option<String>,
        route: Box<ProtectedMcpRouteConfig>,
    },
    Remove {
        name: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GatewayAddParams {
    /// A newly added upstream does not trust its MCP App widgets unless the
    /// spec opts in; the config-file default keeps pre-flag entries trusted.
    #[serde(deserialize_with = "deserialize_new_upstream_spec")]
    pub spec: UpstreamConfig,
    #[serde(default)]
    pub bearer_token_value: Option<String>,
    /// Write-only secret stdio env values keyed by child variable name.
    #[serde(default)]
    pub secret_env_values: BTreeMap<String, String>,
    /// Write-only secret HTTP header values keyed by header name.
    #[serde(default)]
    pub secret_header_values: BTreeMap<String, String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerParams>,
    #[serde(default)]
    pub protected_route: Option<GatewayProtectedRouteMutation>,
}

fn deserialize_new_upstream_spec<'de, D>(deserializer: D) -> Result<UpstreamConfig, D::Error>
where
    D: Deserializer<'de>,
{
    let mut value = serde_json::Value::deserialize(deserializer)?;
    if let Some(object) = value.as_object_mut() {
        object
            .entry("proxy_apps")
            .or_insert(serde_json::Value::Bool(false));
    }
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatewayEnrichPreviewParams {
    #[serde(default)]
    pub upstreams: Vec<String>,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub provider: GatewayEnrichmentProvider,
    #[serde(default)]
    pub max_upstreams: Option<usize>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayEnrichApplyParams {
    pub upstream: String,
    pub hint: String,
    pub metadata_hash: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatewayUsageMetricsParams {
    #[serde(default)]
    pub since_unix: Option<i64>,
    #[serde(default)]
    pub until_unix: Option<i64>,
    #[serde(default)]
    pub upstream: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub capability: Option<String>,
    #[serde(default)]
    pub operation: Option<String>,
    #[serde(default)]
    pub subject_scoped: Option<bool>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub client_version: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub bucket_count: Option<usize>,
    /// IANA zone name used for DST-correct local-hour aggregation.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Minutes east of UTC used as a compatibility fallback when timezone is absent.
    #[serde(default)]
    pub timezone_offset_minutes: Option<i32>,
    #[serde(default)]
    pub include_facets: Option<bool>,
    #[serde(default)]
    pub include_upstream_timeseries: bool,
    #[serde(default)]
    pub include_client_edges: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatewayUsageCallsParams {
    #[serde(default)]
    pub since_unix: Option<i64>,
    #[serde(default)]
    pub until_unix: Option<i64>,
    #[serde(default)]
    pub upstream: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub capability: Option<String>,
    #[serde(default)]
    pub operation: Option<String>,
    #[serde(default)]
    pub subject_scoped: Option<bool>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub client_version: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// Opaque keyset cursor returned by the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Request an exact COUNT(*) for this filter. Disabled by default.
    #[serde(default)]
    pub include_total: Option<bool>,
    /// Deprecated. Non-zero offsets are rejected to prevent deep scans.
    #[serde(default)]
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct GatewayEnrichmentScope {
    pub route_visible_upstreams: Option<BTreeSet<String>>,
    /// The authenticated OAuth subject resolved by the transport layer.
    /// This is intentionally carried out-of-band from action params so a
    /// caller cannot forge another subject through the `owner` field.
    pub oauth_subject: Option<String>,
}

impl GatewayEnrichmentScope {
    /// Enforce route scope for a single named upstream: `Err(unknown_upstream)`
    /// if `name` is outside the route-visible set. A `None` scope (root/unscoped
    /// caller) never errors. Shared by `gateway.enrich.*` and `gateway.usage.*`
    /// so both surfaces produce byte-identical out-of-scope errors.
    pub(crate) fn ensure_visible(&self, name: &str) -> Result<(), labby_runtime::error::ToolError> {
        if self
            .route_visible_upstreams
            .as_ref()
            .is_some_and(|visible| !visible.contains(name))
        {
            return Err(labby_runtime::error::ToolError::Sdk {
                sdk_kind: "unknown_upstream".to_string(),
                message: format!("unknown gateway upstream `{name}`"),
            });
        }
        Ok(())
    }

    /// The route-visible allowlist as an owned `Vec`, or `None` when unscoped.
    pub(crate) fn allowlist(&self) -> Option<Vec<String>> {
        self.route_visible_upstreams
            .as_ref()
            .map(|visible| visible.iter().cloned().collect())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayUpdatePatch {
    #[serde(default)]
    pub name: Option<String>,
    /// Absent leaves the label alone; `null` or blank clears it.
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub display_name: Option<Option<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub command: Option<Option<String>>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// Replace the plain launch environment; an empty map clears it.
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    /// Replace the plain HTTP headers; an empty map clears them.
    #[serde(default)]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub bearer_token_env: Option<Option<String>>,
    /// Replace environment-backed HTTP headers; an empty map clears them.
    #[serde(default)]
    pub headers_env: Option<BTreeMap<String, String>>,
    /// Absent leaves the address alone; `null` works it out from `url` again.
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub agent_host_url: Option<Option<String>>,
    #[serde(default)]
    pub proxy_resources: Option<bool>,
    #[serde(default)]
    pub proxy_prompts: Option<bool>,
    /// Agent Skills aggregation (SEP-2640) for this upstream.
    ///
    /// Absent leaves the current setting alone; `true`/`false` sets it.
    #[serde(default)]
    pub proxy_skills: Option<bool>,
    /// MCP App widget trust for this upstream. Absent leaves it alone.
    #[serde(default)]
    pub proxy_apps: Option<bool>,
    /// Whether people who are not administrators may use this upstream with
    /// the installation's access. Absent leaves it alone.
    #[serde(default)]
    pub share_with_members: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub expose_tools: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub expose_resources: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub expose_prompts: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub expose_skills: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub oauth: Option<Option<UpstreamOauthConfig>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub code_mode: Option<Option<CodeModeConfig>>,
}

/// Distinguish absent from null for `Option<Option<T>>` patch fields.
///
/// With plain `#[serde(default)]`, serde_json treats both absent fields and
/// explicit `null` as `None`, making it impossible to clear a field via patch.
/// This deserializer wraps the result in `Some(...)` so:
///
/// - absent → `None` (from `#[serde(default)]`)
/// - `null` → `Some(None)` (clear the field)
/// - `["a"]` → `Some(Some(["a"]))` (set the field)
fn deserialize_nullable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[cfg(test)]
#[path = "params_task_ms_tests.rs"]
mod task_ms_tests;

#[cfg(test)]
mod tests {
    use super::{GatewayAddParams, GatewayUpdatePatch};

    #[test]
    fn added_upstreams_do_not_trust_apps_unless_the_spec_opts_in() {
        let added: GatewayAddParams =
            serde_json::from_str(r#"{"spec":{"name":"new","url":"https://x/mcp"}}"#)
                .expect("add params");
        assert!(!added.spec.proxy_apps);
        let opted_in: GatewayAddParams = serde_json::from_str(
            r#"{"spec":{"name":"new","url":"https://x/mcp","proxy_apps":true}}"#,
        )
        .expect("add params");
        assert!(opted_in.spec.proxy_apps);
    }

    #[test]
    fn gateway_update_patch_can_clear_bearer_token_env() {
        let patch: GatewayUpdatePatch =
            serde_json::from_str(r#"{"bearer_token_env": null}"#).expect("patch");
        assert_eq!(patch.bearer_token_env, Some(None));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GatewayUpdateParams {
    pub name: String,
    pub patch: GatewayUpdatePatch,
    #[serde(default)]
    pub bearer_token_value: Option<String>,
    /// Write-only secret stdio env values keyed by child variable name.
    #[serde(default)]
    pub secret_env_values: BTreeMap<String, String>,
    /// Write-only secret HTTP header values keyed by header name.
    #[serde(default)]
    pub secret_header_values: BTreeMap<String, String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerParams>,
    #[serde(default)]
    pub protected_route: Option<GatewayProtectedRouteMutation>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayReloadParams {
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerParams>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayStatusParams {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayMcpToggleParams {
    pub name: String,
    #[serde(default)]
    pub cleanup: bool,
    #[serde(default)]
    pub aggressive: bool,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerParams>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayMcpRestartParams {
    pub name: String,
    /// Time to wait for the existing detached restart; zero only acknowledges acceptance.
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub aggressive: bool,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerParams>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GatewayMcpCleanupParams {
    pub name: String,
    #[serde(default)]
    pub aggressive: bool,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GatewayOauthNameParams {
    pub upstream: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GatewayOauthAuthorizeParams {
    pub upstream: String,
    /// Browser destination after the callback; must match a configured origin.
    #[serde(default)]
    pub return_to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ResourceLeaseCreateParams {
    pub resource: String,
    pub scopes: Vec<String>,
    pub ttl_secs: u64,
    pub owner: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ResourceLeaseRenewParams {
    pub id: String,
    pub ttl_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ResourceLeaseReleaseParams {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CodeModeSetParams {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub trusted_read_only_tools: Option<Vec<String>>,
    #[serde(default)]
    pub mcp_ui_enabled: Option<bool>,
    #[serde(default)]
    pub read_tool_enabled: Option<bool>,
    #[serde(default)]
    pub task_promotion: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_task_after_ms")]
    pub task_after_ms: Option<u64>,
    #[serde(default)]
    pub input_wait_ms: Option<u64>,
    #[serde(default)]
    pub trace_params: Option<bool>,
    #[serde(default)]
    pub result_shape_policy: Option<CodeModeResultShapePolicy>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_response_bytes: Option<usize>,
    #[serde(default)]
    pub max_response_tokens: Option<usize>,
    #[serde(default)]
    pub max_programmatic_response_bytes: Option<usize>,
    #[serde(default)]
    pub token_estimate_divisor: Option<u32>,
    #[serde(default)]
    pub max_log_entries: Option<usize>,
    #[serde(default)]
    pub max_log_bytes: Option<usize>,
    #[serde(default)]
    pub search_sources: Option<BTreeSet<CodeModeSearchSource>>,
    #[serde(default)]
    pub search_kinds: Option<BTreeSet<CodeModeSearchKind>>,
}

// The persisted TOML document represents integers as signed 64-bit values.
fn deserialize_task_after_ms<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<u64>::deserialize(deserializer)?;
    if value.is_some_and(|millis| millis > i64::MAX as u64) {
        return Err(serde::de::Error::custom(
            "task_after_ms exceeds the signed 64-bit integer range of the stored TOML document",
        ));
    }
    Ok(value)
}

/// Parameters for `gateway.discover` — read-only scan of external MCP configs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GatewayDiscoverParams {
    /// Limit discovery to these client kinds (e.g. `["cursor", "vscode"]`).
    /// Empty means scan all supported clients.
    #[serde(default)]
    pub clients: Vec<String>,
    /// Also return servers whose name already exists in the gateway config.
    #[serde(default)]
    pub include_existing: bool,
    /// Return redacted scan diagnostics alongside discovered servers.
    #[serde(default)]
    pub explain: bool,
}

/// Parameters for `gateway.import` — import discovered servers (disabled by default).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GatewayImportParams {
    /// Specific server names to import. Mutually exclusive with `all`.
    #[serde(default)]
    pub names: Vec<String>,
    /// Import every discovered server not already in the gateway config.
    #[serde(default)]
    pub all: bool,
    /// Limit discovery to these client kinds. Empty means scan all.
    #[serde(default)]
    pub clients: Vec<String>,
    /// Preview the exact import selection without mutating gateway configuration.
    #[serde(default)]
    pub dry_run: bool,
}
