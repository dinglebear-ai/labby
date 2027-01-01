use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct GatewayArgs {
    #[command(subcommand)]
    pub command: GatewayCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayCommand {
    /// Canonical CLI lifecycle orchestration over the shared runtime actions.
    #[command(skip)]
    Lifecycle(crate::cli::server_lifecycle::Request),
    /// List configured gateways and their runtime status.
    #[command(skip)]
    List,
    /// Get one configured gateway.
    #[command(skip)]
    Get(GatewayGetArgs),
    /// Test a configured or proposed gateway without saving it.
    #[command(skip)]
    Test(GatewayTestArgs),
    /// Add a gateway and reconcile runtime state.
    #[command(skip)]
    Add(GatewayAddArgs),
    /// Update a gateway and reconcile runtime state.
    #[command(skip)]
    Update(GatewayUpdateArgs),
    /// Remove a gateway and reconcile runtime state.
    #[command(skip)]
    Remove(GatewayRemoveArgs),
    /// Manage public MCP routes protected by Labby OAuth.
    #[command(skip)]
    ProtectedRoute(GatewayProtectedRouteArgs),
    /// Manage reusable gateway capability loadouts.
    #[command(skip)]
    Loadout(GatewayLoadoutArgs),
    /// Reload gateways from config and reconcile runtime state.
    Reload,
    /// Report authoritative daemon reachability and upstream runtime state.
    Status,
    /// Manage upstream MCP server lifecycle and OAuth.
    #[command(skip)]
    Mcp(GatewayMcpArgs),
    /// Inspect inbound MCP clients/sessions connected to this gateway.
    #[command(name = "sessions")]
    Clients(GatewayClientsArgs),
    /// Scan the machine for MCP server configs from known editors and tools (read-only)
    #[command(skip)]
    Discover(GatewayDiscoverArgs),
    /// Import discovered MCP servers into the gateway (disabled by default)
    #[command(skip)]
    Import(GatewayImportArgs),
    /// Manage pending discovered servers waiting for approval
    #[command(skip)]
    Pending(GatewayPendingArgs),
    /// Show resolved public URL configuration (app and MCP gateway)
    #[command(name = "urls")]
    PublicUrls,
    /// Search, inspect, and execute Code Mode snippets through dispatch
    #[command(skip)]
    Code(GatewayCodeArgs),
    /// Generate and approve Code Mode upstream hint proposals.
    #[command(skip)]
    Enrich(GatewayEnrichArgs),
    /// Inspect and manage Agent Skills exposed by gateway upstreams.
    #[command(skip)]
    Skills(GatewaySkillsArgs),
    /// Query gateway upstream call-usage telemetry.
    Usage(GatewayUsageArgs),
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutArgs {
    #[command(subcommand)]
    pub command: GatewayLoadoutCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayLoadoutCommand {
    /// List configured Loadouts.
    List,
    /// Get one Loadout.
    Get(GatewayLoadoutNameArgs),
    /// Add a reusable Loadout.
    Add(GatewayLoadoutCreateArgs),
    /// Patch selected Loadout fields without resetting unspecified fields.
    #[command(name = "set")]
    Update(GatewayLoadoutUpdateArgs),
    /// Remove an unreferenced Loadout.
    Remove(GatewayLoadoutRemoveArgs),
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutNameArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutRemoveArgs {
    pub name: String,
    /// Stage removal for restart after protected-route references have been staged away.
    #[arg(long)]
    pub stage_for_restart: bool,
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutCreateArgs {
    pub name: String,
    #[arg(long)]
    pub description: Option<String>,
    /// Upstream names selected by this Loadout. Repeat or comma-separate.
    #[arg(long = "upstream", value_delimiter = ',')]
    pub upstreams: Vec<String>,
    /// Built-in Labby services selected by this Loadout. Repeat or comma-separate.
    #[arg(long = "service", value_delimiter = ',')]
    pub services: Vec<String>,
    /// Hold only this skill, by `skill://` URI. Repeat or comma-separate.
    #[arg(long = "skill", value_delimiter = ',', conflicts_with = "no_skills")]
    pub skills: Vec<String>,
    /// Hold only this snippet, by name. Repeat or comma-separate.
    #[arg(long = "snippet", value_delimiter = ',')]
    pub snippets: Vec<String>,
    /// Hold only this File Stash file, by ID. Repeat or comma-separate.
    #[arg(long = "file", value_delimiter = ',')]
    pub files: Vec<String>,
    /// Hide direct MCP Tools on this Loadout.
    #[arg(long)]
    pub no_tools: bool,
    /// Hide MCP Resources on this Loadout. Skills require Resources.
    #[arg(long)]
    pub no_resources: bool,
    /// Hide MCP Prompts on this Loadout.
    #[arg(long)]
    pub no_prompts: bool,
    /// Hide Agent Skills on this Loadout.
    #[arg(long)]
    pub no_skills: bool,
    /// Expose Code Mode on this Loadout.
    #[arg(long)]
    pub code_mode: bool,
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutUpdateArgs {
    pub name: String,
    #[arg(long)]
    pub new_name: Option<String>,
    #[arg(long, conflicts_with = "clear_description")]
    pub description: Option<String>,
    #[arg(long, conflicts_with = "description")]
    pub clear_description: bool,
    /// Replace upstream selection. Repeat or comma-separate.
    #[arg(
        long = "upstream",
        value_delimiter = ',',
        conflicts_with = "clear_upstreams"
    )]
    pub upstreams: Vec<String>,
    /// Clear all selected upstreams.
    #[arg(long, conflicts_with = "upstreams")]
    pub clear_upstreams: bool,
    /// Replace service selection. Repeat or comma-separate.
    #[arg(
        long = "service",
        value_delimiter = ',',
        conflicts_with = "clear_services"
    )]
    pub services: Vec<String>,
    /// Clear all selected built-in services.
    #[arg(long, conflicts_with = "services")]
    pub clear_services: bool,
    /// Replace the skills this Loadout holds. Repeat or comma-separate.
    #[arg(
        long = "skill",
        value_delimiter = ',',
        conflicts_with = "clear_skill_list"
    )]
    pub skills: Vec<String>,
    /// Drop the skill list: every skill of the selection is held again.
    #[arg(long)]
    pub clear_skill_list: bool,
    /// Replace the snippets this Loadout holds. Repeat or comma-separate.
    #[arg(
        long = "snippet",
        value_delimiter = ',',
        conflicts_with = "clear_snippet_list"
    )]
    pub snippets: Vec<String>,
    /// Drop the snippet list: no saved snippet is held.
    #[arg(long)]
    pub clear_snippet_list: bool,
    /// Replace the File Stash files this Loadout holds. Repeat or comma-separate.
    #[arg(
        long = "file",
        value_delimiter = ',',
        conflicts_with = "clear_file_list"
    )]
    pub files: Vec<String>,
    /// Drop the file list: no Stash file is held, unless the `stash` service is selected.
    #[arg(long)]
    pub clear_file_list: bool,
    #[arg(long, action = clap::ArgAction::Set)]
    pub expose_tools: Option<bool>,
    #[arg(long, action = clap::ArgAction::Set)]
    pub expose_resources: Option<bool>,
    #[arg(long, action = clap::ArgAction::Set)]
    pub expose_prompts: Option<bool>,
    #[arg(long, action = clap::ArgAction::Set)]
    pub expose_skills: Option<bool>,
    #[arg(long, action = clap::ArgAction::Set)]
    pub expose_code_mode: Option<bool>,
    /// Stage this Loadout patch for the next Labby restart. Required when the Loadout is mounted by an enabled protected route.
    #[arg(long)]
    pub stage_for_restart: bool,
}

