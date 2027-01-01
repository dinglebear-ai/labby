//! Read the plugin and marketplace layout of a repository checkout.
//!
//! Three manifests name plugins: `.claude-plugin/marketplace.json`,
//! `.agents/plugins/marketplace.json`, and, for a repository that is a plugin
//! itself, `.claude-plugin/plugin.json`. This module resolves the plugins whose
//! files are in the checkout, and names the ones that a marketplace lists from
//! another repository; nothing here fetches.
//!
//! A repository controls its own tree and manifests, so every path is untrusted:
//! [`relative`] refuses one that could leave the repository, and [`confined`]
//! refuses symlinks.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Largest plugin manifest that is read.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// Most plugins read from one checkout. A manifest of a megabyte can list tens
/// of thousands, and each costs the reading of its own manifests.
const MAX_PLUGINS: usize = 256;
/// Most paths taken from one list of a manifest.
const MAX_PATHS: usize = 256;
/// Most MCP servers of one plugin, files that give some, and size of one.
const MAX_SERVERS: usize = 64;
const MAX_SERVER_FILES: usize = 8;
const MAX_SERVER_BYTES: usize = 64 * 1024;

/// One plugin whose files are in the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalPlugin {
    /// Its folder in the repository, empty for the top level.
    pub(crate) dir: String,
    /// Its name, from its own manifest or else its marketplace entry. `None`
    /// when neither has one.
    pub(crate) name: Option<String>,
    /// Agent files its marketplace entry or its own manifest gives. A manifest
    /// that has any replaces the default `<dir>/agents`.
    pub(crate) agents: AgentPaths,
    /// Paths its marketplace entry or its own manifest gives for skills, besides
    /// the default `<dir>/skills`. Each is one skill or a folder of skills,
    /// relative to the repository, and need not exist.
    pub(crate) skills: Vec<String>,
    /// What its manifests say of it.
    pub(crate) about: About,
    /// The `mcpServers` of its marketplace entry; see [`servers`].
    listed_servers: Option<Value>,
}

/// What the manifests of a plugin say of it, for whoever looks through them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct About {
    pub(crate) description: Option<String>,
    /// Who made it.
    pub(crate) by: Option<String>,
    pub(crate) homepage: Option<String>,
}

impl About {
    /// From a marketplace entry and the plugin's own manifest, the entry first.
    fn of(entry: Option<&Value>, own: Option<&Value>) -> Self {
        let find = |key: &str, text: fn(&Value) -> Option<&str>| {
            let found = entry.iter().chain(&own).find_map(|manifest| {
                let text = text(manifest.get(key)?)?.trim();
                (!text.is_empty()).then(|| text.to_string())
            });
            found
        };
        Self {
            description: find("description", Value::as_str),
            by: find("author", |author| {
                let named = author.as_str().or_else(|| author.get("name")?.as_str());
                // `Name <mail@example.com>` is a name too.
                named.map(|name| name.split('<').next().unwrap_or(name))
            }),
            homepage: find("homepage", Value::as_str).or_else(|| find("repository", Value::as_str)),
        }
    }
}

/// Where a plugin's manifests say its agents are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AgentPaths {
    /// Whether the plugin's own manifest leaves the default folder out.
    pub(crate) only: bool,
    /// Files, relative to the repository. Each need not exist.
    pub(crate) files: Vec<String>,
}

/// Folders a plugin's own manifest can be in, in the order they are read.
const MANIFEST_FOLDERS: [&str; 4] = [".claude-plugin", ".codex-plugin", ".plugin", ""];

/// The plugins a repository lists and holds itself, in manifest order, at most
/// [`MAX_PLUGINS`]. One that is listed again appears again only when that entry
/// adds something to it.
pub(crate) fn local_plugins(checkout: &Path) -> Vec<LocalPlugin> {
    let mut plugins = Vec::new();
    for folder in [".claude-plugin", ".agents/plugins"] {
        let Some(manifest) = read_manifest(checkout, folder, "marketplace.json") else {
            continue;
        };
        let plugin_root = manifest
            .pointer("/metadata/pluginRoot")
            .and_then(Value::as_str)
            .and_then(|base| relative("", base))
            .unwrap_or_default();
        for entry in manifest
            .get("plugins")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(source) = local_source(entry) else {
                continue;
            };
            // `pluginRoot` applies to a bare name; `./` starts at the top level.
            let base = if source.starts_with('.') {
                ""
            } else {
                &plugin_root
            };
            let Some(dir) = relative(base, source) else {
                continue;
            };
            let adds = ["skills", "agents", "mcpServers"]
                .iter()
                .any(|field| entry.get(field).is_some());
            if !adds && plugins.iter().any(|known: &LocalPlugin| known.dir == dir) {
                continue;
            }
            if plugins.len() == MAX_PLUGINS {
                tracing::warn!(
                    subsystem = "skills",
                    limit = MAX_PLUGINS,
                    "a repository lists more plugins than are read"
                );
                return plugins;
            }
            plugins.push(plugin(checkout, dir, Some(entry)));
        }
    }
    let root_known = plugins.iter().any(|known| known.dir.is_empty());
    if !root_known && read_manifest(checkout, ".claude-plugin", "plugin.json").is_some() {
        plugins.push(plugin(checkout, String::new(), None));
    }
    plugins
}

