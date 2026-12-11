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
    "gateway.virtual_server.enable",
    "gateway.virtual_server.disable",
    "gateway.virtual_server.remove",
    "gateway.virtual_server.quarantine.restore",
    "gateway.virtual_server.set_surface",
    "gateway.virtual_server.set_mcp_policy",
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

const NAME_PARAM: ParamSpec = ParamSpec {
    name: "name",
    ty: "string",
    required: true,
    description: "Gateway name",
};

const OPTIONAL_NAME_PARAM: ParamSpec = ParamSpec {
    name: "name",
    ty: "string",
    required: false,
    description: "Optional gateway name filter",
};

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "help",
        description: "Show this action catalog",
        destructive: false,
        requires_admin: false,
        returns: "Catalog",
        output_schema: None,
        params: &[],
    },
    ActionSpec {
        name: "schema",
        description: "Return the parameter schema for a named action",
        destructive: false,
        requires_admin: false,
        returns: "Schema",
        output_schema: None,
        params: &[ParamSpec {
            name: "action",
            ty: "string",
            required: true,
            description: "Action name to describe",
        }],
    },
    ActionSpec {
        name: "gateway.list",
        description: "List configured gateways using the current cached runtime snapshot without connecting upstreams",
        destructive: false,
        requires_admin: true,
        returns: "ServerView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::view_models::ServerView>>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.ssh_hosts.list",
        description: "List concrete SSH host aliases from the gateway process account's OpenSSH config for remote stdio setup",
        destructive: false,
        requires_admin: true,
        returns: "string[]",
        output_schema: Some(labby_primitives::action::schema_for::<Vec<String>>),
        params: &[],
    },
    ActionSpec {
        name: "gateway.skills.list",
        description: "Operator view of Agent Skills support, trust, validation, exposure, and cache state across gateway upstreams; optionally limit to one upstream",
        destructive: false,
        requires_admin: true,
        returns: "UpstreamSkillsView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<GatewaySkillsOperatorRowSchema>>,
        ),
        params: &[ParamSpec {
            name: "upstream",
            ty: "string",
            required: false,
            description: "Limit the listing to one upstream",
        }],
    },
    ActionSpec {
        name: "gateway.code_mode.get",
        description: "Read gateway-wide Code Mode exposure and execution settings",
        destructive: false,
        requires_admin: true,
        returns: "CodeModeConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_runtime::gateway_config::CodeModeConfig>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.code_mode.set",
        description: "Configure gateway Code Mode exposure and execution limits",
        destructive: false,
        requires_admin: true,
        returns: "CodeModeConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_runtime::gateway_config::CodeModeConfig>,
        ),
        params: &[
            ParamSpec {
                name: "enabled",
                ty: "boolean",
                required: false,
                description: "Whether the gateway advertises the Code Mode codemode surface",
            },
            ParamSpec {
                name: "trusted_read_only_tools",
                ty: "array",
                required: false,
                description: "Deprecated compatibility list; codemode_read uses live MCP safety annotations",
            },
            ParamSpec {
                name: "mcp_ui_enabled",
                ty: "boolean",
                required: false,
                description: "Whether the gateway advertises codemode_ui and its MCP App resources",
            },
            ParamSpec {
                name: "read_tool_enabled",
                ty: "boolean",
                required: false,
                description: "Whether the gateway advertises and accepts the read-only codemode_read tool",
            },
            ParamSpec {
                name: "task_promotion",
                ty: "boolean",
                required: false,
                description: "Whether long codemode runs from Tasks-capable clients are returned as MCP Tasks",
            },
            ParamSpec {
                name: "task_after_ms",
                ty: "integer",
                required: false,
                description: "Milliseconds a Tasks-capable codemode run stays inline before it becomes an MCP Task",
            },
            ParamSpec {
                name: "input_wait_ms",
                ty: "integer",
                required: false,
                description: "Milliseconds a codemode run waits for the caller to answer one forwarded upstream input request; the wait does not count against timeout_ms",
            },
            ParamSpec {
                name: "trace_params",
                ty: "boolean",
                required: false,
                description: "Whether call traces include redacted and capped upstream tool params",
            },
            ParamSpec {
                name: "result_shape_policy",
                ty: "string",
                required: false,
                description: "Final-result shaping policy for completed Code Mode runs: off or truncate",
            },
            ParamSpec {
                name: "timeout_ms",
                ty: "integer",
                required: false,
                description: "Maximum wall-clock time for one Code Mode execution",
            },
            ParamSpec {
                name: "max_response_bytes",
                ty: "integer",
                required: false,
                description: "Maximum serialized response envelope size",
            },
            ParamSpec {
                name: "max_response_tokens",
                ty: "integer",
                required: false,
                description: "Approximate maximum response tokens",
            },
            ParamSpec {
                name: "max_programmatic_response_bytes",
                ty: "integer",
                required: false,
                description: "Largest response budget a programmatic MCP client may request through tools/call _meta; 0 disables requests",
            },
            ParamSpec {
                name: "token_estimate_divisor",
                ty: "integer",
                required: false,
                description: "Byte-to-token divisor used by response limiting",
            },
            ParamSpec {
                name: "max_log_entries",
                ty: "integer",
                required: false,
                description: "Maximum captured console log lines per execution",
            },
            ParamSpec {
                name: "max_log_bytes",
                ty: "integer",
                required: false,
                description: "Maximum captured console log bytes per execution",
            },
            ParamSpec {
                name: "search_sources",
                ty: "string[]",
                required: false,
                description: "Replace the Code Mode discovery sources: personal_labby, team_depot, and/or public_depot; an empty array disables all sources",
            },
            ParamSpec {
                name: "search_kinds",
                ty: "string[]",
                required: false,
                description: "Replace the Code Mode discovery artifact families: tool, skill, command, prompt, subagent, and/or snippet; an empty array disables all families",
            },
        ],
    },
    ActionSpec {
        name: "gateway.server.get",
        description: "Get one unified server row by id",
        destructive: false,
        requires_admin: true,
        returns: "ServerView",
        output_schema: Some(labby_primitives::action::schema_for::<super::view_models::ServerView>),
        params: &[ParamSpec {
            name: "id",
            ty: "string",
            required: true,
            description: "Unified server id",
        }],
    },
    ActionSpec {
        name: "gateway.enrich.preview",
        description: "Preview Code Mode upstream hint proposals from cached gateway metadata",
        destructive: false,
        requires_admin: true,
        returns: "GatewayEnrichmentPreviewView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::GatewayEnrichmentPreviewView>,
        ),
        params: &[
            ParamSpec {
                name: "upstreams",
                ty: "string[]",
                required: false,
                description: "Gateway upstream names to preview",
            },
            ParamSpec {
                name: "all",
                ty: "boolean",
                required: false,
                description: "Preview enabled upstreams up to the max-upstreams cap",
            },
            ParamSpec {
                name: "provider",
                ty: "string",
                required: false,
                description: "Preview provider: deterministic, claude, or codex",
            },
            ParamSpec {
                name: "max_upstreams",
                ty: "integer",
                required: false,
                description: "Maximum enabled upstreams to preview when all=true, capped at 25",
            },
            ParamSpec {
                name: "timeout_ms",
                ty: "integer",
                required: false,
                description: "Provider subprocess timeout in milliseconds",
            },
        ],
    },
    ActionSpec {
        name: "gateway.enrich.apply",
        description: "Persist an operator-approved Code Mode upstream hint after hash validation",
        destructive: false,
        requires_admin: true,
        returns: "GatewayHintApplyView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::GatewayHintApplyView>,
        ),
        params: &[
            ParamSpec {
                name: "upstream",
                ty: "string",
                required: true,
                description: "Gateway upstream name",
            },
            ParamSpec {
                name: "hint",
                ty: "string",
                required: true,
                description: "Approved one-line Code Mode capability hint",
            },
            ParamSpec {
                name: "metadata_hash",
                ty: "string",
                required: true,
                description: "Metadata hash from the preview proposal",
            },
        ],
    },
    ActionSpec {
        name: "gateway.usage.metrics",
        description: "Aggregate exact gateway usage analytics; rejects queries above 1000000 matching rows, and facet requests whose unfiltered time window exceeds 1000000 rows",
        destructive: false,
        requires_admin: true,
        returns: "GatewayUsageMetricsView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::GatewayUsageMetricsView>,
        ),
        params: &[
            ParamSpec {
                name: "since_unix",
                ty: "integer",
                required: false,
                description: "Only include calls at or after this Unix timestamp",
            },
            ParamSpec {
                name: "until_unix",
                ty: "integer",
                required: false,
                description: "Only include calls at or before this Unix timestamp",
            },
            ParamSpec {
                name: "upstream",
                ty: "string",
                required: false,
                description: "Restrict to one upstream name",
            },
            ParamSpec {
                name: "tool",
                ty: "string",
                required: false,
                description: "Restrict to one qualified upstream::tool target",
            },
            ParamSpec {
                name: "capability",
                ty: "string",
                required: false,
                description: "Restrict to one capability family",
            },
            ParamSpec {
                name: "operation",
                ty: "string",
                required: false,
                description: "Restrict to one operation name",
            },
            ParamSpec {
                name: "subject_scoped",
                ty: "boolean",
                required: false,
                description: "Restrict by OAuth subject scoping",
            },
            ParamSpec {
                name: "actor",
                ty: "string",
                required: false,
                description: "Restrict to one actor subject",
            },
            ParamSpec {
                name: "client_name",
                ty: "string",
                required: false,
                description: "Restrict to one exact self-reported MCP client name",
            },
            ParamSpec {
                name: "client_version",
                ty: "string",
                required: false,
                description: "Restrict to one exact self-reported MCP client version",
            },
            ParamSpec {
                name: "agent_id",
                ty: "string",
                required: false,
                description: "Restrict to one exact trusted Agent definition ID",
            },
            ParamSpec {
                name: "outcome",
                ty: "string",
                required: false,
                description: "Restrict to one outcome; failed matches every non-ok outcome",
            },
            ParamSpec {
                name: "search",
                ty: "string",
                required: false,
                description: "Case-insensitive search across target, capability, operation, actor, and outcome",
            },
            ParamSpec {
                name: "bucket_count",
                ty: "integer",
                required: false,
                description: "Return this many complete-window time buckets, capped at 168",
            },
            ParamSpec {
                name: "timezone",
                ty: "string",
                required: false,
                description: "IANA zone name for DST-correct local-hour aggregation",
            },
            ParamSpec {
                name: "timezone_offset_minutes",
                ty: "integer",
                required: false,
                description: "Minutes east of UTC fallback when timezone is omitted (-1440 to 1440)",
            },
            ParamSpec {
                name: "include_upstream_timeseries",
                ty: "boolean",
                required: false,
                description: "Include at most four upstream bucket series from the same read transaction as total timeseries; default false",
            },
            ParamSpec {
                name: "include_client_edges",
                ty: "boolean",
                required: false,
                description: "Include calls grouped by inbound client identity, network origin and upstream (at most 500 rows, busiest first); default false",
            },
            ParamSpec {
                name: "include_facets",
                ty: "boolean",
                required: false,
                description: "Include stable window-wide filter facets; returns invalid_param if any facet exceeds 1000 distinct values",
            },
        ],
    },
    ActionSpec {
        name: "gateway.usage.calls",
        description: "List raw gateway upstream call records, newest first",
        destructive: false,
        requires_admin: true,
        returns: "GatewayUsageCallsView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::GatewayUsageCallsView>,
        ),
        params: &[
            ParamSpec {
                name: "since_unix",
                ty: "integer",
                required: false,
                description: "Only include calls at or after this Unix timestamp",
            },
            ParamSpec {
                name: "until_unix",
                ty: "integer",
                required: false,
                description: "Only include calls at or before this Unix timestamp",
            },
            ParamSpec {
                name: "upstream",
                ty: "string",
                required: false,
                description: "Restrict to one upstream name",
            },
            ParamSpec {
                name: "tool",
                ty: "string",
                required: false,
                description: "Restrict to one qualified upstream::tool target",
            },
            ParamSpec {
                name: "capability",
                ty: "string",
                required: false,
                description: "Restrict to one capability family",
            },
            ParamSpec {
                name: "operation",
                ty: "string",
                required: false,
                description: "Restrict to one operation name",
            },
            ParamSpec {
                name: "subject_scoped",
                ty: "boolean",
                required: false,
                description: "Restrict by OAuth subject scoping",
            },
            ParamSpec {
                name: "actor",
                ty: "string",
                required: false,
                description: "Restrict to one actor subject",
            },
            ParamSpec {
                name: "client_name",
                ty: "string",
                required: false,
                description: "Restrict to one exact self-reported MCP client name",
            },
            ParamSpec {
                name: "client_version",
                ty: "string",
                required: false,
                description: "Restrict to one exact self-reported MCP client version",
            },
            ParamSpec {
                name: "agent_id",
                ty: "string",
                required: false,
                description: "Restrict to one exact trusted Agent definition ID",
            },
            ParamSpec {
                name: "outcome",
                ty: "string",
                required: false,
                description: "Restrict to one outcome; failed matches every non-ok outcome",
            },
            ParamSpec {
                name: "search",
                ty: "string",
                required: false,
                description: "Case-insensitive search across target, capability, operation, actor, and outcome",
            },
            ParamSpec {
                name: "limit",
                ty: "integer",
                required: false,
                description: "Max rows to return, capped at 1000 (default 100)",
            },
            ParamSpec {
                name: "cursor",
                ty: "string",
                required: false,
                description: "Opaque keyset cursor returned by the previous page",
            },
            ParamSpec {
                name: "include_total",
                ty: "boolean",
                required: false,
                description: "Compute exact matching row count (default false)",
            },
        ],
    },
    ActionSpec {
        name: "gateway.supported_services",
        description: "List metadata-backed Lab services that can be added as virtual servers",
        destructive: false,
        requires_admin: true,
        returns: "SupportedServiceView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::service_catalog::SupportedServiceView>>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.loadout.list",
        description: "List reusable gateway capability loadouts, including Skills-over-MCP exposure policy",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutConfig[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                Vec<labby_runtime::gateway_config::GatewayLoadoutConfig>,
            >,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.loadout.list_state",
        description: "List desired Loadouts with pending restart state compared with this process's mounted projections",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutState[]",
        output_schema: Some(labby_primitives::action::schema_for::<Vec<GatewayLoadoutStateSchema>>),
        params: &[],
    },
    ActionSpec {
        name: "gateway.loadout.get",
        description: "Get one reusable gateway capability loadout",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.loadout.add",
        description: "Add a reusable gateway loadout that narrows upstreams, services, Tools, Resources, Prompts, Skills, and Code Mode",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >,
        ),
        params: &[ParamSpec {
            name: "loadout",
            ty: "json",
            required: true,
            description: "Loadout config to validate and persist",
        }],
    },
    ActionSpec {
        name: "gateway.loadout.update",
        description: "Replace a reusable gateway loadout; active protected routes may require restart before changes can take effect",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "loadout",
                ty: "json",
                required: true,
                description: "Replacement loadout config",
            },
        ],
    },
    ActionSpec {
        name: "gateway.loadout.patch",
        description: "Patch selected fields on a reusable gateway loadout without resetting unspecified capability gates or selections",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "patch",
                ty: "json",
                required: true,
                description: "Partial loadout fields to update; null description clears it and empty upstream/service arrays clear those selections",
            },
        ],
    },
    ActionSpec {
        name: "gateway.loadout.stage_update",
        description: "Persist a mounted Loadout replacement for the next Labby restart without changing the running route projection",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutStageResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<GatewayLoadoutStageResultSchema>,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "loadout",
                ty: "json",
                required: true,
                description: "Replacement Loadout config to stage",
            },
        ],
    },
    ActionSpec {
        name: "gateway.loadout.stage_patch",
        description: "Patch a mounted Loadout in durable config for the next Labby restart",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutStageResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<GatewayLoadoutStageResultSchema>,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "patch",
                ty: "json",
                required: true,
                description: "Partial Loadout fields to stage",
            },
        ],
    },
    ActionSpec {
        name: "gateway.loadout.stage_remove",
        description: "Remove a Loadout from desired config after its protected-route references have also been staged away",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutStageResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<GatewayLoadoutStageResultSchema>,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.loadout.remove",
        description: "Remove an unreferenced reusable gateway loadout",
        destructive: false,
        requires_admin: false,
        returns: "GatewayLoadoutConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::GatewayLoadoutConfig,
            >,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.protected_route.list",
        description: "List Gateway-managed public MCP routes protected by Lab OAuth",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteConfig[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                Vec<labby_runtime::gateway_config::ProtectedMcpRouteConfig>,
            >,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.protected_route.list_state",
        description: "List desired protected-route config with pending restart state compared with the routes mounted by this process",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteState[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<ProtectedMcpRouteStateSchema>>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.protected_route.get",
        description: "Get one Gateway-managed protected MCP route",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.protected_route.add",
        description: "Add a Gateway-managed protected MCP route",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >,
        ),
        params: &[ParamSpec {
            name: "route",
            ty: "json",
            required: true,
            description: "Protected MCP route config to validate and persist",
        }],
    },
    ActionSpec {
        name: "gateway.protected_route.update",
        description: "Replace a Gateway-managed protected MCP route",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "route",
                ty: "json",
                required: true,
                description: "Replacement protected MCP route config",
            },
        ],
    },
    ActionSpec {
        name: "gateway.protected_route.remove",
        description: "Remove a Gateway-managed protected MCP route",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteConfig",
        output_schema: Some(
            labby_primitives::action::schema_for::<
                labby_runtime::gateway_config::ProtectedMcpRouteConfig,
            >,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.protected_route.stage_add",
        description: "Persist a gateway_subset protected route for the next Labby restart without pretending it is hot-mounted",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteStageResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<ProtectedMcpRouteStageResultSchema>,
        ),
        params: &[ParamSpec {
            name: "route",
            ty: "json",
            required: true,
            description: "Gateway-subset protected MCP route config to stage",
        }],
    },
    ActionSpec {
        name: "gateway.protected_route.stage_update",
        description: "Persist a protected-route update involving a gateway_subset for the next Labby restart",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteStageResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<ProtectedMcpRouteStageResultSchema>,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "route",
                ty: "json",
                required: true,
                description: "Replacement protected MCP route config to stage",
            },
        ],
    },
    ActionSpec {
        name: "gateway.protected_route.stage_remove",
        description: "Persist removal of a gateway_subset protected route for the next Labby restart",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteStageResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<ProtectedMcpRouteStageResultSchema>,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.protected_route.test",
        description: "Validate a proposed protected MCP route without saving it",
        destructive: false,
        requires_admin: false,
        returns: "ProtectedMcpRouteTestResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<ProtectedMcpRouteTestResultSchema>,
        ),
        params: &[ParamSpec {
            name: "route",
            ty: "json",
            required: true,
            description: "Protected MCP route config to validate",
        }],
    },
    ActionSpec {
        name: "gateway.virtual_server.enable",
        description: "Enable a configured Lab-backed service as a virtual server",
        destructive: false,
        requires_admin: true,
        returns: "ServerView",
        output_schema: Some(labby_primitives::action::schema_for::<super::view_models::ServerView>),
        params: &[ParamSpec {
            name: "id",
            ty: "string",
            required: true,
            description: "Virtual server id",
        }],
    },
    ActionSpec {
        name: "gateway.virtual_server.disable",
        description: "Disable a Lab-backed virtual server without removing its config",
        destructive: false,
        requires_admin: true,
        returns: "ServerView",
        output_schema: Some(labby_primitives::action::schema_for::<super::view_models::ServerView>),
        params: &[ParamSpec {
            name: "id",
            ty: "string",
            required: true,
            description: "Virtual server id",
        }],
    },
    ActionSpec {
        name: "gateway.virtual_server.remove",
        description: "Remove a Lab-backed virtual server config entry",
        destructive: false,
        requires_admin: true,
        returns: "ServerView",
        output_schema: Some(labby_primitives::action::schema_for::<super::view_models::ServerView>),
        params: &[ParamSpec {
            name: "id",
            ty: "string",
            required: true,
            description: "Virtual server id",
        }],
    },
    ActionSpec {
        name: "gateway.virtual_server.quarantine.list",
        description: "List Lab-backed virtual servers quarantined during config migration",
        destructive: false,
        requires_admin: true,
        returns: "ServerView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::view_models::ServerView>>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.virtual_server.quarantine.restore",
        description: "Restore a quarantined Lab-backed virtual server into the active gateway list",
        destructive: false,
        requires_admin: true,
        returns: "ServerView",
        output_schema: Some(labby_primitives::action::schema_for::<super::view_models::ServerView>),
        params: &[ParamSpec {
            name: "id",
            ty: "string",
            required: true,
            description: "Quarantined virtual server id",
        }],
    },
    ActionSpec {
        name: "gateway.virtual_server.set_surface",
        description: "Enable or disable one surface on a Lab-backed virtual server",
        destructive: false,
        requires_admin: true,
        returns: "ServerView",
        output_schema: Some(labby_primitives::action::schema_for::<super::view_models::ServerView>),
        params: &[
            ParamSpec {
                name: "id",
                ty: "string",
                required: true,
                description: "Virtual server id",
            },
            ParamSpec {
                name: "surface",
                ty: "string",
                required: true,
                description: "Surface name: cli, api, mcp, or webui",
            },
            ParamSpec {
                name: "enabled",
                ty: "boolean",
                required: true,
                description: "Whether the surface should be enabled",
            },
        ],
    },
    ActionSpec {
        name: "gateway.virtual_server.get_mcp_policy",
        description: "Read the MCP action allowlist for a Lab-backed virtual server",
        destructive: false,
        requires_admin: true,
        returns: "VirtualServerMcpPolicyView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::VirtualServerMcpPolicyView>,
        ),
        params: &[ParamSpec {
            name: "id",
            ty: "string",
            required: true,
            description: "Virtual server id",
        }],
    },
    ActionSpec {
        name: "gateway.virtual_server.set_mcp_policy",
        description: "Replace the MCP action allowlist for a Lab-backed virtual server",
        destructive: false,
        requires_admin: true,
        returns: "VirtualServerMcpPolicyView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::VirtualServerMcpPolicyView>,
        ),
        params: &[
            ParamSpec {
                name: "id",
                ty: "string",
                required: true,
                description: "Virtual server id",
            },
            ParamSpec {
                name: "allowed_actions",
                ty: "string[]",
                required: true,
                description: "Exact Lab action names to expose. Empty means expose all actions.",
            },
        ],
    },
    ActionSpec {
        name: "gateway.service_config.get",
        description: "Read canonical config for one Lab-backed service",
        destructive: false,
        requires_admin: true,
        returns: "ServiceConfigView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::ServiceConfigView>,
        ),
        params: &[ParamSpec {
            name: "service",
            ty: "string",
            required: true,
            description: "Service key",
        }],
    },
    ActionSpec {
        name: "gateway.service_actions",
        description: "List compiled action metadata for one Lab-backed service",
        destructive: false,
        requires_admin: true,
        returns: "ServiceActionView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::ServiceActionView>>,
        ),
        params: &[ParamSpec {
            name: "service",
            ty: "string",
            required: true,
            description: "Service key",
        }],
    },
    ActionSpec {
        name: "gateway.service_config.set",
        description: "Write canonical config for one Lab-backed service",
        destructive: false,
        requires_admin: true,
        returns: "ServiceConfigView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::ServiceConfigView>,
        ),
        params: &[
            ParamSpec {
                name: "service",
                ty: "string",
                required: true,
                description: "Service key",
            },
            ParamSpec {
                name: "values",
                ty: "json",
                required: true,
                description: "Env-field map to persist for this service",
            },
        ],
    },
    ActionSpec {
        name: "gateway.get",
        description: "Get one configured gateway",
        destructive: false,
        requires_admin: true,
        returns: "GatewayView",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::GatewayView>),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.client_config.get",
        description: "Get the MCP client configuration JSON for one gateway",
        destructive: false,
        requires_admin: true,
        returns: "McpClientConfigView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::McpClientConfigView>,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.test",
        description: "Test a configured or proposed gateway without saving it (probing a stdio gateway runs its local command)",
        destructive: false,
        requires_admin: true,
        returns: "GatewayTestResult",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::GatewayRuntimeView>,
        ),
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: false,
                description: "Configured gateway name to test",
            },
            ParamSpec {
                name: "spec",
                ty: "json",
                required: false,
                description: "Proposed gateway config payload to test without saving",
            },
        ],
    },
    ActionSpec {
        name: "gateway.discover",
        description: "Scan the machine for MCP server configs from known editors and tools (cursor, claude-code, claude-desktop, codex, windsurf, opencode, vscode, gemini). Read-only — does not modify config.",
        destructive: false,
        requires_admin: true,
        returns: "DiscoveredServerView[] or ExplainedDiscoveryView when explain=true",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayDiscoverResultSchema>),
        params: &[
            ParamSpec {
                name: "clients",
                ty: "string[]",
                required: false,
                description: "Limit scan to these client kinds (e.g. [\"cursor\",\"vscode\"]). Empty means scan all.",
            },
            ParamSpec {
                name: "include_existing",
                ty: "boolean",
                required: false,
                description: "Also return servers already present in the gateway config",
            },
            ParamSpec {
                name: "explain",
                ty: "boolean",
                required: false,
                description: "Return redacted scan diagnostics with the discovered servers",
            },
        ],
    },
    ActionSpec {
        name: "gateway.import",
        description: "Import discovered MCP servers into the gateway config as disabled-by-default entries. Servers are marked with their discovery source.",
        destructive: false,
        requires_admin: true,
        returns: "ImportResultView",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::ImportResultView>),
        params: &[
            ParamSpec {
                name: "all",
                ty: "boolean",
                required: false,
                description: "Import every discovered server not already in the gateway config",
            },
            ParamSpec {
                name: "names",
                ty: "string[]",
                required: false,
                description: "Specific server names to import. Mutually exclusive with `all`.",
            },
            ParamSpec {
                name: "clients",
                ty: "string[]",
                required: false,
                description: "Limit discovery to these client kinds. Empty means scan all.",
            },
            ParamSpec {
                name: "dry_run",
                ty: "boolean",
                required: false,
                description: "Preview the exact import selection without changing gateway configuration",
            },
        ],
    },
    ActionSpec {
        name: "gateway.import_pending.list",
        description: "List MCP servers discovered but waiting for operator approval (gateway_import_mode=pending)",
        destructive: false,
        requires_admin: true,
        returns: "PendingImportView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::PendingImportView>>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.import_pending.approve",
        description: "Approve a pending discovered server and add it to the gateway config as disabled-by-default",
        destructive: false,
        requires_admin: true,
        returns: "PendingImportView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::PendingImportView>,
        ),
        params: &[ParamSpec {
            name: "name",
            ty: "string",
            required: true,
            description: "Name of the pending server to approve",
        }],
    },
    ActionSpec {
        name: "gateway.import_pending.reject",
        description: "Reject a pending discovered server and tombstone it so it never re-appears",
        destructive: false,
        requires_admin: true,
        returns: "PendingImportView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::PendingImportView>,
        ),
        params: &[ParamSpec {
            name: "name",
            ty: "string",
            required: true,
            description: "Name of the pending server to reject",
        }],
    },
    ActionSpec {
        name: "gateway.import_tombstones.list",
        description: "List operator-deleted imported MCP servers that are suppressed from automatic re-import",
        destructive: false,
        requires_admin: true,
        returns: "ImportTombstoneView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::ImportTombstoneView>>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.import_tombstones.clear",
        description: "Clear one import tombstone so a previously deleted imported server can be imported again",
        destructive: false,
        requires_admin: true,
        returns: "ImportTombstoneView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::ImportTombstoneView>>,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "source_client",
                ty: "string",
                required: false,
                description: "Client kind that originated the import (e.g. \"cursor\", \"vscode\"). Use to disambiguate when multiple tombstones share the same name.",
            },
            ParamSpec {
                name: "source_path",
                ty: "string",
                required: false,
                description: "Path of the client config file the server was imported from. Use to disambiguate when multiple tombstones share the same name.",
            },
            ParamSpec {
                name: "server_name",
                ty: "string",
                required: false,
                description: "Server name as it appeared in the source client config. Use to disambiguate when the gateway name differs from the original config key.",
            },
            ParamSpec {
                name: "transport_fingerprint",
                ty: "string",
                required: false,
                description: "Stable SHA-256 hash of the transport target (URL for HTTP, command+args for stdio). Use to uniquely identify the tombstone when name alone is ambiguous.",
            },
        ],
    },
    ActionSpec {
        name: "gateway.import_tombstones.restore",
        description: "Atomically clear one import tombstone and restore the matching discovered server as disabled",
        destructive: false,
        requires_admin: true,
        returns: "GatewayView",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::GatewayView>),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "source_client",
                ty: "string",
                required: false,
                description: "Client kind that originated the import (e.g. \"cursor\", \"vscode\"). Use to disambiguate when multiple tombstones share the same name.",
            },
            ParamSpec {
                name: "source_path",
                ty: "string",
                required: false,
                description: "Path of the client config file the server was imported from. Use to disambiguate when multiple tombstones share the same name.",
            },
            ParamSpec {
                name: "server_name",
                ty: "string",
                required: false,
                description: "Server name as it appeared in the source client config. Use to disambiguate when the gateway name differs from the original config key.",
            },
            ParamSpec {
                name: "transport_fingerprint",
                ty: "string",
                required: false,
                description: "Stable SHA-256 hash of the transport target (URL for HTTP, command+args for stdio). Use to uniquely identify the tombstone when name alone is ambiguous.",
            },
        ],
    },
    ActionSpec {
        name: "gateway.add",
        description: "Add a gateway and reconcile runtime state",
        destructive: false,
        requires_admin: true,
        returns: "GatewayView",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::GatewayView>),
        params: &[
            ParamSpec {
                name: "spec",
                ty: "json",
                required: true,
                description: "Gateway config payload to persist. \
                    TRUST BOUNDARY: when `command` is set (stdio transport), the gateway \
                    will spawn that command as a local subprocess with labby's full process \
                    environment. Only operators with admin access may call this action; \
                    the command and its arguments are validated against a spawn allowlist \
                    before being persisted, but callers must treat this as an admin-level \
                    code-execution primitive.",
            },
            ParamSpec {
                name: "bearer_token_value",
                ty: "string",
                required: false,
                description: "Write-only: raw bearer token to store securely. Never returned on reads. If bearer_token_env is omitted from the spec, a default env var name is derived from the gateway name.",
            },
            ParamSpec {
                name: "secret_env_values",
                ty: "object",
                required: false,
                description: "Write-only: secret stdio env values keyed by child variable name (^[A-Z][A-Z0-9_]*$; launcher, sandbox, loader, and LABBY_* names are refused). Stored in the credential file, referenced by name from the upstream's secret_env, and never returned on reads. Stdio upstreams only; each value is non-empty, single-line, and at most 16384 bytes; at most 32 per upstream. Replaces a plain env entry of the same name in the spec.",
            },
            ParamSpec {
                name: "protected_route",
                ty: "object",
                required: false,
                description: "Optional route mutation committed atomically with the gateway: {operation:'upsert', name?:existing_route_name, route:ProtectedMcpRouteConfig} or {operation:'remove', name:existing_route_name}. Omission preserves routes. Both drafts validate before persistence; private OAuth and credentials remain backend-owned. Installation scope only: Team routes require the separately scoped protected-route workflow. Startup-mounted gateway_subset routes require staged actions instead.",
            },
        ],
    },
    ActionSpec {
        name: "gateway.update",
        description: "Update a gateway and reconcile runtime state",
        destructive: false,
        requires_admin: true,
        returns: "GatewayView",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::GatewayView>),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "patch",
                ty: "json",
                required: true,
                description: "Partial gateway update payload. \
                    TRUST BOUNDARY: if the patch sets or changes `command` (stdio transport), \
                    the gateway will spawn that command as a local subprocess. The command is \
                    validated against a spawn allowlist before being persisted, but this \
                    remains an admin-level code-execution primitive.",
            },
            ParamSpec {
                name: "bearer_token_value",
                ty: "string",
                required: false,
                description: "Write-only: raw bearer token to store securely. Never returned on reads. Requires bearer_token_env in patch or existing config.",
            },
            ParamSpec {
                name: "secret_env_values",
                ty: "object",
                required: false,
                description: "Write-only: secret stdio env values keyed by child variable name (^[A-Z][A-Z0-9_]*$; launcher, sandbox, loader, and LABBY_* names are refused). Stored in the credential file, referenced by name from the upstream's secret_env, and never returned on reads. Stdio upstreams only; each value is non-empty, single-line, and at most 16384 bytes; at most 32 per upstream. Adds or replaces the named values and keeps every other env entry; a plain env entry with the same name becomes secret.",
            },
            ParamSpec {
                name: "protected_route",
                ty: "object",
                required: false,
                description: "Optional route mutation committed atomically with the gateway: {operation:'upsert', name?:existing_route_name, route:ProtectedMcpRouteConfig} or {operation:'remove', name:existing_route_name}. Omission preserves routes. Both drafts validate before persistence; private OAuth and credentials remain backend-owned. Installation scope only: Team routes require the separately scoped protected-route workflow. Startup-mounted gateway_subset routes require staged actions instead.",
            },
        ],
    },
    ActionSpec {
        name: "gateway.remove",
        description: "Remove a gateway and reconcile runtime state",
        destructive: true,
        requires_admin: true,
        returns: "GatewayView",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::GatewayView>),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.reload",
        description: "Reload gateways from config and reconcile runtime state",
        destructive: false,
        requires_admin: true,
        returns: "GatewayCatalogDiff",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::GatewayCatalogDiff>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.status",
        description: "Refresh and return runtime gateway status",
        destructive: false,
        requires_admin: true,
        returns: "GatewayRuntimeView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayRuntimeView>>,
        ),
        params: &[ParamSpec {
            name: "name",
            ty: "string",
            required: false,
            description: "Optional gateway name filter",
        }],
    },
    ActionSpec {
        name: "gateway.discovered_tools",
        description: "List discovered upstream tool metadata and exposure state for one gateway",
        destructive: false,
        requires_admin: true,
        returns: "GatewayToolExposureRowView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayToolExposureRowView>>,
        ),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.discovered_resources",
        description: "List discovered upstream resources for one gateway",
        destructive: false,
        requires_admin: true,
        returns: "string[]",
        output_schema: Some(labby_primitives::action::schema_for::<Vec<String>>),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.discovered_prompts",
        description: "List discovered upstream prompts for one gateway",
        destructive: false,
        requires_admin: true,
        returns: "string[]",
        output_schema: Some(labby_primitives::action::schema_for::<Vec<String>>),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.servers",
        description: "List upstream MCP servers known to the gateway. Shared upstreams include \
                       cached capability counts and health; OAuth subject-scoped upstreams are \
                       marked request_scoped/not_probed until queried by an authenticated subject.",
        destructive: false,
        requires_admin: true,
        returns: "GatewayServersDoc",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayServersDocSchema>),
        params: &[],
    },
    ActionSpec {
        name: "gateway.schema",
        description: "Return tool schemas (input_schema + output_schema + meta) for one upstream MCP server, \
                       filtered by its exposure policy. OAuth upstreams are discovered live with \
                       the authenticated subject; other upstreams use the shared cache.",
        destructive: false,
        requires_admin: false,
        returns: "GatewayServerSchema",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayServerSchemaDoc>),
        params: &[ParamSpec {
            name: "name",
            ty: "string",
            required: true,
            description: "Upstream server name (as listed by gateway.servers).",
        }],
    },
    ActionSpec {
        name: "gateway.oauth.resource_lease.create",
        description: "Create an in-memory OAuth protected-resource lease",
        destructive: false,
        requires_admin: true,
        returns: "ResourceLease",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_auth::resource_registry::ResourceLease>,
        ),
        params: &[
            ParamSpec {
                name: "resource",
                ty: "string",
                required: true,
                description: "Exact absolute HTTPS OAuth resource audience",
            },
            ParamSpec {
                name: "scopes",
                ty: "string[]",
                required: true,
                description: "Scopes accepted for the resource",
            },
            ParamSpec {
                name: "ttl_secs",
                ty: "integer",
                required: true,
                description: "Lease lifetime in seconds (1 through 86400)",
            },
            ParamSpec {
                name: "owner",
                ty: "string",
                required: true,
                description: "Bounded diagnostic owner label",
            },
        ],
    },
    ActionSpec {
        name: "gateway.oauth.resource_lease.renew",
        description: "Renew an active in-memory OAuth protected-resource lease",
        destructive: false,
        requires_admin: true,
        returns: "ResourceLease",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_auth::resource_registry::ResourceLease>,
        ),
        params: &[
            ParamSpec {
                name: "id",
                ty: "string",
                required: true,
                description: "Opaque resource lease identifier",
            },
            ParamSpec {
                name: "ttl_secs",
                ty: "integer",
                required: true,
                description: "Replacement lease lifetime in seconds",
            },
        ],
    },
    ActionSpec {
        name: "gateway.oauth.resource_lease.release",
        description: "Release an active in-memory OAuth protected-resource lease",
        destructive: false,
        requires_admin: true,
        returns: "ResourceLeaseReleaseView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::ResourceLeaseReleaseView>,
        ),
        params: &[ParamSpec {
            name: "id",
            ty: "string",
            required: true,
            description: "Opaque resource lease identifier",
        }],
    },
    ActionSpec {
        name: "gateway.oauth.probe",
        description: "Probe a URL for OAuth support via RFC 8414 AS metadata discovery. \
                       Rejects userinfo, query strings, and fragments. Registers a transient \
                       OAuth manager keyed by URL host, port, and path; it is persisted only \
                       after a successful callback updates gateway config.",
        destructive: false,
        requires_admin: true,
        returns: "ProbeResult",
        output_schema: Some(labby_primitives::action::schema_for::<super::oauth::ProbeResult>),
        params: &[ParamSpec {
            name: "url",
            ty: "string",
            required: true,
            description: "HTTPS URL of the upstream MCP server to probe for OAuth support",
        }],
    },
    ActionSpec {
        name: "gateway.oauth.authorize",
        description: "Authorize an upstream for the authenticated caller using a non-admin transport scope. Open the returned URL in a browser signed into the same Labby account, then retry the upstream call. Does not grant admin scope or use shared credentials.",
        destructive: false,
        requires_admin: false,
        returns: "BeginAuthorization",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_auth::upstream::types::BeginAuthorization>,
        ),
        params: &[
            ParamSpec {
                name: "upstream",
                ty: "string",
                required: true,
                description: "Configured upstream name",
            },
            ParamSpec {
                name: "return_to",
                ty: "string",
                required: false,
                description: "https URL to return the browser to after the callback; its origin must be in [auth] personal_oauth_return_origins",
            },
        ],
    },
    ActionSpec {
        name: "gateway.oauth.start",
        description: "Start the upstream OAuth flow for the shared gateway credential and return the browser authorization URL",
        destructive: false,
        requires_admin: true,
        returns: "BeginAuthorization",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_auth::upstream::types::BeginAuthorization>,
        ),
        params: &[ParamSpec {
            name: "upstream",
            ty: "string",
            required: true,
            description: "Configured upstream name",
        }],
    },
    ActionSpec {
        name: "gateway.oauth.status",
        description: "Read upstream OAuth status for the shared gateway credential",
        destructive: false,
        requires_admin: true,
        returns: "UpstreamOauthStatusView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::oauth::UpstreamOauthStatusView>,
        ),
        params: &[ParamSpec {
            name: "upstream",
            ty: "string",
            required: true,
            description: "Configured upstream name",
        }],
    },
    ActionSpec {
        name: "gateway.oauth.clear",
        description: "Clear stored upstream OAuth credentials for the shared gateway credential",
        destructive: false,
        requires_admin: true,
        returns: "ok",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayOauthClearResultSchema>),
        params: &[ParamSpec {
            name: "upstream",
            ty: "string",
            required: true,
            description: "Configured upstream name",
        }],
    },
    ActionSpec {
        name: "gateway.oauth.google_revoke",
        description: "Explicitly revoke the central Google provider credential selected by an upstream. This also revokes dependent inbound Labby grants and evicts all cached OAuth clients.",
        destructive: true,
        requires_admin: true,
        returns: "GoogleProviderInvalidation",
        output_schema: Some(
            labby_primitives::action::schema_for::<labby_auth::types::GoogleProviderInvalidation>,
        ),
        params: &[
            ParamSpec {
                name: "upstream",
                ty: "string",
                required: true,
                description: "Configured upstream using credential.source=google_provider",
            },
            ParamSpec {
                name: "confirm",
                ty: "boolean",
                required: true,
                description: "Must be true because this revokes a shared credential",
            },
        ],
    },
    ActionSpec {
        name: "gateway.oauth.wait",
        description: "Poll gateway.oauth.status until the upstream is authenticated or timeout elapses. \
                       Returns {authenticated: bool, timed_out: bool}. \
                       Moves the --wait poll loop out of the CLI into shared dispatch (Q-H3).",
        destructive: false,
        requires_admin: true,
        returns: "{authenticated: bool, timed_out: bool}",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayOauthWaitResultSchema>),
        params: &[
            ParamSpec {
                name: "upstream",
                ty: "string",
                required: true,
                description: "Configured upstream name to wait on",
            },
            ParamSpec {
                name: "timeout_secs",
                ty: "integer",
                required: false,
                description: "Maximum seconds to wait (default: 120)",
            },
        ],
    },
    ActionSpec {
        name: "gateway.mcp.enable",
        description: "Enable an upstream MCP server so new sessions discover and proxy it again",
        destructive: false,
        requires_admin: true,
        returns: "GatewayView",
        output_schema: Some(labby_primitives::action::schema_for::<super::types::GatewayView>),
        params: &[NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.mcp.list",
        description: "List the current upstream MCP runtime snapshot, discovery counts, and likely stale process counts without connecting upstreams",
        destructive: false,
        requires_admin: true,
        returns: "GatewayMcpRuntimeView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayMcpRuntimeView>>,
        ),
        params: &[OPTIONAL_NAME_PARAM],
    },
    ActionSpec {
        name: "gateway.host.metrics",
        description: "Sample daemon-visible host CPU, memory, root filesystem usage and network rates; unsupported fields are null",
        destructive: false,
        requires_admin: true,
        returns: "HostMetrics",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::host_metrics::HostMetrics>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.clients.list",
        description: "List inbound MCP clients/sessions currently connected to this gateway. Best-effort — reflects the most recently observed connect events, not a strict live liveness view",
        destructive: false,
        requires_admin: true,
        returns: "GatewayClientView[]",
        output_schema: Some(
            labby_primitives::action::schema_for::<Vec<super::types::GatewayClientView>>,
        ),
        params: &[],
    },
    ActionSpec {
        name: "gateway.mcp.disable",
        description: "Disable an upstream MCP server and optionally clean up running processes",
        destructive: false,
        requires_admin: true,
        returns: "GatewayView + optional cleanup result",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayMcpDisableResultSchema>),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "cleanup",
                ty: "boolean",
                required: false,
                description: "When true, run runtime cleanup after disabling",
            },
            ParamSpec {
                name: "aggressive",
                ty: "boolean",
                required: false,
                description: "When true, use broader host-wide process matching during cleanup",
            },
        ],
    },
    ActionSpec {
        name: "gateway.mcp.restart",
        description: "Replace one enabled upstream MCP connection, clean up stale runtime processes, and reconnect it",
        destructive: false,
        requires_admin: true,
        returns: "GatewayView + cleanup result",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayMcpRestartResultSchema>),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "aggressive",
                ty: "boolean",
                required: false,
                description: "When true, use broader host-wide process matching during cleanup",
            },
            ParamSpec {
                name: "wait_ms",
                ty: "integer",
                required: false,
                description: "Wait for completion for 0..=300000 milliseconds (default 20000). Zero returns acceptance without waiting; completed=false never means the restart finished.",
            },
        ],
    },
    ActionSpec {
        name: "gateway.mcp.cleanup",
        description: "Kill or preview running processes associated with one upstream MCP server",
        destructive: false,
        requires_admin: true,
        returns: "GatewayCleanupView",
        output_schema: Some(
            labby_primitives::action::schema_for::<super::types::GatewayCleanupView>,
        ),
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "aggressive",
                ty: "boolean",
                required: false,
                description: "When true, use broader host-wide process matching during cleanup",
            },
            ParamSpec {
                name: "dry_run",
                ty: "boolean",
                required: false,
                description: "When true, preview cleanup matches without killing anything",
            },
        ],
    },
    ActionSpec {
        name: "gateway.public_urls.get",
        description: "Read the resolved canonical public URL pair (app and MCP gateway). \
                       Merges LABBY_PUBLIC_URL / LABBY_MCP_GATEWAY_URL env vars over config.toml \
                       [public_urls] section and the legacy [auth].public_url field.",
        destructive: false,
        requires_admin: true,
        returns: "{app: string?, mcp_gateway: string?, effective_mcp_gateway: string?}",
        output_schema: Some(labby_primitives::action::schema_for::<GatewayPublicUrlsResultSchema>),
        params: &[],
    },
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
