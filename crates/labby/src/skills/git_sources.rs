//! Ingest skills from git repositories and keep them in sync.
//!
//! Each `[[skills.sources]]` entry is fetched with the host's `git` into a
//! Labby-owned cache under `$LABBY_HOME/skill-sources/<name>/`:
//!
//! ```text
//! repo.git/            bare, shallow repository; only `git fetch` writes it
//! checkouts/<commit>/  one immutable tree per fetched commit
//! current              which checkout is live, and for which url and ref
//! ```
//!
//! A fetch that lands a new commit extracts it into a fresh directory, renames
//! that directory into place, publishes its skills, and only then points
//! `current` at it, so a scan never reads a half-written tree and `current`
//! never names a commit that was refused. The previous checkout is kept until the
//! next change, because a scan that started before the switch may still be
//! reading it.
//!
//! The live checkouts are scanned after `$LABBY_HOME/skills`, in configured
//! order, through the same loader, limits, and publication as directory
//! skills: an operator's own skill of the same name wins, and every change
//! reaches clients as `resources/list_changed`. A failed fetch keeps the last
//! good checkout live, and a restart serves the cached checkout before the
//! first fetch finishes, so a git host outage never removes skills.
//!
//! Without a configured `path`, a checkout is searched for every folder that
//! commonly holds skills; see [`super::discovery`]. All of them are scanned, and
//! a skill found in several folders is served once, from the first of them.
//!
//! Sources share the first-party limits with the operator's skills, active
//! Artifacts, and each other, and are admitted in configured order. One that
//! does not fit is refused whole: a new commit that breaks a limit is not
//! published and the source stays on its previous commit; a commit that no
//! longer fits because something before it grew serves nothing until it fits
//! again. Either way the reason is in the source's `last_error`. Folders found
//! besides a source's main ones are admitted after every source's main folders
//! and are left out one by one.
//!
//! Credentials come from the host's git configuration (credential helpers, SSH
//! agent). Git never prompts, never runs hooks, and never uses the `ext`
//! remote helper. Logged errors have userinfo stripped from URLs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use labby_runtime::skills::{SKILL_MD_FILE, first_party_skill_uri};
use serde::Serialize;

use crate::chat_library::{self, PluginNames, SourceAgent};
use crate::config::skill_sources::{GitSkillSourceConfig, SkillsPreferences};
use crate::plugin_layout::{confined, read_capped, real_dir, remote_plugins};
use crate::plugin_servers::{self, KeepError, PluginServer};

use super::discovery::{skill_dirs, skill_folders};
use super::local::SkillRoot;
use super::registry::{FirstPartyGenerationManager, first_party_generation_manager};

/// Directory under `$LABBY_HOME` that holds every source's cache.
const SOURCES_DIR: &str = "skill-sources";
/// Longest one git command may run before it is killed.
const GIT_TIMEOUT: Duration = Duration::from_secs(180);
/// Longest error text kept from git's stderr.
const MAX_ERROR_CHARS: usize = 400;

/// Where one source's cache lives.
#[derive(Debug, Clone)]
struct Layout {
    dir: PathBuf,
}

impl Layout {
    fn new(home: &Path, name: &str) -> Self {
        Self {
            dir: home.join(SOURCES_DIR).join(name),
        }
    }
    fn repo(&self) -> PathBuf {
        self.dir.join("repo.git")
    }
    fn checkouts(&self) -> PathBuf {
        self.dir.join("checkouts")
    }
    fn current(&self) -> PathBuf {
        self.dir.join("current")
    }
}

/// The live checkout recorded in `current`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Current {
    commit: String,
    /// SHA-256 of the url, never the url itself: a url may carry a token.
    url: String,
    git_ref: String,
}

/// The form of a source url stored in `current`.
fn url_key(url: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(url.trim().as_bytes()))
}

impl Current {
    fn encode(&self) -> String {
        format!("{}\n{}\n{}\n", self.commit, self.url, self.git_ref)
    }

    fn decode(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let commit = lines.next()?.trim().to_string();
        if commit.len() < 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            commit,
            url: lines.next()?.to_string(),
            git_ref: lines.next().unwrap_or_default().to_string(),
        })
    }
}

fn ref_key(source: &GitSkillSourceConfig) -> String {
    source.git_ref.clone().unwrap_or_default()
}

fn read_current(layout: &Layout) -> Option<Current> {
    Current::decode(&std::fs::read_to_string(layout.current()).ok()?)
}

/// The folders scanned for a source's skills, in order of preference, if it has
/// a usable checkout fetched from its currently configured url and ref.
fn cached_folders(home: &Path, source: &GitSkillSourceConfig) -> Option<Vec<SkillRoot>> {
    let current = read_current(&Layout::new(home, &source.name))?;
    checkout_folders(home, source, &current)
}

/// Like [`cached_folders`], for the fetched checkout `current` names.
fn checkout_folders(
    home: &Path,
    source: &GitSkillSourceConfig,
    current: &Current,
) -> Option<Vec<SkillRoot>> {
    let layout = Layout::new(home, &source.name);
    if current.url != url_key(&source.url) || current.git_ref != ref_key(source) {
        return None;
    }
    let checkout = used_folder(&layout.checkouts().join(&current.commit), source)?;
    let mut roots = skill_folders(&checkout, &source.name, source.path.as_deref())?;
    for root in &mut roots {
        root.off = source.disabled_skills.clone();
        if let Some(wanted) = &source.only_skills {
            root.only = Some(match &root.only {
                Some(offered) => offered.intersection(wanted).cloned().collect(),
                None => wanted.clone(),
            });
        }
    }
    Some(roots)
}

/// The part of a checkout that the source uses.
fn used_folder(checkout: &Path, source: &GitSkillSourceConfig) -> Option<PathBuf> {
    if !real_dir(checkout) {
        return None;
    }
    confined(checkout, source.root.as_deref().unwrap_or_default())
}

/// Why a fetched commit of `source` has no folder to scan.
fn missing_path(source: &GitSkillSourceConfig, commit: &str) -> String {
    let parts = [source.root.as_deref(), source.path.as_deref()];
    let folder = parts
        .into_iter()
        .flatten()
        .map(|part| part.trim_matches('/'));
    let folder: Vec<_> = folder.filter(|part| !part.is_empty()).collect();
    format!(
        "commit {commit} has no folder `{}`, the configured path",
        folder.join("/")
    )
}

/// The live checkout of a source, whether or not it holds skills.
fn live_checkout(home: &Path, source: &GitSkillSourceConfig) -> Option<PathBuf> {
    let layout = Layout::new(home, &source.name);
    let current = read_current(&layout)?;
    if current.url != url_key(&source.url) || current.git_ref != ref_key(source) {
        return None;
    }
    used_folder(&layout.checkouts().join(&current.commit), source)
}

