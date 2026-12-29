//! The exposed subagents, written out for the agents that Labby starts.
//!
//! ```text
//! $LABBY_HOME/agent-library/<hash>/
//!   claude/              exposed subagents and approved hooks for Claude Code
//!   codex/<name>.toml    one file for each that Codex gets
//!   files/               the rest of the plugin, when a subagent or hook refers to it
//! ```
//!
//! A folder's name comes from all that is in it, so it never changes once it is
//! there and an agent that is running keeps its files. Folders that nothing uses
//! go when Labby starts.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use labby_agent_host::ProviderKind;
use labby_agent_host::library::{LibraryAgent, LibraryPlugin, LibraryUser, LinkedAgent};

use crate::plugin_layout::{confined, real_dir};

use super::markdown;
use super::scan::{self, FoundAgent};
use super::store::{Hash, LIBRARY_DIR, write, write_new};
use super::{PLUGIN_ROOT, SourceAgent, SourceHooks, picks};

/// Most files, and bytes, of a plugin that are kept for its subagents.
const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Subagents that Codex has itself.
const CODEX_AGENTS: [&str; 3] = ["default", "explorer", "worker"];
/// Settings in the same table of Codex's configuration as its subagents.
const CODEX_SETTINGS: [&str; 8] = [
    "enabled",
    "max_concurrent_threads_per_session",
    "max_threads",
    "max_depth",
    "default_subagent_model",
    "default_subagent_reasoning_effort",
    "job_max_runtime_seconds",
    "interrupt_message",
];

/// The live checkout of one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checkout {
    pub(crate) source: String,
    pub(crate) dir: PathBuf,
    /// The source's `expose_agents`.
    pub(crate) expose: Vec<String>,
    pub(crate) hooks: Vec<String>,
}

/// What Labby gives to chats now, and what each source holds.
#[derive(Debug, Default)]
pub(crate) struct Shelf {
    made_of: Vec<Checkout>,
    linked: Vec<LinkedAgent>,
    plugins: Vec<ShelfPlugin>,
    agents: BTreeMap<String, Vec<SourceAgent>>,
    hooks: BTreeMap<String, Vec<SourceHooks>>,
}

/// One plugin with an exposed subagent.
#[derive(Debug)]
struct ShelfPlugin {
    /// `<source>/<plugin>`.
    id: String,
    source: String,
    name: String,
    dir: String,
    /// Its folder for Claude Code, when it has a subagent for it.
    claude: Option<PathBuf>,
    agents: Vec<ShelfAgent>,
}

#[derive(Debug)]
struct ShelfAgent {
    name: String,
    path: String,
    description: String,
    /// `None` when it has no Markdown file.
    claude: Option<ShelfClaude>,
    codex: Option<ShelfCodex>,
    lost: Vec<String>,
    notes: Vec<String>,
}

#[derive(Debug, Clone)]
struct ShelfClaude {
    /// The name in the file, which Claude Code goes by.
    name: String,
    model: Option<String>,
    tools: Option<Vec<String>>,
}

#[derive(Debug)]
struct ShelfCodex {
    name: String,
    file: PathBuf,
    model: Option<String>,
}

static SHELF: RwLock<Option<Arc<Shelf>>> = RwLock::new(None);

/// What is given out now.
pub(crate) fn current() -> Arc<Shelf> {
    let shelf = SHELF.read().unwrap_or_else(PoisonError::into_inner);
    shelf.clone().unwrap_or_default()
}

/// Read the sources' checkouts, in configured order, and give out what they
/// expose from now on. Blocking. Does nothing when nothing changed.
pub(crate) fn refresh(home: &Path, checkouts: Vec<Checkout>) {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _held = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    if current().made_of == checkouts {
        return;
    }
    let shelf = Arc::new(Shelf::make(home, checkouts));
    *SHELF.write().unwrap_or_else(PoisonError::into_inner) = Some(shelf);
}

/// Remove folders that nothing given out now uses. Only for startup, when no
/// agent runs that could be reading one.
pub(crate) fn prune(home: &Path) {
    let shelf = current();
    let used: HashSet<&Path> = (shelf.plugins.iter())
        .flat_map(|plugin| {
            let codex = plugin
                .agents
                .iter()
                .filter_map(|agent| agent.codex.as_ref());
            let codex = codex.filter_map(|codex| codex.file.parent());
            plugin.claude.as_deref().into_iter().chain(codex)
        })
        .filter_map(Path::parent)
        .collect();
    let Ok(entries) = std::fs::read_dir(home.join(LIBRARY_DIR)) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !used.contains(path.as_path())
            && real_dir(&path)
            && let Err(error) = std::fs::remove_dir_all(&path)
        {
            tracing::debug!(
                subsystem = "skills",
                action = "skills.agents",
                %error,
                "could not remove a folder of subagents that is no longer used"
            );
        }
    }
}

