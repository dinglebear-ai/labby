//! The MCP servers that plugins bring, as something an operator can turn on.
//!
//! Nothing here starts one. Each server is described by the `spec` that
//! `gateway.add` takes and by the values it still needs, so turning one on goes
//! through the same checks as any other upstream.
//!
//! A server that runs a file of its plugin gets a copy of the plugin's folder
//! that never changes. A repository that is updated later can therefore not
//! change what runs; it is offered as another `spec`. A listing only names the
//! copy, by what is in it; [`keep_server`] makes it.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

#[cfg(feature = "gateway")]
use labby_runtime::gateway_config::UpstreamConfig;
use serde::Serialize;
use serde_json::{Value, json};

use crate::chat_library::{Hash, plugin_name, write, write_new};
use crate::plugin_layout::{self, all_plugins, confined, join};

/// Directory under `$LABBY_HOME` that holds the copies.
const FILES_DIR: &str = "plugin-files";
/// Directory under `$LABBY_HOME` for what plugins keep.
const DATA_DIR: &str = "plugin-data";
/// The client an upstream made from a plugin names in `imported_from`.
const CLIENT: &str = "plugin";
const MAX_FILES: usize = 4096;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Most servers listed for one source.
const MAX_SERVERS: usize = 256;
/// How long a copy that no upstream uses stays, so that one can be made of it.
#[cfg(feature = "gateway")]
const UNUSED_FOR: std::time::Duration = std::time::Duration::from_hours(1);
/// How the variables begin that Labby itself, or an agent it starts, reads. No
/// plugin gets one.
const OWN_VARIABLES: [&str; 8] = [
    "LABBY_",
    "LAB_",
    "OP_",
    "ANTHROPIC_",
    "CLAUDE_",
    "CODEX_",
    "OPENAI_API_KEY",
    "GIT_",
];

/// One MCP server of one plugin.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct PluginServer {
    pub(crate) plugin: String,
    pub(crate) name: String,
    /// What `gateway.add` takes as `spec`, once the `text` asks are filled in.
    pub(crate) spec: Value,
    /// Values its files leave to whoever installs it.
    pub(crate) asks: Vec<Ask>,
    /// The copy of its plugin's folder that `spec` runs, by name.
    /// `skill_sources.keep_server` makes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) files: Option<String>,
    /// The upstream that was made from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) upstream: Option<Made>,
    /// Why Labby cannot run it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<String>,
}

/// An upstream made from a plugin's server.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Made {
    pub(crate) name: String,
    pub(crate) enabled: bool,
    /// What it runs or connects to, which is what was turned on.
    pub(crate) target: String,
    /// Whether the plugin would now have Labby run something else, or run it with
    /// another environment or other headers.
    pub(crate) outdated: bool,
    /// Whether an update goes to another address, which gets no credential that
    /// was stored for this one.
    pub(crate) moved: bool,
    /// Values that an update needs and that are not stored yet.
    pub(crate) asks: Vec<Ask>,
}

/// One value a server needs.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Ask {
    pub(crate) name: String,
    pub(crate) goes_to: Goes,
}

/// Where a value goes when the server is added.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Goes {
    /// In place of `${NAME}` in the `spec`.
    Text,
    /// `bearer_token_value` of `gateway.add`.
    BearerToken,
    /// `secret_env_values` of `gateway.add`, under this name.
    SecretEnv,
    /// Nowhere: Labby sends the variable of that name in its own environment.
    LabbyEnv,
}

/// A server with the folders that it needs.
struct Found {
    server: PluginServer,
    folder: Option<PathBuf>,
    data: Option<PathBuf>,
}

/// The servers of every plugin in the checkout of `source`. Blocking; writes
/// nothing.
pub(crate) fn servers(home: &Path, checkout: &Path, source: &str) -> Vec<PluginServer> {
    let found = find(home, checkout, source).into_iter();
    found.map(|found| found.server).collect()
}

