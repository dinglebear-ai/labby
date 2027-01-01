//! Action catalog for the `setup` Bootstrap orchestrator.

use labby_primitives::action::{ActionSpec, ParamSpec};
use schemars::JsonSchema;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[allow(dead_code)]
#[derive(JsonSchema)]
struct BootstrapResultSchema {
    created: bool,
    env_path: String,
    token: Option<String>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct ServiceSchemaMapSchema {
    services: BTreeMap<String, ServiceSchemaEntrySchema>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct ServiceSchemaEntrySchema {
    name: String,
    display_name: String,
    description: String,
    category: String,
    supports_multi_instance: bool,
    default_port: Option<u16>,
    built_in_upstream_api: bool,
    env: Vec<ServiceEnvSchema>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct ServiceEnvSchema {
    name: String,
    description: String,
    example: String,
    secret: bool,
    required: bool,
    ui: Option<ServiceUiSchema>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct ServiceUiSchema {
    kind: String,
    enum_values: Option<Vec<String>>,
    advanced: bool,
    help_url: Option<String>,
    depends_on: Option<String>,
    validation: ServiceUiValidationSchema,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct ServiceUiValidationSchema {
    required: bool,
    min_length: Option<usize>,
    max_length: Option<usize>,
    pattern: Option<String>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct DraftGetResultSchema {
    entries: Vec<super::types::DraftEntry>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct DraftSetResultSchema {
    written: usize,
    skipped: Vec<String>,
    backup_path: Option<PathBuf>,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct DraftDiscardResultSchema {
    removed: bool,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsUpdateStateSchema {
    config_path: String,
    changed: bool,
    previous: SettingsUpdatePreviousSchema,
    restart_required: bool,
    restart_note: String,
    services: SettingsUpdateServicesSchema,
    surfaces: SettingsUpdateSurfacesSchema,
}

#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsUpdatePreviousSchema {
    services: SettingsUpdatePreviousServicesSchema,
}
#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsUpdatePreviousServicesSchema {
    built_in_upstream_apis_enabled: Option<bool>,
}
#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsUpdateServicesSchema {
    built_in_upstream_apis_enabled: bool,
    built_in_upstream_api_services: Vec<String>,
    bootstrap_services: Vec<String>,
}
#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsUpdateSurfacesSchema {
    mcp: SettingsMcpSurfaceSchema,
    web: SettingsWebSurfaceSchema,
    auth: SettingsAuthSurfaceSchema,
}
#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsMcpSurfaceSchema {
    transport: String,
    host: String,
    port: u16,
    protocol_version: String,
    lifecycle: String,
}
#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsWebSurfaceSchema {
    auth_disabled: bool,
    assets_dir: Option<String>,
}
#[allow(dead_code)]
#[derive(JsonSchema)]
struct SettingsAuthSurfaceSchema {
    mode: String,
    public_url: Option<String>,
}

/// Setup actions that may only run from a trusted local transport. These
/// either mint first-run credentials or initiate an outbound connectivity
/// probe from the host, so an admin bearer alone is not sufficient.
pub const LOCAL_ONLY_ACTIONS: &[&str] = &["bootstrap", "proxy.configure"];

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new("schema", "Return the parameter schema for a named action", "Schema").params(&[ParamSpec::required("action", "string", "Action name to describe")]),
    ActionSpec::new("mcp.verification.tools", "List exposed read-only MCP tools with supported scalar input schemas for a reviewed HTTPS server", "McpVerificationTools").admin().params(&[
            ParamSpec::required("name", "string", "Saved MCP server name"),
            ParamSpec::required("expected_url", "string", "Exact HTTPS endpoint the user reviewed"),
        ]),
    ActionSpec::new("mcp.verification.call", "Perform one explicitly approved read-only MCP call with schema-validated inputs and persist real first-use evidence", "McpVerificationResult").admin().params(&[
            ParamSpec::required("name", "string", "Saved MCP server name"),
            ParamSpec::required("expected_url", "string", "Exact HTTPS endpoint the user reviewed"),
            ParamSpec::required("tool", "string", "Actual exposed tool selected by the user"),
            ParamSpec::required("expected_fingerprint", "string", "Exact reviewed tool schema and runtime publication fingerprint from the tool list"),
            ParamSpec::required("arguments", "object", "Reviewed tool inputs validated against its current runtime schema"),
            ParamSpec::required("approved", "boolean", "Explicit approval of this named tool call"),
        ]),
    ActionSpec::new("clients.session.start", "Issue expiring client-specific observation proofs for the authenticated user's selected applications; does not verify client use or grant authority", "ClientObservationSessions").params(&[ParamSpec::required("clients", "array", "Selected supported applications: codex and claude-code")]).output(labby_primitives::action::schema_for::<super::client_evidence::Issued>),
    ActionSpec::new("clients.session.revoke", "Revoke the authenticated user's current client observation sessions and clear their client readiness evidence", "ClientObservationRevocation").output(
            labby_primitives::action::schema_for::<super::client_evidence::Revocation>),
    ActionSpec::new("readiness.clients.defer", "Choose to use Labby without external applications for now; records an optional deferred step, never a verified client connection", "ReadinessState").output(
            labby_primitives::action::schema_for::<super::readiness::ReadinessState>),
    ActionSpec::new("readiness.state", "Read resumable first-use checks for the authenticated user; required checks remain incomplete until verified by the server", "ReadinessState").output(
            labby_primitives::action::schema_for::<super::readiness::ReadinessState>),
    ActionSpec::new("state", "First-run and draft snapshot for CLI onboarding and settings", "SetupSnapshot").admin().output(labby_primitives::action::schema_for::<super::types::SetupSnapshot>),
    ActionSpec::new("bootstrap", "Create ~/.labby/.env with a generated bearer token when absent (first-run)", "BootstrapOutcome").admin().destructive().output(labby_primitives::action::schema_for::<BootstrapResultSchema>),
    ActionSpec::new("schema.get", "UiSchema projection for all (or filtered) services", "ServiceSchemaMap").params(&[ParamSpec::optional("services", "string[]", "Optional filter; defaults to every service in the registry")]).output(labby_primitives::action::schema_for::<ServiceSchemaMapSchema>),
    ActionSpec::new("draft.get", "Read .env.draft with secret values masked to '***'", "DraftEntry[]").admin().output(labby_primitives::action::schema_for::<DraftGetResultSchema>),
    ActionSpec::new("draft.set", "Write a key (or section) into .env.draft (validated server-side)", "DraftSetOutcome").admin().destructive().params(&[
            ParamSpec::required("entries", "DraftEntry[]", "Key/value pairs to write into the draft"),
            ParamSpec::optional("force", "boolean", "Overwrite conflicting draft keys (default false)"),
        ]).output(labby_primitives::action::schema_for::<DraftSetResultSchema>),
    ActionSpec::new("draft.discard", "Discard .env.draft without modifying .env", "DraftDiscardOutcome").admin().destructive().output(labby_primitives::action::schema_for::<DraftDiscardResultSchema>),
    ActionSpec::new("draft.commit", "Run audit and atomically merge .env.draft into .env", "CommitOutcome").admin().destructive().params(&[ParamSpec::optional("force", "boolean", "Overwrite conflicting .env keys (default false)")]).output(labby_primitives::action::schema_for::<super::types::CommitOutcome>),
    ActionSpec::new("settings.state", "Return section-scoped safe settings values and source metadata", "SettingsState").admin().params(&[ParamSpec::optional("section", "string", "Settings section id; defaults to core")]).output(
            labby_primitives::action::schema_for::<super::settings::SettingsStateResponse>),
    ActionSpec::new("settings.schema", "Return the safe settings schema with risk and write-policy metadata", "SettingsSchema").output(
            labby_primitives::action::schema_for::<super::settings::SettingsSchemaResponse>),
    ActionSpec::new("settings.env_schema", "Return generated and registry-derived environment variable inventory", "EnvSettingSpec[]").output(
            labby_primitives::action::schema_for::<Vec<super::settings::EnvSettingSpec>>),
    ActionSpec::new("settings.advanced_state", "Return redacted advanced settings state", "SettingsState").admin().output(
            labby_primitives::action::schema_for::<super::settings::SettingsStateResponse>),
    ActionSpec::new("settings.update", "Kept for older clients: saves a retired switch that no longer changes anything. Use settings.config.update for settings", "SettingsState").admin().destructive().params(&[ParamSpec::required("services.built_in_upstream_apis_enabled", "boolean", "Retired switch; no built-in service reads it")]).output(labby_primitives::action::schema_for::<SettingsUpdateStateSchema>),
    ActionSpec::new("settings.config.update", "Admin-only scalar config.toml settings update", "SettingsMutationOutcome").admin().destructive().params(&[ParamSpec::required("entries", "SettingsUpdateEntry[]", "Schema-approved config scalar updates")]).output(
            labby_primitives::action::schema_for::<super::settings::SettingsMutationOutcome>),
    ActionSpec::new("settings.env.update", "Admin-only targeted .env settings update for known low-risk LABBY_* keys", "SettingsState").admin().destructive().params(&[ParamSpec::required("entries", "SettingsUpdateEntry[]", "Schema-approved env scalar updates")]).output(
            labby_primitives::action::schema_for::<super::settings::SettingsStateResponse>),
    ActionSpec::new("settings.restart.state", "Return which saved settings wait for a restart, and how a restart for them goes", "SettingsRestartState").admin().output(
            labby_primitives::action::schema_for::<super::settings_restart::SettingsRestartState>),
    ActionSpec::new("settings.restart", "Restart Labby for changed settings once nothing runs; unless settings.restart.confirm follows in time, the old values return", "SettingsRestartState").admin().destructive().params(&[ParamSpec::optional("now", "boolean", "Do not wait for what runs; it is cut off (default false)")]).output(
            labby_primitives::action::schema_for::<super::settings_restart::SettingsRestartState>),
    ActionSpec::new("settings.restart.confirm", "Keep the changed settings after a restart, or dismiss that they were put back", "SettingsRestartState").admin().params(&[ParamSpec::required("id", "string", "The id from settings.restart.state")]).output(
            labby_primitives::action::schema_for::<super::settings_restart::SettingsRestartState>),
    ActionSpec::new("check", "Check local Lab setup prerequisites without mutating the filesystem", "SetupReport").output(
            labby_primitives::action::schema_for::<super::local_setup::SetupReport>),
    ActionSpec::new("repair", "Repair missing local Lab setup prerequisites without contacting external services", "SetupReport").admin().destructive().output(
            labby_primitives::action::schema_for::<super::local_setup::SetupReport>),
    ActionSpec::new("proxy.configure", "Persist local stdio-proxy defaults and securely store a bearer secret when required", "ProxySetupOutcome").admin().destructive().params(&[
            ParamSpec::required("preferences", "ProxyPreferences", "Validated non-secret proxy preferences to persist in config.toml"),
            ParamSpec::optional("bearer_token", "string", "Write-only bearer token read from stdin; never returned or logged"),
            ParamSpec::optional("dry_run", "boolean", "Preview whether config or secret files would change without mutation"),
        ]).output(
            labby_primitives::action::schema_for::<super::proxy::ProxySetupOutcome>),
    ActionSpec::new("finalize", "Alias for draft.commit; same params, same returns", "CommitOutcome").admin().destructive().params(&[ParamSpec::optional("force", "boolean", "Overwrite conflicting .env keys (default false)")]).output(labby_primitives::action::schema_for::<super::types::CommitOutcome>),
];