impl Shelf {
    /// Lend only instructions to new linked chats. Leave all other frames alone.
    #[cfg(feature = "gateway")]
    pub(crate) fn for_peer(&self, text: &str) -> Option<String> {
        if self.linked.is_empty() {
            return None;
        }
        let mut message: serde_json::Value = serde_json::from_str(text).ok()?;
        if message["method"] != "createSession" {
            return None;
        }
        let params = message["params"].as_object_mut()?;
        let meta = params
            .entry("_meta")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()?;
        let acp = meta
            .entry("acp")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()?;
        acp.insert(
            "linkedAgents".into(),
            serde_json::to_value(&self.linked).ok()?,
        );
        Some(message.to_string())
    }

    /// Scan the lent definitions like a final source for this session only.
    /// The sender supplies neither file paths nor raw Claude or Codex configuration.
    pub(super) fn with_linked(&self, home: &Path, agents: &[LinkedAgent]) -> std::io::Result<Self> {
        let temp = tempfile::tempdir_in(home)?;
        for agent in agents.iter().take(scan::MAX_AGENTS) {
            let (Some(plugin), Some(name)) = (
                scan::plain_name(&agent.plugin),
                scan::plain_name(&agent.name),
            ) else {
                continue;
            };
            let dir = temp.path().join("plugins").join(plugin);
            if let Some(body) = &agent.claude {
                let mut fields =
                    serde_json::json!({"name": name, "description": agent.description});
                if let Some(tools) = &agent.tools {
                    fields["tools"] = serde_json::json!(tools);
                }
                let text = format!("---\n{fields}\n---\n{body}");
                write(&dir.join(format!("agents/{name}.md")), text.as_bytes())?;
            }
            if let Some(body) = &agent.codex {
                let mut file = toml::Table::new();
                file.insert("name".into(), name.clone().into());
                file.insert("description".into(), agent.description.clone().into());
                file.insert("developer_instructions".into(), body.clone().into());
                write(
                    &dir.join(format!("codex-agents/{name}.toml")),
                    file.to_string().as_bytes(),
                )?;
            }
        }
        let mut sources = self.made_of.clone();
        sources.push(Checkout {
            source: "linked".into(),
            dir: temp.path().to_owned(),
            expose: vec!["*".into()],
            hooks: Vec::new(),
        });
        Ok(Self::make(home, sources))
    }

    /// The subagents that `source` holds, exposed or not.
    pub(crate) fn agents_of(&self, source: &str) -> Vec<SourceAgent> {
        self.agents.get(source).cloned().unwrap_or_default()
    }

    pub(crate) fn hooks_of(&self, source: &str) -> Vec<SourceHooks> {
        self.hooks.get(source).cloned().unwrap_or_default()
    }

