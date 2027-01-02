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
    /// Read the settings again and bring the servers in line with them.
    Reload,
    /// Say whether Labby answers and how its servers are doing.
    Status,
    /// Manage upstream MCP server lifecycle and OAuth.
    #[command(skip)]
    Mcp(GatewayMcpArgs),
    /// See which apps are connected to this Labby.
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
    /// Show Labby's public addresses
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
    /// See how the servers' tools were used.
    Usage(GatewayUsageArgs),
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutArgs {
    #[command(subcommand)]
    pub command: GatewayLoadoutCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayLoadoutCommand {
    /// List your Loadouts.
    List,
    /// Show one Loadout.
    Get(GatewayLoadoutNameArgs),
    /// Add a Loadout.
    Add(GatewayLoadoutCreateArgs),
    /// Change only what you give, and keep the rest.
    #[command(name = "set")]
    Update(GatewayLoadoutUpdateArgs),
    /// Remove a Loadout that nothing uses.
    Remove(GatewayLoadoutRemoveArgs),
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutNameArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutRemoveArgs {
    pub name: String,
    /// Remove it at the next restart, once no public address uses it any more.
    #[arg(long)]
    pub stage_for_restart: bool,
}

#[derive(Debug, Args)]
pub struct GatewayLoadoutCreateArgs {
    pub name: String,
    #[arg(long)]
    pub description: Option<String>,
    /// Servers in this Loadout. Repeat or separate with commas.
    #[arg(long = "upstream", value_delimiter = ',')]
    pub upstreams: Vec<String>,
    /// Labby's own services in this Loadout. Repeat or separate with commas.
    #[arg(long = "service", value_delimiter = ',')]
    pub services: Vec<String>,
    /// Only this skill, by `skill://` address. Repeat or separate with commas.
    #[arg(long = "skill", value_delimiter = ',', conflicts_with = "no_skills")]
    pub skills: Vec<String>,
    /// Only this snippet, by name. Repeat or separate with commas.
    #[arg(long = "snippet", value_delimiter = ',')]
    pub snippets: Vec<String>,
    /// Only this Stash file, by ID. Repeat or separate with commas.
    #[arg(long = "file", value_delimiter = ',')]
    pub files: Vec<String>,
    /// Hide the tools in this Loadout.
    #[arg(long)]
    pub no_tools: bool,
    /// Hide the resources in this Loadout. Skills need resources.
    #[arg(long)]
    pub no_resources: bool,
    /// Hide the prompts in this Loadout.
    #[arg(long)]
    pub no_prompts: bool,
    /// Hide the Agent Skills in this Loadout.
    #[arg(long)]
    pub no_skills: bool,
    /// Share Code Mode in this Loadout.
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
    /// Replace the servers. Repeat or separate with commas.
    #[arg(
        long = "upstream",
        value_delimiter = ',',
        conflicts_with = "clear_upstreams"
    )]
    pub upstreams: Vec<String>,
    /// Remove all servers.
    #[arg(long, conflicts_with = "upstreams")]
    pub clear_upstreams: bool,
    /// Replace Labby's own services. Repeat or separate with commas.
    #[arg(
        long = "service",
        value_delimiter = ',',
        conflicts_with = "clear_services"
    )]
    pub services: Vec<String>,
    /// Remove all of Labby's own services.
    #[arg(long, conflicts_with = "services")]
    pub clear_services: bool,
    /// Replace the skills. Repeat or separate with commas.
    #[arg(
        long = "skill",
        value_delimiter = ',',
        conflicts_with = "clear_skill_list"
    )]
    pub skills: Vec<String>,
    /// Drop the list of skills, so that every skill of these servers is in it again.
    #[arg(long)]
    pub clear_skill_list: bool,
    /// Replace the snippets. Repeat or separate with commas.
    #[arg(
        long = "snippet",
        value_delimiter = ',',
        conflicts_with = "clear_snippet_list"
    )]
    pub snippets: Vec<String>,
    /// Drop the list of snippets, so that none is in it.
    #[arg(long)]
    pub clear_snippet_list: bool,
    /// Replace the Stash files. Repeat or separate with commas.
    #[arg(
        long = "file",
        value_delimiter = ',',
        conflicts_with = "clear_file_list"
    )]
    pub files: Vec<String>,
    /// Drop the list of files, so that none is in it, unless the `stash` service is chosen.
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
    /// Save the change for the next restart. Needed when a public address that is on uses this
    /// Loadout.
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
    /// Show only one server.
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
    /// Trust it without asking.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct GatewaySkillsExposeArgs {
    pub upstream: String,
    /// Name of a skill, or a pattern with *. Repeat for more.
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
    /// Totals, share of errors, most used tools and most active people.
    Metrics(GatewayUsageMetricsArgs),
    /// Each call, newest first.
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
    /// Show only one tool, written as server::tool.
    #[arg(long)]
    pub tool: Option<String>,
    /// Show only one kind, such as tools or prompts.
    #[arg(long)]
    pub capability: Option<String>,
    /// Show only one action.
    #[arg(long)]
    pub operation: Option<String>,
    /// Show only calls made with a person's own sign-in (`true`) or without (`false`).
    #[arg(long)]
    pub subject_scoped: Option<bool>,
    /// Show only one person.
    #[arg(long)]
    pub actor: Option<String>,
    /// Show only one result; failed means everything that did not work.
    #[arg(long)]
    pub outcome: Option<String>,
    /// Search in tools, actions, people and results. Capitals do not matter.
    #[arg(long)]
    pub search: Option<String>,
    /// Split the time into this many equal parts (max 168).
    #[arg(long)]
    pub bucket_count: Option<usize>,
    /// Your time zone, such as Europe/Paris, to group by local hour.
    #[arg(long)]
    pub timezone: Option<String>,
    /// Minutes ahead of UTC, when --timezone is left out (-1440 to 1440).
    #[arg(long, allow_hyphen_values = true)]
    pub timezone_offset_minutes: Option<i32>,
    /// Also list the values you can filter by; fails if there are more than 1000 of one kind.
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
    /// Show only one tool, written as server::tool.
    #[arg(long)]
    pub tool: Option<String>,
    /// Show only one kind, such as tools or prompts.
    #[arg(long)]
    pub capability: Option<String>,
    /// Show only one action.
    #[arg(long)]
    pub operation: Option<String>,
    /// Show only calls made with a person's own sign-in (`true`) or without (`false`).
    #[arg(long)]
    pub subject_scoped: Option<bool>,
    /// Show only one person.
    #[arg(long)]
    pub actor: Option<String>,
    /// Show only one result; failed means everything that did not work.
    #[arg(long)]
    pub outcome: Option<String>,
    /// Search in tools, actions, people and results. Capitals do not matter.
    #[arg(long)]
    pub search: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    /// Go on from the end of the previous page.
    #[arg(long, conflicts_with = "offset")]
    pub cursor: Option<String>,
    /// Also count all rows that match.
    #[arg(long)]
    pub include_total: bool,
    /// Old way to skip rows; use `--cursor` instead.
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
    /// How long it may take at most, such as 30s or 2m.
    #[arg(long = "timeout", value_parser = crate::cli::duration::milliseconds)]
    pub timeout_ms: Option<u64>,
    /// Do not ask before a preview that uses an AI provider.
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
    /// Search what Code Mode can use, without writing JavaScript.
    Search {
        /// What to search for.
        query: String,
        /// How many results at most, from 1 to 50.
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..=50))]
        limit: u16,
    },
    /// See what a tool needs before you use it.
    Describe {
        /// The path that code search gave.
        path: String,
    },
    /// Show the Code Mode settings.
    Status,
    /// Choose what Code Mode's search looks through.
    #[command(name = "catalog")]
    SearchConfig {
        #[command(subcommand)]
        command: GatewayCodeSearchConfigCommand,
    },
    /// Turn on Code Mode.
    Enable,
    /// Turn off Code Mode.
    Disable,
    /// Turn Code Mode's card on or off. Text results keep working.
    Ui {
        #[command(subcommand)]
        command: GatewayCodeUiCommand,
    },
    /// Turn the read-only `codemode_read` tool on or off. `codemode` keeps working.
    Read {
        #[command(subcommand)]
        command: GatewayCodeReadCommand,
    },
    /// Run JavaScript in a closed-off place. It can call tools as `codemode.<server>.<tool>` (or
    /// with `callTool`).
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
    /// Show what Code Mode's search looks through.
    Status,
    /// Change what Code Mode's search looks through, without a restart.
    Set {
        /// Search here too. Repeat or separate with commas.
        #[arg(
            long = "source",
            value_delimiter = ',',
            value_parser = ["personal_labby"],
            conflicts_with = "clear_sources"
        )]
        sources: Vec<String>,
        /// Search nowhere.
        #[arg(long, conflicts_with = "sources")]
        clear_sources: bool,
        /// Include this kind of artifact. Repeat or separate with commas.
        #[arg(
            long = "kind",
            value_delimiter = ',',
            value_parser = ["tool", "skill", "command", "prompt", "subagent", "snippet"],
            conflicts_with = "clear_kinds"
        )]
        kinds: Vec<String>,
        /// Include no artifacts.
        #[arg(long, conflicts_with = "kinds")]
        clear_kinds: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum GatewayCodeUiCommand {
    /// Say whether Code Mode's card is on.
    Status,
    /// Turn on Code Mode's card.
    Enable,
    /// Turn off Code Mode's card. Code Mode stays on.
    Disable,
}