/// Every plugin whose files are in the checkout: the ones it lists, then the
/// folders that commonly hold one, and last the repository itself, which may be
/// none.
pub(crate) fn all_plugins(checkout: &Path) -> Vec<LocalPlugin> {
    let mut plugins = local_plugins(checkout);
    let mut folders = vec!["plugin".to_string()];
    for group in ["dist/plugins", "plugins"] {
        let inside = confined(checkout, group).map_or_else(Vec::new, |path| child_dirs(&path));
        folders.extend(inside.iter().map(|name| join(group, name)));
    }
    folders.push(String::new());
    for folder in folders {
        let listed = plugins.iter().any(|plugin| plugin.dir == folder);
        // The repository itself is always one of them.
        let full = plugins.len() >= MAX_PLUGINS && !folder.is_empty();
        if !listed && !full && confined(checkout, &folder).is_some() {
            plugins.push(plugin(checkout, folder, None));
        }
    }
    plugins
}

/// A plugin that a marketplace lists from another repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemotePlugin {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) category: Option<String>,
    pub(crate) about: About,
    /// Its repository: `https://` or SSH, with no login in it.
    pub(crate) url: String,
    /// The branch, tag or commit the marketplace names.
    pub(crate) git_ref: Option<String>,
    /// Its folder in that repository, empty for the top level.
    pub(crate) root: String,
}

/// The plugins that the marketplaces of a checkout list from other repositories,
/// each once. Nothing here fetches one.
pub(crate) fn remote_plugins(checkout: &Path) -> Vec<RemotePlugin> {
    let mut plugins: Vec<RemotePlugin> = Vec::new();
    for folder in [".claude-plugin", ".agents/plugins"] {
        let manifest = read_manifest(checkout, folder, "marketplace.json");
        let entries = manifest
            .as_ref()
            .and_then(|manifest| manifest.get("plugins"));
        for entry in entries.and_then(Value::as_array).into_iter().flatten() {
            if let Some(plugin) = remote_plugin(entry)
                && !plugins.iter().any(|known| known.name == plugin.name)
            {
                plugins.push(plugin);
            }
        }
    }
    plugins
}

fn remote_plugin(entry: &Value) -> Option<RemotePlugin> {
    let text = |value: &Value, key: &str| {
        let text = value.get(key)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let source = entry.get("source")?;
    let (url, root) = match source.get("source")?.as_str()? {
        "github" => (text(source, "repo")?, None),
        "url" => (text(source, "url")?, text(source, "path")),
        "git-subdir" => (text(source, "url")?, Some(text(source, "path")?)),
        _ => return None,
    };
    let interface = entry.get("interface");
    Some(RemotePlugin {
        name: text(entry, "name")?,
        description: text(entry, "description"),
        about: About::of(Some(entry), None),
        category: text(entry, "category")
            .or_else(|| interface.and_then(|interface| text(interface, "category"))),
        url: remote_url(&url)?,
        git_ref: text(source, "sha").or_else(|| text(source, "ref")),
        root: relative("", root.as_deref().unwrap_or_default())?,
    })
}

/// A repository a marketplace may send someone to. `owner/name` is on GitHub.
/// A local path, another scheme, or an address with a login in it is refused.
fn remote_url(url: &str) -> Option<String> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or_default();
        return (!host.is_empty() && !host.contains('@')).then(|| url.to_string());
    }
    if let Some(rest) = url
        .strip_prefix("git@")
        .or_else(|| url.strip_prefix("ssh://git@"))
    {
        return (!rest.starts_with(['-', '/', ':'])).then(|| url.to_string());
    }
    let mut parts = url.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let short = parts.next().is_none() && plain(owner) && plain(name);
    let name = name.strip_suffix(".git").unwrap_or(name);
    short.then(|| format!("https://github.com/{owner}/{name}.git"))
}

/// The path a marketplace entry gives for a plugin in the same repository.
fn local_source(entry: &Value) -> Option<&str> {
    match entry.get("source")? {
        Value::String(path) => Some(path),
        Value::Object(source) if source.get("source")?.as_str()? == "local" => {
            source.get("path")?.as_str()
        }
        _ => None,
    }
}