/// A source's folders, split into the skills it exposes and, as further
/// folders, the rest, which only Code Mode finds.
fn split_exposed(
    checkout: &Path,
    source: &GitSkillSourceConfig,
    roots: Vec<SkillRoot>,
) -> Vec<SkillRoot> {
    let Some(patterns) = source.expose_skills.as_deref() else {
        return roots;
    };
    let plugins = PluginNames::of_checkout(checkout, &source.name);
    let mut split = Vec::new();
    let mut unlisted = Vec::new();
    for mut root in roots {
        let plugin = plugins.of(&root.folder);
        let (exposed, rest): (BTreeSet<_>, BTreeSet<_>) = offered_skills(&root)
            .into_iter()
            .partition(|name| chat_library::picks(patterns, plugin, name));
        if !rest.is_empty() {
            unlisted.push(SkillRoot {
                only: Some(rest),
                unlisted: true,
                ..root.clone()
            });
        }
        root.only = Some(exposed);
        split.push(root);
    }
    split.append(&mut unlisted);
    split
}

/// The folders of the checkout `current` names, as the loader takes them.
fn exposed_folders(
    home: &Path,
    source: &GitSkillSourceConfig,
    current: &Current,
) -> Option<Vec<SkillRoot>> {
    let roots = checkout_folders(home, source, current)?;
    let checkouts = Layout::new(home, &source.name).checkouts();
    let checkout = used_folder(&checkouts.join(&current.commit), source)?;
    Some(split_exposed(&checkout, source, roots))
}

/// The order the loader reads folders in: every source's main folders, then
/// every source's extra ones. What a repository keeps outside `skills/` never
/// takes a name or room from another source's main folders.
fn load_order(sources: impl IntoIterator<Item = Vec<SkillRoot>>) -> Vec<SkillRoot> {
    let mut roots: Vec<_> = sources.into_iter().flatten().collect();
    // Stable, so each group keeps the order of the sources.
    roots.sort_by_key(load_rank);
    roots
}

fn load_rank(root: &SkillRoot) -> (bool, bool) {
    (root.unlisted, root.extra)
}

/// [`exposed_folders`] of the live checkout.
fn cached_exposed(home: &Path, source: &GitSkillSourceConfig) -> Option<Vec<SkillRoot>> {
    let current = read_current(&Layout::new(home, &source.name))?;
    exposed_folders(home, source, &current)
}

/// Roots for every configured source with a usable checkout, in load order.
fn cached_roots(home: &Path, prefs: &SkillsPreferences) -> Vec<SkillRoot> {
    load_order(
        prefs
            .sources
            .iter()
            .filter_map(|source| cached_exposed(home, source)),
    )
}

/// Result of one sync.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SyncOutcome {
    /// A new commit has a checkout, but `current` does not name it yet.
    Updated(Current),
    /// The remote still points at the live commit.
    Unchanged,
}

/// Strip `user:password@` from anything URL-shaped before it is logged.
pub(crate) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        let (head, tail) = rest.split_at(index + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str("***@");
                out.push_str(&authority[at + 1..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Where a fetch may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Wherever git is sent: a person named the repository.
    Any,
    /// Only a host at the addresses it was checked at, written as curl takes it.
    Only(String),
}

impl Reach {
    /// Only what `url` was found at, when a stranger named it.
    pub(crate) fn only(url: &str, found: &[std::net::SocketAddr]) -> Self {
        let url = url::Url::parse(url).ok();
        let host = url.as_ref().and_then(url::Url::host_str);
        let port = found.first().map_or(443, std::net::SocketAddr::port);
        let ips = found.iter().map(|at| match at.ip() {
            std::net::IpAddr::V4(ip) => ip.to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
        });
        let ips = ips.collect::<Vec<_>>().join(",");
        Self::Only(format!("{}:{port}:{ips}", host.unwrap_or_default()))
    }

    /// The git options that hold a fetch to it: no other protocol, no
    /// redirection, and no second look at the name.
    fn limits(&self) -> Vec<String> {
        let Self::Only(at) = self else {
            return Vec::new();
        };
        [
            "protocol.allow=never".to_string(),
            "protocol.https.allow=always".to_string(),
            "http.followRedirects=false".to_string(),
            format!("http.curloptResolve={at}"),
        ]
        .into_iter()
        .flat_map(|option| ["-c".to_string(), option])
        .collect()
    }
}

/// Run git with prompts, hooks, and the `ext` helper disabled.
async fn git(args: &[&std::ffi::OsStr]) -> Result<String, String> {
    git_with_index(args, None).await
}

/// Like [`git`], with `GIT_INDEX_FILE` pointed at `index` when given.
async fn git_with_index(args: &[&std::ffi::OsStr], index: Option<&Path>) -> Result<String, String> {
    #[cfg(windows)]
    const NO_HOOKS: &str = "core.hooksPath=NUL";
    #[cfg(not(windows))]
    const NO_HOOKS: &str = "core.hooksPath=/dev/null";
    let mut command = tokio::process::Command::new("git");
    command
        .args(["-c", NO_HOOKS, "-c", "protocol.ext.allow=never"])
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "advice.detachedHead=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        // Never wait on an SSH passphrase or host-key prompt.
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    let output = tokio::time::timeout(GIT_TIMEOUT, command.output())
        .await
        .map_err(|_| format!("git timed out after {}s", GIT_TIMEOUT.as_secs()))?
        .map_err(|error| format!("could not run git: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message: String = redact(stderr.trim())
        .chars()
        .take(MAX_ERROR_CHARS)
        .collect();
    Err(if message.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        message
    })
}

fn os(value: &impl AsRef<std::ffi::OsStr>) -> &std::ffi::OsStr {
    value.as_ref()
}

/// Fetch one source's newest commit into a checkout. The caller publishes it
/// and then records it as `current`.
async fn fetch_source(
    home: &Path,
    source: &GitSkillSourceConfig,
    reach: &Reach,
) -> Result<SyncOutcome, String> {
    let layout = Layout::new(home, &source.name);
    let repo = layout.repo();
    tokio::fs::create_dir_all(layout.checkouts())
        .await
        .map_err(|error| format!("cannot create the source cache: {error}"))?;
    if let Some(cache) = layout.dir.parent() {
        restrict_to_owner(cache).await;
    }
    restrict_to_owner(&layout.dir).await;
    if !repo.join("HEAD").is_file() {
        let _ignored = tokio::fs::remove_dir_all(&repo).await;
        git(&[os(&"init"), os(&"--bare"), os(&"--quiet"), repo.as_os_str()]).await?;
    }
    // Every git command on this repository runs under the source's sync gate,
    // so a lock file here can only be left by a fetch that was killed (an
    // aborted sync or a timeout). Clear them so the next fetch can proceed.
    clear_stale_locks(&repo).await;
    let git_dir = {
        let mut arg = std::ffi::OsString::from("--git-dir=");
        arg.push(&repo);
        arg
    };
    let url = source.url.trim();
    let wanted = source.git_ref.as_deref().unwrap_or("HEAD");
    let limits = reach.limits();
    let mut fetch: Vec<&std::ffi::OsStr> = limits.iter().map(os).collect();
    fetch.extend([
        &*git_dir,
        os(&"fetch"),
        os(&"--quiet"),
        os(&"--no-tags"),
        os(&"--no-recurse-submodules"),
        os(&"--depth=1"),
        os(&"--force"),
        os(&"--"),
        os(&url),
        os(&wanted),
    ]);
    git(&fetch).await?;
    // `^{commit}` is git revision syntax, not a format argument.
    let peel = concat!("FETCH_HEAD^", "{commit}");
    let commit = git(&[
        &git_dir,
        os(&"rev-parse"),
        os(&"--verify"),
        os(&"--end-of-options"),
        os(&peel),
    ])
    .await?;
    if commit.len() < 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("git returned an unexpected commit id".to_string());
    }
    let record = Current {
        commit: commit.clone(),
        url: url_key(url),
        git_ref: ref_key(source),
    };
    let checkout = layout.checkouts().join(&commit);
    let previous = read_current(&layout);
    if previous.as_ref() == Some(&record) && checkout.is_dir() {
        return Ok(SyncOutcome::Unchanged);
    }

    // An empty tree has nothing to extract, and `checkout -- .` refuses it.
    let empty = git(&[&git_dir, os(&"ls-tree"), os(&commit)])
        .await?
        .is_empty();
    if !checkout.is_dir() && empty {
        tokio::fs::create_dir_all(&checkout)
            .await
            .map_err(|error| format!("cannot create a checkout: {error}"))?;
    }
    if !checkout.is_dir() {
        let staging = layout
            .checkouts()
            .join(format!(".staging-{commit}-{}", std::process::id()));
        let _ignored = tokio::fs::remove_dir_all(&staging).await;
        tokio::fs::create_dir_all(&staging)
            .await
            .map_err(|error| format!("cannot create a checkout: {error}"))?;
        let work_tree = {
            let mut arg = std::ffi::OsString::from("--work-tree=");
            arg.push(&staging);
            arg
        };
        // A throwaway index per extraction: a killed or timed-out checkout
        // can leave `index.lock` behind, and a shared index would then block
        // every later sync.
        let index = layout
            .dir
            .join(format!(".index-{commit}-{}", std::process::id()));
        let index_lock = index.with_extension("lock");
        let _ignored = tokio::fs::remove_file(&index).await;
        let _ignored = tokio::fs::remove_file(&index_lock).await;
        let extracted = git_with_index(
            &[
                &git_dir,
                &work_tree,
                os(&"checkout"),
                os(&"--quiet"),
                os(&"--force"),
                os(&commit),
                os(&"--"),
                os(&"."),
            ],
            Some(&index),
        )
        .await;
        let _ignored = tokio::fs::remove_file(&index).await;
        let _ignored = tokio::fs::remove_file(&index_lock).await;
        if let Err(error) = extracted {
            let _ignored = tokio::fs::remove_dir_all(&staging).await;
            return Err(error);
        }
        if let Err(error) = tokio::fs::rename(&staging, &checkout).await {
            let _ignored = tokio::fs::remove_dir_all(&staging).await;
            if !checkout.is_dir() {
                return Err(format!("cannot place the checkout: {error}"));
            }
        }
    }

    prune_checkouts(
        &layout,
        &commit,
        previous.as_ref().map(|p| p.commit.as_str()),
    )
    .await;
    Ok(SyncOutcome::Updated(record))
}

/// Remove `*.lock` files at the top of a bare repository.
async fn clear_stale_locks(repo: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(repo).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "lock") {
            tracing::debug!(
                subsystem = "skills",
                action = "skills.git_sync",
                lock = %path.display(),
                "removing a lock left by an interrupted git command"
            );
            let _ignored = tokio::fs::remove_file(&path).await;
        }
    }
}