    fn make(home: &Path, checkouts: Vec<Checkout>) -> Self {
        let mut shelf = Self::default();
        // Plugin and name of what an earlier source gives, and plugin names.
        let mut given: BTreeSet<(String, String)> = BTreeSet::new();
        let mut plugin_names: BTreeSet<String> = BTreeSet::new();
        let mut codex_names: BTreeSet<String> = (CODEX_AGENTS.iter())
            .chain(&CODEX_SETTINGS)
            .map(|name| (*name).to_owned())
            .collect();
        for checkout in &checkouts {
            let source = &checkout.source;
            let mut listed = Vec::new();
            let mut plugins: BTreeMap<String, Vec<(usize, FoundAgent)>> = BTreeMap::new();
            let layout = crate::plugin_layout::all_plugins(&checkout.dir);
            let mut hooks = BTreeMap::new();
            for local in &layout {
                let plugin = scan::plugin_name(local, source);
                if hooks.contains_key(&plugin) {
                    continue;
                }
                let Some(definition) = crate::plugin_layout::hooks(&checkout.dir, local) else {
                    continue;
                };
                let text = definition.to_string();
                // A checkout's path includes its immutable git commit and selected root.
                let mut revision = Hash::new("claude-hooks");
                revision.add(checkout.dir.as_os_str().as_encoded_bytes());
                revision.add(local.dir.as_bytes());
                revision.add(plugin.as_bytes());
                revision.add(text.as_bytes());
                let revision = revision.name();
                let visible = labby_runtime::redact::redact_log_line(&text) == text
                    && labby_runtime::redact::redact_trace_value(&definition, 65_536) == definition;
                let enabled = visible && checkout.hooks.contains(&format!("{plugin}:{revision}"));
                if enabled {
                    plugins.entry(plugin.clone()).or_default();
                }
                hooks.insert(
                    plugin.clone(),
                    SourceHooks {
                        plugin,
                        revision,
                        definition: visible.then_some(definition),
                        enabled,
                        dir: local.dir.clone(),
                    },
                );
            }
            for found in scan::agents(&checkout.dir, source, &layout) {
                let key = (found.plugin.clone(), found.name.clone());
                let status = if !picks(&checkout.expose, &found.plugin, &found.name) {
                    "off"
                } else if given.contains(&key) {
                    "shadowed"
                } else {
                    "exposed"
                };
                listed.push(describe(&found, status));
                if status == "exposed" {
                    given.insert(key);
                    let plugin = plugins.entry(found.plugin.clone()).or_default();
                    plugin.push((listed.len() - 1, found));
                }
            }
            for (plugin, agents) in plugins {
                // Two sources can each hold a plugin of the same name.
                let name = unused(
                    &plugin_names,
                    [plugin.clone(), format!("{plugin}-{source}")],
                );
                let Some(name) = name else { continue };
                plugin_names.insert(name.clone());
                let (at, agents): (Vec<_>, Vec<_>) = agents.into_iter().unzip();
                let approved = hooks.get_mut(&plugin).filter(|hooks| hooks.enabled);
                match put_away(
                    home,
                    checkout,
                    &plugin,
                    &name,
                    &agents,
                    approved,
                    &mut codex_names,
                ) {
                    Ok(made) => {
                        for ((index, agent), stored) in at.into_iter().zip(agents).zip(&made.agents)
                        {
                            listed[index].codex_name =
                                stored.codex.as_ref().map(|codex| codex.name.clone());
                            listed[index].notes.clone_from(&stored.notes);
                            let doc = agent.markdown.map(|file| file.doc);
                            let codex = agent.codex.and_then(|file| {
                                let table = file.text.parse::<toml::Table>().ok()?;
                                Some(table.get("developer_instructions")?.as_str()?.to_owned())
                            });
                            shelf.linked.push(LinkedAgent {
                                plugin: name.clone(),
                                name: agent.name,
                                description: listed[index].description.clone(),
                                tools: doc.as_ref().and_then(|doc| doc.tools.clone()),
                                claude: doc.map(|doc| doc.body),
                                codex,
                            });
                        }
                        shelf.plugins.push(made);
                    }
                    Err(error) => {
                        if let Some(hook) = hooks.get_mut(&plugin) {
                            hook.enabled = false;
                        }
                        tracing::warn!(
                            subsystem = "skills",
                            action = "skills.agents",
                            %source,
                            %plugin,
                            %error,
                            "chats do not get the subagents of a plugin, because its files could not be written"
                        );
                        for at in at {
                            listed[at].notes =
                                vec![format!("Its files could not be written: {error}.")];
                        }
                    }
                }
            }
            shelf
                .hooks
                .insert(source.clone(), hooks.into_values().collect());
            shelf.agents.insert(source.clone(), listed);
        }
        shelf.made_of = checkouts;
        shelf
    }
}

fn unused<const N: usize>(taken: &BTreeSet<String>, names: [String; N]) -> Option<String> {
    names.into_iter().find(|name| !taken.contains(name))
}

fn describe(found: &FoundAgent, status: &'static str) -> SourceAgent {
    let doc = found.markdown.as_ref().map(|file| &file.doc);
    let native = found.codex.is_some();
    SourceAgent {
        name: found.name.clone(),
        plugin: found.plugin.clone(),
        path: found.path().to_owned(),
        description: found.description().to_owned(),
        model: doc.and_then(|doc| doc.model.clone()),
        tools: doc.and_then(|doc| doc.tools.clone()),
        status,
        codex_name: None,
        codex_native: native,
        codex_lost: doc
            .filter(|_| !native)
            .map_or_else(Vec::new, |doc| doc.lost.clone()),
        notes: Vec::new(),
    }
}

/// A file to write: its path, whether it can be run, and what is in it.
struct Kept {
    path: String,
    runs: bool,
    bytes: Vec<u8>,
}

