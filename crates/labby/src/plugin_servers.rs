//! The MCP servers that plugins bring, as something an operator can turn on.
//!
//! Nothing here starts one. Each server is described by the `spec` that
//! `gateway.add` takes and by the values it still needs, so turning one on goes
//! through the same checks as any other upstream.
//!
//! A server that runs a file of its plugin gets a copy of the plugin's folder
//! that never changes. A repository that is updated later can therefore not
//! change what runs; it is offered as another `spec`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

#[cfg(feature = "gateway")]
use labby_runtime::gateway_config::UpstreamConfig;
use serde::Serialize;
use serde_json::{Value, json};

use crate::chat_library::{Hash, plugin_name, write, write_new};
use crate::plugin_layout::{all_plugins, confined, join};

/// Directory under `$LABBY_HOME` that holds the copies.
const FILES_DIR: &str = "plugin-files";
/// Directory under `$LABBY_HOME` for what plugins keep.
const DATA_DIR: &str = "plugin-data";
/// The client an upstream made from a plugin names in `imported_from`.
const CLIENT: &str = "plugin";
const MAX_FILES: usize = 4096;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// One MCP server of one plugin.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct PluginServer {
    pub(crate) plugin: String,
    pub(crate) name: String,
    /// What `gateway.add` takes as `spec`, once the `text` asks are filled in.
    pub(crate) spec: Value,
    /// Values its files leave to whoever installs it.
    pub(crate) asks: Vec<Ask>,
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
    /// Whether the plugin would now have Labby run something else.
    pub(crate) outdated: bool,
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
    /// The environment Labby itself runs in.
    LabbyEnv,
}

/// The servers of every plugin in the checkout of `source`.
pub(crate) fn servers(home: &Path, checkout: &Path, source: &str) -> Vec<PluginServer> {
    let mut servers: Vec<PluginServer> = Vec::new();
    for plugin in all_plugins(checkout) {
        let name = plugin_name(&plugin, source);
        for (server, entry) in &plugin.servers {
            // Two manifests can list one folder, and two folders one plugin.
            let known = |known: &PluginServer| known.plugin == name && known.name == *server;
            if servers.iter().any(known) {
                continue;
            }
            let mut maker = Maker {
                home,
                source,
                plugin: &name,
                folder: confined(checkout, &plugin.dir),
                asks: BTreeMap::new(),
            };
            let (spec, refusal) = match maker.spec(server, entry) {
                Ok(spec) => (spec, None),
                Err(refusal) => (Value::Null, Some(refusal)),
            };
            servers.push(PluginServer {
                plugin: name.clone(),
                name: server.clone(),
                spec,
                asks: maker
                    .asks
                    .into_iter()
                    .map(|(name, goes_to)| Ask { name, goes_to })
                    .collect(),
                upstream: None,
                refusal,
            });
        }
    }
    servers
}

/// Note which servers are upstreams already, and give the others a name that is
/// free.
#[cfg(feature = "gateway")]
pub(crate) fn find_upstreams(servers: &mut [PluginServer], upstreams: &[UpstreamConfig]) {
    for server in servers.iter_mut().filter(|server| !server.spec.is_null()) {
        let origin = &server.spec["imported_from"];
        let made = upstreams.iter().find(|upstream| {
            upstream.imported_from.as_ref().is_some_and(|from| {
                from.client == CLIENT
                    && origin["path"] == json!(from.path)
                    && origin["server_name"] == json!(from.server_name)
            })
        });
        server.upstream = made.map(|made| {
            // Compare each field separately. A value supplied by the operator
            // in one argument must not hide a new plugin path in another.
            let changed = |spec: &Value, actual: Option<&str>| match (spec.as_str(), actual) {
                (Some(template), Some(value)) => {
                    template != value && open_names(template).is_empty()
                }
                (expected, actual) => expected != actual,
            };
            let args = server.spec["args"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            Made {
                name: made.name.clone(),
                enabled: made.enabled,
                outdated: changed(&server.spec["command"], made.command.as_deref())
                    || changed(&server.spec["url"], made.url.as_deref())
                    || args.len() != made.args.len()
                    || args
                        .iter()
                        .zip(&made.args)
                        .any(|(arg, value)| changed(arg, Some(value))),
            }
        });
        let name = server.spec["name"].as_str().unwrap_or_default();
        if made.is_none() && upstreams.iter().any(|upstream| upstream.name == name) {
            server.spec["name"] = json!(upstream_name(&format!("{}-{name}", server.plugin)));
        }
    }
}

struct Maker<'a> {
    home: &'a Path,
    source: &'a str,
    plugin: &'a str,
    folder: Option<PathBuf>,
    asks: BTreeMap<String, Goes>,
}