/// Keep the source cache private to the service user: checkouts can hold
/// files from private repositories.
async fn restrict_to_owner(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(error) =
            tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await
        {
            tracing::debug!(
                subsystem = "skills",
                action = "skills.git_sync",
                error = %error,
                "could not restrict the skill source cache to its owner"
            );
        }
    }
    #[cfg(not(unix))]
    let _unused = dir;
}

/// Point `current` at a checkout atomically.
async fn write_current(layout: &Layout, record: &Current) -> Result<(), String> {
    let temp = layout.dir.join(format!(".current-{}", std::process::id()));
    tokio::fs::write(&temp, record.encode())
        .await
        .map_err(|error| format!("cannot record the checkout: {error}"))?;
    tokio::fs::rename(&temp, layout.current())
        .await
        .map_err(|error| format!("cannot record the checkout: {error}"))
}

/// Remove every checkout except the newest one and the one served before it.
async fn prune_checkouts(layout: &Layout, live: &str, previous: Option<&str>) {
    let Ok(mut entries) = tokio::fs::read_dir(layout.checkouts()).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == live || Some(name.as_ref()) == previous {
            continue;
        }
        if let Err(error) = tokio::fs::remove_dir_all(entry.path()).await {
            tracing::debug!(
                subsystem = "skills",
                action = "skills.git_sync",
                error = %error,
                "could not remove an old skill source checkout"
            );
        }
    }
}

/// Names of directories under the sources cache that look like a source cache.
fn cache_names(home: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(home.join(SOURCES_DIR)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let path = entry.path();
            path.join("repo.git").is_dir() || path.join("checkouts").is_dir()
        })
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect()
}

/// Remove one source's cache.
fn remove_cache(home: &Path, name: &str) {
    match std::fs::remove_dir_all(home.join(SOURCES_DIR).join(name)) {
        Ok(()) => tracing::info!(
            subsystem = "skills",
            action = "skills.git_sync",
            source = %name,
            "removed the cache of a skill source that is no longer configured"
        ),
        Err(error) => tracing::warn!(
            subsystem = "skills",
            action = "skills.git_sync",
            source = %name,
            error = %error,
            "could not remove the cache of an unconfigured skill source"
        ),
    }
}

/// Remove caches of sources no longer configured. Only directories that look
/// like a source cache are touched. Used at startup, before any sync runs.
fn prune_unconfigured(home: &Path, prefs: &SkillsPreferences) {
    for name in cache_names(home) {
        if !prefs.sources.iter().any(|source| source.name == name) {
            remove_cache(home, &name);
        }
    }
}

/// Live sync state of one source, as reported to operators.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SourceStatus {
    pub(crate) name: String,
    /// The configured url with any `user:password@` removed.
    pub(crate) url: String,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub(crate) git_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    pub(crate) interval_secs: u64,
    /// Commit in use, if any. Its skills are not served while the whole source
    /// is refused; `last_error` then says why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) commit: Option<String>,
    /// Folders of the checkout that hold skills, in order of preference.
    pub(crate) folders: Vec<SourceFolder>,
    /// Skills in the served checkout, with whether each one is served.
    pub(crate) skills: Vec<SourceSkill>,
    /// Subagents in the served checkout, with whether chats get each one.
    pub(crate) agents: Vec<SourceAgent>,
    /// What the source exposes: every skill when there is no list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) expose_skills: Option<Vec<String>>,
    pub(crate) expose_agents: Vec<String>,
    /// The only skills used, when the source is not used whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) only_skills: Option<BTreeSet<String>>,
    /// Plugins that its marketplace lists from other repositories. Each can be
    /// added as a source of its own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) remote_plugins: Vec<ListedPlugin>,
    /// MCP servers of its plugins. None runs until `gateway.add` adds it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) servers: Vec<PluginServer>,
    pub(crate) syncing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_attempt_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_success_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
}