#[derive(Debug, Subcommand)]
pub enum GatewayCodeReadCommand {
    /// Say whether the `codemode_read` tool is on.
    Status,
    /// Turn on the `codemode_read` tool.
    Enable,
    /// Turn off the `codemode_read` tool. Code Mode stays on.
    Disable,
}

#[derive(Debug, Args)]
pub struct GatewayPendingArgs {
    #[command(subcommand)]
    pub command: GatewayPendingCommand,
}

#[derive(Debug, Subcommand)]
pub enum GatewayPendingCommand {
    /// List servers that wait for your approval
    List,
    /// Approve a server and add it (it starts turned off)
    Approve(GatewayPendingNameArgs),
    /// Reject a server so that it is never suggested again
    Reject(GatewayPendingNameArgs),
}

#[derive(Debug, Args)]
pub struct GatewayPendingNameArgs {
    pub name: String,
    /// Do not ask before doing this.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Show what would happen without doing it.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayDiscoverArgs {
    /// Look only in these apps (comma-separated: cursor,claude-code,vscode,...)
    #[arg(long, value_delimiter = ',')]
    pub clients: Vec<String>,
    /// Also show servers that Labby already has
    #[arg(long, default_value_t = false)]
    pub include_existing: bool,
    /// Say which apps and files the results come from.
    #[arg(long, default_value_t = false)]
    pub explain: bool,
}

