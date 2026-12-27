//! Canonical installation paths and the process-wide lifecycle exclusion lock.
//!
//! Product state must resolve through [`InstallationPaths`]. A running daemon
//! owns the exclusive lifecycle lock for its entire lifetime; stopped-daemon
//! setup and recovery commands acquire the same lock before inspecting state.
//! While an interrupted restore is unsettled, only recovery commands get it.

pub(crate) mod identity;
pub(crate) mod readiness;
pub(crate) mod secure_file;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use thiserror::Error;

const LOCK_FILE_NAME: &str = "lifecycle.lock";

/// Canonical paths owned by one Labby installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationPaths {
    root: PathBuf,
}

impl InstallationPaths {
    /// Resolve the one installation root from `LABBY_HOME`, otherwise
    /// `$HOME/.labby` (`USERPROFILE` is the Windows fallback).
    pub fn resolve() -> Result<Self, InstallationError> {
        #[cfg(test)]
        if let Some(root) = crate::dispatch::helpers::test_lab_home() {
            return Self::from_root(root);
        }
        Self::resolve_with(|name| std::env::var_os(name))
    }

    /// [`Self::resolve`] over an explicit variable lookup, so callers that
    /// already hold an environment snapshot resolve the same root without
    /// re-reading process state.
    pub fn resolve_with(
        lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self, InstallationError> {
        let non_empty = |name: &str| {
            lookup(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        if let Some(root) = non_empty("LABBY_HOME") {
            return Self::from_root(root);
        }
        let home = non_empty("HOME")
            .or_else(|| non_empty("USERPROFILE"))
            .ok_or(InstallationError::HomeUnavailable)?;
        Self::from_root(home.join(".labby"))
    }

    /// Validate an explicitly selected installation root.
    pub fn from_root(root: impl Into<PathBuf>) -> Result<Self, InstallationError> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(InstallationError::RelativeRoot(root));
        }
        let root = normalize_absolute(&root);
        if fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(InstallationError::InsecureRoot(root));
        }
        let root = canonicalize_allow_missing(&root)?;
        Ok(Self { root })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn config_toml(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    #[must_use]
    pub fn dotenv(&self) -> PathBuf {
        self.root.join(".env")
    }

    #[must_use]
    pub fn access_db(&self) -> PathBuf {
        self.root.join("access.db")
    }

    #[must_use]
    pub fn lifecycle_lock(&self) -> PathBuf {
        self.root.join(LOCK_FILE_NAME)
    }

    /// Validate an existing root as [`Self::prepare_root`] does, changing
    /// nothing. A missing root is fine: starting Labby creates it.
    pub(crate) fn check_root(&self) -> Result<(), InstallationError> {
        match fs::symlink_metadata(&self.root) {
            Ok(metadata) => validate_root_metadata(&self.root, &metadata),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(InstallationError::InspectRoot {
                path: self.root.clone(),
                source,
            }),
        }
    }

    /// Create and validate the root before any durable state is opened.
    pub fn prepare_root(&self) -> Result<(), InstallationError> {
        match fs::symlink_metadata(&self.root) {
            Ok(metadata) => validate_root_metadata(&self.root, &metadata),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                create_private_dir(&self.root)?;
                let metadata = fs::symlink_metadata(&self.root).map_err(|source| {
                    InstallationError::InspectRoot {
                        path: self.root.clone(),
                        source,
                    }
                })?;
                validate_root_metadata(&self.root, &metadata)
            }
            Err(source) => Err(InstallationError::InspectRoot {
                path: self.root.clone(),
                source,
            }),
        }
    }
}

/// An owning exclusive installation lifecycle lock.
///
/// `fd-lock` guards borrow their lock object. We intentionally forget the
/// acquired guard and retain the owning lock object here: dropping this value
/// closes the underlying OS file handle, which releases the process lock on
/// every supported platform. No method exposes the handle, so it cannot be
/// unlocked while the owner is alive.
#[derive(Debug)]
pub struct InstallationLifecycleLock {
    _lock: fd_lock::RwLock<File>,
    paths: InstallationPaths,
}

impl InstallationLifecycleLock {
    /// Acquire the lock for a long-running daemon.
    pub fn acquire_daemon(paths: &InstallationPaths) -> Result<Self, InstallationError> {
        Self::acquire_daemon_as(paths, "labby serve")
    }