impl Maker<'_> {
    fn spec(&mut self, name: &str, entry: &Value) -> Result<Value, String> {
        let text = |key: &str| entry.get(key).and_then(Value::as_str);
        if text("type").is_some_and(|kind| kind == "sse") {
            return Err("it uses the old SSE transport, which Labby does not speak".to_string());
        }
        if entry.get("headersHelper").is_some() {
            return Err("it runs a program to get its headers".to_string());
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
                self.asks.insert(name.clone(), Goes::SecretEnv);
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
                        self.asks.insert(only.clone(), Goes::BearerToken);
                    }
                    _ => return Err("its Authorization header is not a token to fill in".into()),
                }
                continue;
            }
            match open.as_slice() {
                [] => spec["headers"][name] = json!(self.fill(value, Goes::Text)?),
                [only] if *value == format!("${{{only}}}") => {
                    self.asks.insert(only.clone(), Goes::LabbyEnv);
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
                    out.push_str(&kept(self.home, folder)?.to_string_lossy());
                }
                Part::Name("CLAUDE_PLUGIN_DATA" | "PLUGIN_DATA", _) => {
                    let name = upstream_name(&format!("{}-{}", self.source, self.plugin));
                    let folder = self.home.join(DATA_DIR).join(name);
                    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
                    out.push_str(&folder.to_string_lossy());
                }
                Part::Name(_, Some(default)) => out.push_str(default),
                Part::Name(name, None) => {
                    self.asks.insert(name.to_string(), goes_to);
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
fn upstream_name(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let name: String = name
        .chars()
        .map(|c| if plain(c) { c } else { '-' })
        .take(64)
        .collect();
    let name = name.trim_matches(['-', '_', '.']);
    if name.is_empty() { "server" } else { name }.to_string()
}

/// The copy of `folder`, which is part of a checkout and so never changes.
fn kept(home: &Path, folder: &Path) -> Result<PathBuf, String> {
    static KEPT: Mutex<Option<HashMap<PathBuf, PathBuf>>> = Mutex::new(None);
    let mut known = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let known = known.get_or_insert_default();
    if let Some(copy) = known.get(folder)
        && copy.is_dir()
    {
        return Ok(copy.clone());
    }
    let copy = keep(home, folder)?;
    known.insert(folder.to_path_buf(), copy.clone());
    Ok(copy)
}

fn keep(home: &Path, folder: &Path) -> Result<PathBuf, String> {
    let failed = |error: std::io::Error| format!("its files could not be copied: {error}");
    let mut files = Vec::new();
    let mut bytes = 0;
    list(folder, "", &mut files, &mut bytes).map_err(failed)?;
    if files.len() > MAX_FILES || bytes > MAX_BYTES {
        return Err("its folder is too large to copy".to_string());
    }
    let mut hash = Hash::new("plugin files");
    for file in &files {
        hash.add(file.path.as_bytes());
        hash.add(&[u8::from(file.runs)]);
        hash.add(&std::fs::read(folder.join(&file.path)).map_err(failed)?);
    }
    let copy = home.join(FILES_DIR).join(hash.name());
    if !copy.is_dir() {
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
        .map_err(failed)?;
    }
    Ok(copy)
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