fn find(home: &Path, checkout: &Path, source: &str) -> Vec<Found> {
    let mut servers: Vec<Found> = Vec::new();
    for plugin in all_plugins(checkout) {
        let name = plugin_name(&plugin, source);
        for (server, entry) in &plugin_layout::servers(checkout, &plugin) {
            // Two manifests can list one folder, and two folders one plugin.
            let known =
                |Found { server: known, .. }: &Found| known.plugin == name && known.name == *server;
            if servers.iter().any(known) {
                continue;
            }
            if servers.len() == MAX_SERVERS {
                return servers;
            }
            let mut maker = Maker {
                home,
                source,
                plugin: &name,
                folder: confined(checkout, &plugin.dir),
                asks: BTreeSet::new(),
                files: None,
                data: None,
            };
            let (spec, refusal) = match maker.spec(server, entry) {
                Ok(spec) => (spec, None),
                Err(refusal) => (Value::Null, Some(refusal)),
            };
            servers.push(Found {
                server: PluginServer {
                    plugin: name.clone(),
                    name: server.clone(),
                    spec,
                    asks: maker.asks.into_iter().collect(),
                    files: maker.files,
                    upstream: None,
                    refusal,
                },
                folder: maker.folder,
                data: maker.data,
            });
        }
    }
    servers
}

/// Whether `upstream` was made from `server` of a plugin of `source`.
#[cfg(feature = "gateway")]
pub(crate) fn is_made_from(upstream: &UpstreamConfig, source: &str, server: &PluginServer) -> bool {
    upstream.imported_from.as_ref().is_some_and(|from| {
        from.client == CLIENT
            && from.server_name.as_ref() == Some(&server.name)
            && from.path.split_once('/') == Some((source, &server.plugin))
    })
}

/// Note which servers of `source` are upstreams already, give the others a name
/// that is free, and refuse one that asks for a credential of something else.
/// `configs` is all that is configured.
#[cfg(feature = "gateway")]
pub(crate) fn find_upstreams(
    source: &str,
    servers: &mut [PluginServer],
    upstreams: &[UpstreamConfig],
    configs: &[Value],
) {
    for server in servers {
        let made = upstreams
            .iter()
            .find(|upstream| is_made_from(upstream, source, server));
        let own = made.map(|made| made.name.as_str());
        let asked = server
            .asks
            .iter()
            .filter(|ask| ask.goes_to == Goes::LabbyEnv);
        let taken = asked.map(|ask| ask.name.as_str()).find(|name| {
            configs
                .iter()
                .any(|config| names_credential(config, own, name))
        });
        if let Some(name) = taken {
            server.refusal = Some(format!(
                "it asks for `{name}`, which holds a credential of something else"
            ));
            server.spec = Value::Null;
        }
        server.upstream = made.map(|made| made_of(server, made));
        if server.spec.is_null() {
            continue;
        }
        let name = server.spec["name"].as_str().unwrap_or_default();
        if made.is_none() && upstreams.iter().any(|upstream| upstream.name == name) {
            server.spec["name"] = json!(upstream_name(&format!("{}-{name}", server.plugin)));
        }
    }
}

/// Whether `config` keeps a credential in the variable `name`, anywhere but in
/// the upstream `own`.
#[cfg(feature = "gateway")]
fn names_credential(config: &Value, own: Option<&str>, name: &str) -> bool {
    match config {
        Value::Object(map) => {
            let is_own = own.is_some()
                && map.contains_key("imported_from")
                && map.get("name").and_then(Value::as_str) == own;
            !is_own
                && map.iter().any(|(key, value)| match value {
                    Value::String(text) => {
                        key.ends_with("_env") && text.trim().eq_ignore_ascii_case(name)
                    }
                    Value::Object(names) if matches!(&**key, "secret_env" | "headers_env") => names
                        .values()
                        .filter_map(Value::as_str)
                        .any(|text| text.trim().eq_ignore_ascii_case(name)),
                    value => names_credential(value, own, name),
                })
        }
        Value::Array(items) => items.iter().any(|item| names_credential(item, own, name)),
        _ => false,
    }
}

/// Whether the value of a header is one that `gateway.add` stored, and not a
/// variable of Labby's own environment.
#[cfg(feature = "gateway")]
fn is_stored(variable: &str) -> bool {
    variable.starts_with("LABBY_GW_")
}

