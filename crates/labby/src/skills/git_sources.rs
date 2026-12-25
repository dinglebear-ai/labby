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
//! that directory into place, and only then points `current` at it, so a scan
//! never reads a half-written tree. The previous checkout is kept until the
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
//! Sources share the first-party limits with the operator's skills, active
//! Artifacts, and each other, and are admitted in configured order. One that
//! does not fit is refused whole: a new commit that breaks a limit is not
//! published and the source stays on its previous commit; a commit that no
//! longer fits because something before it grew serves nothing until it fits
//! again. Either way the reason is in the source's `last_error`.
//!
//! Credentials come from the host's git configuration (credential helpers, SSH
//! agent). Git never prompts, never runs hooks, and never uses the `ext`
//! remote helper. Logged errors have userinfo stripped from URLs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use labby_runtime::skills::{SKILL_MD_FILE, first_party_skill_uri};
use serde::Serialize;

use crate::config::skill_sources::{GitSkillSourceConfig, SkillsPreferences};

use super::local::SkillRoot;
use super::registry::first_party_generation_manager;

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

/// The directory scanned for a source's skills, if it has a usable checkout
/// fetched from its currently configured url and ref.
fn cached_root(home: &Path, source: &GitSkillSourceConfig) -> Option<SkillRoot> {
    let layout = Layout::new(home, &source.name);
    let current = read_current(&layout)?;
    if current.url != url_key(&source.url) || current.git_ref != ref_key(source) {
        return None;
    }
    let checkout = layout.checkouts().join(&current.commit);
    if !real_dir(&checkout) {
        return None;
    }
    let path = match source.path.as_deref().map(|p| p.trim_matches('/')) {
        Some(path) if !path.is_empty() => confined(&checkout, path)?,
        Some(_) => checkout,
        // Repositories commonly keep skills under `skills/`.
        None => confined(&checkout, "skills").unwrap_or(checkout),
    };
    Some(SkillRoot {
        path,
        source: Some(source.name.clone()),
    })
}

/// Whether `path` is a directory and not a symlink.
fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// `checkout/relative`, if every component is a real directory inside the
/// checkout. A repository controls its own tree, so a symlinked component
/// could otherwise point the scan at any directory on the host.
fn confined(checkout: &Path, relative: &str) -> Option<PathBuf> {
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

/// Roots for every configured source with a usable checkout, in order.
fn cached_roots(home: &Path, prefs: &SkillsPreferences) -> Vec<SkillRoot> {
    prefs
        .sources
        .iter()
        .filter_map(|source| cached_root(home, source))
        .collect()
}

/// Result of one sync.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SyncOutcome {
    /// A new commit is live.
    Updated {
        commit: String,
        /// The checkout it replaced, to return to if publication is refused.
        previous: Option<Current>,
    },
    /// The remote still points at the live commit.
    Unchanged,
}