/// One plugin of a marketplace that is in another repository, with what
/// `skill_sources.add` takes for it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ListedPlugin {
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) category: Option<String>,
    pub(crate) url: String,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub(crate) git_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) root: Option<String>,
    /// The source that already has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) added_as: Option<String>,
}

/// Two spellings of one repository are the same here.
pub(crate) fn repository(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url).to_ascii_lowercase();
    // The ways of git over ssh, as the address of its page.
    if let Some(rest) = url.strip_prefix("ssh://git@") {
        return format!("https://{rest}");
    }
    match url
        .strip_prefix("git@")
        .and_then(|rest| rest.split_once(':'))
    {
        Some((host, path)) => format!("https://{host}/{path}"),
        None => url,
    }
}

/// The plugins that the marketplace in `checkout` lists from other repositories.
fn listed_plugins(checkout: &Path, configured: &[GitSkillSourceConfig]) -> Vec<ListedPlugin> {
    let plugins = remote_plugins(checkout).into_iter();
    let listed = plugins.map(|plugin| {
        let root = (!plugin.root.is_empty()).then_some(plugin.root);
        let same = |source: &&GitSkillSourceConfig| {
            let used = source.root.as_deref().map(|root| root.trim_matches('/'));
            repository(&source.url) == repository(&plugin.url)
                && used.is_none_or(|used| Some(used) == root.as_deref())
        };
        ListedPlugin {
            added_as: configured
                .iter()
                .find(same)
                .map(|source| source.name.clone()),
            name: plugin.name,
            description: plugin.description,
            category: plugin.category,
            url: plugin.url,
            git_ref: plugin.git_ref,
            root,
        }
    });
    listed.collect()
}

/// One folder of a source's checkout that holds skills.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SourceFolder {
    /// Path in the repository; `.` is its top level.
    pub(crate) path: String,
    /// Skills in this folder, including copies of ones in earlier folders.
    pub(crate) skills: usize,
    /// Why nothing of this folder is served, if it was left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// Another copy of a skill, in a folder that comes later or is not usable.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SkillCopy {
    pub(crate) folder: String,
    /// The plugin that folder is in.
    pub(crate) plugin: String,
    /// Whether its `SKILL.md` is byte for byte the one in use. A copy built for
    /// another tool usually differs, and so does a different skill.
    pub(crate) same_skill_md: bool,
    /// Its description, when that differs from the one in use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// Why it could not be served, when it was tried.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// One skill in a source's checkout.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SourceSkill {
    pub(crate) name: String,
    /// The folder this copy is in; `.` is the top level of the repository.
    pub(crate) folder: String,
    /// The plugin it is in. A repository that is none has its source's name.
    pub(crate) plugin: String,
    /// Frontmatter `description`, when `SKILL.md` parses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// `skill://` URI clients load it by.
    pub(crate) uri: String,
    /// Whether the skill is turned on. While it is off, Labby does not serve it.
    pub(crate) agent_access: bool,
    /// `served`, `off` (turned off, so no agent gets it), `unlisted` (not in
    /// `expose_skills`, so only Code Mode finds it), `shadowed` (an earlier root
    /// has the same name), or `invalid` (not served, for the given reason).
    pub(crate) status: &'static str,
    /// Whether `expose_skills` picks it. A skill that is shadowed or invalid is
    /// not listed either way.
    pub(crate) exposed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    /// Copies in other folders of the same source, which are not used.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) copies: Vec<SkillCopy>,
}

/// Largest `SKILL.md` read for a listing or a read.
const MAX_SKILL_MD_BYTES: u64 = labby_runtime::skills::limits::MAX_SKILL_RESOURCE_BYTES as u64;

/// The `SKILL.md` of one skill folder.
pub(crate) fn read_skill_md(dir: &Path) -> Option<String> {
    read_capped(&dir.join(SKILL_MD_FILE), MAX_SKILL_MD_BYTES)
}

pub(crate) fn description_of(skill_md: &str) -> Option<String> {
    labby_runtime::skills::parse_skill_md_frontmatter(skill_md)
        .ok()?
        .get("description")?
        .as_str()
        .map(str::to_string)
}

/// Why the current generation left out a whole source, if it did.
fn source_refusal<'a>(
    source: &str,
    rejected: &'a [super::local::LocalSkillRejection],
) -> Option<&'a str> {
    let key = super::local::source_rejection_key(source);
    rejected
        .iter()
        .find(|rejection| rejection.skill == key && rejection.folder.is_none())
        .map(|rejection| rejection.reason.as_str())
}

/// Why the current generation left out one folder of a source, or what the source
/// does not expose of it, if it did.
fn folder_refusal<'a>(
    source: &str,
    folder: &str,
    unlisted: bool,
    rejected: &'a [super::local::LocalSkillRejection],
) -> Option<&'a str> {
    let key = if unlisted {
        super::local::unlisted_rejection_key(source)
    } else {
        super::local::source_rejection_key(source)
    };
    rejected
        .iter()
        .find(|rejection| rejection.skill == key && rejection.folder.as_deref() == Some(folder))
        .map(|rejection| rejection.reason.as_str())
}

/// What the live generation says about source skills.
struct Live<'a> {
    rejected: &'a [super::local::LocalSkillRejection],
    /// Manifest URIs that are served.
    uris: BTreeSet<&'a str>,
    /// The source each of them came from, by skill name. Copies in two sources
    /// share a URI, so the URI alone does not say whose copy is live.
    owners: &'a BTreeMap<String, String>,
    /// Why the generation lags the directories, if it does.
    stalled: Option<String>,
}

/// A copy that is not used.
struct Copied {
    folder: String,
    plugin: String,
    dir: PathBuf,
    /// Why it could not be served, if it was tried.
    reason: Option<String>,
}

/// The copies of one skill name in a source, while its folders are walked.
struct Listed {
    skill: SourceSkill,
    dir: PathBuf,
    copies: Vec<Copied>,
}

impl Listed {
    fn finish(self) -> SourceSkill {
        let chosen = read_skill_md(&self.dir);
        let mut skill = self.skill;
        skill.copies = self
            .copies
            .into_iter()
            .map(|copy| {
                let skill_md = read_skill_md(&copy.dir);
                let reason = copy.reason;
                SkillCopy {
                    folder: copy.folder,
                    plugin: copy.plugin,
                    same_skill_md: skill_md.is_some() && skill_md == chosen,
                    description: skill_md
                        .as_deref()
                        .and_then(description_of)
                        .filter(|description| Some(description) != skill.description.as_ref()),
                    reason: reason.filter(|reason| Some(reason) != skill.reason.as_ref()),
                }
            })
            .collect();
        skill
    }
}