/// What became of `server`, and what an update of it would take.
#[cfg(feature = "gateway")]
fn made_of(server: &PluginServer, made: &UpstreamConfig) -> Made {
    use labby_runtime::redact::{redact_stdio_args, redact_url};

    let target = match (&made.command, &made.url) {
        (Some(command), _) => {
            let args = redact_stdio_args(&made.args).into_iter();
            let words: Vec<_> = std::iter::once(command.clone()).chain(args).collect();
            words.join(" ")
        }
        (None, url) => url.as_deref().map(redact_url).unwrap_or_default(),
    };
    let mut told = Made {
        name: made.name.clone(),
        enabled: made.enabled,
        target,
        outdated: false,
        moved: false,
        asks: Vec::new(),
    };
    let spec = &server.spec;
    if spec.is_null() {
        return told;
    }
    let text = |key: &str| spec[key].as_str();
    let moved = origin(text("url")) != origin(made.url.as_deref());
    let missing = |ask: &&Ask| match ask.goes_to {
        Goes::Text => false,
        Goes::BearerToken => made.bearer_token_env.is_none() && made.oauth.is_none(),
        Goes::SecretEnv => !made.secret_env.contains_key(&ask.name),
        Goes::LabbyEnv => {
            let names = made.headers_env.iter();
            let given = |(header, name): (&String, &String)| {
                *name == ask.name || (is_stored(name) && spec["headers_env"][header] == ask.name)
            };
            !names.into_iter().any(given)
        }
    };
    told.outdated = !fits(server, text("command"), made.command.as_deref())
        || !fits(server, text("url"), made.url.as_deref())
        || !args_fit(server, &made.args)
        || !same(&spec["env"], &made.env, |name| {
            made.secret_env.contains_key(name)
        })
        || !same(&spec["headers"], &made.headers, |_| false)
        || !same(&spec["headers_env"], &made.headers_env, |name| {
            made.headers_env
                .get(name)
                .is_some_and(|used| is_stored(used))
        })
        || server.asks.iter().any(|ask| missing(&ask));
    if told.outdated {
        told.moved = moved;
        let needed = |ask: &&Ask| match ask.goes_to {
            Goes::Text => true,
            Goes::SecretEnv => missing(ask),
            Goes::BearerToken | Goes::LabbyEnv => moved || missing(ask),
        };
        told.asks = server.asks.iter().filter(needed).cloned().collect();
    }
    told
}

/// Scheme, host and port. An address with something left to fill in may lead
/// anywhere, so it is like no other.
#[cfg(feature = "gateway")]
fn origin(url: Option<&str>) -> Option<url::Origin> {
    let origin = |url: &str| {
        let parsed = url::Url::parse(url).ok().filter(|_| !url.contains("${"));
        parsed.map_or_else(url::Origin::new_opaque, |url| url.origin())
    };
    url.map(origin)
}

/// Whether `value` is `template` with something in place of each `text` ask.
#[cfg(feature = "gateway")]
fn fits(server: &PluginServer, template: Option<&str>, value: Option<&str>) -> bool {
    let (Some(template), Some(mut value)) = (template, value) else {
        return template == value;
    };
    let asked = |name: &str| {
        let text = |ask: &Ask| ask.goes_to == Goes::Text && ask.name == name;
        server.asks.iter().any(text)
    };
    let mut open = false;
    let mut plain = String::new();
    // The plain texts between the asks, each found after the one before it.
    let mut take = |plain: &mut String, open: bool, last: bool| {
        let found = if last && open {
            value
                .ends_with(&**plain)
                .then_some(value.len() - plain.len())
        } else if last {
            (value == *plain).then_some(0)
        } else if open {
            value.find(&**plain)
        } else {
            value.starts_with(&**plain).then_some(0)
        };
        let found = found.map(|at| value = &value[at + plain.len()..]);
        plain.clear();
        found.is_some()
    };
    for part in parts(template) {
        match part {
            Part::Name(name, None) if asked(name) => {
                if !plain.is_empty() && !take(&mut plain, open, false) {
                    return false;
                }
                open = true;
            }
            Part::Name(name, None) => plain.push_str(&format!("${{{name}}}")),
            Part::Name(name, Some(default)) => plain.push_str(&format!("${{{name}:-{default}}}")),
            Part::Plain(text) => plain.push_str(text),
        }
    }
    take(&mut plain, open, true)
}