/// Write the exposed subagents of one plugin, unless they are there already.
fn put_away(
    home: &Path,
    checkout: &Checkout,
    plugin: &str,
    name: &str,
    found: &[FoundAgent],
    hooks: Option<&mut SourceHooks>,
    codex_names: &mut BTreeSet<String>,
) -> std::io::Result<ShelfPlugin> {
    let source = &checkout.source;
    let mut notes: Vec<Vec<String>> = vec![Vec::new(); found.len()];
    // The files of the plugin's folders that a subagent refers to. A plugin has
    // more than one only when its source and its built form are both there.
    let mut kept: BTreeMap<&str, Vec<Kept>> = BTreeMap::new();
    for (agent, notes) in found.iter().zip(&mut notes) {
        let Some(file) = &agent.markdown else {
            continue;
        };
        if !file.text.contains(PLUGIN_ROOT) {
            continue;
        }
        let dir = agent.plugin_dir.as_str();
        if !kept.contains_key(dir) {
            let Some(files) = plugin_files(&checkout.dir, dir) else {
                notes.push(format!(
                    "It refers to files of its plugin, which has more than Labby copies ({MAX_FILES} files or {} MB).",
                    MAX_FILE_BYTES / 1024 / 1024
                ));
                continue;
            };
            kept.insert(dir, files);
        }
    }
    // An oversized plugin must not take a working subagent away with its hooks.
    let hooks = hooks.and_then(|hook| {
        let text = hook.definition.as_ref()?.to_string();
        if text.contains(PLUGIN_ROOT) && !kept.contains_key(hook.dir.as_str()) {
            let Some(files) = plugin_files(&checkout.dir, &hook.dir) else {
                hook.enabled = false;
                hook.definition = None;
                return None;
            };
            kept.insert(&hook.dir, files);
        }
        Some((&*hook, text))
    });
    let (hooks, definition) = hooks.unzip();
    // Names in Codex, which has no plugins to tell two apart.
    let mut codex: Vec<Option<String>> = Vec::new();
    for (agent, notes) in found.iter().zip(&mut notes) {
        let (names, native) = match &agent.codex {
            Some(file) => (vec![file.name.clone()], true),
            None => (
                vec![
                    agent.name.clone(),
                    format!("{name}-{}", agent.name),
                    format!("{source}-{name}-{}", agent.name),
                ],
                false,
            ),
        };
        let has_body = agent
            .markdown
            .as_ref()
            .is_some_and(|file| file.doc.has_body());
        if !native && !has_body {
            notes.push("Codex does not get it: it has no instructions.".to_owned());
            codex.push(None);
            continue;
        }
        let free = names.into_iter().find(|name| !codex_names.contains(name));
        if let Some(name) = &free {
            codex_names.insert(name.clone());
        } else {
            notes.push("Codex does not get it: another subagent has its name.".to_owned());
        }
        codex.push(free);
    }

    let folder = home
        .join(LIBRARY_DIR)
        .join(hash(name, found, &codex, &kept, hooks));
    let claude = folder.join("claude");
    let has_claude = hooks.is_some() || found.iter().any(|agent| agent.markdown.is_some());
    let roots: BTreeMap<&str, String> = (kept.keys().enumerate())
        .map(|(at, dir)| {
            let root = folder.join("files").join(at.to_string());
            (*dir, root.to_string_lossy().into_owned())
        })
        .collect();
    if !real_dir(&folder) {
        write_new(&folder, |staging| {
            if has_claude {
                let manifest = serde_json::json!({
                    "name": name,
                    "description": format!("Subagents of {plugin}, from {source}"),
                });
                write(
                    &staging.join("claude/.claude-plugin/plugin.json"),
                    manifest.to_string().as_bytes(),
                )?;
            }
            if let (Some(hooks), Some(mut text)) = (hooks, definition) {
                if let Some(index) = kept.keys().position(|dir| *dir == hooks.dir) {
                    text = text.replace(PLUGIN_ROOT, &format!("{PLUGIN_ROOT}/../files/{index}"));
                }
                write(&staging.join("claude/hooks/hooks.json"), text.as_bytes())?;
            }
            for (agent, codex) in found.iter().zip(&codex) {
                let root = roots.get(agent.plugin_dir.as_str());
                let root = root.map_or(PLUGIN_ROOT, String::as_str);
                if let Some(file) = &agent.markdown {
                    let path = format!("claude/agents/{}.md", agent.name);
                    let text = file.text.replace(PLUGIN_ROOT, root);
                    write(&staging.join(path), text.as_bytes())?;
                }
                if let Some(name) = codex {
                    let text = match (&agent.codex, &agent.markdown) {
                        (Some(file), _) => file.text.clone(),
                        (None, Some(file)) => file.doc.codex_toml(name, root),
                        (None, None) => continue,
                    };
                    write(&staging.join(codex_path(&agent.name)), text.as_bytes())?;
                }
            }
            for (at, files) in kept.values().enumerate() {
                for file in files {
                    let path = staging.join(format!("files/{at}")).join(&file.path);
                    write(&path, &file.bytes)?;
                    if file.runs {
                        make_runnable(&path)?;
                    }
                }
            }
            Ok(())
        })?;
    }

    let agents = found.iter().zip(codex).zip(notes);
    let agents = agents.map(|((agent, codex), notes)| {
        let doc = agent.markdown.as_ref().map(|file| &file.doc);
        let converted = doc.filter(|_| agent.codex.is_none());
        ShelfAgent {
            name: agent.name.clone(),
            path: agent.path().to_owned(),
            description: agent.description().to_owned(),
            claude: doc.map(|doc| ShelfClaude {
                name: doc.name.clone(),
                model: doc.model.clone(),
                tools: doc.tools.clone(),
            }),
            codex: codex.map(|name| ShelfCodex {
                name,
                file: folder.join(codex_path(&agent.name)),
                model: converted.and_then(|doc| doc.codex_model().map(str::to_owned)),
            }),
            lost: converted.map_or_else(Vec::new, |doc| doc.lost.clone()),
            notes,
        }
    });
    Ok(ShelfPlugin {
        id: format!("{source}/{plugin}"),
        source: source.clone(),
        name: name.to_owned(),
        dir: found
            .first()
            .map(|agent| agent.plugin_dir.clone())
            .or_else(|| hooks.map(|hooks| hooks.dir.clone()))
            .unwrap_or_default(),
        claude: has_claude.then_some(claude),
        agents: agents.collect(),
    })
}