/// Whether, and why, the skill `name` in one folder of `source` is served.
fn skill_status(
    source: &str,
    root: &SkillRoot,
    name: &str,
    uri: &str,
    taken: &BTreeSet<String>,
    live: &Live<'_>,
) -> (&'static str, Option<String>) {
    // Copies in two sources share a URI, so it does not say whose copy is live.
    let is_live =
        live.uris.contains(uri) && live.owners.get(name).is_some_and(|owner| owner == source);
    if root.off.contains(name) {
        // Off frees the name for another source. While the generation is stuck,
        // the skill may still be in it and hold the name.
        return match &live.stalled {
            Some(reason) if is_live && !taken.contains(name) => (
                "served",
                Some(format!("turned off, but still served: {reason}")),
            ),
            _ => ("off", None),
        };
    }
    if taken.contains(name) {
        return (
            "shadowed",
            Some("a skill with the same name is already served by Labby, the skills directory, or another source".into()),
        );
    }
    let invalid = live
        .rejected
        .iter()
        .find(|rejection| {
            // Only this folder's own rejection, or an active Artifact of the
            // same name, makes this copy invalid; another root's invalid copy
            // of the name does not.
            rejection.skill == name
                && !rejection.reason.contains("earlier skill root")
                && match rejection.source.as_deref() {
                    Some(owner) => {
                        owner == source && rejection.folder.as_ref() == Some(&root.folder)
                    }
                    None => rejection.reason == "active_skill_collision",
                }
        })
        .map(|rejection| rejection.reason.as_str())
        .or_else(|| source_refusal(source, live.rejected))
        .or_else(|| folder_refusal(source, &root.folder, root.unlisted, live.rejected));
    if let Some(reason) = invalid {
        ("invalid", Some(reason.to_string()))
    } else if !is_live {
        let reason = live
            .stalled
            .clone()
            .unwrap_or_else(|| "not in the published skill set yet".into());
        ("invalid", Some(reason))
    } else {
        ("served", None)
    }
}

/// Add the skills of one folder to `listed`, marked against names already
/// served and the live generation. Adds the served names to `taken`.
///
/// Folders come in the order the loader reads them, and as there, a name takes
/// its first copy that is not invalid. Every other copy is kept in the list, so
/// a different skill that happens to share the name is never lost silently.
fn list_folder(
    source: &str,
    root: &SkillRoot,
    plugins: &PluginNames,
    listed: &mut Vec<Listed>,
    taken: &mut BTreeSet<String>,
    live: &Live<'_>,
) {
    let copied = |dir, reason| Copied {
        folder: root.folder.clone(),
        plugin: plugins.of(&root.folder).to_string(),
        dir,
        reason,
    };
    for name in offered_skills(root) {
        let dir = root.path.join(&name);
        let known = listed.iter().position(|item| item.skill.name == name);
        if let Some(known) = known
            && listed[known].skill.status != "invalid"
        {
            listed[known].copies.push(copied(dir, None));
            continue;
        }
        let uri = first_party_skill_uri(&name, SKILL_MD_FILE);
        let (status, reason) = skill_status(source, root, &name, &uri, taken, live);
        if let Some(known) = known
            && status == "invalid"
        {
            listed[known].copies.push(copied(dir, reason));
            continue;
        }
        let mut status = status;
        if status == "served" {
            taken.insert(name.clone());
            if root.unlisted {
                status = "unlisted";
            }
        }
        let off = root.off.contains(&name);
        let skill = SourceSkill {
            description: read_skill_md(&dir).as_deref().and_then(description_of),
            uri,
            name,
            folder: root.folder.clone(),
            plugin: plugins.of(&root.folder).to_string(),
            status,
            exposed: !root.unlisted,
            agent_access: !off,
            reason,
            copies: Vec::new(),
        };
        match known {
            // This copy is used in place of the invalid one before it.
            Some(known) => {
                let item = &mut listed[known];
                let before = std::mem::replace(&mut item.skill, skill);
                let before_dir = std::mem::replace(&mut item.dir, dir);
                item.copies.insert(
                    0,
                    Copied {
                        folder: before.folder,
                        plugin: before.plugin,
                        dir: before_dir,
                        reason: before.reason,
                    },
                );
            }
            None => listed.push(Listed {
                skill,
                dir,
                copies: Vec::new(),
            }),
        }
    }
}

/// Names of the skill folders `root` offers, sorted.
fn offered_skills(root: &SkillRoot) -> Vec<String> {
    let mut names = skill_dirs(&root.path);
    names.retain(|name| root.offers(name));
    names
}

/// One skill's `SKILL.md` and file list, read from the served checkout.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SkillReadout {
    pub(crate) source: String,
    pub(crate) skill: SourceSkill,
    /// Paths relative to the skill folder, sorted; at most 256.
    pub(crate) files: Vec<String>,
    pub(crate) skill_md: String,
}