fn plugin(checkout: &Path, dir: String, entry: Option<&Value>) -> LocalPlugin {
    let own = MANIFEST_FOLDERS
        .iter()
        .find_map(|folder| read_manifest(checkout, &join(&dir, folder), "plugin.json"));
    let claude = read_manifest(checkout, &join(&dir, ".claude-plugin"), "plugin.json");
    let field = |name: &str| {
        let listed = entry.and_then(|entry| entry.get(name));
        let own = claude.as_ref().and_then(|manifest| manifest.get(name));
        (listed, own)
    };
    let paths = |value: Option<&Value>| match value {
        Some(Value::Array(paths)) => paths
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|path| relative(&dir, path))
            .take(MAX_PATHS)
            .collect(),
        Some(Value::String(path)) => relative(&dir, path).into_iter().collect(),
        _ => Vec::new(),
    };
    let (listed, declared) = field("skills");
    let mut skills = paths(listed);
    skills.extend(paths(declared));
    let (listed, declared) = field("agents");
    let mut files: Vec<String> = paths(declared);
    files.extend(paths(listed));
    // An entry is the whole manifest of a plugin that has none of its own.
    let only = declared.is_some() || (own.is_none() && listed.is_some());
    let name = |manifest: Option<&Value>| {
        let name = manifest?.get("name")?.as_str()?.trim();
        (!name.is_empty()).then(|| name.to_string())
    };
    LocalPlugin {
        name: name(own.as_ref()).or_else(|| name(entry)),
        agents: AgentPaths { only, files },
        about: About::of(entry, own.as_ref()),
        listed_servers: entry.and_then(|entry| entry.get("mcpServers")).cloned(),
        dir,
        skills,
    }
}

/// The MCP servers of `plugin` by name, each as its file has it: its `.mcp.json`,
/// then what its manifests give, which is a file, a map of servers, or a list of
/// these. The first of a name counts. Read apart from the plugin, because only a
/// listing of servers needs them.
pub(crate) fn servers(checkout: &Path, plugin: &LocalPlugin) -> Vec<(String, Value)> {
    let dir = plugin.dir.as_str();
    let declared = MANIFEST_FOLDERS.iter().find_map(|folder| {
        let manifest = read_manifest(checkout, &join(dir, folder), "plugin.json")?;
        manifest.get("mcpServers").cloned()
    });
    let read = |path: &str| {
        let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
        read_manifest(checkout, folder, file)
    };
    let mut maps = vec![read(&join(dir, ".mcp.json"))];
    for value in declared.iter().chain(&plugin.listed_servers) {
        let one = std::slice::from_ref(value);
        let given = value.as_array().map_or(one, Vec::as_slice);
        for value in given.iter().take(MAX_SERVER_FILES) {
            maps.push(match value {
                Value::String(path) => relative(dir, path).and_then(|path| read(&path)),
                map => Some(map.clone()),
            });
        }
    }
    let mut servers: Vec<(String, Value)> = Vec::new();
    for map in maps.into_iter().flatten() {
        // The file holds the map itself or has it under `mcpServers`.
        let map = map.get("mcpServers").unwrap_or(&map).as_object().cloned();
        for (name, server) in map.into_iter().flatten() {
            if servers.len() < MAX_SERVERS
                && server.is_object()
                && server.to_string().len() <= MAX_SERVER_BYTES
                && !servers.iter().any(|(known, _)| *known == name)
            {
                servers.push((name, server));
            }
        }
    }
    servers
}

fn read_manifest(checkout: &Path, folder: &str, file: &str) -> Option<Value> {
    let path = confined(checkout, folder)?.join(file);
    let text = read_capped(&path, MAX_MANIFEST_BYTES)?;
    match serde_json::from_str(&text) {
        Ok(manifest) => Some(manifest),
        Err(error) => {
            tracing::debug!(
                manifest = %join(folder, file),
                error = %error,
                "skipping a plugin manifest that is not valid JSON"
            );
            None
        }
    }
}

/// Whether `path` is a directory and not a symlink.
pub(crate) fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// `checkout/relative`, if every component is a real directory inside the
/// checkout. A repository controls its own tree, so a symlinked component
/// could otherwise point the scan at any directory on the host.
pub(crate) fn confined(checkout: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = checkout.to_path_buf();
    for part in relative.split('/').filter(|part| !part.is_empty()) {
        // Only plain names: a prefix or root component (such as `C:` on
        // Windows) would replace the checkout path instead of joining it.
        let mut components = Path::new(part).components();
        if !matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(_)), None)
        ) {
            return None;
        }
        path.push(part);
        if !real_dir(&path) {
            return None;
        }
    }
    Some(path)
}

/// Read a regular, non-symlink file of at most `max_bytes`.
pub(crate) fn read_capped(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Names of the real folders directly under `root`, sorted.
pub(crate) fn child_dirs(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names = entries
        .flatten()
        // The folder itself must be a real directory: a symlinked folder could
        // point outside the checkout, and `join` would follow it.
        .filter(|entry| real_dir(&entry.path()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect::<Vec<_>>();
    names.sort();
    names
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// `path` from a manifest, resolved against `dir` and written as plain folder
/// names joined by `/`. `None` for a path that could leave the repository.
pub(crate) fn relative(dir: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains(['\\', ':']) {
        return None;
    }
    let mut out = dir.to_string();
    for part in path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
    {
        if part == ".." {
            return None;
        }
        out = join(&out, part);
    }
    Some(out)
}

#[cfg(all(test, unix))]
mod tests;