fn codex_path(name: &str) -> String {
    format!("codex/{name}.toml")
}

/// Every file of a plugin's folder. `None` when there are too many.
fn plugin_files(checkout: &Path, dir: &str) -> Option<Vec<Kept>> {
    fn walk(base: &Path, dir: &Path, left: &mut u64, out: &mut Vec<Kept>) -> Option<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                walk(base, &path, left, out)?;
            } else if meta.is_file() {
                *left = left.checked_sub(meta.len())?;
                if out.len() == MAX_FILES {
                    return None;
                }
                let relative = path.strip_prefix(base).ok()?;
                out.push(Kept {
                    path: relative
                        .to_string_lossy()
                        .replace(std::path::MAIN_SEPARATOR, "/"),
                    runs: is_runnable(&meta),
                    bytes: std::fs::read(&path).ok()?,
                });
            }
        }
        Some(())
    }
    let base = confined(checkout, dir)?;
    let mut files = Vec::new();
    walk(&base, &base, &mut MAX_FILE_BYTES.clone(), &mut files)?;
    Some(files)
}

fn hash(
    name: &str,
    found: &[FoundAgent],
    codex: &[Option<String>],
    kept: &BTreeMap<&str, Vec<Kept>>,
    hooks: Option<&SourceHooks>,
) -> String {
    let mut hash = Hash::new("subagents");
    let mut add = |part: &[u8]| hash.add(part);
    add(name.as_bytes());
    if let Some(hooks) = hooks {
        add(hooks.revision.as_bytes());
    }
    for (agent, codex) in found.iter().zip(codex) {
        add(agent.name.as_bytes());
        add(agent.plugin_dir.as_bytes());
        add(codex.as_deref().unwrap_or_default().as_bytes());
        let markdown = agent.markdown.as_ref().map(|file| file.text.as_str());
        let native = agent.codex.as_ref().map(|file| file.text.as_str());
        for text in [markdown, native] {
            add(&[u8::from(text.is_some())]);
            add(text.unwrap_or_default().as_bytes());
        }
    }
    for (dir, files) in kept {
        add(dir.as_bytes());
        add(&(files.len() as u64).to_le_bytes());
        for file in files {
            add(file.path.as_bytes());
            add(&[u8::from(file.runs)]);
            add(&file.bytes);
        }
    }
    hash.name()
}

#[cfg(unix)]
fn is_runnable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_runnable(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn make_runnable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn make_runnable(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Where a file or folder of a source is from, for clients to show.
fn uri(source: &str, path: &str) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const PATH: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'-')
        .remove(b'_')
        .remove(b'.');
    format!("labby-source:/{source}/{}", utf8_percent_encode(path, PATH))
}