    /// Acquire the lock for a long-running process started as `command`, which
    /// a refused process reports. Pass no arguments: they may be private.
    pub(crate) fn acquire_daemon_as(
        paths: &InstallationPaths,
        command: &'static str,
    ) -> Result<Self, InstallationError> {
        Self::try_acquire(paths, LifecycleOwner::Daemon, command)
    }

    /// Acquire the lock for stopped-daemon setup/recovery work.
    pub fn acquire_offline(paths: &InstallationPaths) -> Result<Self, InstallationError> {
        Self::try_acquire(paths, LifecycleOwner::Offline, "an offline labby command")
    }

    /// Acquire the lock for durable-state recovery, the one owner that may
    /// hold it while an interrupted restore has yet to be settled.
    pub(crate) fn acquire_recovery(paths: &InstallationPaths) -> Result<Self, InstallationError> {
        Self::try_acquire(paths, LifecycleOwner::Recovery, "labby state recovery")
    }

    fn try_acquire(
        paths: &InstallationPaths,
        owner: LifecycleOwner,
        command: &'static str,
    ) -> Result<Self, InstallationError> {
        paths.prepare_root()?;
        let lock_path = paths.lifecycle_lock();
        reject_symlink_if_present(&lock_path)?;
        let file = open_private_lock_file(&lock_path)?;
        validate_lock_metadata(&lock_path, &file)?;
        let mut lock = fd_lock::RwLock::new(file);
        let locked = lock.try_write().map(|mut guard| {
            write_lock_holder(&mut guard, command);
            std::mem::forget(guard);
        });
        if let Err(source) = locked {
            let holder = read_lock_holder(lock.into_inner());
            return Err(InstallationError::Locked {
                path: lock_path,
                owner: owner.as_str(),
                holder,
                source,
            });
        }
        if !matches!(owner, LifecycleOwner::Recovery)
            && crate::durable_state::restore_is_unfinished(paths)
        {
            return Err(InstallationError::RestoreUnfinished {
                root: paths.root.clone(),
            });
        }
        Ok(Self {
            _lock: lock,
            paths: paths.clone(),
        })
    }

    #[must_use]
    pub fn paths(&self) -> &InstallationPaths {
        &self.paths
    }
}

#[derive(Debug, Clone, Copy)]
enum LifecycleOwner {
    Daemon,
    Offline,
    Recovery,
}

impl LifecycleOwner {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Offline | Self::Recovery => "offline operation",
        }
    }
}

#[derive(Debug, Error)]
pub enum InstallationError {
    #[error("neither LABBY_HOME nor HOME is set to an absolute installation root")]
    HomeUnavailable,
    #[error(
        "Labby installation root must be absolute, not `{0}`; set LABBY_HOME (or --state-root, where a command takes it) to an absolute path"
    )]
    RelativeRoot(PathBuf),
    #[error("failed to canonicalize Labby installation root {path}: {source}")]
    CanonicalizeRoot { path: PathBuf, source: io::Error },
    #[error(
        "Labby installation root is not a secure directory: {0}; it must be a real directory, owned by the account that runs Labby, that group and others cannot write to (chmod go-w)"
    )]
    InsecureRoot(PathBuf),
    #[error("failed to inspect Labby installation root {path}: {source}")]
    InspectRoot { path: PathBuf, source: io::Error },
    #[error("failed to create Labby installation root {path}: {source}")]
    CreateRoot { path: PathBuf, source: io::Error },
    #[error("lifecycle lock path is a symbolic link: {0}")]
    SymlinkLock(PathBuf),
    #[error("failed to open lifecycle lock {path}: {source}")]
    OpenLock { path: PathBuf, source: io::Error },
    #[error("lifecycle lock metadata is insecure: {0}")]
    InsecureLock(PathBuf),
    #[error(
        "cannot start {owner}; installation lifecycle lock {path} is already held{by}: {source}",
        by = .holder.as_ref().map(|holder| format!(" by {holder}")).unwrap_or_default()
    )]
    Locked {
        path: PathBuf,
        owner: &'static str,
        /// The process that holds the lock, when it recorded itself.
        holder: Option<String>,
        source: io::Error,
    },
    #[error(
        "a restore of {root} was interrupted, so its files are part old and part restored. Run `labby state restore --bundle DIR` again to finish it, or `labby state export --output DIR` to undo it and back up the result; then start Labby again"
    )]
    RestoreUnfinished { root: PathBuf },
}

