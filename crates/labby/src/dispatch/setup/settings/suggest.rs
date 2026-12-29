//! `settings.suggest`, `settings.check` and `settings.folders`: live choices
//! for a setting, a try before saving, and a folder to pick. All three only
//! look; none returns a secret.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;

use crate::config::LabConfig;
use crate::dispatch::error::ToolError;
use crate::dispatch::setup::{backups, credentials};

mod check;
mod folders;
pub(in crate::dispatch) mod machine;
mod refused;
#[cfg(test)]
mod tests;

pub(in crate::dispatch::setup) use check::check;
pub(in crate::dispatch::setup) use folders::folders;

/// The most choices one answer holds.
const MOST_CHOICES: usize = 50;

/// Choices that belong to no setting of the schema: machines this Labby can
/// reach, and the ones a sign-in callback can be passed on to.
const MACHINES: &str = "machines";
const RELAY_MACHINES: &str = "oauth_relay.target";

/// One value to choose, with the words to show for it.
#[derive(Debug, Clone, Default, Serialize, JsonSchema, PartialEq)]
pub struct SettingsChoice {
    pub value: Value,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<&'static str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
    /// Whether it is what the setting holds now.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub current: bool,
}

impl SettingsChoice {
    fn new(value: impl Into<Value>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            ..Self::default()
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    const fn group(mut self, group: &'static str) -> Self {
        self.group = Some(group);
        self
    }

    const fn recommended(mut self) -> Self {
        self.recommended = true;
        self
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq)]
pub struct SettingsSuggestions {
    pub key: String,
    pub choices: Vec<SettingsChoice>,
    /// Whether more matched than are listed.
    pub more: bool,
    /// Why a source of choices could not be read, in one sentence.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq)]
pub struct SettingsVerdict {
    pub key: String,
    /// Whether the value can be saved and will do what it says.
    pub ok: bool,
    /// What was found, in one sentence.
    pub says: String,
    /// The value as it would be kept.
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SettingsFolder {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SettingsFolders {
    pub path: String,
    /// The folder above, unless this is the top.
    pub parent: Option<String>,
    pub folders: Vec<SettingsFolder>,
    /// Whether there are more folders than are listed.
    pub more: bool,
    pub problem: Option<String>,
}

/// The settings as this process sees them, for sources that build on them.
pub(in crate::dispatch::setup) struct Known {
    pub config: LabConfig,
    pub env: fn(&str) -> Option<String>,
}

impl Known {
    fn env(&self, name: &str) -> Option<String> {
        (self.env)(name).filter(|value| !value.trim().is_empty())
    }

    fn port(&self) -> u16 {
        self.env("LABBY_MCP_HTTP_PORT")
            .and_then(|value| value.parse().ok())
            .or(self.config.mcp.port)
            .unwrap_or(8765)
    }

    fn app_address(&self) -> Option<Url> {
        self.env("LABBY_PUBLIC_URL")
            .or_else(|| self.config.auth.as_ref()?.public_url.clone())
            .or_else(|| self.config.public_urls().app)
            .and_then(|value| Url::parse(&value).ok())
            .filter(super::is_public_address)
    }

    fn client_address(&self) -> Option<Url> {
        self.env("LABBY_MCP_GATEWAY_URL")
            .or_else(|| self.config.public_urls().mcp_gateway)
            .and_then(|value| Url::parse(&value).ok())
            .filter(super::is_public_address)
    }

    /// Where Google sends people back to, when that was set by hand.
    fn google_return_address(&self) -> Option<Url> {
        self.env("LABBY_GOOGLE_CALLBACK_URL")
            .and_then(|value| Url::parse(&value).ok())
            .filter(super::is_public_address)
    }
}

/// Where the choices for a setting come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Host,
    Port,
    LogFilter,
    AppAddress,
    ClientAddress,
    HostNames,
    WebOrigins,
    People,
    EmailDomains,
    Folder,
    /// Files with one of these endings, and folders to look for them in.
    File(&'static [&'static str]),
    User,
    Group,
    Program,
    OwnName,
    ReturnAddresses,
    Machines,
    RelayMachines,
}

/// Names that a setting has in `.env` and in config.toml get the same choices.
fn source(key: &str) -> Option<Source> {
    Some(match key {
        "LABBY_MCP_HTTP_HOST" | "mcp.host" => Source::Host,
        "LABBY_MCP_HTTP_PORT" | "mcp.port" | "oauth.callback_port" | "proxy.port" => Source::Port,
        "LABBY_LOG" | "log.filter" => Source::LogFilter,
        "LABBY_PUBLIC_URL" | "public_urls.app" => Source::AppAddress,
        "LABBY_MCP_GATEWAY_URL" | "public_urls.mcp_gateway" => Source::ClientAddress,
        "mcp.allowed_hosts" => Source::HostNames,
        "api.cors_origins" | "auth.personal_oauth_return_origins" => Source::WebOrigins,
        super::ADMIN_EMAILS_KEY | "auth.admin_email" => Source::People,
        "auth.allowed_email_domains" | "auth.viewer_email_domains" => Source::EmailDomains,
        "web.assets_dir" | "log.dir" | "file_stash.root" | backups::FOLDER_KEY => Source::Folder,
        "auth.authelia_ca_certificate_path" => Source::File(&["pem", "crt", "cer"]),
        "auth.key_path" => Source::File(&["pem"]),
        "auth.sqlite_path" => Source::File(&["db", "sqlite", "sqlite3"]),
        "mcp.socket_path" | "mcp.trusted_host.socket_path" => Source::File(&["sock"]),
        "mcp.socket_uid" | "mcp.peer_uid" => Source::User,
        "mcp.socket_gid" | "mcp.peer_gid" => Source::Group,
        "gateway.extra_stdio_commands" => Source::Program,
        "agent_host.name" => Source::OwnName,
        "auth.allowed_client_redirect_uris" => Source::ReturnAddresses,
        MACHINES => Source::Machines,
        RELAY_MACHINES => Source::RelayMachines,
        _ => return None,
    })
}

/// What an app lets people pick for `key`; `None` when there are no live
/// choices for it.
pub(super) fn picks(key: &str) -> Option<&'static str> {
    Some(match source(key)? {
        Source::Host => "host",
        Source::Port => "port",
        Source::LogFilter => "log_filter",
        Source::AppAddress | Source::ClientAddress => "web_address",
        Source::HostNames => "host_names",
        Source::WebOrigins => "web_origins",
        Source::People => "people",
        Source::EmailDomains => "email_domains",
        Source::Folder => "folder",
        Source::File(_) => "file",
        Source::User => "user",
        Source::Group => "group",
        Source::Program => "program",
        Source::OwnName => "name",
        Source::ReturnAddresses => "return_addresses",
        Source::Machines | Source::RelayMachines => "machine",
    })
}

/// Whether `settings.check` does more for `key` than look at its form.
pub(super) fn is_tried(key: &str) -> bool {
    matches!(
        source(key),
        Some(
            Source::Host
                | Source::Port
                | Source::AppAddress
                | Source::ClientAddress
                | Source::HostNames
                | Source::People
                | Source::EmailDomains
                | Source::Folder
        )
    )
}

/// Choices for `key`, narrowed to those that contain `query`.
pub(in crate::dispatch::setup) async fn suggest(
    known: &Known,
    key: &str,
    query: Option<&str>,
) -> Result<SettingsSuggestions, ToolError> {
    let Some(source) = source(key) else {
        return if super::settings_fields()
            .iter()
            .any(|field| field.key == key)
        {
            // Its presets and options are in the schema already.
            Ok(answer(key, Vec::new(), None))
        } else {
            Err(ToolError::InvalidParam {
                message: format!(
                    "no setting is named `{key}`; settings.schema lists them, and `{MACHINES}` and `{RELAY_MACHINES}` list machines"
                ),
                param: "key".into(),
            })
        };
    };
    let mut problem = None;
    let mut choices = match source {
        Source::Host => machine::listen_addresses(&mut problem),
        Source::Port => {
            machine::ports((key.ends_with("PORT") || key == "mcp.port").then(|| known.port())).await
        }
        Source::LogFilter => log_parts(),
        Source::AppAddress => app_addresses(known, false, &mut problem).await,
        Source::ClientAddress => app_addresses(known, true, &mut problem).await,
        Source::HostNames => host_names(known, &mut problem).await,
        Source::WebOrigins => origins(known, key),
        Source::People => people(known, &mut problem),
        Source::EmailDomains => email_domains(known, &mut problem),
        // These look on the disk for what was typed, so nothing is narrowed.
        Source::Folder => return Ok(path_choices(key, query, &[])),
        Source::File(endings) => return Ok(path_choices(key, query, endings)),
        Source::Program => machine::programs(&known.config, query),
        Source::User => machine::people_of("/etc/passwd", &mut problem),
        Source::Group => machine::people_of("/etc/group", &mut problem),
        Source::OwnName => machine::own_name()
            .map(|name| {
                SettingsChoice::new(name.clone(), name)
                    .detail("This machine's name")
                    .recommended()
            })
            .into_iter()
            .collect(),
        Source::ReturnAddresses => return_addresses(),
        Source::Machines => machine::reachable(&known.config, false, &mut problem).await,
        Source::RelayMachines => machine::reachable(&known.config, true, &mut problem).await,
    };
    if let Some(query) = query
        .map(str::to_lowercase)
        .filter(|query| !query.is_empty())
    {
        choices.retain(|choice| matches(choice, &query));
    }
    Ok(answer(key, choices, problem))
}

fn answer(
    key: &str,
    mut choices: Vec<SettingsChoice>,
    problem: Option<String>,
) -> SettingsSuggestions {
    let more = choices.len() > MOST_CHOICES;
    choices.truncate(MOST_CHOICES);
    SettingsSuggestions {
        key: key.to_owned(),
        choices,
        more,
        problem,
    }
}

fn matches(choice: &SettingsChoice, query: &str) -> bool {
    let value = match &choice.value {
        Value::String(value) => value.to_lowercase(),
        value => value.to_string(),
    };
    value.contains(query)
        || choice.label.to_lowercase().contains(query)
        || choice
            .detail
            .as_ref()
            .is_some_and(|detail| detail.to_lowercase().contains(query))
}

fn log_parts() -> Vec<SettingsChoice> {
    const PART: &str = "part";
    const LEVEL: &str = "level";
    [
        ("labby", "Everything in Labby", PART),
        ("labby_gateway", "Connected servers", PART),
        ("labby_auth", "Sign-in", PART),
        ("labby_codemode", "Code Mode", PART),
        ("labby_agent_host", "Agent sessions", PART),
        ("labby_browser", "Browser control", PART),
        ("rmcp", "MCP connections", PART),
        ("tower_http", "Web requests", PART),
        ("off", "Nothing", LEVEL),
        ("error", "Errors", LEVEL),
        ("warn", "Warnings and errors", LEVEL),
        ("info", "Normal", LEVEL),
        ("debug", "Detailed", LEVEL),
        ("trace", "Everything, very large", LEVEL),
    ]
    .into_iter()
    .map(|(value, label, group)| SettingsChoice::new(value, label).group(group))
    .collect()
}

/// Add `choice` unless its value is there already.
fn add(choices: &mut Vec<SettingsChoice>, choice: SettingsChoice) {
    if !choices.iter().any(|known| known.value == choice.value) {
        choices.push(choice);
    }
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

async fn app_addresses(
    known: &Known,
    for_clients: bool,
    problem: &mut Option<String>,
) -> Vec<SettingsChoice> {
    let mut choices = Vec::new();
    let app = known.app_address();
    let clients = known.client_address();
    let own = if for_clients { &clients } else { &app };
    if let Some(own) = own {
        let mut choice = SettingsChoice::new(trimmed(own), trimmed(own)).detail("Set now");
        choice.current = true;
        choices.push(choice);
    }
    if for_clients && let Some(app) = &app {
        add(
            &mut choices,
            SettingsChoice::new(trimmed(app), "Same as the app's address")
                .detail(trimmed(app))
                .recommended(),
        );
    }
    if !for_clients && let Some(google) = known.google_return_address() {
        add(
            &mut choices,
            SettingsChoice::new(origin(&google), origin(&google))
                .detail("Where Google sends people back to"),
        );
    }
    if !for_clients && let Some(clients) = &clients {
        add(
            &mut choices,
            SettingsChoice::new(origin(clients), origin(clients)).detail("The address for clients"),
        );
    }
    match machine::tailnet().await {
        Ok(Some(tailnet)) => add(
            &mut choices,
            SettingsChoice::new(
                format!("https://{}", tailnet.own_name),
                format!("https://{}", tailnet.own_name),
            )
            .detail("Only over Tailscale, once Tailscale Serve passes it on to Labby"),
        ),
        Ok(None) => {}
        Err(error) => *problem = Some(error),
    }
    for host in refused::hosts() {
        add(
            &mut choices,
            SettingsChoice::new(
                format!("https://{}", host.name),
                format!("https://{}", host.name),
            )
            .detail(host.says()),
        );
    }
    let local = format!("http://127.0.0.1:{}", known.port());
    add(
        &mut choices,
        SettingsChoice::new(local.clone(), "This computer only").detail(local),
    );
    choices
}

fn trimmed(url: &Url) -> String {
    url.as_str().trim_end_matches('/').to_owned()
}

async fn host_names(known: &Known, problem: &mut Option<String>) -> Vec<SettingsChoice> {
    let mut choices = Vec::new();
    for (address, detail) in [
        (known.app_address(), "The app's address"),
        (known.client_address(), "The address for clients"),
        (
            known.google_return_address(),
            "Where Google sends people back to",
        ),
    ] {
        if let Some(host) = address.as_ref().and_then(Url::host_str) {
            add(
                &mut choices,
                SettingsChoice::new(host, host).detail(detail).recommended(),
            );
        }
    }
    match machine::tailnet().await {
        Ok(Some(tailnet)) => add(
            &mut choices,
            SettingsChoice::new(tailnet.own_name.clone(), tailnet.own_name)
                .detail("This machine's Tailscale name"),
        ),
        Ok(None) => {}
        Err(error) => *problem = Some(error),
    }
    if let Some(name) = machine::own_name() {
        add(
            &mut choices,
            SettingsChoice::new(name.clone(), name).detail("This machine's name"),
        );
    }
    for host in refused::hosts() {
        add(
            &mut choices,
            SettingsChoice::new(host.name.clone(), host.name.clone())
                .detail(host.says())
                .group("Refused lately"),
        );
    }
    choices
}

fn origins(known: &Known, key: &str) -> Vec<SettingsChoice> {
    let mut choices = Vec::new();
    for (address, detail) in [
        (known.app_address(), "The app's address"),
        (known.client_address(), "The address for clients"),
    ] {
        if let Some(address) = address {
            add(
                &mut choices,
                SettingsChoice::new(origin(&address), origin(&address)).detail(detail),
            );
        }
    }
    if key == "api.cors_origins" {
        for site in refused::origins() {
            add(
                &mut choices,
                SettingsChoice::new(site.name.clone(), &site.name).detail(site.says()),
            );
        }
    }
    choices
}

/// Folders under what was typed, and files with one of `endings` in it.
fn path_choices(key: &str, query: Option<&str>, endings: &[&str]) -> SettingsSuggestions {
    let mut choices = Vec::new();
    if query.is_none_or(str::is_empty) {
        if key == "web.assets_dir" && crate::api::web::embedded_web_assets_available() {
            choices.push(
                SettingsChoice::new(Value::Null, "Built in")
                    .detail("The console that comes with Labby")
                    .recommended(),
            );
        } else if key == backups::FOLDER_KEY {
            choices.extend(backups::folder_choices());
        }
    }
    let listed = folders::listed(query.unwrap_or_default(), endings);
    choices.extend(listed.folders.into_iter().map(|folder| {
        SettingsChoice::new(folder.path.clone(), folder.name)
            .detail(folder.path)
            .group("Folders")
    }));
    choices.extend(listed.files.into_iter().map(|file| {
        SettingsChoice::new(file.path.clone(), file.name)
            .detail(file.path)
            .group("Files")
    }));
    SettingsSuggestions {
        key: key.to_owned(),
        choices,
        more: listed.more,
        problem: listed.problem,
    }
}

/// Where well-known apps finish a sign-in.
fn return_addresses() -> Vec<SettingsChoice> {
    crate::config::DEFAULT_CLIENT_REDIRECT_URI_PATTERNS
        .iter()
        .map(|pattern| {
            let host = pattern
                .split("://")
                .nth(1)
                .and_then(|rest| rest.split('/').next())
                .unwrap_or(pattern);
            SettingsChoice::new(*pattern, host)
                .detail(*pattern)
                .group("Allowed by default")
        })
        .collect()
}

/// Mail services where anybody can get an address.
const OPEN_MAIL: &[&str] = &[
    "aol.com",
    "gmail.com",
    "gmx.com",
    "googlemail.com",
    "hotmail.com",
    "icloud.com",
    "live.com",
    "mail.com",
    "me.com",
    "outlook.com",
    "pm.me",
    "proton.me",
    "protonmail.com",
    "yahoo.com",
];

/// The domains of the people this Labby knows, but none that anybody can join.
fn email_domains(known: &Known, problem: &mut Option<String>) -> Vec<SettingsChoice> {
    let mut choices = Vec::new();
    for person in people(known, problem) {
        if let Some((_, domain)) = person.label.rsplit_once('@')
            && !OPEN_MAIL.contains(&domain)
        {
            add(
                &mut choices,
                SettingsChoice::new(domain, domain)
                    .detail(format!("The domain of {}", person.label)),
            );
        }
    }
    choices
}

/// People this Labby has seen, so nobody has to spell an address.
fn people(known: &Known, problem: &mut Option<String>) -> Vec<SettingsChoice> {
    let admins = known
        .env(super::ADMIN_EMAILS_KEY)
        .map(|raw| labby_auth::config::parse_admin_emails(&raw))
        .unwrap_or_default();
    let mut found: BTreeMap<String, Option<i64>> = BTreeMap::new();
    match credentials::sign_ins(&known.config) {
        Ok(overview) => {
            for person in overview.people {
                found.insert(person.email, person.last_signed_in);
            }
        }
        Err(error) => *problem = Some(error),
    }
    let mut choices: Vec<SettingsChoice> = admins
        .iter()
        .map(|email| {
            found.remove(email);
            let mut choice = SettingsChoice::new(email.clone(), email.clone())
                .detail("Already an administrator");
            choice.current = true;
            choice
        })
        .collect();
    let mut others: Vec<_> = found.into_iter().collect();
    others.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    choices.extend(others.into_iter().map(|(email, at)| {
        let detail = at
            .and_then(|at| jiff::Timestamp::from_second(at).ok())
            .map_or_else(
                || "Let in, has not signed in yet".to_owned(),
                |at| format!("Last signed in {}", at.strftime("%Y-%m-%d")),
            );
        SettingsChoice::new(json!(email), email).detail(detail)
    }));
    choices
}