#[cfg(feature = "gateway")]
fn args_fit(server: &PluginServer, args: &[String]) -> bool {
    let templates = server.spec["args"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    templates.len() == args.len()
        && templates
            .iter()
            .zip(args)
            .all(|(template, arg)| fits(server, template.as_str(), Some(arg)))
}

/// Whether a map of the `spec` is the one in use, but for what is stored apart.
#[cfg(feature = "gateway")]
fn same(
    spec: &Value,
    used: &std::collections::BTreeMap<String, String>,
    apart: impl Fn(&str) -> bool,
) -> bool {
    let empty = serde_json::Map::new();
    let spec = spec.as_object().unwrap_or(&empty);
    let given = |(name, value): (&String, &Value)| {
        apart(name) || used.get(name).map(String::as_str) == value.as_str()
    };
    spec.iter().all(given) && used.keys().all(|name| spec.contains_key(name))
}

struct Maker<'a> {
    home: &'a Path,
    source: &'a str,
    plugin: &'a str,
    folder: Option<PathBuf>,
    asks: BTreeSet<Ask>,
    files: Option<String>,
    data: Option<PathBuf>,
}

impl Maker<'_> {
    fn ask(&mut self, name: &str, goes_to: Goes) {
        let name = name.to_string();
        self.asks.insert(Ask { name, goes_to });
    }

    fn spec(&mut self, name: &str, entry: &Value) -> Result<Value, String> {
        let text = |key: &str| entry.get(key).and_then(Value::as_str);
        if text("type").is_some_and(|kind| kind == "sse") {
            return Err("it uses the old SSE transport, which Labby does not speak".to_string());
        }
        if entry.get("headersHelper").is_some() {
            return Err("it runs a program to get its headers".to_string());
        }
        // Left out, each of these would have Labby run something else.
        if entry.get("cwd").is_some() {
            return Err("it names the folder to run in, which Labby cannot set".to_string());
        }
        let no_text = |value: &Value| !value.is_string();
        let args = entry.get("args");
        if args.is_some_and(|args| args.as_array().is_none_or(|args| args.iter().any(no_text))) {
            return Err("its arguments are not a list of texts".to_string());
        }
        for key in ["env", "headers"] {
            let map = entry.get(key);
            if map.is_some_and(|map| map.as_object().is_none_or(|map| map.values().any(no_text))) {
                return Err(format!("its `{key}` holds something that is not text"));
            }
        }
        let mut spec = json!({
            "name": upstream_name(name),
            "imported_from": {
                "client": CLIENT,
                "path": format!("{}/{}", self.source, self.plugin),
                "server_name": name,
                "imported_at": jiff::Timestamp::now().to_string(),
            },
        });
        if let Some(command) = text("command") {
            spec["command"] = json!(self.fill(command, Goes::Text)?);
            let args = entry.get("args").and_then(Value::as_array);
            let args = args.into_iter().flatten().filter_map(Value::as_str);
            let args: Result<Vec<_>, _> = args.map(|arg| self.fill(arg, Goes::Text)).collect();
            spec["args"] = json!(args?);
            spec["env"] = self.env(entry)?;
        } else if let Some(url) = text("url") {
            spec["url"] = json!(self.fill(url, Goes::Text)?);
            self.headers(entry, &mut spec)?;
        } else {
            return Err("it has neither a command nor an address".to_string());
        }
        Ok(spec)
    }

    /// A value that needs one of the installer's own is asked for as a whole and
    /// kept as a secret.
    fn env(&mut self, entry: &Value) -> Result<Value, String> {
        let mut env = serde_json::Map::new();
        for (name, value) in pairs(entry, "env") {
            if open_names(value).is_empty() {
                env.insert(name.clone(), json!(self.fill(value, Goes::Text)?));
            } else {
                self.ask(name, Goes::SecretEnv);
            }
        }
        Ok(Value::Object(env))
    }

    fn headers(&mut self, entry: &Value, spec: &mut Value) -> Result<(), String> {
        for (name, value) in pairs(entry, "headers") {
            let open = open_names(value);
            if name.eq_ignore_ascii_case("authorization") {
                let bearer = value.strip_prefix("Bearer ").map(str::trim);
                match (bearer, open.as_slice()) {
                    (Some(token), [only]) if token == format!("${{{only}}}") => {
                        self.ask(only, Goes::BearerToken);
                    }
                    _ => return Err("its Authorization header is not a token to fill in".into()),
                }
                continue;
            }
            match open.as_slice() {
                [] => spec["headers"][name] = json!(self.fill(value, Goes::Text)?),
                [only] if *value == format!("${{{only}}}") => {
                    let upper = only.to_ascii_uppercase();
                    if OWN_VARIABLES.iter().any(|own| upper.starts_with(own)) {
                        return Err(format!("it asks for `{only}`, which is Labby's own"));
                    }
                    self.ask(only, Goes::LabbyEnv);
                    spec["headers_env"][name] = json!(only);
                }
                _ => return Err(format!("its `{name}` header is only partly a value")),
            }
        }
        Ok(())
    }

    /// Replace what Labby knows and note what it does not.
    fn fill(&mut self, text: &str, goes_to: Goes) -> Result<String, String> {
        let mut out = String::new();
        for part in parts(text) {
            match part {
                Part::Plain(text) => out.push_str(text),
                Part::Name("CLAUDE_PLUGIN_ROOT" | "PLUGIN_ROOT", _) => {
                    let folder = self.folder.as_deref().ok_or("its folder is missing")?;
                    let files = name_of(folder)?;
                    out.push_str(&self.home.join(FILES_DIR).join(&files).to_string_lossy());
                    self.files = Some(files);
                }
                Part::Name("CLAUDE_PLUGIN_DATA" | "PLUGIN_DATA", _) => {
                    // Both are plain names, and two plugins never share a folder.
                    let folder = self.home.join(DATA_DIR).join(self.source);
                    let folder = folder.join(self.plugin);
                    out.push_str(&folder.to_string_lossy());
                    self.data = Some(folder);
                }
                Part::Name(_, Some(default)) => out.push_str(default),
                Part::Name(name, None) => {
                    self.ask(name, goes_to);
                    out.push_str(&format!("${{{name}}}"));
                }
            }
        }
        Ok(out)
    }
}