fn validate_root_metadata(path: &Path, metadata: &fs::Metadata) -> Result<(), InstallationError> {
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(InstallationError::InsecureRoot(path.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != nix::unistd::Uid::effective().as_raw() || metadata.mode() & 0o022 != 0
        {
            return Err(InstallationError::InsecureRoot(path.to_path_buf()));
        }
    }
    Ok(())
}

fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf, InstallationError> {
    let mut existing = path;
    let mut missing = Vec::new();
    loop {
        match fs::canonicalize(existing) {
            Ok(mut canonical) => {
                for component in missing.iter().rev() {
                    canonical.push(component);
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name =
                    existing
                        .file_name()
                        .ok_or_else(|| InstallationError::CanonicalizeRoot {
                            path: path.to_path_buf(),
                            source: error,
                        })?;
                missing.push(name.to_os_string());
                existing =
                    existing
                        .parent()
                        .ok_or_else(|| InstallationError::CanonicalizeRoot {
                            path: path.to_path_buf(),
                            source: io::Error::new(io::ErrorKind::NotFound, "no existing ancestor"),
                        })?;
            }
            Err(source) => {
                return Err(InstallationError::CanonicalizeRoot {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }
}

fn normalize_absolute(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::Normal(name) => normalized.push(name),
        }
    }
    normalized
}

fn create_private_dir(path: &Path) -> Result<(), InstallationError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|source| InstallationError::CreateRoot {
            path: path.to_path_buf(),
            source,
        })
}

fn reject_symlink_if_present(path: &Path) -> Result<(), InstallationError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(InstallationError::SymlinkLock(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(InstallationError::OpenLock {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn open_private_lock_file(path: &Path) -> Result<File, InstallationError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    }
    options
        .open(path)
        .map_err(|source| InstallationError::OpenLock {
            path: path.to_path_buf(),
            source,
        })
}

const MAX_LOCK_HOLDER_BYTES: u64 = 128;

/// Name this process in the lock file it just locked. The lock counts, not its
/// contents, so a failed write (a full disk) changes nothing else.
fn write_lock_holder(file: &mut File, command: &str) {
    let holder = format!("process {} ({command})\n", std::process::id());
    drop(
        file.set_len(0)
            .and_then(|()| file.rewind())
            .and_then(|()| file.write_all(holder.as_bytes())),
    );
}

/// The process named in a lock file that another process has locked.
fn read_lock_holder(file: File) -> Option<String> {
    let mut holder = String::new();
    file.take(MAX_LOCK_HOLDER_BYTES)
        .read_to_string(&mut holder)
        .ok()?;
    let holder = holder.trim_end();
    let pid = holder
        .strip_prefix("process ")?
        .split_once(' ')?
        .0
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0)?;
    // An older Labby holds the lock without naming itself; what a newer one
    // left in the file is then about a process that ended.
    #[cfg(unix)]
    if matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    ) {
        return None;
    }
    #[cfg(not(unix))]
    let _ = pid;
    (!holder.contains(char::is_control)).then(|| holder.to_owned())
}

fn validate_lock_metadata(path: &Path, file: &File) -> Result<(), InstallationError> {
    let metadata = file
        .metadata()
        .map_err(|source| InstallationError::OpenLock {
            path: path.to_path_buf(),
            source,
        })?;
    if !metadata.is_file() {
        return Err(InstallationError::InsecureLock(path.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != nix::unistd::Uid::effective().as_raw()
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(InstallationError::InsecureLock(path.to_path_buf()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<std::ffi::OsString> + use<> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |name| {
            vars.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| std::ffi::OsString::from(value))
        }
    }

    /// The root selection is a contract every surface shares, so it is pinned
    /// against literal expected paths rather than against `from_root`, which
    /// would restate the implementation.
    #[test]
    fn resolve_with_selects_one_root_in_a_fixed_precedence() {
        let directory = tempfile::tempdir().unwrap();
        // Canonicalized once: the resolver canonicalizes its result, and on
        // macOS the system temporary directory is itself a symlink.
        let base = directory.path().canonicalize().unwrap();
        let instance = base.join("instance");
        let home = base.join("home");
        let profile = base.join("profile");
        let (instance, home, profile) = (
            instance.to_str().unwrap(),
            home.to_str().unwrap(),
            profile.to_str().unwrap(),
        );

        for (label, vars, expected) in [
            (
                "explicit LABBY_HOME wins",
                vec![
                    ("LABBY_HOME", instance),
                    ("HOME", home),
                    ("USERPROFILE", profile),
                ],
                base.join("instance"),
            ),
            (
                "empty LABBY_HOME falls back to the user home",
                vec![("LABBY_HOME", ""), ("HOME", home)],
                base.join("home/.labby"),
            ),
            (
                "HOME precedes USERPROFILE",
                vec![("HOME", home), ("USERPROFILE", profile)],
                base.join("home/.labby"),
            ),
            (
                "USERPROFILE alone is the Windows fallback",
                vec![("USERPROFILE", profile)],
                base.join("profile/.labby"),
            ),
        ] {
            let resolved = InstallationPaths::resolve_with(lookup(&vars))
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(resolved.root(), expected, "{label}");
        }
    }

    #[test]
    fn resolve_with_reports_a_missing_or_invalid_root() {
        assert!(matches!(
            InstallationPaths::resolve_with(lookup(&[])),
            Err(InstallationError::HomeUnavailable)
        ));
        assert!(matches!(
            InstallationPaths::resolve_with(lookup(&[("HOME", ""), ("USERPROFILE", "")])),
            Err(InstallationError::HomeUnavailable)
        ));
        assert!(matches!(
            InstallationPaths::resolve_with(lookup(&[
                ("LABBY_HOME", "relative/root"),
                ("HOME", "/Users/operator"),
            ])),
            Err(InstallationError::RelativeRoot(root)) if root == Path::new("relative/root")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_with_rejects_a_symlinked_root() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let target = base.join("target");
        fs::create_dir(&target).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(matches!(
            InstallationPaths::resolve_with(lookup(&[("LABBY_HOME", link.to_str().unwrap())])),
            Err(InstallationError::InsecureRoot(root)) if root == link
        ));
    }

    #[test]
    fn a_refused_process_learns_who_holds_the_lock() {
        let directory = tempfile::tempdir().unwrap();
        let paths = InstallationPaths::from_root(directory.path().join("root")).unwrap();
        let own = format!("process {} (labby mcp)", std::process::id());
        let held = InstallationLifecycleLock::acquire_daemon_as(&paths, "labby mcp").unwrap();
        let refused = InstallationLifecycleLock::acquire_daemon(&paths).unwrap_err();
        // Windows locks the contents too, so the holder stays unknown there.
        if cfg!(unix) {
            assert!(refused.to_string().contains(&own), "{refused}");
        }
        drop(held);

        // Contents without a running process behind them are not reported.
        for stale in [
            "",
            "process 0 (labby mcp)",
            "process 2147483647 (labby mcp)",
            "junk",
        ] {
            fs::write(paths.lifecycle_lock(), stale).unwrap();
            let file = File::open(paths.lifecycle_lock()).unwrap();
            if cfg!(unix) {
                assert_eq!(read_lock_holder(file), None, "{stale}");
            }
        }
        InstallationLifecycleLock::acquire_offline(&paths).unwrap();
    }
}
