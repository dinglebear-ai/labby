//! Read the plugin and marketplace layout of a repository checkout.
//!
//! Three manifests name plugins: `.claude-plugin/marketplace.json`,
//! `.agents/plugins/marketplace.json`, and, for a repository that is a plugin
//! itself, `.claude-plugin/plugin.json`. This module resolves the plugins whose
//! files are in the checkout. An entry that points at another repository is
//! skipped; nothing here fetches.
//!
//! A repository controls its own tree and manifests, so every path is untrusted:
//! [`relative`] refuses one that could leave the repository, and [`confined`]
//! refuses symlinks.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Largest plugin manifest that is read.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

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

/// The plugins a repository lists and holds itself, in manifest order. One that
/// several manifests list appears once for each.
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
            if let Some(dir) = relative(base, source) {
                plugins.push(plugin(checkout, dir, Some(entry)));
            }
        }
    }
    if read_manifest(checkout, ".claude-plugin", "plugin.json").is_some() {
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
        if !listed && confined(checkout, &folder).is_some() {
            plugins.push(plugin(checkout, folder, None));
        }
    }
    plugins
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
        dir,
        skills,
    }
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
