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
//! Credentials come from the host's git configuration (credential helpers, SSH
//! agent). Git never prompts, never runs hooks, and never uses the `ext`
//! remote helper. Logged errors have userinfo stripped from URLs.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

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
    url: String,
    git_ref: String,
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
    if current.url != source.url.trim() || current.git_ref != ref_key(source) {
        return None;
    }
    let checkout = layout.checkouts().join(&current.commit);
    if !checkout.is_dir() {
        return None;
    }
    let path = match source.path.as_deref().map(|p| p.trim_matches('/')) {
        Some(path) if !path.is_empty() => checkout.join(path),
        Some(_) => checkout,
        // Repositories commonly keep skills under `skills/`.
        None if checkout.join("skills").is_dir() => checkout.join("skills"),
        None => checkout,
    };
    Some(SkillRoot {
        path,
        source: Some(source.name.clone()),
    })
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
    Updated { commit: String },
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
    if !repo.join("HEAD").is_file() {
        let _ignored = tokio::fs::remove_dir_all(&repo).await;
        git(&[os(&"init"), os(&"--bare"), os(&"--quiet"), repo.as_os_str()]).await?;
    }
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
    let commit = git(&[
        &git_dir,
        os(&"rev-parse"),
        os(&"--verify"),
        os(&"--end-of-options"),
        os(&"FETCH_HEAD^{commit}"),
    ])
    .await?;
    if commit.len() < 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("git returned an unexpected commit id".to_string());
    }
    let record = Current {
        commit: commit.clone(),
        url: url.to_string(),
        git_ref: ref_key(source),
    };
    let checkout = layout.checkouts().join(&commit);
    let previous = read_current(&layout);
    if previous.as_ref() == Some(&record) && checkout.is_dir() {
        return Ok(SyncOutcome::Unchanged);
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
        let extracted = git(&[
            &git_dir,
            &work_tree,
            os(&"checkout"),
            os(&"--quiet"),
            os(&"--force"),
            os(&commit),
            os(&"--"),
            os(&"."),
        ])
        .await;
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

    // Point `current` at the new checkout atomically.
    let temp = layout.dir.join(format!(".current-{}", std::process::id()));
    tokio::fs::write(&temp, record.encode())
        .await
        .map_err(|error| format!("cannot record the checkout: {error}"))?;
    tokio::fs::rename(&temp, layout.current())
        .await
        .map_err(|error| format!("cannot record the checkout: {error}"))?;

    prune_checkouts(&layout, &commit, previous.map(|p| p.commit).as_deref()).await;
    Ok(SyncOutcome::Updated { commit })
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

/// Remove caches of sources no longer configured. Only directories that look
/// like a source cache are touched.
fn prune_unconfigured(home: &Path, prefs: &SkillsPreferences) {
    let Ok(entries) = std::fs::read_dir(home.join(SOURCES_DIR)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if prefs.sources.iter().any(|source| source.name == name) {
            continue;
        }
        let path = entry.path();
        if path.join("repo.git").is_dir() || path.join("checkouts").is_dir() {
            match std::fs::remove_dir_all(&path) {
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
    }
}

/// Serve every source's cached checkout now, then keep each source in sync.
///
/// Call once at startup, after the skill generation manager exists and before
/// requests are served. Blocking: it scans the cached checkouts.
pub(crate) fn spawn(prefs: &SkillsPreferences, on_change: impl Fn() + Send + Sync + 'static) {
    let home = labby_runtime::lab_home();
    prune_unconfigured(&home, prefs);
    if prefs.sources.is_empty() {
        return;
    }
    let manager = first_party_generation_manager();
    if manager.set_source_roots(cached_roots(&home, prefs)) {
        // Startup: nobody is connected yet, so there is nobody to notify.
        let _ = manager.rescan_local_skills();
    }
    let prefs = Arc::new(prefs.clone());
    let home = Arc::new(home);
    let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(on_change);
    for index in 0..prefs.sources.len() {
        let prefs = Arc::clone(&prefs);
        let home = Arc::clone(&home);
        let on_change = Arc::clone(&on_change);
        tokio::spawn(async move {
            let source = &prefs.sources[index];
            let interval = Duration::from_secs(source.interval_secs());
            tracing::info!(
                subsystem = "skills",
                action = "skills.git_sync",
                source = %source.name,
                interval_secs = interval.as_secs(),
                "keeping a git skill source in sync"
            );
            loop {
                match sync_source(&home, source).await {
                    Ok(SyncOutcome::Updated { commit }) => {
                        tracing::info!(
                            subsystem = "skills",
                            action = "skills.git_sync",
                            source = %source.name,
                            commit = %commit,
                            "fetched a new commit of a git skill source"
                        );
                        let roots = cached_roots(&home, &prefs);
                        first_party_generation_manager().set_source_roots(roots);
                        super::watch::rescan(on_change.as_ref()).await;
                    }
                    Ok(SyncOutcome::Unchanged) => {
                        tracing::debug!(
                            subsystem = "skills",
                            action = "skills.git_sync",
                            source = %source.name,
                            "git skill source is up to date"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(
                            subsystem = "skills",
                            action = "skills.git_sync",
                            source = %source.name,
                            error = %error,
                            "git skill source sync failed; its last fetched skills stay live"
                        );
                    }
                }
                tokio::time::sleep(interval).await;
            }
        });
    }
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
        assert!(cached_roots(home.path(), &prefs).is_empty());

        let first = sync_source(home.path(), &source).await.unwrap();
        assert!(matches!(first, SyncOutcome::Updated { .. }));
        let root = cached_root(home.path(), &source).expect("a live checkout");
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
        let SyncOutcome::Updated { commit } = sync_source(home.path(), &source).await.unwrap()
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
