//! Find the subagents in a repository checkout.
//!
//! They are looked for in each plugin that the repository holds, then in the
//! repository itself:
//!
//! 1. Markdown for Claude Code: the files that the plugin's manifest gives, or
//!    else `agents/`; then `.apm/agents/` and, at the top level, `.claude/agents/`
//! 2. TOML for Codex: `codex-agents/`, `.apm/agents/codex/`, `.codex/agents/`
//!
//! A plugin's subagent is listed once, from the first file with its name. Its
//! Codex version may be in another folder of the plugin, such as the source of a
//! plugin that is also in the repository as built.

use std::path::Path;

use crate::plugin_layout::{LocalPlugin, all_plugins, child_dirs, confined, join, read_capped};

use super::markdown::{self, AgentDoc};

/// Largest subagent file that is read.
const MAX_AGENT_BYTES: u64 = 256 * 1024;
/// Most subagents listed for one source.
const MAX_AGENTS: usize = 1024;
/// Folders inside an `agents` folder that are looked in.
const MAX_DEPTH: usize = 4;
/// Longest name given out.
const MAX_NAME: usize = 64;

/// One subagent of a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FoundAgent {
    pub(super) plugin: String,
    /// The folder of the plugin that the Markdown file is in.
    pub(super) plugin_dir: String,
    pub(super) name: String,
    pub(super) markdown: Option<Markdown>,
    pub(super) codex: Option<Codex>,
}

/// The file for Claude Code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Markdown {
    /// Path in the repository.
    pub(super) path: String,
    pub(super) text: String,
    pub(super) doc: AgentDoc,
}

/// The repository's own file for Codex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Codex {
    pub(super) path: String,
    pub(super) text: String,
    /// The name in the file, which Codex goes by.
    pub(super) name: String,
    pub(super) description: String,
}

impl FoundAgent {
    /// Its file in the repository, Claude Code's first.
    pub(super) fn path(&self) -> &str {
        match (&self.markdown, &self.codex) {
            (Some(file), _) => &file.path,
            (None, Some(file)) => &file.path,
            (None, None) => "",
        }
    }

    pub(super) fn description(&self) -> &str {
        match (&self.markdown, &self.codex) {
            (Some(file), _) => &file.doc.description,
            (None, Some(file)) => &file.description,
            (None, None) => "",
        }
    }
}

/// `name` as a file name and as a name in Codex's configuration. `None` when no
/// letter or digit is left of it.
pub(super) fn plain_name(name: &str) -> Option<String> {
    let mut plain = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            plain.push(c);
        } else if !plain.is_empty() && !plain.ends_with('-') {
            plain.push('-');
        }
        if plain.len() == MAX_NAME {
            break;
        }
    }
    plain.truncate(plain.trim_end_matches('-').len());
    plain
        .contains(|c: char| c.is_ascii_alphanumeric())
        .then_some(plain)
}

/// The name a plugin goes by here: its own, or its folder's, or else its source's.
pub(crate) fn plugin_name(plugin: &LocalPlugin, source: &str) -> String {
    let folder = plugin.dir.rsplit('/').next().unwrap_or_default();
    let name = plugin.name.as_deref().and_then(plain_name);
    let name = name.or_else(|| plain_name(folder));
    name.unwrap_or_else(|| source.to_owned())
}

/// The plugins of a checkout by folder, to tell which one a file is in.
pub(crate) struct PluginNames(Vec<(String, String)>);

impl PluginNames {
    pub(crate) fn of_checkout(checkout: &Path, source: &str) -> Self {
        let plugins = all_plugins(checkout);
        let named = plugins
            .iter()
            .map(|plugin| (plugin.dir.clone(), plugin_name(plugin, source)));
        Self(named.collect())
    }

    /// The name of the plugin that the folder `folder` belongs to, `.` being the
    /// top level.
    pub(crate) fn of(&self, folder: &str) -> &str {
        let holds = |dir: &str| {
            dir.is_empty()
                || folder
                    .strip_prefix(dir)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let holding = self.0.iter().filter(|(dir, _)| holds(dir));
        // The first of the deepest, as the first that lists a folder names it.
        let deepest = holding.rev().max_by_key(|(dir, _)| dir.len());
        deepest.map_or("", |(_, name)| name)
    }
}

/// The same subagent is often `a-b` for Claude Code and `a_b` for Codex.
fn same_name(a: &str, b: &str) -> bool {
    let plain = |name: &str| name.replace('_', "-").to_ascii_lowercase();
    plain(a) == plain(b)
}

/// The subagents in the checkout of `source`, by plugin and name.
pub(super) fn agents(checkout: &Path, source: &str) -> Vec<FoundAgent> {
    let mut finder = Finder {
        checkout,
        found: Vec::new(),
        full: false,
    };
    // The repository itself comes last, so its plugins keep what is theirs.
    for plugin in &all_plugins(checkout) {
        finder.plugin(plugin, &plugin_name(plugin, source));
    }
    let Finder {
        mut found, full, ..
    } = finder;
    if full {
        tracing::warn!(
            subsystem = "skills",
            action = "skills.git_sync",
            source = %source,
            limit = MAX_AGENTS,
            "a git skill source has more subagents than are listed"
        );
    }
    found.sort_by(|a, b| (&a.plugin, &a.name).cmp(&(&b.plugin, &b.name)));
    found
}

/// A subagent of a checkout, as [`crate::discover`] tells of it.
pub(crate) struct CheckoutAgent {
    pub(crate) plugin: String,
    /// The folder of its plugin.
    pub(crate) dir: String,
    pub(crate) name: String,
    pub(crate) description: String,
}

/// Every subagent in the checkout of `source`, given out or not.
pub(crate) fn agents_in(checkout: &Path, source: &str) -> Vec<CheckoutAgent> {
    let found = agents(checkout, source).into_iter();
    let told = found.map(|agent| CheckoutAgent {
        description: agent.description().to_string(),
        plugin: agent.plugin,
        dir: agent.plugin_dir,
        name: agent.name,
    });
    told.collect()
}

struct Finder<'a> {
    checkout: &'a Path,
    found: Vec<FoundAgent>,
    full: bool,
}