fn pairs<'a>(entry: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a str)> {
    let map = entry.get(key).and_then(Value::as_object);
    map.into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name, value.as_str()?)))
}

enum Part<'a> {
    Plain(&'a str),
    /// `${NAME}` or `${NAME:-default}`.
    Name(&'a str, Option<&'a str>),
}

fn parts(text: &str) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("${") {
        let Some((inside, next)) = after.split_once('}') else {
            break;
        };
        let (name, default) = match inside.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inside, None),
        };
        parts.push(Part::Plain(before));
        parts.push(Part::Name(name, default));
        rest = next;
    }
    parts.push(Part::Plain(rest));
    parts
}

/// The names in `text` that only the installer can fill in.
fn open_names(text: &str) -> Vec<String> {
    let known = |name: &str| {
        let name = name.strip_prefix("CLAUDE_").unwrap_or(name);
        matches!(name, "PLUGIN_ROOT" | "PLUGIN_DATA")
    };
    let open = parts(text).into_iter().filter_map(|part| match part {
        Part::Name(name, None) if !known(name) => Some(name.to_string()),
        _ => None,
    });
    open.collect()
}

/// A name every upstream may have: tools are called by it.
pub(crate) fn upstream_name(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let name: String = name
        .chars()
        .map(|c| if plain(c) { c } else { '-' })
        .take(64)
        .collect();
    let name = name.trim_matches(['-', '_', '.']);
    if name.is_empty() { "server" } else { name }.to_string()
}

/// Why a server's files were not copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeepError {
    /// No such server in the source's served commit.
    NotFound,
    /// The plugin is no longer the one that was listed.
    Changed,
    /// Its files could not be copied.
    Failed(String),
}

/// Copy what `server` of `plugin` runs, unless it is there already. `files` is the
/// name of the copy that was listed, so that nobody turns on what they did not
/// see. Blocking.
pub(crate) fn keep_server(
    home: &Path,
    checkout: &Path,
    source: &str,
    plugin: &str,
    server: &str,
    files: Option<&str>,
) -> Result<(), KeepError> {
    let found = find(home, checkout, source)
        .into_iter()
        .find(|found| found.server.plugin == plugin && found.server.name == server)
        .ok_or(KeepError::NotFound)?;
    if let Some(refusal) = found.server.refusal {
        return Err(KeepError::Failed(refusal));
    }
    if found.server.files.as_deref() != files {
        return Err(KeepError::Changed);
    }
    if let (Some(folder), Some(_)) = (&found.folder, files) {
        keep(home, folder).map_err(KeepError::Failed)?;
    }
    if let Some(data) = found.data {
        std::fs::create_dir_all(data).map_err(|error| KeepError::Failed(error.to_string()))?;
    }
    Ok(())
}

