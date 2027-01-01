use labby_primitives::action::{ActionSpec, ParamSpec};
use schemars::JsonSchema;

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayLoadoutStateSchema {
    #[serde(flatten)]
    loadout: labby_runtime::gateway_config::GatewayLoadoutConfig,
    restart_required: bool,
    pending_operation: Option<String>,
    runtime_present: bool,
    desired_present: bool,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayLoadoutStageResultSchema {
    loadout: labby_runtime::gateway_config::GatewayLoadoutConfig,
    restart_required: bool,
    pending_operation: Option<String>,
    restart_note: String,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct ProtectedMcpRouteStateSchema {
    #[serde(flatten)]
    route: labby_runtime::gateway_config::ProtectedMcpRouteConfig,
    restart_required: bool,
    pending_operation: Option<String>,
    runtime_present: bool,
    desired_present: bool,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct ProtectedMcpRouteStageResultSchema {
    route: labby_runtime::gateway_config::ProtectedMcpRouteConfig,
    restart_required: bool,
    pending_operation: Option<String>,
    restart_note: String,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct ProtectedMcpRouteTestResultSchema {
    ok: bool,
    route: labby_runtime::gateway_config::ProtectedMcpRouteConfig,
    resource: String,
    metadata_url: String,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayOauthClearResultSchema {
    ok: bool,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayOauthWaitResultSchema {
    authenticated: bool,
    timed_out: bool,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayPublicUrlsResultSchema {
    app: Option<String>,
    mcp_gateway: Option<String>,
    effective_mcp_gateway: Option<String>,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
#[serde(untagged)]
enum GatewayDiscoverResultSchema {
    Servers(Vec<super::types::DiscoveredServerView>),
    Explained(Box<super::types::ExplainedDiscoveryView>),
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayMcpDisableResultSchema {
    gateway: super::types::GatewayView,
    cleanup: Option<super::types::GatewayCleanupView>,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
#[serde(untagged)]
enum GatewayMcpRestartResultSchema {
    InFlight {
        completed: bool,
        in_flight: bool,
    },
    Completed {
        completed: bool,
        gateway: Box<super::types::GatewayView>,
        cleanup: super::types::GatewayCleanupView,
    },
    Pending {
        completed: bool,
    },
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayServersDocSchema {
    servers: Vec<GatewayServerRowSchema>,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayServerRowSchema {
    name: String,
    tool_count: Option<usize>,
    prompt_count: usize,
    resource_count: usize,
    tool_health: String,
    tool_last_error: Option<String>,
    discovery_mode: Option<String>,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayServerSchemaDoc {
    name: String,
    tools: Vec<GatewayServerToolSchemaRow>,
    health: String,
    last_error: Option<String>,
    catalog_source: String,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayServerToolSchemaRow {
    name: String,
    description: Option<String>,
    input_schema: Option<serde_json::Value>,
    output_schema: Option<serde_json::Value>,
    meta: Option<serde_json::Value>,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewaySkillsOperatorRowSchema {
    upstream: String,
    enabled: bool,
    trusted: bool,
    supports_skills: Option<bool>,
    exposure_patterns: Option<Vec<String>>,
    skills: Vec<GatewayOperatorSkillSchema>,
    discovered_count: usize,
    exposed_count: usize,
    rejected: Vec<GatewayOperatorSkillRejectionSchema>,
    excluded_count: usize,
    truncated: bool,
    cache_age_secs: u64,
    refreshing: bool,
    refresh_started_ago_secs: Option<u64>,
    retry_after_ms: Option<u64>,
    error: Option<String>,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayOperatorSkillSchema {
    name: String,
    identity: GatewaySkillIdentitySchema,
    uri: Option<String>,
    description: String,
    resource_count: usize,
    exposed: bool,
    exposure: GatewaySkillExposureSchema,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewaySkillIdentitySchema {
    provider: GatewaySkillProviderSchema,
    source_id: String,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewaySkillProviderSchema {
    kind: GatewaySkillProviderKindSchema,
    instance: String,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum GatewaySkillProviderKindSchema {
    Bundled,
    OperatorLocal,
    McpUpstream,
    ArtifactStore,
    Registry,
    Other(String),
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewaySkillExposureSchema {
    status: String,
    reason: String,
    matched_pattern: Option<String>,
}

#[allow(dead_code)]
#[derive(serde::Serialize, JsonSchema)]
struct GatewayOperatorSkillRejectionSchema {
    uri: String,
    reason: String,
    detail: String,
}

/// Actions whose authoritative result must not be cut off by the thin
/// client's ordinary request deadline.
///
/// The mutation entries hand durable persistence/reconciliation to an owned
/// task so cancellation cannot leave configuration half-committed.  A client
/// timeout would make their outcome ambiguous.  The OAuth wait entry is an
/// explicit long poll with its own caller-selected server-side bound.
pub const AUTHORITATIVE_RESULT_ACTIONS: &[&str] = &[
    "gateway.oauth.wait",
    "gateway.code_mode.set",
    "gateway.enrich.apply",
    "gateway.protected_route.add",
    "gateway.protected_route.update",
    "gateway.protected_route.remove",
    "gateway.protected_route.stage_add",
    "gateway.protected_route.stage_update",
    "gateway.protected_route.stage_remove",
    "gateway.loadout.add",
    "gateway.loadout.update",
    "gateway.loadout.patch",
    "gateway.loadout.remove",
    "gateway.loadout.stage_update",
    "gateway.loadout.stage_patch",
    "gateway.loadout.stage_remove",
    "gateway.service_config.set",
    "gateway.discover",
    "gateway.add",
    "gateway.update",
    "gateway.remove",
    "gateway.import",
    "gateway.import_pending.approve",
    "gateway.import_pending.reject",
    "gateway.import_tombstones.clear",
    "gateway.import_tombstones.restore",
    "gateway.reload",
    "gateway.mcp.enable",
    "gateway.mcp.disable",
    "gateway.mcp.restart",
];

#[must_use]
pub fn requires_authoritative_result(action: &str) -> bool {
    AUTHORITATIVE_RESULT_ACTIONS.contains(&action)
}

const NAME_PARAM: ParamSpec = ParamSpec::required("name", "string", "Gateway name");

const OPTIONAL_NAME_PARAM: ParamSpec =
    ParamSpec::optional("name", "string", "Optional gateway name filter");

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new("schema", "Return the parameter schema for a named action", "Schema").params(&[ParamSpec::required("action", "string", "Action name to describe")]),
    ActionSpec::new("gateway.list", "List configured gateways using the current cached runtime snapshot without connecting upstreams", "ServerView[]").admin().output(
            labby_primitives::action::schema_for::<Vec<super::view_models::ServerView>>),
    ActionSpec::new("gateway.ssh_hosts.list", "List concrete SSH host aliases from the gateway process account's OpenSSH config for remote stdio setup", "string[]").admin().output(labby_primitives::action::schema_for::<Vec<String>>),
    ActionSpec::new("gateway.skills.list", "Operator view of Agent Skills support, trust, validation, exposure, and cache state across gateway upstreams; optionally limit to one upstream", "UpstreamSkillsView[]").admin().params(&[ParamSpec::optional("upstream", "string", "Limit the listing to one upstream")]).output(
            labby_primitives::action::schema_for::<Vec<GatewaySkillsOperatorRowSchema>>),
    ActionSpec::new("gateway.code_mode.get", "Read gateway-wide Code Mode exposure and execution settings", "CodeModeConfig").admin().output(
            labby_primitives::action::schema_for::<labby_runtime::gateway_config::CodeModeConfig>),
    ActionSpec::new("gateway.code_mode.set", "Configure gateway Code Mode exposure and execution limits", "CodeModeConfig").admin().params(&[
            ParamSpec::optional("enabled", "boolean", "Whether the gateway advertises the Code Mode codemode surface"),
            ParamSpec::optional("trusted_read_only_tools", "array", "Deprecated compatibility list; codemode_read uses live MCP safety annotations"),
            ParamSpec::optional("mcp_ui_enabled", "boolean", "Whether the gateway advertises codemode_ui and its MCP App resources"),
            ParamSpec::optional("read_tool_enabled", "boolean", "Whether the gateway advertises and accepts the read-only codemode_read tool"),
            ParamSpec::optional("task_promotion", "boolean", "Whether long codemode runs from Tasks-capable clients are returned as MCP Tasks"),
            ParamSpec::optional("task_after_ms", "integer", "Milliseconds a Tasks-capable codemode run stays inline before it becomes an MCP Task"),
            ParamSpec::optional("input_wait_ms", "integer", "Milliseconds a codemode run waits for the caller to answer one forwarded upstream input request; the wait does not count against timeout_ms"),
            ParamSpec::optional("trace_params", "boolean", "Whether call traces include redacted and capped upstream tool params"),
            ParamSpec::optional("result_shape_policy", "string", "Final-result shaping policy for completed Code Mode runs: off or truncate"),
            ParamSpec::optional("timeout_ms", "integer", "Maximum wall-clock time for one Code Mode execution"),
            ParamSpec::optional("max_response_bytes", "integer", "Maximum serialized response envelope size"),
            ParamSpec::optional("max_response_tokens", "integer", "Approximate maximum response tokens"),
            ParamSpec::optional("max_programmatic_response_bytes", "integer", "Largest response budget a programmatic MCP client may request through tools/call _meta; 0 disables requests"),
            ParamSpec::optional("token_estimate_divisor", "integer", "Byte-to-token divisor used by response limiting"),
            ParamSpec::optional("max_log_entries", "integer", "Maximum captured console log lines per execution"),
            ParamSpec::optional("max_log_bytes", "integer", "Maximum captured console log bytes per execution"),
            ParamSpec::optional("search_sources", "string[]", "Replace the Code Mode discovery sources; personal_labby is the only one, and an empty array disables discovery"),
            ParamSpec::optional("search_kinds", "string[]", "Replace the Code Mode discovery artifact families: tool, skill, command, prompt, subagent, and/or snippet; an empty array disables all families"),
        ]).output(
            labby_primitives::action::schema_for::<labby_runtime::gateway_config::CodeModeConfig>),
    ActionSpec::new("gateway.server.get", "Get one unified server row by id", "ServerView").admin().params(&[ParamSpec::required("id", "string", "Unified server id")]).output(labby_primitives::action::schema_for::<super::view_models::ServerView>),
    ActionSpec::new("gateway.enrich.preview", "Preview Code Mode upstream hint proposals from cached gateway metadata", "GatewayEnrichmentPreviewView").admin().params(&[
            ParamSpec::optional("upstreams", "string[]", "Gateway upstream names to preview"),
            ParamSpec::optional("all", "boolean", "Preview enabled upstreams up to the max-upstreams cap"),
            ParamSpec::optional("provider", "string", "Preview provider: deterministic, claude, or codex"),
            ParamSpec::optional("max_upstreams", "integer", "Maximum enabled upstreams to preview when all=true, capped at 25"),
            ParamSpec::optional("timeout_ms", "integer", "Provider subprocess timeout in milliseconds"),
        ]).output(
            labby_primitives::action::schema_for::<super::types::GatewayEnrichmentPreviewView>),
    ActionSpec::new("gateway.enrich.apply", "Persist an operator-approved Code Mode upstream hint after hash validation", "GatewayHintApplyView").admin().params(&[
            ParamSpec::required("upstream", "string", "Gateway upstream name"),
            ParamSpec::required("hint", "string", "Approved one-line Code Mode capability hint"),
            ParamSpec::required("metadata_hash", "string", "Metadata hash from the preview proposal"),
        ]).output(
            labby_primitives::action::schema_for::<super::types::GatewayHintApplyView>),
    ActionSpec::new("gateway.usage.metrics", "Aggregate exact gateway usage analytics; rejects queries above 1000000 matching rows, and facet requests whose unfiltered time window exceeds 1000000 rows", "GatewayUsageMetricsView").admin().params(&[
            ParamSpec::optional("since_unix", "integer", "Only include calls at or after this Unix timestamp"),
            ParamSpec::optional("until_unix", "integer", "Only include calls at or before this Unix timestamp"),
            ParamSpec::optional("upstream", "string", "Restrict to one upstream name"),
            ParamSpec::optional("tool", "string", "Restrict to one qualified upstream::tool target"),
            ParamSpec::optional("capability", "string", "Restrict to one capability family"),
            ParamSpec::optional("operation", "string", "Restrict to one operation name"),
            ParamSpec::optional("subject_scoped", "boolean", "Restrict by OAuth subject scoping"),
            ParamSpec::optional("actor", "string", "Restrict to one actor subject"),
            ParamSpec::optional("client_name", "string", "Restrict to one exact self-reported MCP client name"),
            ParamSpec::optional("client_version", "string", "Restrict to one exact self-reported MCP client version"),
            ParamSpec::optional("agent_id", "string", "Restrict to one exact trusted Agent definition ID"),
            ParamSpec::optional("outcome", "string", "Restrict to one outcome; failed matches every non-ok outcome"),
            ParamSpec::optional("search", "string", "Case-insensitive search across target, capability, operation, actor, and outcome"),
            ParamSpec::optional("bucket_count", "integer", "Return this many complete-window time buckets, capped at 168"),
            ParamSpec::optional("timezone", "string", "IANA zone name for DST-correct local-hour aggregation"),
            ParamSpec::optional("timezone_offset_minutes", "integer", "Minutes east of UTC fallback when timezone is omitted (-1440 to 1440)"),
            ParamSpec::optional("include_upstream_timeseries", "boolean", "Include at most four upstream bucket series from the same read transaction as total timeseries; default false"),
            ParamSpec::optional("include_client_edges", "boolean", "Include calls grouped by inbound client identity, network origin and upstream (at most 500 rows, busiest first); default false"),
            ParamSpec::optional("include_facets", "boolean", "Include stable window-wide filter facets; returns invalid_param if any facet exceeds 1000 distinct values"),
        ]).output(
            labby_primitives::action::schema_for::<super::types::GatewayUsageMetricsView>),
    ActionSpec::new("gateway.usage.calls", "List raw gateway upstream call records, newest first", "GatewayUsageCallsView").admin().params(&[
            ParamSpec::optional("since_unix", "integer", "Only include calls at or after this Unix timestamp"),
            ParamSpec::optional("until_unix", "integer", "Only include calls at or before this Unix timestamp"),
            ParamSpec::optional("upstream", "string", "Restrict to one upstream name"),
            ParamSpec::optional("tool", "string", "Restrict to one qualified upstream::tool target"),
            ParamSpec::optional("capability", "string", "Restrict to one capability family"),
            ParamSpec::optional("operation", "string", "Restrict to one operation name"),
            ParamSpec::optional("subject_scoped", "boolean", "Restrict by OAuth subject scoping"),
            ParamSpec::optional("actor", "string", "Restrict to one actor subject"),
            ParamSpec::optional("client_name", "string", "Restrict to one exact self-reported MCP client name"),
            ParamSpec::optional("client_version", "string", "Restrict to one exact self-reported MCP client version"),
            ParamSpec::optional("agent_id", "string", "Restrict to one exact trusted Agent definition ID"),
            ParamSpec::optional("outcome", "string", "Restrict to one outcome; failed matches every non-ok outcome"),
            ParamSpec::optional("search", "string", "Case-insensitive search across target, capability, operation, actor, and outcome"),
            ParamSpec::optional("limit", "integer", "Max rows to return, capped at 1000 (default 100)"),
            ParamSpec::optional("cursor", "string", "Opaque keyset cursor returned by the previous page"),
            ParamSpec::optional("include_total", "boolean", "Compute exact matching row count (default false)"),
        ]).output(
            labby_primitives::action::schema_for::<super::types::GatewayUsageCallsView>),
    ActionSpec::new("gateway.supported_services", "List Lab services that declare setup metadata", "SupportedServiceView[]").admin().output(
            labby_primitives::action::schema_for::<Vec<super::service_catalog::SupportedServiceView>>),
    ActionSpec::new("gateway.loadout.list", "List reusable gateway capability loadouts, including Skills-over-MCP exposure policy", "GatewayLoadoutConfig[]").output(
            labby_primitives::action::schema_for::<
                Vec<labby_runtime::gateway_config::GatewayLoadoutConfig>,
            >),
    ActionSpec::new("gateway.loadout.list_state", "List desired Loadouts with pending restart state compared with this process's mounted projections", "GatewayLoadoutState[]").output(labby_primitives::action::schema_for::<Vec<GatewayLoadoutStateSchema>>),
    ActionSpec::new("gateway.loadout.get", "Get one reusable gateway capability loadout", "GatewayLoadoutConfig").params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >),
    ActionSpec::new("gateway.loadout.add", "Add a reusable gateway loadout that narrows upstreams, services, Tools, Resources, Prompts, Skills, and Code Mode, or holds single skills, snippets, and files", "GatewayLoadoutConfig").params(&[ParamSpec::required("loadout", "json", "Loadout config to validate and persist")]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >),
    ActionSpec::new("gateway.loadout.update", "Replace a reusable gateway loadout; active protected routes may require restart before changes can take effect", "GatewayLoadoutConfig").params(&[
            NAME_PARAM,
            ParamSpec::required("loadout", "json", "Replacement loadout config"),
        ]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >),
    ActionSpec::new("gateway.loadout.patch", "Patch selected fields on a reusable gateway loadout without resetting unspecified capability gates or selections", "GatewayLoadoutConfig").params(&[
            NAME_PARAM,
            ParamSpec::required("patch", "json", "Partial loadout fields to update; null description clears it and empty upstream/service arrays clear those selections. skills (skill:// SKILL.md URIs), snippets (names) and files (File Stash IDs) each hold exactly the listed items; [] holds none, null goes back to no list"),
        ]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >),
    ActionSpec::new("gateway.loadout.stage_update", "Persist a mounted Loadout replacement for the next Labby restart without changing the running route projection", "GatewayLoadoutStageResult").params(&[
            NAME_PARAM,
            ParamSpec::required("loadout", "json", "Replacement Loadout config to stage"),
        ]).output(
            labby_primitives::action::schema_for::<GatewayLoadoutStageResultSchema>),
    ActionSpec::new("gateway.loadout.stage_patch", "Patch a mounted Loadout in durable config for the next Labby restart", "GatewayLoadoutStageResult").params(&[
            NAME_PARAM,
            ParamSpec::required("patch", "json", "Partial Loadout fields to stage"),
        ]).output(
            labby_primitives::action::schema_for::<GatewayLoadoutStageResultSchema>),
    ActionSpec::new("gateway.loadout.stage_remove", "Remove a Loadout from desired config after its protected-route references have also been staged away", "GatewayLoadoutStageResult").params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<GatewayLoadoutStageResultSchema>),
    ActionSpec::new("gateway.loadout.remove", "Remove an unreferenced reusable gateway loadout", "GatewayLoadoutConfig").params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >),
    ActionSpec::new("gateway.protected_route.list", "List Gateway-managed public MCP routes protected by Lab OAuth", "ProtectedMcpRouteConfig[]").output(
            labby_primitives::action::schema_for::<
                Vec<labby_runtime::gateway_config::ProtectedMcpRouteConfig>,
            >),
    ActionSpec::new("gateway.protected_route.list_state", "List desired protected-route config with pending restart state compared with the routes mounted by this process", "ProtectedMcpRouteState[]").output(
            labby_primitives::action::schema_for::<Vec<ProtectedMcpRouteStateSchema>>),
    ActionSpec::new("gateway.protected_route.get", "Get one Gateway-managed protected MCP route", "ProtectedMcpRouteConfig").params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >),
    ActionSpec::new("gateway.protected_route.add", "Add a Gateway-managed protected MCP route", "ProtectedMcpRouteConfig").params(&[ParamSpec::required("route", "json", "Protected MCP route config to validate and persist")]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >),
    ActionSpec::new("gateway.protected_route.update", "Replace a Gateway-managed protected MCP route", "ProtectedMcpRouteConfig").params(&[
            NAME_PARAM,
            ParamSpec::required("route", "json", "Replacement protected MCP route config"),
        ]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >),
    ActionSpec::new("gateway.protected_route.remove", "Remove a Gateway-managed protected MCP route", "ProtectedMcpRouteConfig").params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >),
    ActionSpec::new("gateway.protected_route.stage_add", "Persist a gateway_subset protected route for the next Labby restart without pretending it is hot-mounted", "ProtectedMcpRouteStageResult").params(&[ParamSpec::required("route", "json", "Gateway-subset protected MCP route config to stage")]).output(
            labby_primitives::action::schema_for::<ProtectedMcpRouteStageResultSchema>),
    ActionSpec::new("gateway.protected_route.stage_update", "Persist a protected-route update involving a gateway_subset for the next Labby restart", "ProtectedMcpRouteStageResult").params(&[
            NAME_PARAM,
            ParamSpec::required("route", "json", "Replacement protected MCP route config to stage"),
        ]).output(
            labby_primitives::action::schema_for::<ProtectedMcpRouteStageResultSchema>),
    ActionSpec::new("gateway.protected_route.stage_remove", "Persist removal of a gateway_subset protected route for the next Labby restart", "ProtectedMcpRouteStageResult").params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<ProtectedMcpRouteStageResultSchema>),
    ActionSpec::new("gateway.protected_route.test", "Validate a proposed protected MCP route without saving it", "ProtectedMcpRouteTestResult").params(&[ParamSpec::required("route", "json", "Protected MCP route config to validate")]).output(
            labby_primitives::action::schema_for::<ProtectedMcpRouteTestResultSchema>),
    ActionSpec::new("gateway.service_config.get", "Read canonical config for one Lab-backed service", "ServiceConfigView").admin().params(&[ParamSpec::required("service", "string", "Service key")]).output(
            labby_primitives::action::schema_for::<super::types::ServiceConfigView>),
    ActionSpec::new("gateway.service_actions", "List compiled action metadata for one Lab-backed service", "ServiceActionView[]").admin().params(&[ParamSpec::required("service", "string", "Service key")]).output(
            labby_primitives::action::schema_for::<Vec<super::types::ServiceActionView>>),
    ActionSpec::new("gateway.service_config.set", "Write canonical config for one Lab-backed service", "ServiceConfigView").admin().params(&[
            ParamSpec::required("service", "string", "Service key"),
            ParamSpec::required("values", "json", "Env-field map to persist for this service"),
        ]).output(
            labby_primitives::action::schema_for::<super::types::ServiceConfigView>),
    ActionSpec::new("gateway.get", "Get one configured gateway", "GatewayView").admin().params(&[NAME_PARAM]).output(labby_primitives::action::schema_for::<super::types::GatewayView>),
    ActionSpec::new("gateway.client_config.get", "Get the MCP client configuration JSON for one gateway", "McpClientConfigView").admin().params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<super::types::McpClientConfigView>),
    ActionSpec::new("gateway.test", "Test a configured or proposed gateway without saving it (probing a stdio gateway runs its local command)", "GatewayTestResult").admin().params(&[
            ParamSpec::optional("name", "string", "Configured gateway name to test"),
            ParamSpec::optional("spec", "json", "Proposed gateway config payload to test without saving"),
        ]).output(
            labby_primitives::action::schema_for::<super::types::GatewayRuntimeView>),
    ActionSpec::new("gateway.discover", "Scan the machine for MCP server configs from known editors and tools (cursor, claude-code, claude-desktop, codex, windsurf, opencode, vscode, gemini). Read-only — does not modify config.", "DiscoveredServerView[] or ExplainedDiscoveryView when explain=true").admin().params(&[
            ParamSpec::optional("clients", "string[]", "Limit scan to these client kinds (e.g. [\"cursor\",\"vscode\"]). Empty means scan all."),
            ParamSpec::optional("include_existing", "boolean", "Also return servers already present in the gateway config"),
            ParamSpec::optional("explain", "boolean", "Return redacted scan diagnostics with the discovered servers"),
        ]).output(labby_primitives::action::schema_for::<GatewayDiscoverResultSchema>),
    ActionSpec::new("gateway.import", "Import discovered MCP servers into the gateway config as disabled-by-default entries. Servers are marked with their discovery source.", "ImportResultView").admin().params(&[
            ParamSpec::optional("all", "boolean", "Import every discovered server not already in the gateway config"),
            ParamSpec::optional("names", "string[]", "Specific server names to import. Mutually exclusive with `all`."),
            ParamSpec::optional("clients", "string[]", "Limit discovery to these client kinds. Empty means scan all."),
            ParamSpec::optional("dry_run", "boolean", "Preview the exact import selection without changing gateway configuration"),
        ]).output(labby_primitives::action::schema_for::<super::types::ImportResultView>),
    ActionSpec::new("gateway.import_pending.list", "List MCP servers discovered but waiting for operator approval (gateway_import_mode=pending)", "PendingImportView[]").admin().output(
            labby_primitives::action::schema_for::<Vec<super::types::PendingImportView>>),
    ActionSpec::new("gateway.import_pending.approve", "Approve a pending discovered server and add it to the gateway config as disabled-by-default", "PendingImportView").admin().params(&[ParamSpec::required("name", "string", "Name of the pending server to approve")]).output(
            labby_primitives::action::schema_for::<super::types::PendingImportView>),
    ActionSpec::new("gateway.import_pending.reject", "Reject a pending discovered server and tombstone it so it never re-appears", "PendingImportView").admin().params(&[ParamSpec::required("name", "string", "Name of the pending server to reject")]).output(
            labby_primitives::action::schema_for::<super::types::PendingImportView>),
    ActionSpec::new("gateway.import_tombstones.list", "List operator-deleted imported MCP servers that are suppressed from automatic re-import", "ImportTombstoneView[]").admin().output(
            labby_primitives::action::schema_for::<Vec<super::types::ImportTombstoneView>>),
    ActionSpec::new("gateway.import_tombstones.clear", "Clear one import tombstone so a previously deleted imported server can be imported again", "ImportTombstoneView[]").admin().params(&[
            NAME_PARAM,
            ParamSpec::optional("source_client", "string", "Client kind that originated the import (e.g. \"cursor\", \"vscode\"). Use to disambiguate when multiple tombstones share the same name."),
            ParamSpec::optional("source_path", "string", "Path of the client config file the server was imported from. Use to disambiguate when multiple tombstones share the same name."),
            ParamSpec::optional("server_name", "string", "Server name as it appeared in the source client config. Use to disambiguate when the gateway name differs from the original config key."),
            ParamSpec::optional("transport_fingerprint", "string", "Stable SHA-256 hash of the transport target (URL for HTTP, command+args for stdio). Use to uniquely identify the tombstone when name alone is ambiguous."),
        ]).output(
            labby_primitives::action::schema_for::<Vec<super::types::ImportTombstoneView>>),
    ActionSpec::new("gateway.import_tombstones.restore", "Atomically clear one import tombstone and restore the matching discovered server as disabled", "GatewayView").admin().params(&[
            NAME_PARAM,
            ParamSpec::optional("source_client", "string", "Client kind that originated the import (e.g. \"cursor\", \"vscode\"). Use to disambiguate when multiple tombstones share the same name."),
            ParamSpec::optional("source_path", "string", "Path of the client config file the server was imported from. Use to disambiguate when multiple tombstones share the same name."),
            ParamSpec::optional("server_name", "string", "Server name as it appeared in the source client config. Use to disambiguate when the gateway name differs from the original config key."),
            ParamSpec::optional("transport_fingerprint", "string", "Stable SHA-256 hash of the transport target (URL for HTTP, command+args for stdio). Use to uniquely identify the tombstone when name alone is ambiguous."),
        ]).output(labby_primitives::action::schema_for::<super::types::GatewayView>),
    ActionSpec::new("gateway.add", "Add a gateway and reconcile runtime state", "GatewayView").admin().params(&[
            ParamSpec::required("spec", "json", "Gateway config payload to persist. \
                    An upstream that uses the installation's own access (a local command, a Unix \
                    socket, or a saved token, header or sign-in) is open to administrators only \
                    unless `share_with_members` is true. \
                    TRUST BOUNDARY: when `command` is set (stdio transport), the gateway \
                    will spawn that command as a local subprocess with labby's full process \
                    environment. Only operators with admin access may call this action; \
                    the command and its arguments are validated against a spawn allowlist \
                    before being persisted, but callers must treat this as an admin-level \
                    code-execution primitive."),
            ParamSpec::optional("bearer_token_value", "string", "Write-only: raw bearer token to store securely. Never returned on reads. If bearer_token_env is omitted from the spec, a default env var name is derived from the gateway name."),
            ParamSpec::optional("secret_env_values", "object", "Write-only: secret stdio env values keyed by child variable name (^[A-Z][A-Z0-9_]*$; launcher, sandbox, loader, and LABBY_* names are refused). Stored in the credential file, referenced by name from the upstream's secret_env, and never returned on reads. Stdio upstreams only; each value is non-empty, single-line, and at most 16384 bytes; at most 32 per upstream. Replaces a plain env entry of the same name in the spec."),
            ParamSpec::optional("secret_header_values", "object", "Write-only: secret HTTP header values keyed by header name, such as X-API-Key. Stored in the credential file, referenced by name from the upstream's headers_env, and never returned on reads. Not for Authorization, which is bearer_token_value. Upstreams with an address only; each value is non-empty, single-line, and at most 16384 bytes; at most 32 per upstream. Replaces a plain header of the same name in the spec."),
            ParamSpec::optional("protected_route", "object", "Optional route mutation committed atomically with the gateway: {operation:'upsert', name?:existing_route_name, route:ProtectedMcpRouteConfig} or {operation:'remove', name:existing_route_name}. Omission preserves routes. Both drafts validate before persistence; private OAuth and credentials remain backend-owned. Installation scope only: Team routes require the separately scoped protected-route workflow. Startup-mounted gateway_subset routes require staged actions instead."),
        ]).output(labby_primitives::action::schema_for::<super::types::GatewayView>),
    ActionSpec::new("gateway.update", "Update a gateway and reconcile runtime state", "GatewayView").admin().params(&[
            NAME_PARAM,
            ParamSpec::required("patch", "json", "Partial gateway update payload. \
                    An upstream that uses the installation's own access (a local command, a Unix \
                    socket, or a saved token, header or sign-in) is open to administrators only \
                    unless `share_with_members` is true. \
                    TRUST BOUNDARY: if the patch sets or changes `command` (stdio transport), \
                    the gateway will spawn that command as a local subprocess. The command is \
                    validated against a spawn allowlist before being persisted, but this \
                    remains an admin-level code-execution primitive."),
            ParamSpec::optional("bearer_token_value", "string", "Write-only: raw bearer token to store securely. Never returned on reads. Requires bearer_token_env in patch or existing config."),
            ParamSpec::optional("secret_env_values", "object", "Write-only: secret stdio env values keyed by child variable name (^[A-Z][A-Z0-9_]*$; launcher, sandbox, loader, and LABBY_* names are refused). Stored in the credential file, referenced by name from the upstream's secret_env, and never returned on reads. Stdio upstreams only; each value is non-empty, single-line, and at most 16384 bytes; at most 32 per upstream. Adds or replaces the named values and keeps every other env entry; a plain env entry with the same name becomes secret."),
            ParamSpec::optional("secret_header_values", "object", "Write-only: secret HTTP header values keyed by header name, such as X-API-Key. Stored in the credential file, referenced by name from the upstream's headers_env, and never returned on reads. Not for Authorization, which is bearer_token_value. Upstreams with an address only; each value is non-empty, single-line, and at most 16384 bytes; at most 32 per upstream. Adds or replaces the named values and keeps every other header."),
            ParamSpec::optional("protected_route", "object", "Optional route mutation committed atomically with the gateway: {operation:'upsert', name?:existing_route_name, route:ProtectedMcpRouteConfig} or {operation:'remove', name:existing_route_name}. Omission preserves routes. Both drafts validate before persistence; private OAuth and credentials remain backend-owned. Installation scope only: Team routes require the separately scoped protected-route workflow. Startup-mounted gateway_subset routes require staged actions instead."),
        ]).output(labby_primitives::action::schema_for::<super::types::GatewayView>),
    ActionSpec::new("gateway.remove", "Remove a gateway and reconcile runtime state", "GatewayView").admin().destructive().params(&[NAME_PARAM]).output(labby_primitives::action::schema_for::<super::types::GatewayView>),
    ActionSpec::new("gateway.reload", "Reload gateways from config and reconcile runtime state", "GatewayCatalogDiff").admin().output(
            labby_primitives::action::schema_for::<super::types::GatewayCatalogDiff>),
    ActionSpec::new("gateway.status", "Refresh and return runtime gateway status", "GatewayRuntimeView[]").admin().params(&[ParamSpec::optional("name", "string", "Optional gateway name filter")]).output(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayRuntimeView>>),
    ActionSpec::new("gateway.interceptors.status", "Show each MCP interceptor set under [mcp.extensions.interceptors] (experimental): whether it works, its resolved policy, and how often it ran, refused, changed or failed", "InterceptorsStatus").admin().output(
            labby_primitives::action::schema_for::<crate::interceptors::status::InterceptorsStatus>),
    ActionSpec::new("gateway.discovered_tools", "List discovered upstream tool metadata and exposure state for one gateway", "GatewayToolExposureRowView[]").admin().params(&[NAME_PARAM]).output(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayToolExposureRowView>>),
    ActionSpec::new("gateway.discovered_resources", "List discovered upstream resources for one gateway", "string[]").admin().params(&[NAME_PARAM]).output(labby_primitives::action::schema_for::<Vec<String>>),
    ActionSpec::new("gateway.discovered_prompts", "List discovered upstream prompts for one gateway", "string[]").admin().params(&[NAME_PARAM]).output(labby_primitives::action::schema_for::<Vec<String>>),
    ActionSpec::new("gateway.servers", "List upstream MCP servers known to the gateway. Shared upstreams include \
                       cached capability counts and health; OAuth subject-scoped upstreams are \
                       marked request_scoped/not_probed until queried by an authenticated subject.", "GatewayServersDoc").admin().output(labby_primitives::action::schema_for::<GatewayServersDocSchema>),
    ActionSpec::new("gateway.schema", "Return tool schemas (input_schema + output_schema + meta) for one upstream MCP server, \
                       filtered by its exposure policy. OAuth upstreams are discovered live with \
                       the authenticated subject; other upstreams use the shared cache.", "GatewayServerSchema").params(&[ParamSpec::required("name", "string", "Upstream server name (as listed by gateway.servers).")]).output(labby_primitives::action::schema_for::<GatewayServerSchemaDoc>),
    ActionSpec::new("gateway.oauth.resource_lease.create", "Create an in-memory OAuth protected-resource lease", "ResourceLease").admin().params(&[
            ParamSpec::required("resource", "string", "Exact absolute HTTPS OAuth resource audience"),
            ParamSpec::required("scopes", "string[]", "Scopes accepted for the resource"),
            ParamSpec::required("ttl_secs", "integer", "Lease lifetime in seconds (1 through 86400)"),
            ParamSpec::required("owner", "string", "Bounded diagnostic owner label"),
        ]).output(
            labby_primitives::action::schema_for::<labby_auth::resource_registry::ResourceLease>),
    ActionSpec::new("gateway.oauth.resource_lease.renew", "Renew an active in-memory OAuth protected-resource lease", "ResourceLease").admin().params(&[
            ParamSpec::required("id", "string", "Opaque resource lease identifier"),
            ParamSpec::required("ttl_secs", "integer", "Replacement lease lifetime in seconds"),
        ]).output(
            labby_primitives::action::schema_for::<labby_auth::resource_registry::ResourceLease>),
    ActionSpec::new("gateway.oauth.resource_lease.release", "Release an active in-memory OAuth protected-resource lease", "ResourceLeaseReleaseView").admin().params(&[ParamSpec::required("id", "string", "Opaque resource lease identifier")]).output(
            labby_primitives::action::schema_for::<super::types::ResourceLeaseReleaseView>),
    ActionSpec::new("gateway.oauth.probe", "Probe a URL for OAuth support via RFC 8414 AS metadata discovery. \
                       Rejects userinfo, query strings, and fragments. Registers a transient \
                       OAuth manager keyed by URL host, port, and path; it is persisted only \
                       after a successful callback updates gateway config.", "ProbeResult").admin().params(&[ParamSpec::required("url", "string", "HTTPS URL of the upstream MCP server to probe for OAuth support")]).output(labby_primitives::action::schema_for::<super::oauth::ProbeResult>),
    ActionSpec::new("gateway.oauth.authorize", "Authorize an upstream for the authenticated caller using a non-admin transport scope. Open the returned URL in a browser signed into the same Labby account, then retry the upstream call. Does not grant admin scope or use shared credentials.", "BeginAuthorization").params(&[
            ParamSpec::required("upstream", "string", "Configured upstream name"),
            ParamSpec::optional("return_to", "string", "https URL to return the browser to after the callback; its origin must be in [auth] personal_oauth_return_origins"),
        ]).output(
            labby_primitives::action::schema_for::<labby_auth::upstream::types::BeginAuthorization>),
    ActionSpec::new("gateway.oauth.start", "Start the upstream OAuth flow for the shared gateway credential and return the browser authorization URL", "BeginAuthorization").admin().params(&[ParamSpec::required("upstream", "string", "Configured upstream name")]).output(
            labby_primitives::action::schema_for::<labby_auth::upstream::types::BeginAuthorization>),
    ActionSpec::new("gateway.oauth.status", "Read upstream OAuth status for the shared gateway credential", "UpstreamOauthStatusView").admin().params(&[ParamSpec::required("upstream", "string", "Configured upstream name")]).output(
            labby_primitives::action::schema_for::<super::oauth::UpstreamOauthStatusView>),
    ActionSpec::new("gateway.oauth.clear", "Clear stored upstream OAuth credentials for the shared gateway credential", "ok").admin().params(&[ParamSpec::required("upstream", "string", "Configured upstream name")]).output(labby_primitives::action::schema_for::<GatewayOauthClearResultSchema>),
    ActionSpec::new("gateway.oauth.google_revoke", "Explicitly revoke the central Google provider credential selected by an upstream. This also revokes dependent inbound Labby grants and evicts all cached OAuth clients.", "GoogleProviderInvalidation").admin().destructive().params(&[
            ParamSpec::required("upstream", "string", "Configured upstream using credential.source=google_provider"),
            ParamSpec::required("confirm", "boolean", "Must be true because this revokes a shared credential"),
        ]).output(
            labby_primitives::action::schema_for::<labby_auth::types::GoogleProviderInvalidation>),
    ActionSpec::new("gateway.oauth.wait", "Poll gateway.oauth.status until the upstream is authenticated or timeout elapses. \
                       Returns {authenticated: bool, timed_out: bool}. \
                       Moves the --wait poll loop out of the CLI into shared dispatch (Q-H3).", "{authenticated: bool, timed_out: bool}").admin().params(&[
            ParamSpec::required("upstream", "string", "Configured upstream name to wait on"),
            ParamSpec::optional("timeout_secs", "integer", "Maximum seconds to wait (default: 120)"),
        ]).output(labby_primitives::action::schema_for::<GatewayOauthWaitResultSchema>),
    ActionSpec::new("gateway.mcp.enable", "Enable an upstream MCP server so new sessions discover and proxy it again", "GatewayView").admin().params(&[NAME_PARAM]).output(labby_primitives::action::schema_for::<super::types::GatewayView>),
    ActionSpec::new("gateway.mcp.list", "List the current upstream MCP runtime snapshot, discovery counts, and likely stale process counts without connecting upstreams", "GatewayMcpRuntimeView[]").admin().params(&[OPTIONAL_NAME_PARAM]).output(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayMcpRuntimeView>>),
    ActionSpec::new("gateway.host.metrics", "Sample daemon-visible host CPU, memory, root filesystem usage and network rates; unsupported fields are null", "HostMetrics").admin().output(
            labby_primitives::action::schema_for::<super::host_metrics::HostMetrics>),
    ActionSpec::new("gateway.clients.list", "List inbound MCP clients/sessions currently connected to this gateway. Best-effort — reflects the most recently observed connect events, not a strict live liveness view", "GatewayClientView[]").admin().output(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayClientView>>),
    ActionSpec::new("gateway.mcp.disable", "Disable an upstream MCP server and optionally clean up running processes", "GatewayView + optional cleanup result").admin().params(&[
            NAME_PARAM,
            ParamSpec::optional("cleanup", "boolean", "When true, run runtime cleanup after disabling"),
            ParamSpec::optional("aggressive", "boolean", "When true, cleanup also stops processes that a leftover runtime started outside its own process group"),
        ]).output(labby_primitives::action::schema_for::<GatewayMcpDisableResultSchema>),
    ActionSpec::new("gateway.mcp.restart", "Replace one enabled upstream MCP connection, clean up stale runtime processes, and reconnect it", "GatewayView + cleanup result").admin().params(&[
            NAME_PARAM,
            ParamSpec::optional("aggressive", "boolean", "When true, cleanup also stops processes that a leftover runtime started outside its own process group"),
            ParamSpec::optional("wait_ms", "integer", "Wait for completion for 0..=300000 milliseconds (default 20000). Zero returns acceptance without waiting; completed=false never means the restart finished."),
        ]).output(labby_primitives::action::schema_for::<GatewayMcpRestartResultSchema>),
    ActionSpec::new("gateway.mcp.cleanup", "Stop or preview the processes Labby started for one upstream MCP server", "GatewayCleanupView").admin().params(&[
            NAME_PARAM,
            ParamSpec::optional("aggressive", "boolean", "When true, cleanup also stops processes that a leftover runtime started outside its own process group"),
            ParamSpec::optional("dry_run", "boolean", "When true, preview cleanup matches without killing anything"),
        ]).output(
            labby_primitives::action::schema_for::<super::types::GatewayCleanupView>),
    ActionSpec::new("gateway.public_urls.get", "Read the resolved canonical public URL pair (app and MCP gateway). \
                       Merges LABBY_PUBLIC_URL / LABBY_MCP_GATEWAY_URL env vars over config.toml \
                       [public_urls] section and the legacy [auth].public_url field.", "{app: string?, mcp_gateway: string?, effective_mcp_gateway: string?}").admin().output(labby_primitives::action::schema_for::<GatewayPublicUrlsResultSchema>),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::ACTIONS;

    /// `destructive` means "can cause permanent loss of data that cannot be
    /// quickly and easily regenerated" — see the doc comment on
    /// `ActionSpec::destructive`. It is deliberately narrower than "mutates
    /// state", so config writes, imports of disabled-by-default entries,
    /// reversible tombstone operations, process kills, and in-memory lease
    /// releases are all NOT destructive. Only two gateway actions clear the
    /// bar:
    ///
    /// - `gateway.remove` deletes an operator-authored upstream config entry
    ///   (command line, args, token env bindings) with no undo path.
    /// - `gateway.oauth.google_revoke` revokes a credential at Google and
    ///   cascades to dependent inbound grants; recovery requires a fresh
    ///   interactive consent flow, which is not "quick and easy".
    ///
    /// Do not re-add an action here because it merely feels dangerous. The
    /// gate for admin-only-but-not-destructive actions is `requires_admin`.
    #[test]
    fn gateway_destructive_actions_are_intentional() {
        let expected = BTreeSet::from(["gateway.remove", "gateway.oauth.google_revoke"]);
        let actual = ACTIONS
            .iter()
            .filter(|spec| spec.destructive)
            .map(|spec| spec.name)
            .collect::<BTreeSet<_>>();

        assert_eq!(actual, expected);
    }

    #[test]
    fn gateway_code_mode_actions_are_primary_catalog_entries() {
        let get = ACTIONS
            .iter()
            .find(|spec| spec.name == "gateway.code_mode.get")
            .expect("gateway.code_mode.get catalog entry");
        assert!(!get.destructive);

        let set = ACTIONS
            .iter()
            .find(|spec| spec.name == "gateway.code_mode.set")
            .expect("gateway.code_mode.set catalog entry");
        assert!(!set.destructive);
        let params: Vec<&str> = set.params.iter().map(|param| param.name).collect();
        for param in [
            "enabled",
            "mcp_ui_enabled",
            "read_tool_enabled",
            "task_promotion",
            "task_after_ms",
            "input_wait_ms",
            "trace_params",
            "result_shape_policy",
            "timeout_ms",
            "max_response_bytes",
            "max_response_tokens",
            "max_programmatic_response_bytes",
            "token_estimate_divisor",
            "max_log_entries",
            "max_log_bytes",
            "search_sources",
            "search_kinds",
        ] {
            assert!(
                params.contains(&param),
                "gateway.code_mode.set catalog missing {param}; have {params:?}"
            );
        }
    }

    #[test]
    fn gateway_code_mode_actions_are_catalog_entries() {
        let get = ACTIONS
            .iter()
            .find(|spec| spec.name == "gateway.code_mode.get")
            .expect("gateway.code_mode.get catalog entry");
        assert!(!get.destructive);

        let set = ACTIONS
            .iter()
            .find(|spec| spec.name == "gateway.code_mode.set")
            .expect("gateway.code_mode.set catalog entry");
        assert!(!set.destructive);
    }

    // ── A-H2 / S5: requires_admin field tests ────────────────────────────────

    #[test]
    fn help_and_schema_do_not_require_admin() {
        for name in ["help", "schema", "gateway.help", "gateway.schema"] {
            if let Some(spec) = ACTIONS.iter().find(|s| s.name == name) {
                assert!(
                    !spec.requires_admin,
                    "`{name}` should not require admin — it is a discovery action"
                );
            }
        }
        // The two that are definitely present
        let help = ACTIONS.iter().find(|s| s.name == "help").expect("help");
        assert!(!help.requires_admin);
        let schema = ACTIONS.iter().find(|s| s.name == "schema").expect("schema");
        assert!(!schema.requires_admin);
    }

    /// `requires_admin` is the transport ceiling for installation-scoped
    /// platform administration. Team-scoped policy (`gateway.loadout.*`,
    /// `gateway.protected_route.*`) is authorized by the durable Team role
    /// instead, so those actions must not demand `lab:admin`.
    #[test]
    fn requires_admin_marks_exactly_the_platform_scoped_actions() {
        for spec in ACTIONS {
            let discovery = matches!(
                spec.name,
                "help" | "schema" | "gateway.help" | "gateway.schema"
            );
            let team_scoped = spec.name.starts_with("gateway.loadout.")
                || spec.name.starts_with("gateway.protected_route.");
            assert_eq!(
                spec.requires_admin,
                !(discovery || team_scoped || spec.name == "gateway.oauth.authorize"),
                "`{}` requires_admin={} disagrees with its authority class",
                spec.name,
                spec.requires_admin
            );
        }
    }

    // ── Q-H3: gateway.oauth.wait catalog entry ─────────────────────────────

    #[test]
    fn gateway_oauth_google_revoke_is_destructive_and_confirmed() {
        let spec = ACTIONS
            .iter()
            .find(|spec| spec.name == "gateway.oauth.google_revoke")
            .expect("gateway.oauth.google_revoke should be in the catalog");
        assert!(spec.destructive);
        assert!(spec.requires_admin);
        assert_eq!(spec.returns, "GoogleProviderInvalidation");
        let param_names: Vec<&str> = spec.params.iter().map(|param| param.name).collect();
        assert!(param_names.contains(&"upstream"));
        assert!(param_names.contains(&"confirm"));
    }

    #[test]
    fn gateway_oauth_wait_is_in_catalog() {
        let spec = ACTIONS
            .iter()
            .find(|s| s.name == "gateway.oauth.wait")
            .expect("gateway.oauth.wait should be in the catalog");
        // Not destructive (read-like poll), but requires admin.
        assert!(
            !spec.destructive,
            "gateway.oauth.wait should not be destructive"
        );
        assert!(
            spec.requires_admin,
            "gateway.oauth.wait should require admin"
        );
        let param_names: Vec<&str> = spec.params.iter().map(|p| p.name).collect();
        assert!(param_names.contains(&"upstream"), "missing upstream param");
        assert!(
            param_names.contains(&"timeout_secs"),
            "missing timeout_secs param"
        );
    }

    #[test]
    fn shared_gateway_oauth_actions_do_not_advertise_subject_overrides() {
        for action in [
            "gateway.oauth.start",
            "gateway.oauth.status",
            "gateway.oauth.clear",
            "gateway.oauth.wait",
        ] {
            let spec = ACTIONS
                .iter()
                .find(|spec| spec.name == action)
                .expect("shared OAuth action should be in the catalog");
            assert!(
                spec.params.iter().all(|param| param.name != "subject"),
                "{action} must not advertise an unsupported subject override"
            );
        }
    }
}