/// Files under `dir`, relative and sorted, skipping symlinks.
pub(crate) fn skill_files(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if out.len() >= 256 {
                return;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                walk(base, &path, out);
            } else if meta.is_file()
                && let Ok(relative) = path.strip_prefix(base)
            {
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// A source's last sync error together with the reason none of it is served.
fn with_refusal(last_error: Option<String>, refusal: Option<&str>) -> Option<String> {
    match (last_error, refusal) {
        (Some(error), Some(refusal)) => Some(format!("{error}; {refusal}")),
        (error, refusal) => error.or_else(|| refusal.map(str::to_string)),
    }
}

/// Times and errors of the most recent syncs, by source name.
#[derive(Debug, Default, Clone)]
struct SyncState {
    syncing: bool,
    last_attempt_at: Option<String>,
    last_success_at: Option<String>,
    last_error: Option<String>,
}

/// One running source: its configuration and sync loop.
struct Running {
    config: GitSkillSourceConfig,
    task: tokio::task::JoinHandle<()>,
}

/// Process-wide sync runtime, set once at startup.
struct Runtime {
    home: PathBuf,
    manager: &'static FirstPartyGenerationManager,
    on_change: Arc<dyn Fn() + Send + Sync>,
    /// Configured sources in precedence order, with their loops.
    sources: Mutex<Vec<Running>>,
    state: Mutex<BTreeMap<String, SyncState>>,
    /// One sync per source name at a time, whether scheduled or requested.
    /// Kept across edits of a source, so a request still running against
    /// the old configuration finishes before the new one starts writing the
    /// same cache.
    gates: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Serializes collecting and installing source roots across sources.
    publish: tokio::sync::Mutex<()>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn now() -> String {
    jiff::Timestamp::now().to_string()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Runtime {
    fn update(&self, name: &str, apply: impl FnOnce(&mut SyncState)) {
        apply(lock(&self.state).entry(name.to_string()).or_default());
    }

    fn prefs(&self) -> SkillsPreferences {
        SkillsPreferences {
            sources: lock(&self.sources)
                .iter()
                .map(|running| running.config.clone())
                .collect(),
        }
    }

    fn lookup(&self, name: &str) -> Option<GitSkillSourceConfig> {
        lock(&self.sources)
            .iter()
            .find(|running| running.config.name == name)
            .map(|running| running.config.clone())
    }

    fn gate(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(lock(&self.gates).entry(name.to_string()).or_default())
    }

    fn status(
        &self,
        source: &GitSkillSourceConfig,
        folders: Vec<SourceFolder>,
        skills: Vec<SourceSkill>,
        refusal: Option<&str>,
    ) -> SourceStatus {
        let state = lock(&self.state)
            .get(&source.name)
            .cloned()
            .unwrap_or_default();
        let commit = read_current(&Layout::new(&self.home, &source.name))
            .filter(|current| {
                current.url == url_key(&source.url) && current.git_ref == ref_key(source)
            })
            .map(|current| current.commit);
        let checkout = live_checkout(&self.home, source);
        SourceStatus {
            name: source.name.clone(),
            url: redact(source.url.trim()),
            git_ref: source.git_ref.clone(),
            root: source.root.clone(),
            path: source.path.clone(),
            interval_secs: source.interval_secs(),
            commit,
            folders,
            skills,
            agents: chat_library::current().agents_of(&source.name),
            expose_skills: source.expose_skills.clone(),
            expose_agents: source.expose_agents.clone().unwrap_or_default(),
            only_skills: source.only_skills.clone(),
            remote_plugins: checkout.as_deref().map_or_else(Vec::new, |checkout| {
                listed_plugins(checkout, &self.prefs().sources)
            }),
            servers: checkout.as_deref().map_or_else(Vec::new, |checkout| {
                plugin_servers::servers(&self.home, checkout, &source.name)
            }),
            syncing: state.syncing,
            last_attempt_at: state.last_attempt_at,
            last_success_at: state.last_success_at,
            last_error: with_refusal(state.last_error, refusal),
        }
    }

    /// Status of every source, in precedence order, with each skill marked
    /// served, shadowed, or invalid against the live generation.
    fn statuses(&self) -> Vec<SourceStatus> {
        let generation = self.manager.generation();
        let owners = self.manager.skill_sources();
        let rejected = &generation.rejected;
        let live = Live {
            owners: &owners,
            rejected,
            uris: generation
                .providers
                .discover()
                .iter()
                .map(|entry| entry.descriptor().id.source_id())
                .collect(),
            stalled: self.manager.stalled().map(|reason| {
                format!(
                    "not served: no skill change is applied until the operator's own skills fit ({reason})"
                )
            }),
        };
        // Operator skills take precedence only when they were admitted: an
        // invalid operator copy leaves the name free for a source.
        let mut taken = skill_dirs(&self.home.join("skills"))
            .into_iter()
            .filter(|name| {
                !rejected.iter().any(|rejection| {
                    rejection.source.is_none()
                        && rejection.skill == *name
                        && rejection.reason != "active_skill_collision"
                })
            })
            .collect::<BTreeSet<_>>();
        // Bundled skills are always served first.
        taken.extend(
            super::EMBEDDED_FILES
                .iter()
                .map(|(name, _, _)| (*name).to_string()),
        );
        let prefs = self.prefs();
        let mut sources = prefs
            .sources
            .iter()
            .map(|source| {
                let folders = cached_folders(&self.home, source).unwrap_or_default();
                (source, folders, Vec::new())
            })
            .collect::<Vec<_>>();
        // The order of `load_order`, with the place of each folder's source.
        let mut roots = Vec::new();
        for (at, (source, folders, _)) in sources.iter().enumerate() {
            let Some(checkout) = live_checkout(&self.home, source) else {
                continue;
            };
            let plugins = Arc::new(PluginNames::of_checkout(&checkout, &source.name));
            let split = split_exposed(&checkout, source, folders.clone());
            roots.extend(
                split
                    .into_iter()
                    .map(|root| (at, Arc::clone(&plugins), root)),
            );
        }
        roots.sort_by_key(|(_, _, root)| load_rank(root));
        for (at, plugins, root) in &roots {
            let (source, _, listed) = &mut sources[*at];
            list_folder(&source.name, root, plugins, listed, &mut taken, &live);
        }
        sources
            .into_iter()
            .map(|(source, roots, listed)| {
                let mut skills = listed.into_iter().map(Listed::finish).collect::<Vec<_>>();
                skills.sort_by(|a, b| a.name.cmp(&b.name));
                let folders = roots
                    .iter()
                    .map(|root| SourceFolder {
                        path: root.folder.clone(),
                        skills: offered_skills(root).len(),
                        reason: folder_refusal(&source.name, &root.folder, false, rejected)
                            .map(str::to_string),
                    })
                    .filter(|folder| folder.skills > 0)
                    .collect();
                let held_back = live
                    .stalled
                    .as_deref()
                    .filter(|_| skills.iter().any(|skill| skill.reason == live.stalled));
                let refusal = source_refusal(&source.name, rejected).or(held_back);
                self.status(source, folders, skills, refusal)
            })
            .collect()
    }

    /// Point the skill registry at the current checkouts and rescan.
    /// Serialized, so a slower call never installs roots older than a faster one.
    async fn republish(&self) -> Result<(), String> {
        let _held = self.publish.lock().await;
        let (home, prefs) = (self.home.clone(), self.prefs());
        let manager = self.manager;
        let published = super::watch::publish(self.on_change.as_ref(), move || {
            let roots = cached_roots(&home, &prefs);
            manager.set_source_roots(roots);
            manager.rescan_local_skills()
        })
        .await;
        self.refresh_agents().await;
        published
    }

    /// Give chats the subagents of the current checkouts. Called while `publish`
    /// is held, so it never goes back to an older checkout.
    async fn refresh_agents(&self) {
        let (home, prefs) = (self.home.clone(), self.prefs());
        let refresh = move || refresh_agents(&home, &prefs);
        if let Err(error) = tokio::task::spawn_blocking(refresh).await {
            tracing::error!(
                subsystem = "skills",
                action = "skills.agents",
                error = %error,
                "could not read the subagents of the skill sources"
            );
        }
    }

    /// Like `republish`, with `source` on the fetched commit `record`, which
    /// becomes its current one. When the source is refused, nothing changes and
    /// the reason is returned. `current` is written only after publication, so
    /// neither another source's publication nor a restart uses a refused commit.
    async fn publish_update(
        &self,
        source: &GitSkillSourceConfig,
        record: &Current,
    ) -> Result<(), String> {
        let _held = self.publish.lock().await;
        if checkout_folders(&self.home, source, record).is_none() {
            return Err(missing_path(source, &record.commit));
        }
        let (home, prefs) = (self.home.clone(), self.prefs());
        let (updated, commit) = (source.clone(), record.clone());
        let manager = self.manager;
        super::watch::publish(self.on_change.as_ref(), move || {
            let roots = load_order(prefs.sources.iter().filter_map(|configured| {
                // A switch flipped during the fetch does not make this another
                // checkout; the folders take the switches as they are now.
                if configured.same_except_switches(&updated) {
                    exposed_folders(&home, configured, &commit)
                } else {
                    cached_exposed(&home, configured)
                }
            }));
            manager.publish_source_update(roots, &updated.name)
        })
        .await?;
        write_current(&Layout::new(&self.home, &source.name), record).await?;
        self.refresh_agents().await;
        Ok(())
    }

    /// Whether a rescan could bring back skills of the source `name`: it, or one
    /// of its folders, is left out of the live generation, or that generation is
    /// behind.
    fn held_back(&self, name: &str) -> bool {
        let keys = [
            super::local::source_rejection_key(name),
            super::local::unlisted_rejection_key(name),
        ];
        self.manager.stalled().is_some()
            || self
                .manager
                .generation()
                .rejected
                .iter()
                .any(|rejection| keys.contains(&rejection.skill))
    }

    /// Sync one source now, publish any change, and record the outcome.
    /// Returns `None` when the source was removed meanwhile.
    async fn sync(&self, name: &str) -> Option<Result<SyncOutcome, String>> {
        self.lookup(name)?;
        let gate = self.gate(name);
        let _held = gate.lock().await;
        // Re-read under the gate: the source may have been edited meanwhile.
        let source = self.lookup(name)?;
        self.update(name, |state| {
            state.syncing = true;
            state.last_attempt_at = Some(now());
        });
        let mut result = fetch_source(&self.home, &source, &Reach::Any).await;
        if !matches!(result, Ok(SyncOutcome::Updated(_))) && self.held_back(name) {
            // Room can appear without a file event, such as when an Artifact is
            // deactivated. The commit in use needs no git host, so a failed
            // fetch is no reason to wait. The outcome is in the source's status.
            let _reported = self.republish().await;
        }
        if let Ok(SyncOutcome::Updated(record)) = &result
            && let Err(reason) = self.publish_update(&source, record).await
        {
            // Nothing was published or recorded. Serve what `current` names,
            // which may fit by now even if it did not before.
            let _reported = self.republish().await;
            let kept = if cached_folders(&self.home, &source).is_some() {
                "the source stays on its previous commit"
            } else {
                "the source has no earlier commit to serve"
            };
            result = Err(format!(
                "commit {} was fetched but not published ({reason}); {kept}",
                record.commit
            ));
        }
        // The path can have changed without a new commit.
        if matches!(result, Ok(SyncOutcome::Unchanged))
            && let Some(current) = read_current(&Layout::new(&self.home, name))
            && checkout_folders(&self.home, &source, &current).is_none()
        {
            result = Err(missing_path(&source, &current.commit));
        }
        match &result {
            Ok(SyncOutcome::Updated(record)) => {
                tracing::info!(
                    subsystem = "skills",
                    action = "skills.git_sync",
                    source = %name,
                    commit = %record.commit,
                    "published a new commit of a git skill source"
                );
            }
            Ok(SyncOutcome::Unchanged) => {
                tracing::debug!(
                    subsystem = "skills",
                    action = "skills.git_sync",
                    source = %name,
                    "git skill source is up to date"
                );
            }
            Err(error) => {
                tracing::warn!(
                    subsystem = "skills",
                    action = "skills.git_sync",
                    source = %name,
                    error = %error,
                    "git skill source sync failed; it stays on its previous commit"
                );
            }
        }
        self.update(name, |state| {
            state.syncing = false;
            match &result {
                Ok(_) => {
                    state.last_success_at = state.last_attempt_at.clone();
                    state.last_error = None;
                }
                Err(error) => state.last_error = Some(error.clone()),
            }
        });
        Some(result)
    }

    /// Remove caches of sources that are not configured now. Each removal
    /// holds that name's sync gate and re-checks the live configuration, so a
    /// source added again meanwhile keeps its cache.
    async fn prune_removed(&self) {
        for name in cache_names(&self.home) {
            if self.lookup(&name).is_some() {
                continue;
            }
            let gate = self.gate(&name);
            let _held = gate.lock().await;
            if self.lookup(&name).is_some() {
                continue;
            }
            let home = self.home.clone();
            let _removed = tokio::task::spawn_blocking(move || remove_cache(&home, &name)).await;
        }
    }

    /// Start the sync loop of one source.
    fn start(&'static self, config: GitSkillSourceConfig) -> Running {
        let name = config.name.clone();
        let interval = Duration::from_secs(config.interval_secs());
        tracing::info!(
            subsystem = "skills",
            action = "skills.git_sync",
            source = %name,
            interval_secs = interval.as_secs(),
            "keeping a git skill source in sync"
        );
        let task = tokio::spawn(async move {
            loop {
                if self.sync(&name).await.is_none() {
                    return;
                }
                tokio::time::sleep(interval).await;
            }
        });
        Running { config, task }
    }

    /// Make the running sources match `prefs`: stop removed or edited ones,
    /// start new or edited ones, and keep unchanged ones running.
    fn apply(&'static self, prefs: &SkillsPreferences) -> bool {
        let mut sources = lock(&self.sources);
        let current = sources
            .iter()
            .map(|running| running.config.clone())
            .collect::<Vec<_>>();
        if current == prefs.sources {
            return false;
        }
        let mut previous = std::mem::take(&mut *sources)
            .into_iter()
            .map(|running| (running.config.name.clone(), running))
            .collect::<BTreeMap<_, _>>();
        for config in &prefs.sources {
            match previous.remove(&config.name) {
                // The loop looks its source up at every sync, so new switches
                // need no restart and no fetch.
                Some(mut running) if running.config.same_except_switches(config) => {
                    running.config = config.clone();
                    sources.push(running);
                }
                Some(running) => {
                    running.task.abort();
                    sources.push(self.start(config.clone()));
                }
                None => sources.push(self.start(config.clone())),
            }
        }
        drop(sources);
        let mut state = lock(&self.state);
        for (name, running) in previous {
            running.task.abort();
            state.remove(&name);
        }
        true
    }
}

/// Every configured source, in order. None while sync is not running.
pub(crate) fn configured() -> Vec<GitSkillSourceConfig> {
    RUNTIME
        .get()
        .map(|runtime| runtime.prefs().sources)
        .unwrap_or_default()
}

/// What `source` has now: its live checkout, from its `root` down.
pub(crate) fn live_files(source: &GitSkillSourceConfig) -> Option<PathBuf> {
    live_checkout(&RUNTIME.get()?.home, source)
}

/// Fetch `source` into a cache of its own under `home`, which no sync loop and
/// no skill scan knows, and give its checkout from its `root` down. One fetch of
/// a name at a time.
pub(crate) async fn fetch_apart(
    home: &Path,
    source: &GitSkillSourceConfig,
    reach: &Reach,
) -> Result<PathBuf, String> {
    if let SyncOutcome::Updated(record) = fetch_source(home, source, reach).await? {
        write_current(&Layout::new(home, &source.name), &record).await?;
    }
    fetched_apart(home, source).ok_or_else(|| "the repository has no such folder".to_string())
}

/// What [`fetch_apart`] fetched last.
pub(crate) fn fetched_apart(home: &Path, source: &GitSkillSourceConfig) -> Option<PathBuf> {
    live_checkout(home, source)
}

/// Where [`fetch_apart`] keeps `name` under `home`.
pub(crate) fn apart_dir(home: &Path, name: &str) -> PathBuf {
    Layout::new(home, name).dir
}

/// One skill folder of a checkout, used or not.
pub(crate) struct CheckoutSkill {
    pub(crate) name: String,
    /// The folder it is in; `.` is the top level.
    pub(crate) folder: String,
    pub(crate) dir: PathBuf,
}

/// Every skill folder in a checkout, in the order of preference.
pub(crate) fn skills_in(checkout: &Path, path: Option<&str>) -> Vec<CheckoutSkill> {
    let roots = skill_folders(checkout, "", path).unwrap_or_default();
    let skills = roots.iter().flat_map(|root| {
        offered_skills(root).into_iter().map(|name| CheckoutSkill {
            dir: root.path.join(&name),
            folder: root.folder.clone(),
            name,
        })
    });
    skills.collect()
}

/// Give chats the subagents that the live checkouts hold and `prefs` exposes.
fn refresh_agents(home: &Path, prefs: &SkillsPreferences) {
    let checkouts = prefs.sources.iter().filter_map(|source| {
        Some(chat_library::Checkout {
            source: source.name.clone(),
            dir: live_checkout(home, source)?,
            expose: source.expose_agents.clone().unwrap_or_default(),
        })
    });
    chat_library::refresh(home, checkouts.collect());
}

/// Status of every configured git skill source, in configured order. Read off the
/// async runtime: it goes through every checkout.
pub(crate) async fn statuses() -> Vec<SourceStatus> {
    let Some(runtime) = RUNTIME.get() else {
        return Vec::new();
    };
    let read = tokio::task::spawn_blocking(|| runtime.statuses()).await;
    read.unwrap_or_else(|error| {
        tracing::error!(
            subsystem = "skills",
            action = "skills.git_sync",
            error = %error,
            "could not read the status of the skill sources"
        );
        Vec::new()
    })
}

/// Copy what one MCP server of a source's plugin runs, as `files` names it, so
/// that an upstream can be made of it. Blocking.
pub(crate) fn keep_server(
    source: &str,
    plugin: &str,
    server: &str,
    files: Option<&str>,
) -> Result<(), KeepError> {
    let runtime = RUNTIME.get().ok_or(KeepError::NotFound)?;
    let config = runtime.lookup(source).ok_or(KeepError::NotFound)?;
    let checkout = live_checkout(&runtime.home, &config).ok_or(KeepError::NotFound)?;
    plugin_servers::keep_server(&runtime.home, &checkout, source, plugin, server, files)
}

/// Read one skill of one source from its served checkout.
pub(crate) fn read_skill(source: &str, skill: &str) -> Result<SkillReadout, SyncRequestError> {
    let runtime = RUNTIME.get().ok_or(SyncRequestError::NotRunning)?;
    let config = runtime
        .lookup(source)
        .ok_or_else(|| SyncRequestError::UnknownSource(source.to_string()))?;
    let missing = || SyncRequestError::UnknownSkill(skill.to_string());
    if skill.is_empty() || skill.starts_with('.') || skill.contains(['/', '\\']) {
        return Err(missing());
    }
    let listed = find_skill(source, skill)?;
    let dir = cached_folders(&runtime.home, &config)
        .into_iter()
        .flatten()
        .find(|root| root.folder == listed.folder)
        .map(|root| root.path.join(skill))
        .filter(|dir| real_dir(dir))
        .ok_or_else(missing)?;
    let skill_md = read_skill_md(&dir).ok_or_else(missing)?;
    Ok(SkillReadout {
        source: source.to_string(),
        skill: listed,
        files: skill_files(&dir),
        skill_md,
    })
}

/// One skill of one source, as [`statuses`] lists it.
pub(crate) fn find_skill(source: &str, skill: &str) -> Result<SourceSkill, SyncRequestError> {
    let runtime = RUNTIME.get().ok_or(SyncRequestError::NotRunning)?;
    runtime
        .statuses()
        .into_iter()
        .find(|status| status.name == source)
        .ok_or_else(|| SyncRequestError::UnknownSource(source.to_string()))?
        .skills
        .into_iter()
        .find(|item| item.name == skill)
        .ok_or_else(|| SyncRequestError::UnknownSkill(skill.to_string()))
}

/// Why an on-demand sync could not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SyncRequestError {
    /// No `[[skills.sources]]` entry has this name.
    UnknownSource(String),
    /// Git skill sources are not running in this process.
    NotRunning,
    /// The source's served checkout has no skill folder with this name.
    UnknownSkill(String),
}

/// Fetch one source, or every source, right now and return the new status.
/// A failed fetch is reported in the status, not as an error.
pub(crate) async fn sync_now(name: Option<&str>) -> Result<Vec<SourceStatus>, SyncRequestError> {
    let runtime = RUNTIME.get().ok_or(SyncRequestError::NotRunning)?;
    let selected = runtime
        .prefs()
        .sources
        .into_iter()
        .filter(|source| name.is_none_or(|name| source.name == name))
        .collect::<Vec<_>>();
    if let Some(name) = name
        && selected.is_empty()
    {
        return Err(SyncRequestError::UnknownSource(name.to_string()));
    }
    for source in &selected {
        let _reported = runtime.sync(&source.name).await;
    }
    let wanted = selected
        .iter()
        .map(|source| source.name.as_str())
        .collect::<Vec<_>>();
    Ok(statuses()
        .await
        .into_iter()
        .filter(|status| wanted.contains(&status.name.as_str()))
        .collect())
}

/// Apply a new `[skills]` configuration to the running process: start added
/// sources, stop removed ones, drop their caches, and republish. A no-op
/// when the sources did not change or sync is not running.
///
/// Republishing runs on its own; await the returned task to know that it is
/// done, and why it was refused if it was.
pub(crate) fn reconfigure(
    prefs: &SkillsPreferences,
) -> Option<tokio::task::JoinHandle<Result<(), String>>> {
    let runtime = RUNTIME.get()?;
    if !runtime.apply(prefs) {
        return None;
    }
    tracing::info!(
        subsystem = "skills",
        action = "skills.git_sync",
        sources = prefs.sources.len(),
        "applied a new set of git skill sources"
    );
    Some(tokio::spawn(async move {
        // Publish first: pruning can wait for a fetch that is still running,
        // and a skill that was turned off must not stay served meanwhile.
        let published = runtime.republish().await;
        runtime.prune_removed().await;
        published
    }))
}

/// Publish the sources as configured now and wait for it. Says why when the
/// change was refused and the previous skills stay live.
pub(crate) async fn publish_switches() -> Result<(), String> {
    match RUNTIME.get() {
        Some(runtime) => runtime.republish().await,
        None => Err("git skill sources run only in the Labby server".to_string()),
    }
}

/// Serve every source's cached checkout now, then keep each source in sync.
///
/// Call once at startup, after the skill generation manager exists and before
/// requests are served. Blocking: it scans the cached checkouts.
pub(crate) fn spawn(prefs: &SkillsPreferences, on_change: impl Fn() + Send + Sync + 'static) {
    let home = labby_runtime::lab_home();
    prune_unconfigured(&home, prefs);
    let manager = first_party_generation_manager();
    if manager.set_source_roots(cached_roots(&home, prefs)) {
        // Startup: nobody is connected yet, so there is nobody to notify.
        let _outcome = manager.rescan_local_skills();
    }
    refresh_agents(&home, prefs);
    chat_library::prune(&home);
    let runtime = Runtime {
        home,
        manager,
        on_change: Arc::new(on_change),
        sources: Mutex::new(Vec::new()),
        state: Mutex::new(BTreeMap::new()),
        gates: Mutex::new(BTreeMap::new()),
        publish: tokio::sync::Mutex::new(()),
    };
    if RUNTIME.set(runtime).is_err() {
        tracing::warn!(
            subsystem = "skills",
            action = "skills.git_sync",
            "git skill sources were already started"
        );
        return;
    }
    RUNTIME.get().expect("set above").apply(prefs);
}

#[cfg(all(test, unix))]
mod tests;