impl Shelf {
    /// The plugins with subagents for one agent.
    pub(super) fn library(&self, user: LibraryUser<'_>) -> Vec<LibraryPlugin> {
        let has = match user.provider {
            ProviderKind::Codex if !self.plugins.is_empty() => {
                codex_agents(user.codex_home, user.directories)
            }
            ProviderKind::Claude | ProviderKind::Codex => HashSet::new(),
            ProviderKind::Custom(_) => return Vec::new(),
        };
        let plugins = self.plugins.iter().map(|plugin| LibraryPlugin {
            id: plugin.id.clone(),
            uri: uri(&plugin.source, &plugin.dir),
            name: plugin.name.clone(),
            folder: if user.provider == ProviderKind::Claude {
                plugin.claude.clone()
            } else {
                None
            },
            agents: Vec::new(),
            skills: Vec::new(),
            skills_folder: None,
            notes: Vec::new(),
        });
        let mut plugins: Vec<LibraryPlugin> = plugins.collect();
        for (shown, plugin) in plugins.iter_mut().zip(&self.plugins) {
            for agent in &plugin.agents {
                let uri = uri(&plugin.source, &agent.path);
                let description = agent.description.clone();
                if user.provider == ProviderKind::Claude {
                    let Some(claude) = agent.claude.clone() else {
                        continue;
                    };
                    shown.agents.push(LibraryAgent {
                        // How Claude Code names a plugin's subagent.
                        name: format!("{}:{}", plugin.name, claude.name),
                        uri,
                        description,
                        model: claude.model,
                        tools: claude.tools,
                        codex_file: None,
                    });
                } else if let Some(codex) = &agent.codex {
                    if has.contains(&codex.name) {
                        shown.notes.push(format!(
                            "{}: your own Codex subagent of that name is used.",
                            codex.name
                        ));
                        continue;
                    }
                    if agent
                        .lost
                        .iter()
                        .any(|field| field.to_lowercase().contains("tools"))
                    {
                        shown.notes.push(format!(
                            "{}: its tool limits do not apply in Codex.",
                            codex.name
                        ));
                    }
                    shown.agents.push(LibraryAgent {
                        name: codex.name.clone(),
                        uri,
                        description,
                        model: codex.model.clone(),
                        tools: None,
                        codex_file: Some(codex.file.clone()),
                    });
                }
                let notes = agent.notes.iter();
                shown
                    .notes
                    .extend(notes.map(|note| format!("{}: {note}", agent.name)));
            }
        }
        plugins.retain(|plugin| {
            plugin.folder.is_some() || !plugin.agents.is_empty() || !plugin.notes.is_empty()
        });
        plugins
    }
}

/// Names of the subagents that a Codex account or the session's folders have
/// already. What Labby hands over would replace them.
fn codex_agents(codex_home: Option<&Path>, directories: &[PathBuf]) -> HashSet<String> {
    let mut names = HashSet::new();
    let home = codex_home.map(Path::to_owned).or_else(|| {
        let set = std::env::var_os("CODEX_HOME").filter(|home| !home.is_empty());
        set.map(PathBuf::from)
            .or_else(|| Some(labby_runtime::home_dir()?.join(".codex")))
    });
    let mut folders: Vec<PathBuf> = home.into_iter().collect();
    for directory in directories {
        // Codex reads from the working directory up to the top of its project.
        let top = directory
            .ancestors()
            .position(|folder| folder.join(".git").exists());
        let up = directory.ancestors().take(top.unwrap_or(0) + 1);
        folders.extend(up.map(|folder| folder.join(".codex")));
    }
    for folder in folders {
        let config = std::fs::read_to_string(folder.join("config.toml"));
        if let Some(agents) = config
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .and_then(|config| config.get("agents")?.as_table().cloned())
        {
            let roles = agents.into_iter().filter(|(_, value)| value.is_table());
            names.extend(roles.map(|(name, _)| name));
        }
        role_files(&folder.join("agents"), 4, &mut names);
    }
    names
}

fn role_files(folder: &Path, depth: usize, names: &mut HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            if depth > 0 {
                role_files(&path, depth - 1, names);
            }
        } else if path
            .extension()
            .is_some_and(|extension| extension == "toml")
            && let Ok(text) = std::fs::read_to_string(&path)
            && let Ok((name, _)) = markdown::parse_codex(&text)
        {
            names.insert(name);
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