impl Finder<'_> {
    fn plugin(&mut self, plugin: &LocalPlugin, name: &str) {
        let mut files = Vec::new();
        for path in &plugin.agents.files {
            if path.to_ascii_lowercase().ends_with(".md") {
                files.push(path.clone());
            } else {
                self.files(path, "md", MAX_DEPTH, &mut files);
            }
        }
        if !plugin.agents.only {
            self.files(&join(&plugin.dir, "agents"), "md", MAX_DEPTH, &mut files);
        }
        self.files(&join(&plugin.dir, ".apm/agents"), "md", 0, &mut files);
        if plugin.dir.is_empty() {
            self.files(".claude/agents", "md", MAX_DEPTH, &mut files);
        }
        for path in files {
            self.markdown(plugin, name, path);
        }
        let mut files = Vec::new();
        for folder in ["codex-agents", ".apm/agents/codex", ".codex/agents"] {
            self.files(&join(&plugin.dir, folder), "toml", MAX_DEPTH, &mut files);
        }
        for path in files {
            self.codex(plugin, name, path);
        }
    }

    /// The files under `folder` that end in `extension`, by name.
    fn files(&self, folder: &str, extension: &str, depth: usize, out: &mut Vec<String>) {
        let Some(path) = confined(self.checkout, folder) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&path) else {
            return;
        };
        let mut names: Vec<String> = (entries.flatten())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                let file = Path::new(name).extension();
                file.is_some_and(|file| file.eq_ignore_ascii_case(extension))
            })
            .collect();
        names.sort();
        out.extend(names.iter().map(|name| join(folder, name)));
        if depth > 0 {
            for inside in child_dirs(&path) {
                self.files(&join(folder, &inside), extension, depth - 1, out);
            }
        }
    }

    fn read(&self, path: &str) -> Option<String> {
        let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
        let folder = confined(self.checkout, folder)?;
        read_capped(&folder.join(file), MAX_AGENT_BYTES)
    }

    fn markdown(&mut self, plugin: &LocalPlugin, of: &str, path: String) {
        let file = path.rsplit('/').next().unwrap_or(&path);
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        let stem = stem.strip_suffix(".agent").unwrap_or(stem);
        let Some(text) = self.read(&path) else {
            return;
        };
        let Some(doc) = markdown::parse(&text, stem) else {
            return;
        };
        let Some(name) = plain_name(&doc.name).or_else(|| plain_name(stem)) else {
            return;
        };
        let file = Markdown { path, text, doc };
        match self.known(of, &name) {
            Some(known) if known.markdown.is_some() => {}
            Some(known) => {
                known.plugin_dir.clone_from(&plugin.dir);
                known.markdown = Some(file);
            }
            None => self.push(FoundAgent {
                plugin: of.to_owned(),
                plugin_dir: plugin.dir.clone(),
                name,
                markdown: Some(file),
                codex: None,
            }),
        }
    }

    fn codex(&mut self, plugin: &LocalPlugin, of: &str, path: String) {
        let Some(text) = self.read(&path) else {
            return;
        };
        let (name, description) = match markdown::parse_codex(&text) {
            Ok(read) => read,
            Err(reason) => {
                tracing::debug!(%path, reason, "skipping a file that Codex would not load");
                return;
            }
        };
        let Some(plain) = plain_name(&name) else {
            return;
        };
        let file = Codex {
            path,
            text,
            name,
            description,
        };
        match self.known(of, &plain) {
            Some(known) => {
                known.codex.get_or_insert(file);
            }
            None => self.push(FoundAgent {
                plugin: of.to_owned(),
                plugin_dir: plugin.dir.clone(),
                name: plain,
                markdown: None,
                codex: Some(file),
            }),
        }
    }

    fn known(&mut self, plugin: &str, name: &str) -> Option<&mut FoundAgent> {
        let mut found = self.found.iter_mut();
        found.find(|agent| agent.plugin == plugin && same_name(&agent.name, name))
    }

    fn push(&mut self, agent: FoundAgent) {
        if self.found.len() < MAX_AGENTS {
            self.found.push(agent);
        } else {
            self.full = true;
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