#[derive(Debug, Args)]
pub struct GatewayImportArgs {
    /// Add every server found that Labby does not have yet
    #[arg(long, default_value_t = false)]
    pub all: bool,
    /// Names of the servers to add (space-separated)
    #[arg(long = "name")]
    pub names: Vec<String>,
    /// Look only in these apps (comma-separated)
    #[arg(long, value_delimiter = ',')]
    pub clients: Vec<String>,
    /// Do not ask before adding them.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Show what would be added without changing anything.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayGetArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct GatewayTestArgs {
    /// Name of the server to test.
    #[arg(required = true)]
    pub name: Option<String>,
}

#[derive(Debug, Args)]
pub struct GatewayAddArgs {
    /// A name no other server has. What you leave out is asked for.
    #[arg(default_value = "", hide_default_value = true)]
    pub name: String,
    /// Web address of a server elsewhere (not with --command).
    #[arg(long, conflicts_with = "command")]
    pub url: Option<String>,
    /// Command that starts a server on this machine (not with --url).
    #[arg(long, conflicts_with = "url")]
    pub command: Option<String>,
    /// Extra words for the command (repeat for more).
    #[arg(long = "arg")]
    pub args: Vec<String>,
    /// Name of the environment variable that holds the server's access token.
    #[arg(long)]
    pub bearer_token_env: Option<String>,
    /// JSON that says which environment variable fills each extra HTTP header.
    #[arg(long, value_parser = parse_headers_env)]
    pub headers_env: Option<std::collections::BTreeMap<String, String>>,
    /// Secret environment variable for the server's command (repeat for more).
    ///
    /// Each `--env NAME` reads its value from standard input, one value per line in the order of
    /// the flags (LF or CRLF; the last line break can be left out). Values are never typed on the
    /// command line or shown, and can't be read back after they are saved. It does not work typed
    /// into a terminal.
    #[arg(long = "env", value_name = "NAME")]
    pub env: Vec<String>,
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub proxy_resources: bool,
    /// Share this server's Agent Skills (SEP-2640) through Labby.
    ///
    /// Off unless you ask for it, unlike the other options. Skills tell an agent what to do, so
    /// share them only from servers you trust.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    pub proxy_skills: bool,
    /// Show this server's MCP cards (`ui://` resources).
    ///
    /// Off unless you ask for it. All cards share Labby's one connection and can use any tool that
    /// cards may use, so show them only from servers you trust.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    pub proxy_apps: bool,
    /// Let people who are not administrators use this server.
    ///
    /// Off unless you ask for it. A command on this machine, a Unix socket or a saved key acts with
    /// Labby's own access for everybody who uses it, so only administrators can use such a server
    /// until you share it.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    pub share_with_members: bool,
    /// Skills to share, by name. Repeat for more.
    #[arg(long = "expose-skill")]
    pub expose_skills: Vec<String>,
    /// Show what would be saved, without connecting or changing anything.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GatewayUpdateArgs {
    /// Name of the server to change.
    pub name: String,
    /// New name for the server.
    #[arg(long)]
    pub new_name: Option<String>,
    /// New web address of the server.
    #[arg(long, conflicts_with = "command")]
    pub url: Option<String>,
    /// Remove the web address.
    #[arg(long, conflicts_with = "url")]
    pub clear_url: bool,
    /// New command that starts the server.
    #[arg(long, conflicts_with = "url")]
    pub command: Option<String>,
    /// Remove the command.
    #[arg(long, conflicts_with = "command")]
    pub clear_command: bool,
    /// Replace all words for the command (repeat for more).
    #[arg(long = "arg")]
    pub args: Vec<String>,
    /// Name of the environment variable that holds the server's access token.
    #[arg(long)]
    pub bearer_token_env: Option<String>,
    /// JSON that says which environment variable fills each extra HTTP header.
    #[arg(long, value_parser = parse_headers_env)]
    pub headers_env: Option<std::collections::BTreeMap<String, String>>,
    /// Remove the access token's environment variable name.
    #[arg(long, conflicts_with = "bearer_token_env")]
    pub clear_bearer_token_env: bool,
    /// Remove all extra HTTP headers.
    #[arg(long, conflicts_with = "headers_env")]
    pub clear_headers_env: bool,
    /// Secret environment variable for the server's command (repeat for more).
    ///
    /// Each `--env NAME` reads its value from standard input, one value per line in the order of
    /// the flags (LF or CRLF; the last line break can be left out). Values are never typed on the
    /// command line or shown, and can't be read back after they are saved. It does not work typed
    /// into a terminal.
    /// Adds or replaces the named values and keeps every other env entry.
    #[arg(long = "env", value_name = "NAME")]
    pub env: Vec<String>,
    #[arg(long)]
    pub proxy_resources: Option<bool>,
    /// Share this server's Agent Skills, or stop sharing them.
    #[arg(long)]
    pub proxy_skills: Option<bool>,
    /// Trust this server's MCP cards, or stop trusting them.
    #[arg(long)]
    pub proxy_apps: Option<bool>,
    /// Let people who are not administrators use this server, or stop that.
    #[arg(long)]
    pub share_with_members: Option<bool>,
    /// Replace the list of skills to share. Repeat for more.
    #[arg(long = "expose-skill", conflicts_with = "clear_expose_skills")]
    pub expose_skills: Vec<String>,
    /// Drop the list and share every skill that passed the check.
    #[arg(long, conflicts_with = "expose_skills")]
    pub clear_expose_skills: bool,
}