/// Strip `user:password@` from anything URL-shaped before it is logged.
fn redact(text: &str) -> String {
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

/// Fetch one source and make its newest commit live.
async fn sync_source(home: &Path, source: &GitSkillSourceConfig) -> Result<SyncOutcome, String> {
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
    git(&[
        &git_dir,
        os(&"fetch"),
        os(&"--quiet"),
        os(&"--no-tags"),
        os(&"--no-recurse-submodules"),
        os(&"--depth=1"),
        os(&"--force"),
        os(&"--"),
        os(&url),
        os(&wanted),
    ])
    .await?;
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

    write_current(&layout, &record).await?;

    prune_checkouts(
        &layout,
        &commit,
        previous.as_ref().map(|p| p.commit.as_str()),
    )
    .await;
    Ok(SyncOutcome::Updated { commit, previous })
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

/// Remove every checkout except the live one and the one it replaced.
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
    pub(crate) path: Option<String>,
    pub(crate) interval_secs: u64,
    /// Commit in use, if any. Its skills are not served while the whole source
    /// is refused; `last_error` then says why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) commit: Option<String>,
    /// Skills in the served checkout, with whether each one is served.
    pub(crate) skills: Vec<SourceSkill>,
    pub(crate) syncing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_attempt_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_success_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
}

/// One skill folder in a source's checkout.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SourceSkill {
    pub(crate) name: String,
    /// Frontmatter `description`, when `SKILL.md` parses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// `skill://` URI clients load it by.
    pub(crate) uri: String,
    /// `served`, `shadowed` (an earlier root has the same name), or `invalid`.
    pub(crate) status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// Largest `SKILL.md` read for a listing or a read.
const MAX_SKILL_MD_BYTES: u64 = labby_runtime::skills::limits::MAX_SKILL_RESOURCE_BYTES as u64;

/// Read a regular, non-symlink file under the size cap.
fn read_capped(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SKILL_MD_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn skill_description(dir: &Path) -> Option<String> {
    let body = read_capped(&dir.join("SKILL.md"))?;
    labby_runtime::skills::parse_skill_md_frontmatter(&body)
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
        .find(|rejection| rejection.skill == key)
        .map(|rejection| rejection.reason.as_str())
}

/// Skills in one root, marked against names earlier roots already serve and
/// the current generation's rejections. Adds the served names to `taken`.
fn source_skills(
    source: &str,
    root: &Path,
    taken: &mut std::collections::BTreeSet<String>,
    rejected: &[super::local::LocalSkillRejection],
) -> Vec<SourceSkill> {
    let refusal = source_refusal(source, rejected);
    skill_dirs(root)
        .into_iter()
        .map(|name| {
            let dir = root.join(&name);
            let invalid = rejected
                .iter()
                .find(|rejection| {
                    // Only this source's own rejection, or an active Artifact
                    // of the same name, makes this copy invalid; another root's
                    // invalid copy of the name does not.
                    rejection.skill == name
                        && !rejection.reason.contains("earlier skill root")
                        && match rejection.source.as_deref() {
                            Some(owner) => owner == source,
                            None => rejection.reason == "active_skill_collision",
                        }
                })
                .map(|rejection| rejection.reason.clone())
                .or_else(|| refusal.map(str::to_string));
            let (status, reason) = if taken.contains(&name) {
                (
                    "shadowed",
                    Some("a skill with the same name is already served by Labby, the skills directory, or an earlier source".into()),
                )
            } else if let Some(reason) = invalid {
                ("invalid", Some(reason))
            } else {
                taken.insert(name.clone());
                ("served", None)
            };
            SourceSkill {
                description: skill_description(&dir),
                uri: first_party_skill_uri(&name, SKILL_MD_FILE),
                name,
                status,
                reason,
            }
        })
        .collect()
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
fn skill_files(dir: &Path) -> Vec<String> {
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
        SourceStatus {
            name: source.name.clone(),
            url: redact(source.url.trim()),
            git_ref: source.git_ref.clone(),
            path: source.path.clone(),
            interval_secs: source.interval_secs(),
            commit,
            skills,
            syncing: state.syncing,
            last_attempt_at: state.last_attempt_at,
            last_success_at: state.last_success_at,
            last_error: with_refusal(state.last_error, refusal),
        }
    }

    /// Status of every source, in precedence order, with each skill marked
    /// served, shadowed, or invalid against the live generation.
    fn statuses(&self) -> Vec<SourceStatus> {
        let rejected = first_party_generation_manager()
            .generation()
            .rejected
            .clone();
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
            .collect::<std::collections::BTreeSet<_>>();
        // Bundled skills are always served first.
        taken.extend(
            super::EMBEDDED_FILES
                .iter()
                .map(|(name, _, _)| (*name).to_string()),
        );
        self.prefs()
            .sources
            .iter()
            .map(|source| {
                let skills = cached_root(&self.home, source)
                    .map(|root| source_skills(&source.name, &root.path, &mut taken, &rejected))
                    .unwrap_or_default();
                self.status(source, skills, source_refusal(&source.name, &rejected))
            })
            .collect()
    }

    /// Point the skill registry at the current checkouts and rescan.
    /// Serialized, so a slower call never installs roots older than a faster one.
    async fn republish(&self) -> Result<(), String> {
        let _held = self.publish.lock().await;
        let roots = cached_roots(&self.home, &self.prefs());
        first_party_generation_manager().set_source_roots(roots);
        super::watch::rescan(self.on_change.as_ref()).await
    }

    /// Like `republish`, for a new commit of the source `name`: when that
    /// source is refused, nothing changes and the reason is returned.
    async fn publish_update(&self, name: &str) -> Result<(), String> {
        let _held = self.publish.lock().await;
        let roots = cached_roots(&self.home, &self.prefs());
        let name = name.to_string();
        super::watch::publish(self.on_change.as_ref(), move || {
            first_party_generation_manager().publish_source_update(roots, &name)
        })
        .await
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
        let mut result = sync_source(&self.home, &source).await;
        if let Ok(SyncOutcome::Updated { commit, previous }) = &result
            && let Err(reason) = self.publish_update(name).await
        {
            // The registry refused the new skill set (for example, it breaks a
            // size limit) and kept the previous skills live. Point `current`
            // back at the checkout that is still served, so a restart serves
            // it too, and report the refusal.
            let layout = Layout::new(&self.home, name);
            let restored = match previous {
                Some(previous) => write_current(&layout, previous).await,
                None => tokio::fs::remove_file(layout.current())
                    .await
                    .map_err(|error| error.to_string()),
            };
            if let Err(error) = restored {
                tracing::warn!(
                    subsystem = "skills",
                    action = "skills.git_sync",
                    source = %name,
                    error = %error,
                    "could not restore the previous skill source checkout"
                );
            }
            let _reported = self.republish().await;
            let kept = if cached_root(&self.home, &source).is_some() {
                "the source stays on its previous commit"
            } else {
                "the source has no earlier commit to serve"
            };
            result = Err(format!(
                "commit {commit} was fetched but not published ({reason}); {kept}"
            ));
        }
        match &result {
            Ok(SyncOutcome::Updated { commit, .. }) => {
                tracing::info!(
                    subsystem = "skills",
                    action = "skills.git_sync",
                    source = %name,
                    commit = %commit,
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
                Some(running) if running.config == *config => sources.push(running),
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

/// Names of skill folders directly under `root`.
fn skill_dirs(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names = entries
        .flatten()
        // The folder itself must be a real directory: a symlinked folder could
        // point outside the checkout, and `join` would follow it.
        .filter(|entry| real_dir(&entry.path()))
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            super::local::is_checkout_skill(&name, &entry.path()).then_some(name)
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// Status of every configured git skill source, in configured order.
pub(crate) fn statuses() -> Vec<SourceStatus> {
    RUNTIME.get().map_or_else(Vec::new, Runtime::statuses)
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
    let root = cached_root(&runtime.home, &config).ok_or_else(missing)?;
    let dir = root.path.join(skill);
    if !real_dir(&dir) {
        return Err(missing());
    }
    let skill_md = read_capped(&dir.join("SKILL.md")).ok_or_else(missing)?;
    let listed = runtime
        .statuses()
        .into_iter()
        .find(|status| status.name == source)
        .and_then(|status| status.skills.into_iter().find(|item| item.name == skill))
        .ok_or_else(missing)?;
    Ok(SkillReadout {
        source: source.to_string(),
        skill: listed,
        files: skill_files(&dir),
        skill_md,
    })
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
    Ok(runtime
        .statuses()
        .into_iter()
        .filter(|status| wanted.contains(&status.name.as_str()))
        .collect())
}

/// Apply a new `[skills]` configuration to the running process: start added
/// sources, stop removed ones, drop their caches, and republish. A no-op
/// when the sources did not change or sync is not running.
pub(crate) fn reconfigure(prefs: &SkillsPreferences) {
    let Some(runtime) = RUNTIME.get() else {
        return;
    };
    if !runtime.apply(prefs) {
        return;
    }
    tracing::info!(
        subsystem = "skills",
        action = "skills.git_sync",
        sources = prefs.sources.len(),
        "applied a new set of git skill sources"
    );
    tokio::spawn(async move {
        runtime.prune_removed().await;
        let _reported = runtime.republish().await;
    });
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
    let runtime = Runtime {
        home,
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
mod tests {
    use super::*;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn skill_md(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n")
    }

    fn upstream() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "--quiet", "--initial-branch=main"]);
        write(&dir.path().join("README.md"), "not a skill");
        write(
            &dir.path().join("skills/alpha/SKILL.md"),
            &skill_md("alpha", "first"),
        );
        run(dir.path(), &["add", "-A"]);
        run(dir.path(), &["commit", "--quiet", "-m", "one"]);
        dir
    }

    fn source(url: &Path) -> GitSkillSourceConfig {
        GitSkillSourceConfig {
            name: "team".into(),
            url: url.display().to_string(),
            git_ref: None,
            path: None,
            interval_secs: None,
        }
    }

    fn names(root: &SkillRoot) -> Vec<String> {
        super::super::local::load_skill_roots_bounded(std::slice::from_ref(root), None)
            .unwrap()
            .skills
            .into_keys()
            .collect()
    }

    #[tokio::test]
    async fn fetches_updates_and_removes_skills_from_a_repository() {
        let remote = upstream();
        let home = tempfile::tempdir().unwrap();
        let source = source(remote.path());
        let prefs = SkillsPreferences {
            sources: vec![source.clone()],
        };
        assert_eq!(cached_roots(home.path(), &prefs), Vec::<SkillRoot>::new());

        let first = sync_source(home.path(), &source).await.unwrap();
        assert!(matches!(first, SyncOutcome::Updated { .. }));
        let root = cached_root(home.path(), &source).expect("a live checkout");
        // `current` never stores the url, and the cache is private.
        let layout = Layout::new(home.path(), &source.name);
        let recorded = std::fs::read_to_string(layout.current()).unwrap();
        assert!(!recorded.contains(&source.url));
        // Extraction never touches the shared repository index.
        assert!(!layout.repo().join("index").exists());
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&layout.dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
        }
        assert!(root.path.ends_with("skills"), "defaults to skills/");
        assert_eq!(names(&root), ["alpha"]);
        assert_eq!(
            sync_source(home.path(), &source).await.unwrap(),
            SyncOutcome::Unchanged
        );

        // A new commit adds one skill and removes another.
        std::fs::remove_dir_all(remote.path().join("skills/alpha")).unwrap();
        write(
            &remote.path().join("skills/beta/SKILL.md"),
            &skill_md("beta", "second"),
        );
        run(remote.path(), &["add", "-A"]);
        run(remote.path(), &["commit", "--quiet", "-m", "two"]);
        let SyncOutcome::Updated { commit, .. } = sync_source(home.path(), &source).await.unwrap()
        else {
            panic!("a new commit is fetched");
        };
        let root = cached_root(home.path(), &source).unwrap();
        assert!(root.path.to_string_lossy().contains(&commit));
        assert_eq!(names(&root), ["beta"]);

        // A third commit prunes the first checkout but keeps the one it replaced.
        write(
            &remote.path().join("skills/beta/SKILL.md"),
            &skill_md("beta", "edited"),
        );
        run(remote.path(), &["commit", "--quiet", "-am", "three"]);
        sync_source(home.path(), &source).await.unwrap();
        let kept = std::fs::read_dir(Layout::new(home.path(), "team").checkouts())
            .unwrap()
            .count();
        assert_eq!(kept, 2);
    }

    #[tokio::test]
    async fn a_failed_fetch_keeps_the_last_checkout_and_a_new_url_drops_it() {
        let remote = upstream();
        let home = tempfile::tempdir().unwrap();
        let good = source(remote.path());
        sync_source(home.path(), &good).await.unwrap();

        let mut broken = good.clone();
        broken.git_ref = Some("no-such-branch".into());
        assert!(sync_source(home.path(), &broken).await.is_err());
        assert!(cached_root(home.path(), &good).is_some());
        // The live checkout belongs to another ref, so it is not served for this one.
        assert!(cached_root(home.path(), &broken).is_none());
    }

    #[tokio::test]
    async fn follows_a_configured_ref_and_path() {
        let remote = upstream();
        run(remote.path(), &["checkout", "--quiet", "-b", "release"]);
        write(
            &remote.path().join("custom/gamma/SKILL.md"),
            &skill_md("gamma", "on release"),
        );
        run(remote.path(), &["add", "-A"]);
        run(remote.path(), &["commit", "--quiet", "-m", "release"]);
        run(remote.path(), &["checkout", "--quiet", "main"]);

        let home = tempfile::tempdir().unwrap();
        let mut source = source(remote.path());
        source.git_ref = Some("release".into());
        source.path = Some("custom".into());
        sync_source(home.path(), &source).await.unwrap();
        assert_eq!(
            names(&cached_root(home.path(), &source).unwrap()),
            ["gamma"]
        );
    }

    #[test]
    fn repository_root_scans_skip_non_skill_directories_quietly() {
        let checkout = tempfile::tempdir().unwrap();
        write(&checkout.path().join(".git/HEAD"), "ref");
        write(&checkout.path().join("docs/index.md"), "docs");
        write(
            &checkout.path().join("delta/SKILL.md"),
            &skill_md("delta", "root level"),
        );
        let loaded = super::super::local::load_skill_roots_bounded(
            &[SkillRoot {
                path: checkout.path().to_path_buf(),
                source: Some("team".into()),
            }],
            None,
        )
        .unwrap();
        assert_eq!(loaded.skills.keys().collect::<Vec<_>>(), ["delta"]);
        assert!(loaded.rejections.is_empty(), "{:?}", loaded.rejections);
    }

    #[test]
    fn an_operator_skill_wins_over_a_source_skill_of_the_same_name() {
        let operator = tempfile::tempdir().unwrap();
        let checkout = tempfile::tempdir().unwrap();
        write(
            &operator.path().join("same/SKILL.md"),
            &skill_md("same", "operator"),
        );
        write(
            &checkout.path().join("same/SKILL.md"),
            &skill_md("same", "repo"),
        );
        let loaded = super::super::local::load_skill_roots_bounded(
            &[
                SkillRoot::operator(operator.path().to_path_buf()),
                SkillRoot {
                    path: checkout.path().to_path_buf(),
                    source: Some("team".into()),
                },
            ],
            None,
        )
        .unwrap();
        let skill = &loaded.skills["same"];
        assert_eq!(
            skill
                .entry
                .frontmatter
                .get("description")
                .and_then(|v| v.as_str()),
            Some("operator")
        );
        assert_eq!(loaded.rejections.len(), 1);
    }

    #[tokio::test]
    async fn deleting_every_file_upstream_publishes_an_empty_checkout() {
        let remote = upstream();
        let home = tempfile::tempdir().unwrap();
        let source = source(remote.path());
        sync_source(home.path(), &source).await.unwrap();
        run(remote.path(), &["rm", "-r", "--quiet", "."]);
        run(remote.path(), &["commit", "--quiet", "-m", "empty"]);
        let outcome = sync_source(home.path(), &source).await.unwrap();
        assert!(matches!(outcome, SyncOutcome::Updated { .. }));
        let root = cached_root(home.path(), &source).expect("an empty live checkout");
        assert_eq!(names(&root), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_lock_left_by_a_killed_fetch_does_not_block_the_next_sync() {
        let remote = upstream();
        let home = tempfile::tempdir().unwrap();
        let source = source(remote.path());
        sync_source(home.path(), &source).await.unwrap();
        let repo = Layout::new(home.path(), &source.name).repo();
        std::fs::write(repo.join("shallow.lock"), "").unwrap();
        write(
            &remote.path().join("skills/beta/SKILL.md"),
            &skill_md("beta", "second"),
        );
        run(remote.path(), &["add", "-A"]);
        run(remote.path(), &["commit", "--quiet", "-m", "two"]);
        let outcome = sync_source(home.path(), &source).await.unwrap();
        assert!(matches!(outcome, SyncOutcome::Updated { .. }));
        assert!(!repo.join("shallow.lock").exists());
    }

    #[test]
    fn a_symlinked_skill_folder_is_not_listed() {
        let outside = tempfile::tempdir().unwrap();
        write(
            &outside.path().join("private/SKILL.md"),
            &skill_md("private", "host file"),
        );
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("real/SKILL.md"), &skill_md("real", "ok"));
        std::os::unix::fs::symlink(outside.path().join("private"), root.path().join("leak"))
            .unwrap();
        assert_eq!(skill_dirs(root.path()), vec!["real".to_string()]);
    }

    #[tokio::test]
    async fn a_symlinked_path_component_never_leaves_the_checkout() {
        let outside = tempfile::tempdir().unwrap();
        write(
            &outside.path().join("skills/secret/SKILL.md"),
            &skill_md("secret", "host file"),
        );
        let remote = upstream();
        std::os::unix::fs::symlink(outside.path(), remote.path().join("nested")).unwrap();
        std::fs::remove_dir_all(remote.path().join("skills")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("skills"), remote.path().join("skills"))
            .unwrap();
        run(remote.path(), &["add", "-A"]);
        run(remote.path(), &["commit", "--quiet", "-m", "links"]);

        let home = tempfile::tempdir().unwrap();
        let mut nested = source(remote.path());
        nested.path = Some("nested/skills".into());
        sync_source(home.path(), &nested).await.unwrap();
        assert_eq!(cached_root(home.path(), &nested), None);

        // The default `skills/` is a symlink too: fall back to the checkout
        // root, which holds no skills.
        let default = source(remote.path());
        let mut default_named = default.clone();
        default_named.name = "other".into();
        sync_source(home.path(), &default_named).await.unwrap();
        let root = cached_root(home.path(), &default_named).unwrap();
        assert!(!root.path.ends_with("skills"));
        assert_eq!(names(&root), Vec::<String>::new());
    }

    #[test]
    fn source_skills_report_description_shadowing_and_invalid_skills() {
        let root = tempfile::tempdir().unwrap();
        write(
            &root.path().join("alpha/SKILL.md"),
            &skill_md("alpha", "does alpha"),
        );
        write(&root.path().join("alpha/references/notes.md"), "notes");
        write(
            &root.path().join("taken/SKILL.md"),
            &skill_md("taken", "dup"),
        );
        write(&root.path().join("broken/SKILL.md"), "no frontmatter");
        let mut taken = std::collections::BTreeSet::from(["taken".to_string()]);
        write(
            &root.path().join("gamma/SKILL.md"),
            &skill_md("gamma", "valid here"),
        );
        let rejection = |skill: &str, source: &str| super::super::local::LocalSkillRejection {
            skill: skill.into(),
            reason: "frontmatter: missing".into(),
            source: Some(source.into()),
        };
        // `gamma` is invalid only in another source, so this copy is served.
        let rejected = vec![rejection("broken", "team"), rejection("gamma", "other")];
        let skills = source_skills("team", root.path(), &mut taken, &rejected);
        let by_name = |name: &str| skills.iter().find(|skill| skill.name == name).unwrap();
        assert_eq!(by_name("alpha").status, "served");
        assert_eq!(by_name("alpha").description.as_deref(), Some("does alpha"));
        assert_eq!(by_name("alpha").uri, "skill://labby/alpha/SKILL.md");
        assert_eq!(by_name("taken").status, "shadowed");
        assert_eq!(by_name("broken").status, "invalid");
        assert_eq!(by_name("gamma").status, "served");
        assert!(taken.contains("alpha"));

        // A refused source serves none of its skills and claims no names.
        let mut taken = std::collections::BTreeSet::from(["taken".to_string()]);
        let mut loaded = super::super::local::LocalSkillLoad::default();
        loaded.refuse_source(
            "team",
            super::super::local::LocalLoadLimit {
                kind: "aggregate_bytes",
                limit: 10,
                actual: 11,
                counters: super::super::local::LocalLoadCounters::default(),
            },
        );
        let refused = source_skills("team", root.path(), &mut taken, &loaded.rejections);
        assert_eq!(refused.len(), 4);
        for skill in &refused {
            let expected = if skill.name == "taken" {
                "shadowed"
            } else {
                "invalid"
            };
            assert_eq!(skill.status, expected, "{}", skill.name);
        }
        assert_eq!(taken.len(), 1);
        let refusal = source_refusal("team", &loaded.rejections);
        assert!(
            refusal
                .unwrap()
                .contains("aggregate_bytes limit (10 allowed")
        );
        assert_eq!(source_refusal("other", &loaded.rejections), None);
        assert_eq!(with_refusal(None, None), None);
        assert_eq!(with_refusal(None, refusal).as_deref(), refusal);
        assert_eq!(
            with_refusal(Some("fetch failed".into()), Some("too big")).as_deref(),
            Some("fetch failed; too big")
        );
        assert_eq!(
            skill_files(&root.path().join("alpha")),
            ["SKILL.md", "references/notes.md"]
        );
    }

    #[test]
    fn redacts_userinfo_in_urls() {
        assert_eq!(
            redact("fatal: unable to access 'https://user:tok@github.com/a/b.git/': 403"),
            "fatal: unable to access 'https://***@github.com/a/b.git/': 403"
        );
        assert_eq!(redact("no urls here"), "no urls here");
    }

    #[test]
    fn prunes_only_unconfigured_source_caches() {
        let home = tempfile::tempdir().unwrap();
        let base = home.path().join(SOURCES_DIR);
        std::fs::create_dir_all(base.join("kept/repo.git")).unwrap();
        std::fs::create_dir_all(base.join("gone/checkouts")).unwrap();
        std::fs::create_dir_all(base.join("unrelated")).unwrap();
        let mut kept = source(Path::new("/nowhere"));
        kept.name = "kept".into();
        prune_unconfigured(
            home.path(),
            &SkillsPreferences {
                sources: vec![kept],
            },
        );
        assert!(base.join("kept").is_dir());
        assert!(!base.join("gone").exists());
        assert!(base.join("unrelated").is_dir());
    }
}