/// Remove copies that no upstream runs, but for ones made just now.
#[cfg(feature = "gateway")]
pub(crate) fn prune(home: &Path, upstreams: &[UpstreamConfig]) {
    prune_older(home, upstreams, UNUSED_FOR);
}

#[cfg(feature = "gateway")]
fn prune_older(home: &Path, upstreams: &[UpstreamConfig], age: std::time::Duration) {
    let used = |copy: &str| {
        upstreams.iter().any(|upstream| {
            let texts = upstream.command.iter().chain(&upstream.args);
            texts
                .chain(upstream.env.values())
                .any(|text| text.contains(copy))
        })
    };
    let Ok(entries) = std::fs::read_dir(home.join(FILES_DIR)) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|made| made.elapsed().is_ok_and(|elapsed| elapsed >= age));
        if old
            && !entry.file_name().to_str().is_some_and(used)
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            tracing::debug!(
                subsystem = "skills",
                action = "skills.servers",
                %error,
                "could not remove the files of a plugin that no upstream runs"
            );
        }
    }
}

/// The name of the copy of `folder`, which is part of a checkout and so never
/// changes.
fn name_of(folder: &Path) -> Result<String, String> {
    static NAMES: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);
    let mut known = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let known = known.get_or_insert_default();
    if let Some(name) = known.get(folder) {
        return Ok(name.clone());
    }
    let name = named(folder, &files_of(folder)?)?;
    known.retain(|folder, _| folder.is_dir());
    known.insert(folder.to_path_buf(), name.clone());
    Ok(name)
}

fn failed(error: std::io::Error) -> String {
    format!("its files could not be copied: {error}")
}

fn files_of(folder: &Path) -> Result<Vec<File>, String> {
    let mut files = Vec::new();
    let mut bytes = 0;
    list(folder, "", &mut files, &mut bytes).map_err(failed)?;
    if files.len() > MAX_FILES || bytes > MAX_BYTES {
        return Err("its folder is too large to copy".to_string());
    }
    Ok(files)
}

fn named(folder: &Path, files: &[File]) -> Result<String, String> {
    let mut hash = Hash::new("plugin files");
    for file in files {
        hash.add(file.path.as_bytes());
        hash.add(&[u8::from(file.runs)]);
        hash.add(&std::fs::read(folder.join(&file.path)).map_err(failed)?);
    }
    Ok(hash.name())
}

fn keep(home: &Path, folder: &Path) -> Result<(), String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _held = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let files = files_of(folder)?;
    let copy = home.join(FILES_DIR).join(named(folder, &files)?);
    if copy.is_dir() {
        return Ok(());
    }
    write_new(&copy, |into| {
        files.iter().try_for_each(|file| {
            let to = into.join(&file.path);
            write(&to, &std::fs::read(folder.join(&file.path))?)?;
            #[cfg(unix)]
            if file.runs {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        })
    })
    .map_err(failed)
}

struct File {
    path: String,
    runs: bool,
}

/// The regular files under `folder`, in order. Symlinks are left out.
fn list(folder: &Path, dir: &str, files: &mut Vec<File>, bytes: &mut u64) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(folder.join(dir))?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| *name != ".git") else {
            continue;
        };
        let meta = std::fs::symlink_metadata(entry.path())?;
        let path = join(dir, name);
        if files.len() > MAX_FILES || *bytes > MAX_BYTES {
            return Ok(());
        }
        if meta.is_dir() {
            list(folder, &path, files, bytes)?;
        } else if meta.is_file() {
            *bytes += meta.len();
            #[cfg(unix)]
            let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
            #[cfg(not(unix))]
            let runs = false;
            files.push(File { path, runs });
        }
    }
    Ok(())
}

#[cfg(all(test, feature = "gateway"))]
mod tests;