#[derive(Debug, Args)]
pub struct GatewaySkillsArgs {
    #[command(subcommand)]
    pub command: GatewaySkillsCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewaySkillsCommand {
    /// List Skills support, trust state, validation results, and exposure.
    List(GatewaySkillsListArgs),
    /// Trust an upstream's Agent Skills and allow Labby to enumerate them.
    Trust(GatewaySkillsTrustArgs),
    /// Stop trusting an upstream's Agent Skills.
    Untrust(GatewaySkillsUpstreamArgs),
    /// Replace the skill-name exposure allowlist. Repeat --pattern for multiple patterns.
    Expose(GatewaySkillsExposeArgs),
    /// Clear the skill exposure allowlist so every validated skill may be exposed.
    ExposeAll(GatewaySkillsUpstreamArgs),
}

#[derive(Debug, Args)]
pub struct GatewaySkillsListArgs {
    /// Limit the operator view to one upstream.
    #[arg(long)]
    pub upstream: Option<String>,
}

#[derive(Debug, Args)]
pub struct GatewaySkillsUpstreamArgs {
    pub upstream: String,
}

#[derive(Debug, Args)]
pub struct GatewaySkillsTrustArgs {
    pub upstream: String,
    /// Skip the trust confirmation prompt.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct GatewaySkillsExposeArgs {
    pub upstream: String,
    /// Exact skill name or wildcard pattern. Repeat to build the allowlist.
    #[arg(long = "pattern", required = true)]
    pub patterns: Vec<String>,
}

#[derive(Debug, Args)]
pub struct GatewayUsageArgs {
    #[command(subcommand)]
    pub command: GatewayUsageCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayUsageCommand {
    /// Aggregated totals, error rate, top tools, top actors.
    Metrics(GatewayUsageMetricsArgs),
    /// Raw call records, newest first.
    Calls(GatewayUsageCallsArgs),
}

#[derive(Debug, Args)]
pub struct GatewayUsageMetricsArgs {
    #[arg(long)]
    pub since_unix: Option<i64>,
    #[arg(long)]
    pub until_unix: Option<i64>,
    #[arg(long)]
    pub upstream: Option<String>,
    /// Restrict to one qualified upstream::tool target.
    #[arg(long)]
    pub tool: Option<String>,
    /// Restrict to one capability family.
    #[arg(long)]
    pub capability: Option<String>,
    /// Restrict to one operation name.
    #[arg(long)]
    pub operation: Option<String>,
    /// Restrict by OAuth subject scoping (`true` or `false`).
    #[arg(long)]
    pub subject_scoped: Option<bool>,
    /// Restrict to one actor subject.
    #[arg(long)]
    pub actor: Option<String>,
    /// Restrict to one outcome; failed matches every non-ok outcome.
    #[arg(long)]
    pub outcome: Option<String>,
    /// Case-insensitive search across target, operation, actor, and outcome.
    #[arg(long)]
    pub search: Option<String>,
    /// Return this many complete-window time buckets (max 168).
    #[arg(long)]
    pub bucket_count: Option<usize>,
    /// IANA zone name for DST-correct local-hour aggregation.
    #[arg(long)]
    pub timezone: Option<String>,
    /// Minutes east of UTC fallback when --timezone is omitted (-1440 to 1440).
    #[arg(long, allow_hyphen_values = true)]
    pub timezone_offset_minutes: Option<i32>,
    /// Include stable facets; errors if any facet exceeds 1000 values.
    #[arg(long)]
    pub include_facets: bool,
}

#[derive(Debug, Args)]
pub struct GatewayUsageCallsArgs {
    #[arg(long)]
    pub since_unix: Option<i64>,
    #[arg(long)]
    pub until_unix: Option<i64>,
    #[arg(long)]
    pub upstream: Option<String>,
    /// Restrict to one qualified upstream::tool target.
    #[arg(long)]
    pub tool: Option<String>,
    /// Restrict to one capability family.
    #[arg(long)]
    pub capability: Option<String>,
    /// Restrict to one operation name.
    #[arg(long)]
    pub operation: Option<String>,
    /// Restrict by OAuth subject scoping (`true` or `false`).
    #[arg(long)]
    pub subject_scoped: Option<bool>,
    /// Restrict to one actor subject.
    #[arg(long)]
    pub actor: Option<String>,
    /// Restrict to one outcome; failed matches every non-ok outcome.
    #[arg(long)]
    pub outcome: Option<String>,
    /// Case-insensitive search across target, operation, actor, and outcome.
    #[arg(long)]
    pub search: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    /// Continue from the opaque cursor returned by the previous page.
    #[arg(long, conflicts_with = "offset")]
    pub cursor: Option<String>,
    /// Include the exact number of rows matching the filters.
    #[arg(long)]
    pub include_total: bool,
    /// Deprecated deep-offset pagination; use `--cursor` instead.
    #[arg(long)]
    pub offset: Option<usize>,
}

#[derive(Debug, Args)]
pub struct GatewayEnrichArgs {
    #[command(subcommand)]
    pub command: Option<GatewayEnrichCommand>,
    #[arg(long = "upstream")]
    pub upstreams: Vec<String>,
    #[arg(long)]
    pub all: bool,
    #[arg(long, default_value = "deterministic", value_parser = ["deterministic", "claude", "codex"])]
    pub provider: String,
    #[arg(long)]
    pub max_upstreams: Option<usize>,
    /// Maximum duration, with a unit such as 30s or 2m.
    #[arg(long = "timeout", value_parser = crate::cli::duration::milliseconds)]
    pub timeout_ms: Option<u64>,
    /// Skip confirmation for provider-backed preview runs.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
}

#[derive(Debug, Subcommand)]
pub enum GatewayEnrichCommand {
    #[command(skip)]
    Apply(GatewayEnrichApplyArgs),
}

#[derive(Debug, Args)]
pub struct GatewayEnrichApplyArgs {
    #[arg(long)]
    pub upstream: String,
    #[arg(long)]
    pub hint: String,
    #[arg(long, alias = "suggestion-hash")]
    pub metadata_hash: String,
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct GatewayCodeArgs {
    #[command(subcommand)]
    pub command: GatewayCodeCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayCodeCommand {
    /// Search the Code Mode catalog without constructing a JavaScript payload.
    Search {
        /// Metadata search query.
        query: String,
        /// Maximum number of results, from 1 through 50.
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..=50))]
        limit: u16,
    },
    /// Inspect a catalog entry's schema before using it.
    Describe {
        /// Qualified catalog path returned by code search.
        path: String,
    },
    /// Read gateway-wide Code Mode settings.
    Status,
    /// Configure the sources and artifact families included by Code Mode search.
    #[command(name = "catalog")]
    SearchConfig {
        #[command(subcommand)]
        command: GatewayCodeSearchConfigCommand,
    },
    /// Enable the gateway codemode MCP surface.
    Enable,
    /// Disable the gateway codemode MCP surface.
    Disable,
    /// Manage the explicit Code Mode MCP App UI while keeping text execution available.
    Ui {
        #[command(subcommand)]
        command: GatewayCodeUiCommand,
    },
    /// Manage the read-only `codemode_read` MCP tool while keeping `codemode` available.
    Read {
        #[command(subcommand)]
        command: GatewayCodeReadCommand,
    },
    /// Execute a sandboxed JavaScript snippet that calls the typed
    /// `codemode.<upstream>.<tool>` helpers (or `callTool` directly).
    #[command(name = "run")]
    Exec {
        #[arg(long, conflicts_with = "file", required_unless_present = "file")]
        code: Option<String>,
        #[arg(long)]
        file: Option<std::path::PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum GatewayCodeSearchConfigCommand {
    /// Read the effective Code Mode search policy.
    Status,
    /// Patch the effective Code Mode search policy without restarting the server.
    Set {
        /// Include a search source. Repeat or pass a comma-separated list.
        #[arg(
            long = "source",
            value_delimiter = ',',
            value_parser = ["personal_labby"],
            conflicts_with = "clear_sources"
        )]
        sources: Vec<String>,
        /// Disable every search source.
        #[arg(long, conflicts_with = "sources")]
        clear_sources: bool,
        /// Include an artifact family. Repeat or pass a comma-separated list.
        #[arg(
            long = "kind",
            value_delimiter = ',',
            value_parser = ["tool", "skill", "command", "prompt", "subagent", "snippet"],
            conflicts_with = "clear_kinds"
        )]
        kinds: Vec<String>,
        /// Disable every artifact family.
        #[arg(long, conflicts_with = "kinds")]
        clear_kinds: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum GatewayCodeUiCommand {
    /// Read whether the explicit Code Mode MCP App UI is enabled.
    Status,
    /// Enable the explicit Code Mode MCP App UI.
    Enable,
    /// Disable the explicit Code Mode MCP App UI without disabling Code Mode.
    Disable,
}

#[derive(Debug, Subcommand)]
pub enum GatewayCodeReadCommand {
    /// Read whether the `codemode_read` MCP tool is enabled.
    Status,
    /// Advertise and accept the `codemode_read` MCP tool.
    Enable,
    /// Hide and reject the `codemode_read` MCP tool without disabling Code Mode.
    Disable,
}

#[derive(Debug, Args)]
pub struct GatewayPendingArgs {
    #[command(subcommand)]
    pub command: GatewayPendingCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayPendingCommand {
    /// List discovered servers waiting for approval
    List,
    /// Approve a pending server and add it to the gateway (disabled by default)
    Approve(GatewayPendingNameArgs),
    /// Reject a pending server and tombstone it so it never re-appears
    Reject(GatewayPendingNameArgs),
}

#[derive(Debug, Args)]
pub struct GatewayPendingNameArgs {
    pub name: String,
    /// Skip the destructive-action confirmation prompt.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Print what would be done without executing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayDiscoverArgs {
    /// Limit scan to specific client kinds (comma-separated: cursor,claude-code,vscode,...)
    #[arg(long, value_delimiter = ',')]
    pub clients: Vec<String>,
    /// Also show servers already present in the gateway config
    #[arg(long, default_value_t = false)]
    pub include_existing: bool,
    /// Explain which clients and matching config paths produced the result.
    #[arg(long, default_value_t = false)]
    pub explain: bool,
}

#[derive(Debug, Args)]
pub struct GatewayImportArgs {
    /// Import every discovered server not already in the gateway config
    #[arg(long, default_value_t = false)]
    pub all: bool,
    /// Specific server names to import (space-separated)
    #[arg(long = "name")]
    pub names: Vec<String>,
    /// Limit discovery to specific client kinds (comma-separated)
    #[arg(long, value_delimiter = ',')]
    pub clients: Vec<String>,
    /// Skip confirmation for the destructive config import.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Preview the import plan without changing gateway configuration.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayGetArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct GatewayTestArgs {
    /// Name of the configured upstream to test.
    #[arg(required = true)]
    pub name: Option<String>,
}

#[derive(Debug, Args)]
pub struct GatewayAddArgs {
    /// Unique upstream name. Missing values can be filled interactively.
    #[arg(default_value = "", hide_default_value = true)]
    pub name: String,
    /// HTTP(S) URL for a remote MCP server (mutually exclusive with --command).
    #[arg(long, conflicts_with = "command")]
    pub url: Option<String>,
    /// Stdio command to launch for a local MCP server (mutually exclusive with --url).
    #[arg(long, conflicts_with = "url")]
    pub command: Option<String>,
    /// Additional arguments passed to the stdio command (repeat for multiple).
    #[arg(long = "arg")]
    pub args: Vec<String>,
    /// Environment variable name whose value is used as the upstream bearer token.
    #[arg(long)]
    pub bearer_token_env: Option<String>,
    /// JSON object mapping custom HTTP header names to environment variable names.
    #[arg(long, value_parser = parse_headers_env)]
    pub headers_env: Option<std::collections::BTreeMap<String, String>>,
    /// Secret stdio environment variable to set (repeat for multiple).
    ///
    /// Each `--env NAME` reads its value from standard input, one value per
    /// line in flag order (LF or CRLF; final newline optional). Values never
    /// come from the command line, are never echoed, and are stored write-only
    /// in the gateway credential file. A terminal on stdin is refused.
    #[arg(long = "env", value_name = "NAME")]
    pub env: Vec<String>,
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub proxy_resources: bool,
    /// Aggregate this upstream's Agent Skills (SEP-2640) through the gateway.
    ///
    /// Defaults to false, unlike the other proxy flags: an upstream's skills
    /// carry instructions an agent will act on, so aggregating them is a
    /// deliberate trust decision. Without this flag there is no way to turn it
    /// on from the CLI at all.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    pub proxy_skills: bool,
    /// Pass this upstream's MCP App widgets (`ui://` resources) through.
    ///
    /// Defaults to false: every proxied widget shares Labby's one MCP
    /// connection and can call any app-visible tool on it, so trusting an
    /// upstream's UI is a deliberate decision.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    pub proxy_apps: bool,
    /// Let people who are not administrators use this upstream.
    ///
    /// Defaults to false. A local command, a Unix socket or a saved credential
    /// acts with this installation's own access for everybody who calls it, so
    /// only administrators can use such an upstream until it is shared.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    pub share_with_members: bool,
    /// Initial skill-name exposure allowlist. Repeat for multiple patterns.
    #[arg(long = "expose-skill")]
    pub expose_skills: Vec<String>,
    /// Preview the proposed configuration without contacting or changing a gateway.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayUpdateArgs {
    /// Name of the gateway upstream to update.
    pub name: String,
    /// Rename the gateway upstream to this new name.
    #[arg(long)]
    pub new_name: Option<String>,
    /// New HTTP(S) URL for a remote MCP server.
    #[arg(long, conflicts_with = "command")]
    pub url: Option<String>,
    /// Clear the HTTP(S) URL from this gateway.
    #[arg(long, conflicts_with = "url")]
    pub clear_url: bool,
    /// New stdio command for a local MCP server.
    #[arg(long, conflicts_with = "url")]
    pub command: Option<String>,
    /// Clear the stdio command from this gateway.
    #[arg(long, conflicts_with = "command")]
    pub clear_command: bool,
    /// Replace all command arguments with these values (repeat for multiple).
    #[arg(long = "arg")]
    pub args: Vec<String>,
    /// Environment variable name whose value is used as the upstream bearer token.
    #[arg(long)]
    pub bearer_token_env: Option<String>,
    /// JSON object mapping custom HTTP header names to environment variable names.
    #[arg(long, value_parser = parse_headers_env)]
    pub headers_env: Option<std::collections::BTreeMap<String, String>>,
    /// Clear the upstream bearer token environment variable name.
    #[arg(long, conflicts_with = "bearer_token_env")]
    pub clear_bearer_token_env: bool,
    /// Clear all environment-backed custom HTTP headers.
    #[arg(long, conflicts_with = "headers_env")]
    pub clear_headers_env: bool,
    /// Secret stdio environment variable to set (repeat for multiple).
    ///
    /// Each `--env NAME` reads its value from standard input, one value per
    /// line in flag order (LF or CRLF; final newline optional). Values never
    /// come from the command line, are never echoed, and are stored write-only
    /// in the gateway credential file. A terminal on stdin is refused.
    /// Adds or replaces the named values and keeps every other env entry.
    #[arg(long = "env", value_name = "NAME")]
    pub env: Vec<String>,
    #[arg(long)]
    pub proxy_resources: Option<bool>,
    /// Turn Agent Skills aggregation on or off for this upstream.
    #[arg(long)]
    pub proxy_skills: Option<bool>,
    /// Trust or stop trusting this upstream's MCP App widgets.
    #[arg(long)]
    pub proxy_apps: Option<bool>,
    /// Let people who are not administrators use this upstream, or stop that.
    #[arg(long)]
    pub share_with_members: Option<bool>,
    /// Replace the skill-name exposure allowlist. Repeat for multiple patterns.
    #[arg(long = "expose-skill", conflicts_with = "clear_expose_skills")]
    pub expose_skills: Vec<String>,
    /// Clear the skill-name allowlist and expose all validated Skills.
    #[arg(long, conflicts_with = "expose_skills")]
    pub clear_expose_skills: bool,
}

#[derive(Debug, Args)]
pub struct GatewayRemoveArgs {
    pub name: String,
    /// Skip the destructive-action confirmation prompt.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Print what would be done without executing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteArgs {
    #[command(subcommand)]
    pub command: GatewayProtectedRouteCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayProtectedRouteCommand {
    /// List Gateway-managed public MCP routes protected by Labby OAuth.
    List,
    /// Get one Gateway-managed protected MCP route.
    Get(GatewayProtectedRouteNameArgs),
    /// Add a Gateway-managed protected MCP route.
    Add(GatewayProtectedRouteUpsertArgs),
    /// Replace a Gateway-managed protected MCP route.
    #[command(name = "replace")]
    Update(GatewayProtectedRouteUpdateArgs),
    /// Remove a Gateway-managed protected MCP route.
    Remove(GatewayProtectedRouteRemoveArgs),
    /// Validate a proposed protected MCP route without saving it.
    Test(GatewayProtectedRouteUpsertArgs),
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteNameArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteRemoveArgs {
    pub name: String,
    /// Persist a gateway-subset removal for the next Labby restart.
    #[arg(long)]
    pub stage_for_restart: bool,
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteUpdateArgs {
    pub name: String,
    #[arg(long)]
    pub new_name: Option<String>,
    #[arg(long)]
    pub enabled: Option<bool>,
    #[arg(long)]
    pub public_host: String,
    #[arg(long)]
    pub public_path: String,
    #[arg(long)]
    pub upstream: Option<String>,
    #[arg(long)]
    pub backend_url: Option<String>,
    #[arg(long, hide = true)]
    pub backend_mcp_path: Option<String>,
    #[arg(long = "scope")]
    pub scopes: Vec<String>,
    #[arg(long)]
    pub health_path: Option<String>,
    /// Expose a scoped Labby gateway MCP surface instead of proxying one backend.
    #[arg(long)]
    pub gateway_subset: bool,
    /// Bind this gateway subset to an access-control project.
    #[arg(long, conflicts_with = "clear_project_id")]
    pub project_id: Option<String>,
    /// Explicitly remove the existing access-control project binding.
    #[arg(long, conflicts_with = "project_id")]
    pub clear_project_id: bool,
    /// Reuse a named Loadout for this gateway subset. Cannot be combined with inline target fields.
    #[arg(long, conflicts_with_all = ["target_upstream", "target_service", "expose_code_mode"])]
    pub loadout: Option<String>,
    /// Upstream names to expose for --gateway-subset. Repeat or comma-separate.
    #[arg(long, value_delimiter = ',')]
    pub target_upstream: Vec<String>,
    /// Built-in Labby service names to expose for --gateway-subset. Repeat or comma-separate.
    #[arg(long, value_delimiter = ',')]
    pub target_service: Vec<String>,
    /// Expose codemode on this gateway subset.
    #[arg(long)]
    pub expose_code_mode: bool,
    /// Persist this route change for the next Labby restart instead of attempting a hot route mutation.
    #[arg(long)]
    pub stage_for_restart: bool,
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteUpsertArgs {
    /// Unique route name.
    pub name: String,
    #[arg(long, default_value_t = true)]
    pub enabled: bool,
    #[arg(long)]
    pub public_host: String,
    #[arg(long)]
    pub public_path: String,
    #[arg(long)]
    pub upstream: Option<String>,
    #[arg(long)]
    pub backend_url: Option<String>,
    #[arg(long, hide = true)]
    pub backend_mcp_path: Option<String>,
    #[arg(long = "scope")]
    pub scopes: Vec<String>,
    #[arg(long)]
    pub health_path: Option<String>,
    /// Expose a scoped Labby gateway MCP surface instead of proxying one backend.
    #[arg(long)]
    pub gateway_subset: bool,
    /// Bind this gateway subset to an access-control project.
    #[arg(long)]
    pub project_id: Option<String>,
    /// Reuse a named Loadout for this gateway subset. Cannot be combined with inline target fields.
    #[arg(long, conflicts_with_all = ["target_upstream", "target_service", "expose_code_mode"])]
    pub loadout: Option<String>,
    /// Upstream names to expose for --gateway-subset. Repeat or comma-separate.
    #[arg(long, value_delimiter = ',')]
    pub target_upstream: Vec<String>,
    /// Built-in Labby service names to expose for --gateway-subset. Repeat or comma-separate.
    #[arg(long, value_delimiter = ',')]
    pub target_service: Vec<String>,
    /// Expose codemode on this gateway subset.
    #[arg(long)]
    pub expose_code_mode: bool,
    /// Persist this route for the next Labby restart instead of attempting a hot route mount.
    #[arg(long)]
    pub stage_for_restart: bool,
}

#[derive(Debug, Args)]
pub struct GatewayMcpArgs {
    #[command(subcommand)]
    pub command: GatewayMcpCommand,
}

#[derive(Debug, Args)]
pub struct GatewayClientsArgs {
    #[command(subcommand)]
    pub command: GatewayClientsCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayClientsCommand {
    /// List inbound MCP clients/sessions currently connected to this gateway.
    /// Best-effort — reflects the most recently observed connect events, not
    /// a strict live liveness view.
    List,
}

#[derive(Debug, Subcommand)]
pub enum GatewayMcpCommand {
    /// Manage upstream MCP server OAuth credentials.
    Auth(GatewayMcpAuthArgs),
    /// List upstream MCP runtime state, discovery counts, and likely stale process counts.
    List,
    /// Enable an upstream MCP server so new sessions discover and proxy it again.
    Enable(GatewayMcpLifecycleArgs),
    /// Disable an upstream MCP server and optionally clean up running processes.
    Disable(GatewayMcpLifecycleArgs),
    /// Replace one enabled upstream MCP connection and clean up stale runtime processes.
    Restart(GatewayMcpRestartArgs),
    /// Kill or preview running processes associated with one upstream MCP server.
    Cleanup(GatewayMcpCleanupArgs),
}

#[derive(Debug, Args)]
pub struct GatewayMcpAuthArgs {
    #[command(subcommand)]
    pub command: GatewayMcpAuthCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayMcpAuthCommand {
    /// Start the upstream OAuth flow and print the browser authorization URL.
    Start(GatewayOauthUpstreamArgs),
    /// Start the upstream OAuth flow and open the authorization URL in a browser.
    Open(GatewayOauthUpstreamArgs),
    /// Read upstream OAuth status for the shared gateway credential.
    Status(GatewayOauthUpstreamArgs),
    /// Clear stored dedicated upstream OAuth credentials.
    Clear(GatewayOauthUpstreamArgs),
    /// Revoke the central Google provider credential and all dependent Labby grants.
    RevokeGoogle(GatewayOauthRevokeArgs),
}

#[derive(Debug, Args)]
pub struct GatewayOauthUpstreamArgs {
    pub name: String,
    #[arg(long, default_value_t = false)]
    pub open: bool,
    #[arg(long, default_value_t = false)]
    pub wait: bool,
    #[arg(long = "timeout", default_value = "120s", value_parser = crate::cli::duration::seconds)]
    pub wait_timeout_secs: u64,
}

#[derive(Debug, Args)]
pub struct GatewayOauthRevokeArgs {
    pub name: String,
    /// Confirm revocation of a credential shared by Google MCP servers and inbound grants.
    #[arg(long, default_value_t = false)]
    pub confirm: bool,
}

#[derive(Debug, Args)]
pub struct GatewayMcpLifecycleArgs {
    pub name: String,
    #[arg(long, default_value_t = false)]
    pub cleanup: bool,
    #[arg(long, default_value_t = false)]
    pub aggressive: bool,
}

#[derive(Debug, Args)]
pub struct GatewayMcpCleanupArgs {
    pub name: String,
    #[arg(long, default_value_t = false)]
    pub aggressive: bool,
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayMcpRestartArgs {
    /// Name of the enabled upstream MCP server to reconnect.
    pub name: String,
    /// Also stop processes that a leftover runtime started outside its own process group.
    #[arg(long, default_value_t = false)]
    pub aggressive: bool,
}

fn parse_headers_env(value: &str) -> Result<std::collections::BTreeMap<String, String>, String> {
    let invalid = || {
        "expected a JSON object mapping valid custom HTTP header names to environment variable names; Authorization and duplicate names are forbidden".to_string()
    };
    let headers: std::collections::BTreeMap<String, String> =
        serde_json::from_str(value).map_err(|_| invalid())?;
    // Validate references before guided creation can render a replay command.
    let config: labby_runtime::gateway_config::UpstreamConfig =
        serde_json::from_value(serde_json::json!({
            "name":"header-validation", "url":"https://example.invalid/mcp", "headers_env":headers
        }))
        .map_err(|_| invalid())?;
    config.validate().map_err(|_| invalid())?;
    Ok(config.headers_env)
}

#[cfg(test)]
mod header_env_tests {
    use super::parse_headers_env;

    #[test]
    fn rejects_invalid_or_secret_values_before_guided_preview() {
        for input in [
            r#"{"CF-Access-Client-Secret":"fixture-secret.value"}"#,
            r#"{"Authorization":"TOKEN"}"#,
            r#"{"bad header":"TOKEN"}"#,
            r#"{"X-Key":"TOKEN","x-key":"OTHER"}"#,
        ] {
            let error = parse_headers_env(input).unwrap_err();
            assert!(!error.contains("fixture-secret.value"));
        }
        assert!(parse_headers_env(r#"{"CF-Access-Client-Secret":"CF_SECRET"}"#).is_ok());
    }
}