#[derive(Debug, Args)]
pub struct GatewayRemoveArgs {
    pub name: String,
    /// Do not ask before doing this.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Show what would happen without doing it.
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
    /// List the public MCP addresses that need a sign-in.
    List,
    /// Show one of these addresses.
    Get(GatewayProtectedRouteNameArgs),
    /// Add a public MCP address that needs a sign-in.
    Add(GatewayProtectedRouteUpsertArgs),
    /// Replace one of these addresses.
    #[command(name = "replace")]
    Update(GatewayProtectedRouteUpdateArgs),
    /// Remove one of these addresses.
    Remove(GatewayProtectedRouteRemoveArgs),
    /// Check an address without saving it.
    Test(GatewayProtectedRouteUpsertArgs),
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteNameArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteRemoveArgs {
    pub name: String,
    /// Save the removal for the next restart.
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
    /// Share a part of this Labby here, instead of a single server.
    #[arg(long)]
    pub gateway_subset: bool,
    /// Let only people of this project use it.
    #[arg(long, conflicts_with = "clear_project_id")]
    pub project_id: Option<String>,
    /// Remove the project, so that it is no longer limited to one.
    #[arg(long, conflicts_with = "project_id")]
    pub clear_project_id: bool,
    /// Use a saved Loadout for what is shared. Do not list servers as well.
    #[arg(long, conflicts_with_all = ["target_upstream", "target_service", "expose_code_mode"])]
    pub loadout: Option<String>,
    /// Servers to share with --gateway-subset. Repeat or separate with commas.
    #[arg(long, value_delimiter = ',')]
    pub target_upstream: Vec<String>,
    /// Labby's own services to share with --gateway-subset. Repeat or separate with commas.
    #[arg(long, value_delimiter = ',')]
    pub target_service: Vec<String>,
    /// Share Code Mode here too.
    #[arg(long)]
    pub expose_code_mode: bool,
    /// Save the change for the next restart instead of using it now.
    #[arg(long)]
    pub stage_for_restart: bool,
}

#[derive(Debug, Args)]
pub struct GatewayProtectedRouteUpsertArgs {
    /// A name no other address has.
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
    /// Share a part of this Labby here, instead of a single server.
    #[arg(long)]
    pub gateway_subset: bool,
    /// Let only people of this project use it.
    #[arg(long)]
    pub project_id: Option<String>,
    /// Use a saved Loadout for what is shared. Do not list servers as well.
    #[arg(long, conflicts_with_all = ["target_upstream", "target_service", "expose_code_mode"])]
    pub loadout: Option<String>,
    /// Servers to share with --gateway-subset. Repeat or separate with commas.
    #[arg(long, value_delimiter = ',')]
    pub target_upstream: Vec<String>,
    /// Labby's own services to share with --gateway-subset. Repeat or separate with commas.
    #[arg(long, value_delimiter = ',')]
    pub target_service: Vec<String>,
    /// Share Code Mode here too.
    #[arg(long)]
    pub expose_code_mode: bool,
    /// Save it for the next restart instead of using it now.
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
    /// List the apps connected to this Labby. It goes by the last connections seen, so an app that
    /// just left can still be listed.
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
    /// Confirm that you want to take back a sign-in that Google servers and people use.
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
    /// Also stop processes that an earlier run started outside its own group.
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
