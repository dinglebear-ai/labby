//! CLI-only management helpers for the system `labby.service`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::dispatch::error::ToolError;

#[cfg(target_os = "macos")]
mod launchd;
mod microsandbox_image;

const SERVICE_NAME: &str = "labby.service";
const WATCHDOG_SERVICE_NAME: &str = "labby-watchdog.service";
const WATCHDOG_TIMER_NAME: &str = "labby-watchdog.timer";
const WATCHDOG_ESCALATION_NAME: &str = "labby-watchdog-escalation.service";
const SERVICE_INSTALLATION_ROOT: &str = "/home/labby/.labby";
const SYSTEM_UNIT_DIR: &str = "/etc/systemd/system";
const SERVICE_DROPIN_DIR: &str = "/etc/systemd/system/labby.service.d";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const READY_POLL_INTERVAL: Duration = Duration::from_millis(300);
const CAPTURE_BYTES: usize = 16 * 1024;
const PREVIOUS_HOST_RELEASE_DIR: &str = "/var/lib/labby/host-service-previous";
const HOST_SERVICE_ROLLBACK_JOURNAL: &str = "/var/lib/labby/host-service-rollback-journal";
const HOST_SERVICE_RESTORED_GARBAGE: &str = "/var/lib/labby/host-service-restored-garbage";
const HOST_SERVICE_PREVIOUS_GARBAGE: &str = "/var/lib/labby/host-service-previous-garbage";
const UPGRADE_ACTIVATED_MARKER: &str = "upgrade-activated";
/// Written once a failed change starts to put the journaled release back.
const RESTORE_STARTED_MARKER: &str = "restore-started";
const SYSTEM_BINARY: &str = "/usr/local/bin/labby";
const HOST_SERVICE_TRANSACTION_LOCK: &str = "/var/lib/labby/host-service.transaction.lock";
/// How long a lock without an owner counts as a starting installation.
const ABANDONED_LOCK_AGE: Duration = Duration::from_mins(10);
const SYSTEM_INSTALLER_TRANSACTION_LOCK: &str = "/usr/local/bin/.labby-install/transaction-lock";

#[derive(Debug)]
struct HostServiceTransactionLock {
    _file: std::fs::File,
}

#[derive(Debug)]
struct InstallerTransactionLock {
    path: PathBuf,
}

impl Drop for InstallerTransactionLock {
    fn drop(&mut self) {
        drop(release_installer_transaction_lock_at(
            &self.path,
            sync_parent_directory,
        ));
    }
}

fn acquire_installer_transaction_lock_at(
    path: &Path,
) -> Result<InstallerTransactionLock, ToolError> {
    acquire_installer_transaction_lock_with(path, probe_installer_owner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallerOwnerProbe {
    #[cfg(any(unix, test))]
    Alive,
    #[cfg(any(unix, test))]
    Dead,
    Unknown,
}

#[cfg(unix)]
fn probe_installer_owner(pid: i32) -> InstallerOwnerProbe {
    match nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None) {
        Ok(()) => InstallerOwnerProbe::Alive,
        Err(nix::errno::Errno::ESRCH) => InstallerOwnerProbe::Dead,
        Err(_) => InstallerOwnerProbe::Unknown,
    }
}

#[cfg(not(unix))]
fn probe_installer_owner(_pid: i32) -> InstallerOwnerProbe {
    // The shared system installer path is Unix-specific. If this code is ever
    // reached elsewhere, preserve the lock rather than guessing that it died.
    InstallerOwnerProbe::Unknown
}

fn acquire_installer_transaction_lock_with(
    path: &Path,
    probe_owner: impl Fn(i32) -> InstallerOwnerProbe,
) -> Result<InstallerTransactionLock, ToolError> {
    acquire_installer_transaction_lock_with_writer(path, probe_owner, atomic_write)
}

fn acquire_installer_transaction_lock_with_writer(
    path: &Path,
    probe_owner: impl Fn(i32) -> InstallerOwnerProbe,
    write_pid: impl FnOnce(&Path, &[u8]) -> Result<(), ToolError>,
) -> Result<InstallerTransactionLock, ToolError> {
    let parent = path.parent().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "host_service_transaction_lock_unsafe".into(),
        message: format!(
            "installer transaction lock has no parent: {}",
            path.display()
        ),
    })?;
    std::fs::create_dir_all(parent).map_err(io_error)?;
    if let Err(error) = std::fs::create_dir(path) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(io_error(error));
        }
        if let Some(holder) = installer_lock_holder(path, &probe_owner) {
            return Err(installer_lock_busy(path, &holder));
        }
        replace_abandoned_installer_lock(path, parent, &probe_owner)?;
    }
    let guard = InstallerTransactionLock {
        path: path.to_path_buf(),
    };
    write_pid(
        &path.join("pid"),
        format!("{}\n", std::process::id()).as_bytes(),
    )?;
    sync_parent_directory(parent).map_err(io_error)?;
    Ok(guard)
}

/// Who still uses the lock at `path`; `None` when it is abandoned. An owner
/// publishes its pid right after creating the directory, so a lock without one
/// is a starting installation until it is [`ABANDONED_LOCK_AGE`] old.
fn installer_lock_holder(
    path: &Path,
    probe_owner: &impl Fn(i32) -> InstallerOwnerProbe,
) -> Option<String> {
    let owner = std::fs::read_to_string(path.join("pid"))
        .ok()
        .and_then(|value| value.trim().parse::<i32>().ok())
        .filter(|pid| *pid > 0);
    let Some(owner) = owner else {
        return (!is_abandoned_age(path)).then(|| "another installation is starting".to_string());
    };
    match probe_owner(owner) {
        #[cfg(any(unix, test))]
        InstallerOwnerProbe::Dead => None,
        #[cfg(any(unix, test))]
        InstallerOwnerProbe::Alive => Some(format!("live owner pid {owner}")),
        InstallerOwnerProbe::Unknown => {
            Some(format!("owner pid {owner} could not be safely probed"))
        }
    }
}

fn is_abandoned_age(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > ABANDONED_LOCK_AGE)
}

/// Take the place of an abandoned lock. Only the holder of the `.takeover`
/// guard removes a lock, and it looks at the lock again first, so a lock that
/// another installation has just created is never removed.
fn replace_abandoned_installer_lock(
    path: &Path,
    parent: &Path,
    probe_owner: &impl Fn(i32) -> InstallerOwnerProbe,
) -> Result<(), ToolError> {
    let guard = PathBuf::from(format!("{}.takeover", path.display()));
    if is_abandoned_age(&guard) {
        drop(std::fs::remove_dir(&guard));
    }
    std::fs::create_dir(&guard)
        .map_err(|_| installer_lock_busy(path, "another installation is recovering the lock"))?;
    let replaced = (|| {
        if let Some(holder) = installer_lock_holder(path, probe_owner) {
            return Err(installer_lock_busy(path, &holder));
        }
        let stale = PathBuf::from(format!("{}.stale.{}", path.display(), std::process::id()));
        std::fs::rename(path, &stale)
            .map_err(|_| installer_lock_busy(path, "stale-lock takeover lost a race"))?;
        sync_parent_directory(parent).map_err(io_error)?;
        remove_directory_if_present(&stale)?;
        std::fs::create_dir(path)
            .map_err(|_| installer_lock_busy(path, "another installation won stale-lock recovery"))
    })();
    drop(std::fs::remove_dir(&guard));
    replaced
}

fn installer_lock_busy(path: &Path, detail: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "host_service_installer_transaction_busy".into(),
        message: format!(
            "another Labby installation owns `{}`: {detail}",
            path.display()
        ),
    }
}

fn release_installer_transaction_lock_at(
    path: &Path,
    sync_parent: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), ToolError> {
    remove_directory_if_present(path)?;
    if let Some(parent) = path.parent() {
        sync_parent(parent).map_err(io_error)?;
    }
    Ok(())
}

fn acquire_binary_transaction_locks()
-> Result<(InstallerTransactionLock, HostServiceTransactionLock), ToolError> {
    acquire_binary_transaction_locks_at(
        Path::new(SYSTEM_INSTALLER_TRANSACTION_LOCK),
        Path::new(HOST_SERVICE_TRANSACTION_LOCK),
    )
}

fn acquire_binary_transaction_locks_at(
    installer: &Path,
    host_service: &Path,
) -> Result<(InstallerTransactionLock, HostServiceTransactionLock), ToolError> {
    // The script knows only the installer lock, so always take it first.
    let installer = acquire_installer_transaction_lock_at(installer)?;
    let host_service = acquire_host_service_transaction_lock_at(host_service)?;
    Ok((installer, host_service))
}

fn acquire_host_service_transaction_lock() -> Result<HostServiceTransactionLock, ToolError> {
    acquire_host_service_transaction_lock_at(Path::new(HOST_SERVICE_TRANSACTION_LOCK))
}

fn acquire_host_service_transaction_lock_at(
    path: &Path,
) -> Result<HostServiceTransactionLock, ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_error)?;
    }
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && metadata.file_type().is_symlink()
    {
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_transaction_lock_unsafe".into(),
            message: format!(
                "host-service transaction lock is a symlink: {}",
                path.display()
            ),
        });
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(io_error)?;
    if !file.metadata().map_err(io_error)?.is_file() {
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_transaction_lock_unsafe".into(),
            message: "host-service transaction lock is not a regular file".into(),
        });
    }
    file.lock().map_err(io_error)?;
    Ok(HostServiceTransactionLock { _file: file })
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct HostServiceStatus {
    pub installed: bool,
    pub load_state: Option<String>,
    pub active_state: Option<String>,
    pub sub_state: Option<String>,
    pub main_pid: Option<u32>,
    pub exec_main_status: Option<i32>,
    pub unit_path: PathBuf,
    pub process_exe: Option<PathBuf>,
    pub local_ready: Option<bool>,
    pub local_ready_error: Option<String>,
    pub ready_owned_by_service: Option<bool>,
    /// Set while an upgrade or rollback runs, and after one was cut off.
    pub unfinished_change: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct HostServiceOutcome {
    pub ok: bool,
    pub changed: bool,
    pub message: String,
    pub unit_path: PathBuf,
    pub stdout: String,
    pub stderr: String,
}

/// Where the service answers on this host: the configured listen address as the
/// host part of a URL, and the port.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalAddress {
    host: String,
    port: u16,
}

struct CommandCapture {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapturedActiveState {
    Active,
    Inactive,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapturedUnitFileState {
    Enabled,
    EnabledRuntime,
    Disabled,
}

impl CapturedActiveState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Inactive => "inactive",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Result<Self, ToolError> {
        match value {
            "active" => Ok(Self::Active),
            "inactive" => Ok(Self::Inactive),
            "failed" => Ok(Self::Failed),
            _ => Err(ToolError::Sdk {
                sdk_kind: "host_service_previous_manifest_invalid".into(),
                message: format!("invalid retained ActiveState `{value}`"),
            }),
        }
    }
}

impl CapturedUnitFileState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::EnabledRuntime => "enabled-runtime",
            Self::Disabled => "disabled",
        }
    }

    fn parse(value: &str) -> Result<Self, ToolError> {
        match value {
            "enabled" => Ok(Self::Enabled),
            "enabled-runtime" => Ok(Self::EnabledRuntime),
            "disabled" => Ok(Self::Disabled),
            _ => Err(ToolError::Sdk {
                sdk_kind: "host_service_previous_manifest_invalid".into(),
                message: format!("invalid retained UnitFileState `{value}`"),
            }),
        }
    }
}

pub(crate) async fn unit() -> Result<String, ToolError> {
    Ok(unit_text().to_string())
}

pub(crate) async fn install() -> Result<HostServiceOutcome, ToolError> {
    let _transaction = acquire_host_service_transaction_lock()?;
    prepare_host_service_mutation().await?;
    let address = preflight_port_available("install").await?;
    let path = unit_path();
    let text = unit_text();
    std::fs::create_dir_all(unit_dir()).map_err(io_error)?;
    let snapshot = HostServiceSnapshot::capture(&path).await?;
    let changed = std::fs::read_to_string(&path).ok().as_deref() != Some(text);
    match install_commit(&address, path.clone(), text, changed).await {
        Ok(outcome) => Ok(outcome),
        Err(primary) => match snapshot.rollback(&path).await {
            Ok(()) => Err(host_transaction_failure(&primary, None)),
            Err(rollback) => Err(host_transaction_failure(&primary, Some(&rollback))),
        },
    }
}

/// Install the service on a host being provisioned. The unit runs
/// `/usr/local/bin/labby`, which the binary installer does not create by
/// default, so place the running binary there when nothing is.
pub(crate) async fn provision() -> Result<HostServiceOutcome, ToolError> {
    if Path::new(SYSTEM_BINARY).exists() {
        return install().await;
    }
    install_self_transaction(&std::env::current_exe().map_err(io_error)?).await
}

fn persist_previous_host_release_at(
    root: &Path,
    binary: Option<&[u8]>,
    state: Option<(CapturedActiveState, CapturedUnitFileState)>,
    unit: Option<&[u8]>,
    dropins: &DirectorySnapshot,
) -> Result<(), ToolError> {
    persist_previous_host_release_with_checkpoint(root, binary, state, unit, dropins, || Ok(()))
}

fn persist_full_recovery_journal(
    root: &Path,
    binary: Option<&[u8]>,
    snapshot: &HostServiceSnapshot,
) -> Result<(), ToolError> {
    persist_full_recovery_journal_with_checkpoint(root, binary, snapshot, |_| Ok(()))
}

fn recovery_journal_staging_path(root: &Path) -> PathBuf {
    root.with_extension("staging")
}

fn persist_full_recovery_journal_with_checkpoint(
    root: &Path,
    binary: Option<&[u8]>,
    snapshot: &HostServiceSnapshot,
    mut checkpoint: impl FnMut(&str) -> Result<(), ToolError>,
) -> Result<(), ToolError> {
    if root.exists() {
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_recovery_journal_exists".into(),
            message: format!(
                "refusing to replace existing recovery journal `{}`",
                root.display()
            ),
        });
    }
    let staging = recovery_journal_staging_path(root);
    remove_directory_if_present(&staging)?;
    let state = snapshot
        .unit
        .as_ref()
        .map(|_| (snapshot.active, snapshot.enabled));
    persist_previous_host_release_at(
        &staging,
        binary,
        state,
        snapshot.unit.as_deref(),
        &snapshot.dropins,
    )?;
    checkpoint("base-manifest")?;
    for (name, bytes) in [
        ("watchdog.service", snapshot.watchdog_service.as_deref()),
        ("watchdog.timer", snapshot.watchdog_timer.as_deref()),
        (
            "watchdog-escalation.service",
            snapshot.watchdog_escalation.as_deref(),
        ),
    ] {
        restore_optional(&staging.join(name), bytes)?;
        checkpoint(name)?;
    }
    let optional_hash = |bytes: Option<&[u8]>| bytes.map(sha256).unwrap_or_default();
    atomic_write(
        &staging.join("full-manifest"),
        format!(
            "watchdog_service_present={}\nwatchdog_service_sha256={}\nwatchdog_timer_present={}\nwatchdog_timer_sha256={}\nwatchdog_escalation_present={}\nwatchdog_escalation_sha256={}\nwatchdog_active={}\nwatchdog_enabled={}\n",
            snapshot.watchdog_service.is_some(), optional_hash(snapshot.watchdog_service.as_deref()),
            snapshot.watchdog_timer.is_some(), optional_hash(snapshot.watchdog_timer.as_deref()),
            snapshot.watchdog_escalation.is_some(), optional_hash(snapshot.watchdog_escalation.as_deref()),
            snapshot.watchdog_active.as_str(), snapshot.watchdog_enabled.as_str(),
        ).as_bytes(),
    )?;
    checkpoint("full-manifest")?;
    sync_parent_directory(&staging).map_err(io_error)?;
    rename_and_sync_parent(&staging, root)
}

fn persist_previous_host_release_with_checkpoint(
    root: &Path,
    binary: Option<&[u8]>,
    state: Option<(CapturedActiveState, CapturedUnitFileState)>,
    unit: Option<&[u8]>,
    dropins: &DirectorySnapshot,
    after_binary_write: impl FnOnce() -> Result<(), ToolError>,
) -> Result<(), ToolError> {
    let (active, enabled) = state.unwrap_or((
        CapturedActiveState::Inactive,
        CapturedUnitFileState::Disabled,
    ));
    let binary_path = root.join("labby");
    let manifest_path = root.join("manifest");
    let previous_binary = read_optional(&binary_path)?;
    let previous_manifest = read_optional(&manifest_path)?;
    let unit_path = root.join("labby.service");
    let previous_unit = read_optional(&unit_path)?;
    let dropins_path = root.join("labby.service.d");
    let previous_dropins = DirectorySnapshot::capture(&dropins_path)?;
    std::fs::create_dir_all(root).map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).map_err(io_error)?;
    }
    let publication = (|| {
        restore_executable(&binary_path, binary)?;
        restore_optional(&unit_path, unit)?;
        dropins.restore(&dropins_path)?;
        after_binary_write()?;
        atomic_write(
            &manifest_path,
            format!(
                "active={}\nenabled={}\nbinary_present={}\nunit_present={}\nbinary_sha256={}\nunit_sha256={}\ndropins_sha256={}\n",
                active.as_str(),
                enabled.as_str(),
                binary.is_some(),
                unit.is_some(),
                binary.map(sha256).unwrap_or_default(),
                unit.map(sha256).unwrap_or_default(),
                dropins_sha256(dropins)?
            )
            .as_bytes(),
        )
    })();
    if let Err(primary) = publication {
        // Retention is a pair: preserving active service state is insufficient
        // if a failed upgrade leaves an older manifest beside a newer binary.
        let mut failures = Vec::new();
        collect_restore(
            &mut failures,
            "retained binary",
            restore_executable(&binary_path, previous_binary.as_deref()),
        );
        collect_restore(
            &mut failures,
            "retained manifest",
            restore_optional(&manifest_path, previous_manifest.as_deref()),
        );
        collect_restore(
            &mut failures,
            "retained unit",
            restore_optional(&unit_path, previous_unit.as_deref()),
        );
        collect_restore(
            &mut failures,
            "retained drop-ins",
            previous_dropins.restore(&dropins_path),
        );
        if failures.is_empty() {
            return Err(primary);
        }
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_previous_release_restore_failed".into(),
            message: format!(
                "previous release retention failed: {}; restoring retained release failed: {}",
                primary.user_message(),
                failures.join("; ")
            ),
        });
    }
    Ok(())
}

pub(crate) async fn rollback_previous_release() -> Result<HostServiceOutcome, ToolError> {
    let _transactions = acquire_binary_transaction_locks()?;
    prepare_host_service_mutation().await?;
    let root = Path::new(PREVIOUS_HOST_RELEASE_DIR);
    let full_retained = root.join("full-manifest").exists();
    let (retained, retained_snapshot) = if full_retained {
        let (retained, snapshot) = load_full_recovery_snapshot_at(root)?;
        (retained, Some(snapshot))
    } else {
        (load_previous_host_release_at(root)?, None)
    };
    let destination = Path::new(SYSTEM_BINARY);
    let current = read_optional(destination)?;
    let unit_path = unit_path();
    let current_service = HostServiceSnapshot::capture(&unit_path).await?;
    let message = release_rollback_message(&retained.dropins, &current_service.dropins)?;
    persist_full_recovery_journal(
        Path::new(HOST_SERVICE_ROLLBACK_JOURNAL),
        current.as_deref(),
        &current_service,
    )?;
    let activation = async {
        if let Some(snapshot) = retained_snapshot {
            restore_executable(destination, retained.binary.as_deref())?;
            snapshot.rollback(&unit_path).await
        } else {
            restore_retained_generation_files_at(&retained, destination, &unit_path)?;
            run_systemctl(&["daemon-reload"]).await?;
            restore_captured_unit_file_state(SERVICE_NAME, retained.enabled).await?;
            restore_captured_active_state(SERVICE_NAME, retained.active).await
        }
    }
    .await;
    if let Err(primary) = activation {
        mark_restore_started();
        let binary_restore = restore_executable(destination, current.as_deref());
        let service_restore = current_service.rollback(&unit_path).await;
        let journal_cleanup = if binary_restore.is_ok() && service_restore.is_ok() {
            retire_recovery_journal()
        } else {
            Ok(())
        };
        return Err(release_rollback_failure(
            &primary,
            binary_restore,
            service_restore,
            journal_cleanup,
        ));
    }
    atomic_write(
        &Path::new(HOST_SERVICE_ROLLBACK_JOURNAL).join("committed"),
        b"previous-generation-active\n",
    )?;
    finish_committed_host_service_rollback_at(Path::new(HOST_SERVICE_ROLLBACK_JOURNAL), root)?;
    Ok(HostServiceOutcome {
        ok: true,
        changed: true,
        message,
        unit_path,
        stdout: String::new(),
        stderr: String::new(),
    })
}

fn release_rollback_failure(
    primary: &ToolError,
    binary_restore: Result<(), ToolError>,
    service_restore: Result<(), ToolError>,
    journal_cleanup: Result<(), ToolError>,
) -> ToolError {
    let mut failures = Vec::new();
    collect_restore(&mut failures, "binary", binary_restore);
    collect_restore(&mut failures, "service", service_restore);
    collect_restore(&mut failures, "journal", journal_cleanup);
    let candidate = if failures.is_empty() {
        "the current release was restored".to_string()
    } else {
        format!(
            "restoring the current release left residual failures: {}",
            failures.join("; ")
        )
    };
    ToolError::Sdk {
        sdk_kind: "host_service_release_rollback_failed".into(),
        message: format!(
            "previous host release activation failed: {}; {candidate}",
            primary.user_message()
        ),
    }
}

fn release_rollback_message(
    retained: &DirectorySnapshot,
    current: &DirectorySnapshot,
) -> Result<String, ToolError> {
    let mut message = "restored the retained previous host release; .env, config.toml and service drop-ins were left as they are".to_string();
    if dropins_sha256(retained)? != dropins_sha256(current)? {
        message.push_str(&format!(
            "; the drop-ins in {SERVICE_DROPIN_DIR} changed since that release was replaced, so check that they still suit it"
        ));
    }
    Ok(message)
}

fn parse_previous_host_manifest(
    text: &str,
) -> Result<(CapturedActiveState, CapturedUnitFileState), ToolError> {
    let props = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect::<BTreeMap<_, _>>();
    Ok((
        CapturedActiveState::parse(props.get("active").copied().unwrap_or(""))?,
        CapturedUnitFileState::parse(props.get("enabled").copied().unwrap_or(""))?,
    ))
}

#[derive(Debug)]
struct RetainedHostRelease {
    binary: Option<Vec<u8>>,
    unit: Option<Vec<u8>>,
    dropins: DirectorySnapshot,
    active: CapturedActiveState,
    enabled: CapturedUnitFileState,
}

fn load_previous_host_release_at(root: &Path) -> Result<RetainedHostRelease, ToolError> {
    let integrity_error = |message: String| ToolError::Sdk {
        sdk_kind: "host_service_previous_generation_invalid".into(),
        message,
    };
    let manifest = std::fs::read_to_string(root.join("manifest")).map_err(|error| {
        integrity_error(format!(
            "retained host-service manifest is unavailable: {error}"
        ))
    })?;
    let props = manifest
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect::<BTreeMap<_, _>>();
    let (active, enabled) = parse_previous_host_manifest(&manifest)?;
    let presence = |label: &str| -> Result<bool, ToolError> {
        match props.get(label).copied() {
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            None => Ok(true),
            Some(value) => Err(integrity_error(format!(
                "invalid retained {label} `{value}`"
            ))),
        }
    };
    let binary_present = presence("binary_present")?;
    let binary = if binary_present {
        Some(std::fs::read(root.join("labby")).map_err(|error| {
            integrity_error(format!(
                "retained host-service binary is unavailable: {error}"
            ))
        })?)
    } else {
        if root.join("labby").exists() {
            return Err(integrity_error(
                "retained host-service binary exists despite absent marker".into(),
            ));
        }
        None
    };
    let unit_present = presence("unit_present")?;
    let unit = if unit_present {
        Some(std::fs::read(root.join("labby.service")).map_err(|error| {
            integrity_error(format!(
                "retained host-service unit is unavailable: {error}"
            ))
        })?)
    } else {
        if root.join("labby.service").exists() {
            return Err(integrity_error(
                "retained host-service unit exists despite absent marker".into(),
            ));
        }
        None
    };
    let dropins = DirectorySnapshot::capture(&root.join("labby.service.d"))?;
    for (label, actual) in [
        (
            "binary_sha256",
            binary.as_deref().map(sha256).unwrap_or_default(),
        ),
        (
            "unit_sha256",
            unit.as_deref().map(sha256).unwrap_or_default(),
        ),
        ("dropins_sha256", dropins_sha256(&dropins)?),
    ] {
        let expected = props.get(label).copied().ok_or_else(|| {
            integrity_error(format!("retained host-service manifest is missing {label}"))
        })?;
        if expected != actual {
            return Err(integrity_error(format!(
                "retained host-service {label} mismatch: expected {expected}, found {actual}"
            )));
        }
    }
    Ok(RetainedHostRelease {
        binary,
        unit,
        dropins,
        active,
        enabled,
    })
}

fn load_full_recovery_snapshot_at(
    root: &Path,
) -> Result<(RetainedHostRelease, HostServiceSnapshot), ToolError> {
    let retained = load_previous_host_release_at(root)?;
    let text =
        std::fs::read_to_string(root.join("full-manifest")).map_err(|error| ToolError::Sdk {
            sdk_kind: "host_service_previous_generation_invalid".into(),
            message: format!("full recovery manifest is unavailable: {error}"),
        })?;
    let props = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect::<BTreeMap<_, _>>();
    let optional =
        |name: &str, present_key: &str, hash_key: &str| -> Result<Option<Vec<u8>>, ToolError> {
            let present = props
                .get(present_key)
                .copied()
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "host_service_previous_generation_invalid".into(),
                    message: format!("full recovery manifest is missing {present_key}"),
                })?;
            let path = root.join(name);
            match present {
                "false" if path.exists() => Err(ToolError::Sdk {
                    sdk_kind: "host_service_previous_generation_invalid".into(),
                    message: format!("{name} exists despite absent marker"),
                }),
                "false" => Ok(None),
                "true" => {
                    let bytes = std::fs::read(&path).map_err(io_error)?;
                    let expected = props.get(hash_key).copied().unwrap_or("");
                    if sha256(&bytes) != expected {
                        return Err(ToolError::Sdk {
                            sdk_kind: "host_service_previous_generation_invalid".into(),
                            message: format!("{name} integrity mismatch"),
                        });
                    }
                    Ok(Some(bytes))
                }
                value => Err(ToolError::Sdk {
                    sdk_kind: "host_service_previous_generation_invalid".into(),
                    message: format!("invalid {present_key} `{value}`"),
                }),
            }
        };
    let snapshot = HostServiceSnapshot {
        unit: retained.unit.clone(),
        watchdog_service: optional(
            "watchdog.service",
            "watchdog_service_present",
            "watchdog_service_sha256",
        )?,
        watchdog_timer: optional(
            "watchdog.timer",
            "watchdog_timer_present",
            "watchdog_timer_sha256",
        )?,
        watchdog_escalation: optional(
            "watchdog-escalation.service",
            "watchdog_escalation_present",
            "watchdog_escalation_sha256",
        )?,
        active: retained.active,
        enabled: retained.enabled,
        watchdog_active: CapturedActiveState::parse(
            props.get("watchdog_active").copied().unwrap_or(""),
        )?,
        watchdog_enabled: CapturedUnitFileState::parse(
            props.get("watchdog_enabled").copied().unwrap_or(""),
        )?,
        dropins: DirectorySnapshot {
            existed: retained.dropins.existed,
            files: retained.dropins.files.clone(),
        },
    };
    Ok((retained, snapshot))
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn dropins_sha256(snapshot: &DirectorySnapshot) -> Result<String, ToolError> {
    let mut files = snapshot
        .files
        .iter()
        .map(|(name, bytes)| {
            name.to_str()
                .map(|name| (name, bytes.as_slice()))
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "host_service_state_capture_failed".into(),
                    message: "service drop-in name is not valid UTF-8".into(),
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    files.sort_unstable_by_key(|(name, _)| *name);
    let mut digest = Sha256::new();
    digest.update([u8::from(snapshot.existed)]);
    digest.update((files.len() as u64).to_be_bytes());
    for (name, bytes) in files {
        digest.update((name.len() as u64).to_be_bytes());
        digest.update(name.as_bytes());
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    }
    Ok(hex::encode(digest.finalize()))
}

fn restore_retained_generation_files_at(
    retained: &RetainedHostRelease,
    binary_path: &Path,
    unit_path: &Path,
) -> Result<(), ToolError> {
    restore_executable(binary_path, retained.binary.as_deref())?;
    restore_optional(unit_path, retained.unit.as_deref())
}

/// What the next command makes of a change that never finished.
enum UnfinishedChange {
    /// The installed release was never replaced; there is nothing to undo.
    NotStarted,
    /// The installed release was replaced. It stays, and the retained release
    /// is the one that `labby host service rollback` returns to.
    Kept,
    /// The change had failed and its restore had put the binary back. The rest
    /// of that restore is still due.
    RestoreDue(Box<HostServiceSnapshot>),
}

/// Settle a journal without a completion marker. The cut can be weeks old, and
/// the newer release may have served and upgraded its databases since, so the
/// installed binary is never replaced here.
fn settle_unfinished_change_at(
    journal: &Path,
    restored_garbage: &Path,
    previous: &Path,
    previous_garbage: &Path,
    binary: &Path,
) -> Result<UnfinishedChange, ToolError> {
    let (journaled, snapshot) = load_full_recovery_snapshot_at(journal)?;
    let installed = read_optional(binary)?;
    if installed == journaled.binary {
        if journal.join(RESTORE_STARTED_MARKER).exists() {
            return Ok(UnfinishedChange::RestoreDue(Box::new(snapshot)));
        }
        retire_recovery_journal_at(journal, restored_garbage)?;
        return Ok(UnfinishedChange::NotStarted);
    }
    if installed.is_some() {
        // The cut can fall between the file replacement and its mode change.
        set_executable_permissions(binary)?;
    }
    let rollback_began = installed.is_some()
        && load_previous_host_release_at(previous)
            .is_ok_and(|retained| retained.binary == installed);
    if rollback_began {
        // Keep the retained release, so that `rollback` can finish.
        retire_recovery_journal_at(journal, restored_garbage)?;
    } else {
        commit_upgrade_journal_as_previous_at(journal, previous, previous_garbage)?;
    }
    Ok(UnfinishedChange::Kept)
}

/// Returns whether a cut-off change left its release installed.
async fn settle_unfinished_change() -> Result<bool, ToolError> {
    let journal = Path::new(HOST_SERVICE_ROLLBACK_JOURNAL);
    if !journal.exists() {
        return Ok(false);
    }
    if journal.join("committed").exists() {
        finish_committed_host_service_rollback_at(journal, Path::new(PREVIOUS_HOST_RELEASE_DIR))?;
        return Ok(false);
    }
    if journal.join(UPGRADE_ACTIVATED_MARKER).exists() {
        commit_upgrade_journal_as_previous()?;
        return Ok(false);
    }
    match settle_unfinished_change_at(
        journal,
        Path::new(HOST_SERVICE_RESTORED_GARBAGE),
        Path::new(PREVIOUS_HOST_RELEASE_DIR),
        Path::new(HOST_SERVICE_PREVIOUS_GARBAGE),
        Path::new(SYSTEM_BINARY),
    )? {
        UnfinishedChange::NotStarted => Ok(false),
        UnfinishedChange::Kept => Ok(true),
        UnfinishedChange::RestoreDue(snapshot) => {
            snapshot.rollback(&unit_path()).await?;
            retire_recovery_journal()?;
            Ok(false)
        }
    }
}

/// A failed change is about to put the journaled release back. Without the
/// marker, a later command would leave a half-finished restore as it is.
fn mark_restore_started() {
    drop(atomic_write(
        &Path::new(HOST_SERVICE_ROLLBACK_JOURNAL).join(RESTORE_STARTED_MARKER),
        b"journaled-release-restoring\n",
    ));
}

/// Returns whether a cut-off change left its release installed.
async fn prepare_host_service_mutation() -> Result<bool, ToolError> {
    remove_directory_if_present(Path::new(HOST_SERVICE_RESTORED_GARBAGE))?;
    remove_directory_if_present(&recovery_journal_staging_path(Path::new(
        HOST_SERVICE_ROLLBACK_JOURNAL,
    )))?;
    let kept = settle_unfinished_change().await?;
    remove_directory_if_present(Path::new(HOST_SERVICE_PREVIOUS_GARBAGE))?;
    Ok(kept)
}

fn retire_recovery_journal() -> Result<(), ToolError> {
    retire_recovery_journal_at(
        Path::new(HOST_SERVICE_ROLLBACK_JOURNAL),
        Path::new(HOST_SERVICE_RESTORED_GARBAGE),
    )
}

fn retire_recovery_journal_at(journal: &Path, garbage: &Path) -> Result<(), ToolError> {
    if !journal.exists() {
        return Ok(());
    }
    if garbage.exists() {
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_journal_cleanup_failed".into(),
            message: format!("recovery garbage still exists: {}", garbage.display()),
        });
    }
    rename_and_sync_parent(journal, garbage)?;
    remove_directory_if_present(garbage)
}

fn rename_and_sync_parent(from: &Path, to: &Path) -> Result<(), ToolError> {
    rename_and_sync_parent_with(from, to, sync_parent_directory)
}

fn rename_and_sync_parent_with(
    from: &Path,
    to: &Path,
    sync_parent: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), ToolError> {
    std::fs::rename(from, to).map_err(io_error)?;
    let parent = to.parent().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "host_service_parent_sync_failed".into(),
        message: format!("path has no parent directory: {}", to.display()),
    })?;
    sync_parent(parent).map_err(|error| ToolError::Sdk {
        sdk_kind: "host_service_parent_sync_failed".into(),
        message: format!(
            "failed to sync `{}` after rename: {error}",
            parent.display()
        ),
    })
}

fn remove_directory_if_present(path: &Path) -> Result<(), ToolError> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => {
            if let Some(parent) = path.parent() {
                sync_parent_directory(parent).map_err(io_error)?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
    }
}

fn finish_committed_host_service_rollback_at(
    journal: &Path,
    previous: &Path,
) -> Result<(), ToolError> {
    remove_directory_if_present(previous)?;
    let garbage = recovery_garbage_path(journal);
    retire_recovery_journal_at(journal, &garbage)
}

fn recovery_garbage_path(journal: &Path) -> PathBuf {
    if journal == Path::new(HOST_SERVICE_ROLLBACK_JOURNAL) {
        PathBuf::from(HOST_SERVICE_RESTORED_GARBAGE)
    } else {
        journal.with_extension("restored-garbage")
    }
}

fn commit_upgrade_journal_as_previous() -> Result<(), ToolError> {
    commit_upgrade_journal_as_previous_at(
        Path::new(HOST_SERVICE_ROLLBACK_JOURNAL),
        Path::new(PREVIOUS_HOST_RELEASE_DIR),
        Path::new(HOST_SERVICE_PREVIOUS_GARBAGE),
    )
}

fn commit_upgrade_journal_as_previous_at(
    journal: &Path,
    previous: &Path,
    garbage: &Path,
) -> Result<(), ToolError> {
    if !journal.exists() {
        return Ok(());
    }
    if previous.exists() {
        if garbage.exists() {
            return Err(ToolError::Sdk {
                sdk_kind: "host_service_previous_cleanup_failed".into(),
                message: format!(
                    "previous-generation garbage still exists: {}",
                    garbage.display()
                ),
            });
        }
        rename_and_sync_parent(previous, garbage)?;
    }
    if let Err(error) = rename_and_sync_parent(journal, previous) {
        if garbage.exists() {
            drop(rename_and_sync_parent(garbage, previous));
        }
        return Err(error);
    }
    remove_directory_if_present(garbage)
}

pub(crate) async fn install_self_transaction(
    source: &Path,
) -> Result<HostServiceOutcome, ToolError> {
    let _transactions = acquire_binary_transaction_locks()?;
    let kept_unfinished = prepare_host_service_mutation().await?;
    let address = preflight_port_available("install").await?;
    let path = unit_path();
    let text = unit_text();
    std::fs::create_dir_all(unit_dir()).map_err(io_error)?;
    let snapshot = HostServiceSnapshot::capture(&path).await?;
    let destination = Path::new(SYSTEM_BINARY);
    let prior_binary = read_optional(destination)?;
    // Repeating an upgrade that was cut off: the retained release is already the
    // one before it, and must not be replaced by the one being installed.
    let finishes_unfinished = kept_unfinished && prior_binary == read_optional(source)?;
    let changed = snapshot.unit.as_deref() != Some(text.as_bytes());
    persist_full_recovery_journal(
        Path::new(HOST_SERVICE_ROLLBACK_JOURNAL),
        prior_binary.as_deref(),
        &snapshot,
    )?;
    let result = run_self_install_transaction(
        destination,
        prior_binary.as_deref(),
        async {
            let outcome = async {
                install_executable(source, destination)?;
                install_commit(&address, path.clone(), text, changed).await
            }
            .await;
            if outcome.is_err() {
                mark_restore_started();
            }
            outcome
        },
        || snapshot.rollback(&path),
    )
    .await;
    match result {
        Ok(outcome) => {
            if finishes_unfinished {
                retire_recovery_journal()?;
            } else if Path::new(HOST_SERVICE_ROLLBACK_JOURNAL).exists() {
                atomic_write(
                    &Path::new(HOST_SERVICE_ROLLBACK_JOURNAL).join(UPGRADE_ACTIVATED_MARKER),
                    b"candidate-generation-active\n",
                )?;
                commit_upgrade_journal_as_previous()?;
            }
            Ok(outcome)
        }
        Err(error) if error.kind() == "host_service_upgrade_rolled_back" => {
            retire_recovery_journal()?;
            Err(error)
        }
        Err(error) => Err(error),
    }
}

/// Binary replacement, activation, and recovery retention share one rollback
/// boundary, including failures after an atomic file replacement committed.
async fn run_self_install_transaction<F, R, RF>(
    destination: &Path,
    prior_binary: Option<&[u8]>,
    operation: F,
    restore_service: R,
) -> Result<HostServiceOutcome, ToolError>
where
    F: Future<Output = Result<HostServiceOutcome, ToolError>>,
    R: FnOnce() -> RF,
    RF: Future<Output = Result<(), ToolError>>,
{
    match operation.await {
        Ok(outcome) => Ok(outcome),
        Err(primary) => {
            let mut failures = Vec::new();
            collect_restore(
                &mut failures,
                "prior binary",
                restore_executable(destination, prior_binary),
            );
            collect_restore(
                &mut failures,
                "prior service snapshot",
                restore_service().await,
            );
            if failures.is_empty() {
                Err(ToolError::Sdk {
                    sdk_kind: "host_service_upgrade_rolled_back".into(),
                    message: format!(
                        "host-service upgrade failed and the prior binary/service state was restored: {}",
                        primary.user_message()
                    ),
                })
            } else {
                Err(ToolError::Sdk {
                    sdk_kind: "host_service_upgrade_rollback_failed".into(),
                    message: format!(
                        "host-service upgrade failed: {}; rollback residuals: {}",
                        primary.user_message(),
                        failures.join("; ")
                    ),
                })
            }
        }
    }
}

fn install_executable(source: &Path, destination: &Path) -> Result<(), ToolError> {
    install_executable_with_permissions(source, destination, set_executable_permissions)
}

fn install_executable_with_permissions(
    source: &Path,
    destination: &Path,
    permissions: impl FnOnce(&Path) -> Result<(), ToolError>,
) -> Result<(), ToolError> {
    let bytes = std::fs::read(source).map_err(io_error)?;
    atomic_write(destination, &bytes)?;
    permissions(destination)
}

fn set_executable_permissions(destination: &Path) -> Result<(), ToolError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(destination, std::fs::Permissions::from_mode(0o755))
            .map_err(io_error)?;
    }
    #[cfg(not(unix))]
    let _ = destination;
    Ok(())
}

fn restore_executable(destination: &Path, prior: Option<&[u8]>) -> Result<(), ToolError> {
    match prior {
        Some(bytes) => {
            atomic_write(destination, bytes)?;
            set_executable_permissions(destination)
        }
        None => match std::fs::remove_file(destination) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_error(error)),
        },
    }
}

async fn install_commit(
    address: &LocalAddress,
    path: PathBuf,
    text: &str,
    changed: bool,
) -> Result<HostServiceOutcome, ToolError> {
    if changed {
        atomic_write(&path, text.as_bytes())?;
        host_checkpoint("unit-write")?;
    }

    let mut stdout = String::new();
    let mut stderr = String::new();
    append_optional_verify(&path, &mut stdout, &mut stderr).await?;
    host_checkpoint("unit-verify")?;
    let daemon = run_systemctl(&["daemon-reload"]).await?;
    stdout.push_str(&daemon.stdout);
    stderr.push_str(&daemon.stderr);
    host_checkpoint("daemon-reload")?;
    let enable = run_systemctl(&["enable", SERVICE_NAME]).await?;
    stdout.push_str(&enable.stdout);
    stderr.push_str(&enable.stderr);
    host_checkpoint("enable")?;
    adopt_earlier_watchdog_record().await?;
    let watchdog_requested =
        std::env::var_os("LABBY_HOST_WATCHDOG").as_deref() == Some(std::ffi::OsStr::new("1"));
    if write_watchdog_units(
        &unit_dir(),
        Path::new(SERVICE_INSTALLATION_ROOT),
        watchdog_requested,
    )? {
        host_checkpoint("watchdog-units")?;
        let reload = run_systemctl(&["daemon-reload"]).await?;
        stdout.push_str(&reload.stdout);
        stderr.push_str(&reload.stderr);
        host_checkpoint("watchdog-reload")?;
    }
    if watchdog_requested {
        let watchdog = run_systemctl(&["enable", "--now", WATCHDOG_TIMER_NAME]).await?;
        stdout.push_str(&watchdog.stdout);
        stderr.push_str(&watchdog.stderr);
        host_checkpoint("watchdog-enable")?;
    }
    provision_oauth_encryption_key_before_restart().await?;
    host_checkpoint("credential-provision")?;
    microsandbox_image::prepare_before_restart().await?;
    host_checkpoint("sandbox-prepare")?;
    let restart = run_systemctl(&["restart", SERVICE_NAME]).await?;
    stdout.push_str(&restart.stdout);
    stderr.push_str(&restart.stderr);
    host_checkpoint("restart")?;
    if let Err(err) = poll_ready(address).await {
        stderr.push_str(&format!("\nreadiness failed: {err}"));
        return Err(ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!(
                "installed {SERVICE_NAME}, but local readiness did not pass: {err}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            ),
        });
    }
    host_checkpoint("readiness")?;
    Ok(HostServiceOutcome {
        ok: true,
        changed,
        message: format!("{SERVICE_NAME} installed and running"),
        unit_path: path,
        stdout,
        stderr,
    })
}

fn host_checkpoint(label: &str) -> Result<(), ToolError> {
    host_checkpoint_from(
        std::env::var("LABBY_HOST_SERVICE_FAIL_AFTER")
            .ok()
            .as_deref(),
        label,
    )
}

fn host_checkpoint_from(configured: Option<&str>, label: &str) -> Result<(), ToolError> {
    if configured == Some(label) {
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_injected_failure".into(),
            message: format!("injected host-service activation failure after {label}"),
        });
    }
    Ok(())
}

/// The release-owned service state that a rollback puts back.
///
/// The service `.env`, its backups and `config.toml` are not part of it: they
/// belong to the operator and to the running service. Credentials can change at
/// any time, and an encryption key that this transaction added may already
/// protect stored provider credentials. Drop-ins hold settings as well. They are
/// captured to report a difference, never to be written back.
struct HostServiceSnapshot {
    unit: Option<Vec<u8>>,
    watchdog_service: Option<Vec<u8>>,
    watchdog_timer: Option<Vec<u8>>,
    watchdog_escalation: Option<Vec<u8>>,
    active: CapturedActiveState,
    enabled: CapturedUnitFileState,
    watchdog_active: CapturedActiveState,
    watchdog_enabled: CapturedUnitFileState,
    dropins: DirectorySnapshot,
}

#[derive(Debug)]
struct DirectorySnapshot {
    existed: bool,
    files: Vec<(std::ffi::OsString, Vec<u8>)>,
}

impl HostServiceSnapshot {
    async fn capture(path: &Path) -> Result<Self, ToolError> {
        let unit = read_optional(path)?;
        let watchdog_service = read_optional(&unit_dir().join(WATCHDOG_SERVICE_NAME))?;
        let watchdog_timer = read_optional(&unit_dir().join(WATCHDOG_TIMER_NAME))?;
        let watchdog_escalation = read_optional(&unit_dir().join(WATCHDOG_ESCALATION_NAME))?;
        let dropins = DirectorySnapshot::capture(Path::new(SERVICE_DROPIN_DIR))?;
        let (active, enabled) = if unit.is_some() {
            capture_systemd_state(SERVICE_NAME).await?
        } else {
            (
                CapturedActiveState::Inactive,
                CapturedUnitFileState::Disabled,
            )
        };
        let (watchdog_active, watchdog_enabled) = if watchdog_timer.is_some() {
            capture_systemd_state(WATCHDOG_TIMER_NAME).await?
        } else {
            (
                CapturedActiveState::Inactive,
                CapturedUnitFileState::Disabled,
            )
        };
        Ok(Self {
            unit,
            watchdog_service,
            watchdog_timer,
            watchdog_escalation,
            active,
            enabled,
            watchdog_active,
            watchdog_enabled,
            dropins,
        })
    }

    async fn rollback(&self, path: &Path) -> Result<(), ToolError> {
        let mut failures = Vec::new();
        // Settle transaction-created units while their files are still present.
        // An absent snapshot is not a disabled/inactive unit after daemon-reload.
        for (unit, current_path, prior) in [
            (
                WATCHDOG_TIMER_NAME,
                unit_dir().join(WATCHDOG_TIMER_NAME),
                &self.watchdog_timer,
            ),
            (
                WATCHDOG_SERVICE_NAME,
                unit_dir().join(WATCHDOG_SERVICE_NAME),
                &self.watchdog_service,
            ),
            (
                WATCHDOG_ESCALATION_NAME,
                unit_dir().join(WATCHDOG_ESCALATION_NAME),
                &self.watchdog_escalation,
            ),
            (SERVICE_NAME, path.to_path_buf(), &self.unit),
        ] {
            if prior.is_none() {
                collect_restore(
                    &mut failures,
                    unit,
                    settle_created_unit_with(unit, &current_path, |args| async move {
                        let args: Vec<_> = args.iter().map(String::as_str).collect();
                        run_systemctl(&args).await.map(|output| output.stdout)
                    })
                    .await,
                );
            }
        }
        self.restore_unit_files_at(&unit_dir(), &mut failures);
        collect_async(
            &mut failures,
            "daemon reload",
            run_systemctl(&["daemon-reload"]).await,
        );
        if self.unit.is_some() {
            collect_restore(
                &mut failures,
                "main enablement",
                restore_captured_unit_file_state(SERVICE_NAME, self.enabled).await,
            );
            collect_restore(
                &mut failures,
                "main activity",
                restore_captured_active_state(SERVICE_NAME, self.active).await,
            );
        }
        if self.watchdog_timer.is_some() {
            collect_restore(
                &mut failures,
                "watchdog enablement",
                restore_captured_unit_file_state(WATCHDOG_TIMER_NAME, self.watchdog_enabled).await,
            );
            collect_restore(
                &mut failures,
                "watchdog activity",
                restore_captured_active_state(WATCHDOG_TIMER_NAME, self.watchdog_active).await,
            );
        }
        rollback_result(failures)
    }

    /// Writes only the units that Labby owns. Drop-ins and other files in the
    /// directory keep their current contents.
    fn restore_unit_files_at(&self, unit_dir: &Path, failures: &mut Vec<String>) {
        for (action, name, prior) in [
            ("main unit", SERVICE_NAME, &self.unit),
            (
                "watchdog service",
                WATCHDOG_SERVICE_NAME,
                &self.watchdog_service,
            ),
            (
                "watchdog escalation",
                WATCHDOG_ESCALATION_NAME,
                &self.watchdog_escalation,
            ),
            ("watchdog timer", WATCHDOG_TIMER_NAME, &self.watchdog_timer),
        ] {
            collect_restore(
                failures,
                action,
                restore_optional(&unit_dir.join(name), prior.as_deref()),
            );
        }
    }
}

async fn settle_created_unit_with<F, Fut>(
    unit: &str,
    path: &Path,
    mut run: F,
) -> Result<(), ToolError>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: Future<Output = Result<String, ToolError>>,
{
    // A newly written unit may not have been loaded yet; its file still needs
    // cleanup. For an untouched unit, distinguish absence from a failed probe.
    if !path.try_exists().map_err(io_error)? {
        let state = run(vec![
            "show".into(),
            unit.into(),
            "--property=LoadState".into(),
            "--value".into(),
            "--no-pager".into(),
        ])
        .await?;
        if state.trim() == "not-found" {
            return Ok(());
        }
        if state.trim().is_empty() {
            return Err(ToolError::Sdk {
                sdk_kind: "host_service_state_capture_failed".into(),
                message: format!("systemctl did not report LoadState for {unit}"),
            });
        }
    }
    rollback_result(stop_and_disable_unit_with(unit, run).await)
}

/// Stop a unit, clear a retained failed state and disable it. Every step is
/// attempted; the returned list names the ones that failed.
async fn stop_and_disable_unit_with<F, Fut>(unit: &str, mut run: F) -> Vec<String>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: Future<Output = Result<String, ToolError>>,
{
    let mut failures = Vec::new();
    collect_restore(
        &mut failures,
        "stop",
        run(vec!["stop".into(), unit.into()]).await.map(|_| ()),
    );
    // disable reloads systemd and can unload inactive units. Reset only a
    // retained failed state, before disabling, rather than failing on an
    // already inactive unit that systemd has garbage-collected.
    let state = run(vec![
        "show".into(),
        unit.into(),
        "--property=ActiveState".into(),
        "--value".into(),
        "--no-pager".into(),
    ])
    .await;
    match state {
        Ok(state) if state.trim() == "failed" => collect_restore(
            &mut failures,
            "reset-failed",
            run(vec!["reset-failed".into(), unit.into()])
                .await
                .map(|_| ()),
        ),
        Ok(state) if state.trim() == "inactive" => {}
        Ok(state) => failures.push(format!("unexpected activity after stop: {}", state.trim())),
        Err(error) => failures.push(format!("activity probe: {}", error.user_message())),
    }
    collect_restore(
        &mut failures,
        "disable",
        run(vec!["disable".into(), unit.into()]).await.map(|_| ()),
    );
    failures
}

async fn restore_captured_active_state(
    unit: &str,
    state: CapturedActiveState,
) -> Result<(), ToolError> {
    match state {
        CapturedActiveState::Active => {
            // Stopped first, so systemd lets go of a kept listener: the
            // restored binary may be too old to take it over.
            drop(run_systemctl(&["stop", unit]).await);
            run_systemctl(&["restart", unit]).await?;
        }
        CapturedActiveState::Inactive => {
            run_systemctl(&["stop", unit]).await?;
            run_systemctl(&["reset-failed", unit]).await?;
        }
        CapturedActiveState::Failed => {
            // Starting the restored unit is the only supported way to recreate a
            // systemd failed state. A successful start means exact restoration is
            // impossible, so fail closed and retain the compound rollback error.
            drop(run_systemctl(&["start", unit]).await);
            let (actual, _) = capture_systemd_state(unit).await?;
            if actual != CapturedActiveState::Failed {
                return Err(ToolError::Sdk {
                    sdk_kind: "host_service_state_restore_failed".into(),
                    message: format!(
                        "restored {unit}, but could not reproduce prior failed state (found {actual:?})"
                    ),
                });
            }
        }
    }
    Ok(())
}

async fn restore_captured_unit_file_state(
    unit: &str,
    state: CapturedUnitFileState,
) -> Result<(), ToolError> {
    match state {
        CapturedUnitFileState::Enabled => drop(run_systemctl(&["enable", unit]).await?),
        CapturedUnitFileState::EnabledRuntime => {
            drop(run_systemctl(&["disable", unit]).await?);
            drop(run_systemctl(&["enable", "--runtime", unit]).await?);
        }
        CapturedUnitFileState::Disabled => drop(run_systemctl(&["disable", unit]).await?),
    }
    Ok(())
}

impl DirectorySnapshot {
    fn capture(path: &Path) -> Result<Self, ToolError> {
        if !path.exists() {
            return Ok(Self {
                existed: false,
                files: Vec::new(),
            });
        }
        let mut files = Vec::new();
        for entry in std::fs::read_dir(path).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            if !entry.file_type().map_err(io_error)?.is_file() {
                return Err(ToolError::Sdk {
                    sdk_kind: "host_service_state_capture_failed".into(),
                    message: format!(
                        "cannot transactionally snapshot non-file service drop-in `{}`",
                        entry.path().display()
                    ),
                });
            }
            files.push((
                entry.file_name(),
                std::fs::read(entry.path()).map_err(io_error)?,
            ));
        }
        Ok(Self {
            existed: true,
            files,
        })
    }

    fn restore(&self, path: &Path) -> Result<(), ToolError> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(error)),
        }
        if self.existed {
            std::fs::create_dir_all(path).map_err(io_error)?;
            for (name, bytes) in &self.files {
                atomic_write(&path.join(name), bytes)?;
            }
        }
        Ok(())
    }
}

fn collect_restore(failures: &mut Vec<String>, action: &str, result: Result<(), ToolError>) {
    if let Err(error) = result {
        failures.push(format!("{action}: {}", error.user_message()));
    }
}

fn collect_async(
    failures: &mut Vec<String>,
    action: &str,
    result: Result<CommandCapture, ToolError>,
) {
    if let Err(error) = result {
        failures.push(format!("{action}: {}", error.user_message()));
    }
}

fn rollback_result(failures: Vec<String>) -> Result<(), ToolError> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ToolError::Sdk {
            sdk_kind: "host_service_rollback_failed".into(),
            message: format!(
                "host-service rollback left residual failures: {}",
                failures.join("; ")
            ),
        })
    }
}

async fn capture_systemd_state(
    unit: &str,
) -> Result<(CapturedActiveState, CapturedUnitFileState), ToolError> {
    let output = run_systemctl(&[
        "show",
        unit,
        "--property=ActiveState,UnitFileState",
        "--no-pager",
    ])
    .await?;
    parse_captured_systemd_state(&output.stdout, unit)
}

fn parse_captured_systemd_state(
    stdout: &str,
    unit: &str,
) -> Result<(CapturedActiveState, CapturedUnitFileState), ToolError> {
    let props = parse_systemctl_show(stdout);
    let active = props.get("ActiveState").ok_or_else(|| ToolError::Sdk {
        sdk_kind: "host_service_state_capture_failed".into(),
        message: format!("systemctl did not report ActiveState for {unit}"),
    })?;
    let enabled = props.get("UnitFileState").ok_or_else(|| ToolError::Sdk {
        sdk_kind: "host_service_state_capture_failed".into(),
        message: format!("systemctl did not report UnitFileState for {unit}"),
    })?;
    let active = match active.as_str() {
        "active" => CapturedActiveState::Active,
        "inactive" => CapturedActiveState::Inactive,
        "failed" => CapturedActiveState::Failed,
        other => {
            return Err(ToolError::Sdk {
                sdk_kind: "host_service_state_capture_failed".into(),
                message: format!("unsupported ActiveState `{other}` for {unit}"),
            });
        }
    };
    let enabled = match enabled.as_str() {
        "enabled" => CapturedUnitFileState::Enabled,
        "enabled-runtime" => CapturedUnitFileState::EnabledRuntime,
        "disabled" => CapturedUnitFileState::Disabled,
        other => {
            return Err(ToolError::Sdk {
                sdk_kind: "host_service_state_capture_failed".into(),
                message: format!("unsupported UnitFileState `{other}` for {unit}"),
            });
        }
    };
    Ok((active, enabled))
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, ToolError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn restore_optional(path: &Path, bytes: Option<&[u8]>) -> Result<(), ToolError> {
    match bytes {
        Some(bytes) => atomic_write(path, bytes),
        None => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_error(error)),
        },
    }
}

fn host_transaction_failure(primary: &ToolError, rollback: Option<&ToolError>) -> ToolError {
    let (sdk_kind, message) = match rollback {
        None => (
            "host_service_install_rolled_back",
            format!(
                "host-service activation failed and the prior unit/service state was restored: {}",
                primary.user_message()
            ),
        ),
        Some(rollback) => (
            "host_service_install_rollback_failed",
            format!(
                "host-service activation failed: {}; rollback also failed: {}; inspect the system unit and service state before retrying",
                primary.user_message(),
                rollback.user_message()
            ),
        ),
    };
    ToolError::Sdk {
        sdk_kind: sdk_kind.into(),
        message,
    }
}

pub(crate) async fn status() -> Result<HostServiceStatus, ToolError> {
    #[cfg(target_os = "macos")]
    return launchd::status().await;
    #[cfg(not(target_os = "macos"))]
    systemd_status().await
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
async fn systemd_status() -> Result<HostServiceStatus, ToolError> {
    let path = unit_path();
    let address = configured_local_address()?;
    let port = address.port;
    let installed = path.is_file();
    let (ready_response, mut local_ready_error) = match check_ready(&address).await {
        Ok(value) => (Some(value), None),
        Err(err) => (None, Some(err)),
    };
    let mut load_state = None;
    let mut active_state = None;
    let mut sub_state = None;
    let mut main_pid = None;

    let exec_main_status = if installed {
        let output = run_systemctl(&[
            "show",
            SERVICE_NAME,
            "--property=LoadState,ActiveState,SubState,MainPID,ExecMainStatus",
            "--no-pager",
        ])
        .await?;
        let props = parse_systemctl_show(&output.stdout);
        load_state = non_empty_prop(&props, "LoadState");
        active_state = non_empty_prop(&props, "ActiveState");
        sub_state = non_empty_prop(&props, "SubState");
        main_pid = parse_main_pid(&props);
        non_empty_prop(&props, "ExecMainStatus").and_then(|value| value.parse().ok())
    } else {
        None
    };

    let process_exe = main_pid.and_then(process_exe);
    let ready_owned_by_service = match ready_response {
        Some(true) => match readiness_owner_matches(main_pid, port).await {
            Ok(value) => Some(value),
            Err(err) => {
                local_ready_error = Some(err.user_message().to_string());
                None
            }
        },
        Some(false) => Some(false),
        None => None,
    };
    let local_ready = match (ready_response, ready_owned_by_service) {
        (Some(true), Some(true)) => Some(true),
        (Some(true), Some(false)) => {
            local_ready_error.get_or_insert_with(|| {
                "ready endpoint responded, but the listener is not labby.service".to_string()
            });
            Some(false)
        }
        (Some(false), _) => Some(false),
        (None, _) | (Some(true), None) => None,
    };

    Ok(HostServiceStatus {
        installed,
        load_state,
        active_state,
        sub_state,
        main_pid,
        exec_main_status,
        unit_path: path,
        process_exe,
        local_ready,
        local_ready_error,
        ready_owned_by_service,
        unfinished_change: unfinished_change_at(Path::new(HOST_SERVICE_ROLLBACK_JOURNAL)),
    })
}

/// Reads no journal contents, so it works for an unprivileged caller too.
fn unfinished_change_at(journal: &Path) -> Option<String> {
    journal.exists().then(|| {
        format!(
            "an upgrade or rollback is running or was cut off (journal {}); if none is running, `labby host service install` keeps the installed release and `labby host service rollback` returns to the one before it",
            journal.display()
        )
    })
}

pub(crate) async fn installed_and_ready() -> Result<bool, ToolError> {
    let path = unit_path();
    let address = configured_local_address()?;
    if !unit_file_is_current(&path) || !Path::new(SYSTEM_BINARY).is_file() {
        return Ok(false);
    }

    let output = match run_systemctl(&[
        "show",
        SERVICE_NAME,
        "--property=LoadState,ActiveState,MainPID",
        "--no-pager",
    ])
    .await
    {
        Ok(output) => output,
        Err(err) if command_not_found(&err) => return Ok(false),
        Err(err) => return Err(err),
    };
    let props = parse_systemctl_show(&output.stdout);
    if non_empty_prop(&props, "LoadState").as_deref() != Some("loaded")
        || non_empty_prop(&props, "ActiveState").as_deref() != Some("active")
    {
        return Ok(false);
    }
    let Some(main_pid) = parse_main_pid(&props) else {
        return Ok(false);
    };
    if check_ready(&address).await.unwrap_or(false) {
        readiness_owner_matches(Some(main_pid), address.port).await
    } else {
        Ok(false)
    }
}

pub(crate) async fn restart() -> Result<HostServiceOutcome, ToolError> {
    let _transaction = acquire_host_service_transaction_lock()?;
    let kept_unfinished = prepare_host_service_mutation().await?;
    let address = preflight_port_available("restart").await?;
    let path = unit_path();
    adopt_earlier_watchdog_record().await?;
    // A changed listen address in config.toml takes effect with this restart.
    if write_watchdog_units(&unit_dir(), Path::new(SERVICE_INSTALLATION_ROOT), false)? {
        run_systemctl(&["daemon-reload"]).await?;
    }
    provision_oauth_encryption_key_before_restart().await?;
    microsandbox_image::prepare_before_restart().await?;
    let restart = run_systemctl(&["restart", SERVICE_NAME]).await?;
    let mut stderr = restart.stderr;
    let note = if kept_unfinished {
        "; an earlier upgrade or rollback had been cut off, and the installed release was kept: `labby host service install` completes it, `labby host service rollback` returns to the retained release"
    } else {
        ""
    };
    if let Err(err) = poll_ready(&address).await {
        stderr.push_str(&format!("\nreadiness failed: {err}"));
        return Err(ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!(
                "restarted {SERVICE_NAME}, but local readiness did not pass: {err}{note}\nstdout:\n{}\nstderr:\n{stderr}",
                restart.stdout
            ),
        });
    }
    Ok(HostServiceOutcome {
        ok: true,
        changed: true,
        message: format!("{SERVICE_NAME} restarted{note}"),
        unit_path: path,
        stdout: restart.stdout,
        stderr,
    })
}

async fn provision_oauth_encryption_key_before_restart() -> Result<(), ToolError> {
    let env = Path::new("/home/labby/.labby/.env");
    let outcome = super::bootstrap::ensure_oauth_encryption_key_at(env)?;
    if outcome.changed {
        // env_merge's atomic replacement is created by the provisioning user;
        // restore the service account ownership before systemd reads it.
        run_command("chown", &["labby:labby", path_to_str(env)?]).await?;
        if let Some(backup) = outcome.backup_path.as_deref() {
            run_command("chown", &["labby:labby", path_to_str(backup)?]).await?;
        }
        tracing::info!(
            service = "setup",
            action = "oauth_encryption_key.provision",
            changed = true,
            backup_created = outcome.backup_path.is_some(),
            "provisioned OAuth credential encryption key before service restart"
        );
    }
    Ok(())
}

pub(crate) async fn uninstall() -> Result<HostServiceOutcome, ToolError> {
    let _transaction = acquire_host_service_transaction_lock()?;
    prepare_host_service_mutation().await?;
    uninstall_units_with(&unit_dir(), |args| async move {
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        run_systemctl(&args).await
    })
    .await
}

/// Remove the optional watchdog units, then the main unit, from `unit_dir`.
/// Units that are already absent are skipped, so an interrupted run can be
/// repeated.
async fn uninstall_units_with<F, Fut>(
    unit_dir: &Path,
    mut run: F,
) -> Result<HostServiceOutcome, ToolError>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: Future<Output = Result<CommandCapture, ToolError>>,
{
    let path = unit_dir.join(SERVICE_NAME);
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut removed = Vec::new();
    // The watchdog goes first so it cannot restart the service being removed:
    // the timer, then the escalation unit so that stopping a running probe
    // raises no alert, then the probe itself.
    for unit in [
        WATCHDOG_TIMER_NAME,
        WATCHDOG_ESCALATION_NAME,
        WATCHDOG_SERVICE_NAME,
    ] {
        let unit_path = unit_dir.join(unit);
        if !unit_path.try_exists().map_err(io_error)? {
            continue;
        }
        let daemon = match remove_watchdog_unit_with(unit, &unit_path, &mut run).await {
            Ok(daemon) => daemon,
            Err(error) => {
                let remaining = if path.exists() {
                    format!("; {SERVICE_NAME} is still installed")
                } else {
                    String::new()
                };
                return Err(ToolError::Sdk {
                    sdk_kind: "internal_error".into(),
                    message: format!(
                        "uninstall stopped at {unit}{remaining}; fix the cause and run it again: {error}"
                    ),
                });
            }
        };
        stdout.push_str(&daemon.stdout);
        stderr.push_str(&daemon.stderr);
        removed.push(unit);
    }
    let service_installed = path.exists();
    if service_installed {
        let disable = run(vec!["disable".into(), "--now".into(), SERVICE_NAME.into()]).await?;
        stdout.push_str(&disable.stdout);
        stderr.push_str(&disable.stderr);
        remove_unit_file(&path)?;
        let daemon = run(vec!["daemon-reload".into()]).await?;
        stdout.push_str(&daemon.stdout);
        stderr.push_str(&daemon.stderr);
    }
    let mut message = if service_installed {
        format!("{SERVICE_NAME} disabled and removed")
    } else {
        format!("{SERVICE_NAME} is not installed")
    };
    if !removed.is_empty() {
        message.push_str(&format!("; also removed {}", removed.join(", ")));
    }
    Ok(HostServiceOutcome {
        ok: true,
        changed: service_installed || !removed.is_empty(),
        message,
        unit_path: path,
        stdout,
        stderr,
    })
}

async fn remove_watchdog_unit_with<F, Fut>(
    unit: &str,
    unit_path: &Path,
    run: &mut F,
) -> Result<CommandCapture, ToolError>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: Future<Output = Result<CommandCapture, ToolError>>,
{
    let failures = stop_and_disable_unit_with(unit, |args| {
        let output = run(args);
        async move { output.await.map(|output| output.stdout) }
    })
    .await;
    if !failures.is_empty() {
        return Err(ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: failures.join("; "),
        });
    }
    remove_unit_file(unit_path)?;
    run(vec!["daemon-reload".into()]).await
}

/// `systemctl disable` itself removes a unit that is a link to a file kept
/// elsewhere, so an absent file is already the wanted result.
fn remove_unit_file(path: &Path) -> Result<(), ToolError> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(io_error(error)),
        _ => Ok(()),
    }
}

fn unit_text() -> &'static str {
    r"[Unit]
Description=Labby host gateway
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=60
StartLimitBurst=5

[Service]
Type=simple
User=labby
Group=labby
ExecStart=/usr/local/bin/labby serve
ExecReload=/bin/kill -USR1 $MAINPID
WorkingDirectory=/home/labby
Environment=HOME=/home/labby
Environment=LABBY_HOME=/home/labby/.labby
Environment=LABBY_LOG_DIR=/home/labby/.labby/logs
Environment=XDG_CACHE_HOME=/home/labby/.cache
Environment=XDG_CONFIG_HOME=/home/labby/.config
Environment=XDG_DATA_HOME=/home/labby/.local/share
Environment=PATH=/home/labby/.local/bin:/usr/local/bin:/usr/bin:/bin
Environment=LABBY_STDIO_SANDBOX_REQUIRED=1
EnvironmentFile=-/home/labby/.labby/.env
NoNewPrivileges=true
ProtectSystem=strict
ReadWritePaths=/home/labby/.labby
InaccessiblePaths=-/home/labby/.codex -/home/labby/.claude -/home/labby/.gemini
ProtectHome=read-only
PrivateTmp=true
RestrictNamespaces=true
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
RestrictSUIDSGID=true
LockPersonality=true
ProtectKernelTunables=true
ProtectKernelModules=true
CapabilityBoundingSet=
SystemCallFilter=@system-service
TasksMax=1000
MemoryMax=4G
OOMPolicy=continue
Restart=on-failure
RestartSec=3
KillSignal=SIGINT
NotifyAccess=main
FileDescriptorStoreMax=1

[Install]
WantedBy=multi-user.target
"
}

/// Hand over the escalation record that an earlier release kept, owned by root,
/// inside the service's state directory.
async fn adopt_earlier_watchdog_record() -> Result<(), ToolError> {
    #[cfg(unix)]
    {
        if let Some(record) = earlier_watchdog_record(Path::new(SERVICE_INSTALLATION_ROOT), 0) {
            // -P and -h: never follow a link out of the directory.
            run_command("chown", &["-RPh", "labby:labby", path_to_str(&record)?]).await?;
        }
    }
    Ok(())
}

/// The record directory in `state_root` when `owner` holds it. The service
/// account can replace `state_root` with a link, and then the directory behind
/// it is not Labby's to hand over.
#[cfg(unix)]
fn earlier_watchdog_record(state_root: &Path, owner: u32) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let directory = |path: &Path| {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(std::fs::Metadata::is_dir)
    };
    directory(state_root)?;
    let record = state_root.join("watchdog");
    (directory(&record)?.uid() == owner).then_some(record)
}

/// Write the watchdog units that are missing or out of date, and report whether
/// any changed. Without `requested`, only a watchdog that is installed already
/// is brought up to date.
fn write_watchdog_units(
    unit_dir: &Path,
    service_root: &Path,
    requested: bool,
) -> Result<bool, ToolError> {
    let watchdog = unit_dir.join(WATCHDOG_SERVICE_NAME);
    if !requested && !watchdog.exists() {
        return Ok(false);
    }
    let mcp = service_config_at(service_root)?.mcp;
    let service = watchdog_service_text(
        mcp.host.as_deref().unwrap_or("127.0.0.1"),
        configured_local_port_from(None, mcp.port).map_err(|message| ToolError::InvalidParam {
            message,
            param: "mcp.port".into(),
        })?,
    )?;
    let mut changed = false;
    for (path, text) in [
        (watchdog, service.as_str()),
        (unit_dir.join(WATCHDOG_TIMER_NAME), watchdog_timer_text()),
        (
            unit_dir.join(WATCHDOG_ESCALATION_NAME),
            watchdog_escalation_text(),
        ),
    ] {
        if read_optional(&path)?.as_deref() != Some(text.as_bytes()) {
            atomic_write(&path, text.as_bytes())?;
            changed = true;
        }
    }
    Ok(changed)
}

/// `host` and `port` come from config.toml. The unit reads the service `.env`
/// on every run, so the variables there take precedence as in `labby serve`.
fn watchdog_service_text(host: &str, port: u16) -> Result<String, ToolError> {
    // The host becomes part of a root shell command and of a systemd unit.
    if host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".:-_[]".contains(&byte))
    {
        return Err(ToolError::InvalidParam {
            message: format!("the watchdog cannot probe the listen address {host:?}"),
            param: "mcp.host".into(),
        });
    }
    Ok(WATCHDOG_SERVICE_TEMPLATE
        .replace("@HOST@", host)
        .replace("@PORT@", &port.to_string()))
}

// `$${...}` is systemd and shell syntax. The host mapping matches `probe_host`.
const WATCHDOG_SERVICE_TEMPLATE: &str = r#"[Unit]
Description=Labby bounded readiness watchdog
After=labby.service
ConditionPathExists=!/run/labby-maintenance
OnFailure=labby-watchdog-escalation.service

[Service]
Type=oneshot
TimeoutStartSec=60
EnvironmentFile=-/home/labby/.labby/.env
ExecStart=/bin/sh -c 'host="$${LABBY_MCP_HTTP_HOST:-@HOST@}"; case "$host" in 0.0.0.0|::|"[::]") host=127.0.0.1;; "["*) ;; *:*) host="[$host]";; esac; url="http://$host:$${LABBY_MCP_HTTP_PORT:-@PORT@}/ready"; /usr/bin/curl --noproxy "*" -fsS --max-time 3 "$url" && exit 0; sleep 5; systemctl restart labby.service || exit 1; for delay in 1 2 4 8; do sleep "$delay"; /usr/bin/curl --noproxy "*" -fsS --max-time 3 "$url" && exit 0; done; systemctl show labby.service --property=Result,NRestarts,ActiveState --no-pager >&2; exit 1'
"#;

/// The escalation runs as root, so its record stays out of the service's state
/// directory: export and restore read all of that as the service account.
fn watchdog_escalation_text() -> &'static str {
    r#"[Unit]
Description=Persist and escalate repeated Labby watchdog recovery failure

[Service]
Type=oneshot
ExecStart=/bin/sh -c 'install -d -m 0700 /var/lib/labby/watchdog; { date -u; systemctl show labby.service --property=Result,NRestarts,ActiveState --no-pager; journalctl -u labby.service -n 100 --no-pager; } >>/var/lib/labby/watchdog/recovery-failures.log; systemd-cat -t labby-watchdog-escalation echo "Labby recovery exhausted; notification owner must alert on this tag"'
"#
}

fn watchdog_timer_text() -> &'static str {
    r"[Unit]
Description=Periodically probe Labby readiness

[Timer]
OnBootSec=2min
OnUnitActiveSec=30s
RandomizedDelaySec=5s
Persistent=false

[Install]
WantedBy=timers.target
"
}

#[cfg(test)]
fn exercise_watchdog<P, R>(
    maintenance: bool,
    delays: &[u64],
    mut probe: P,
    mut restart: R,
) -> (bool, Vec<u64>)
where
    P: FnMut() -> bool,
    R: FnMut() -> bool,
{
    if maintenance || probe() {
        return (true, Vec::new());
    }
    if !restart() {
        return (false, Vec::new());
    }
    let mut used = Vec::new();
    for delay in delays {
        used.push(*delay);
        if probe() {
            return (true, used);
        }
    }
    (false, used)
}

fn unit_file_is_current(path: &Path) -> bool {
    std::fs::read_to_string(path).ok().as_deref() == Some(unit_text())
}

fn unit_dir() -> PathBuf {
    PathBuf::from(SYSTEM_UNIT_DIR)
}

fn unit_path() -> PathBuf {
    unit_dir().join(SERVICE_NAME)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    atomic_write_with_parent_sync(path, bytes, sync_parent_directory)
}

fn sync_parent_directory(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        // Match configuration and durable-state publication: the file is
        // synced before atomic replacement, but we do not claim Unix directory
        // fsync durability on platforms without that operation.
        let _ = dir;
        Ok(())
    }
}

fn atomic_write_with_parent_sync(
    path: &Path,
    bytes: &[u8],
    sync_parent: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), ToolError> {
    let dir = path.parent().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("cannot determine parent directory for `{}`", path.display()),
    })?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io_error)?;
    std::io::Write::write_all(&mut temp, bytes).map_err(io_error)?;
    temp.as_file_mut().sync_all().map_err(io_error)?;
    temp.persist(path).map_err(|err| io_error(err.error))?;
    sync_parent(dir).map_err(|error| ToolError::Sdk {
        sdk_kind: "host_service_parent_sync_failed".into(),
        message: format!(
            "persisted `{}`, but failed to sync parent directory `{}`: {error}; verify the file before retrying",
            path.display(),
            dir.display()
        ),
    })?;
    Ok(())
}

async fn append_optional_verify(
    path: &Path,
    stdout: &mut String,
    stderr: &mut String,
) -> Result<(), ToolError> {
    match run_command("systemd-analyze", &["verify", path_to_str(path)?]).await {
        Ok(output) => {
            stdout.push_str(&output.stdout);
            stderr.push_str(&output.stderr);
            Ok(())
        }
        Err(err) if command_not_found(&err) => {
            stderr.push_str("systemd-analyze not found; skipped unit verification\n");
            Ok(())
        }
        Err(err) => Err(err),
    }
}

async fn preflight_port_available(operation: &str) -> Result<LocalAddress, ToolError> {
    let address = configured_local_address()?;
    let port = address.port;
    let holder = port_holder(port).await?;
    let (active_state, main_pid) = if holder.is_some() {
        systemctl_service_identity().await?
    } else {
        (None, None)
    };
    if holder.is_some()
        && active_state.as_deref() == Some("active")
        && main_pid.is_some_and(|pid| process_listens_on_port(pid, port))
    {
        return Ok(address);
    }
    if holder.as_deref().is_some_and(held_only_by_systemd)
        && stored_descriptors().await? > 0
        && !socket_unit_listens_on(&systemd_sockets().await?, port)
    {
        return Ok(address);
    }
    preflight_decision(
        operation,
        port,
        holder.as_deref(),
        active_state.as_deref(),
        main_pid,
    )?;
    Ok(address)
}

/// Whether only systemd listens on the port, as between two starts of the
/// service: it keeps the listener of the last one (see `restart_listener`).
fn held_only_by_systemd(holder: &str) -> bool {
    holder_contains_pid_data(holder)
        && holder
            .split("pid=")
            .skip(1)
            .all(|rest| rest.split(|c: char| !c.is_ascii_digit()).next() == Some("1"))
}

/// The listeners of all socket units, one per line with the address first.
async fn systemd_sockets() -> Result<String, ToolError> {
    let output = run_systemctl(&[
        "list-sockets",
        "--all",
        "--full",
        "--no-legend",
        "--no-pager",
    ])
    .await?;
    Ok(output.stdout)
}

/// Whether a socket unit has `port`: then systemd holds it for that unit, not
/// for Labby's descriptor store.
fn socket_unit_listens_on(sockets: &str, port: u16) -> bool {
    let end = format!(":{port}");
    sockets
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .any(|address| address.ends_with(&end))
}

async fn stored_descriptors() -> Result<u32, ToolError> {
    let output = run_systemctl(&[
        "show",
        SERVICE_NAME,
        "--property=NFileDescriptorStore",
        "--no-pager",
    ])
    .await?;
    Ok(non_empty_prop(
        &parse_systemctl_show(&output.stdout),
        "NFileDescriptorStore",
    )
    .and_then(|value| value.parse().ok())
    .unwrap_or(0))
}

fn preflight_decision(
    operation: &str,
    port: u16,
    holder: Option<&str>,
    active_state: Option<&str>,
    main_pid: Option<u32>,
) -> Result<(), ToolError> {
    if let Some(holder) = holder
        && !holder_can_be_host_service_from(holder, active_state, main_pid)
    {
        return Err(ToolError::Conflict {
            message: format!(
                "cannot {operation} {SERVICE_NAME}: local port {port} is already in use:\n{holder}"
            ),
            existing_id: format!("127.0.0.1:{port}"),
        });
    }
    Ok(())
}

fn configured_local_address() -> Result<LocalAddress, ToolError> {
    configured_local_address_at(Path::new(SERVICE_INSTALLATION_ROOT))
}

fn configured_local_address_at(service_root: &Path) -> Result<LocalAddress, ToolError> {
    // The same precedence as `labby serve`: the service environment, then
    // config.toml, then loopback.
    let host = match env_file_value_at(&service_root.join(".env"), "LABBY_MCP_HTTP_HOST")? {
        Some(host) => Some(host),
        None => service_config_at(service_root)?.mcp.host,
    };
    if host.as_deref().is_some_and(|host| host.trim().is_empty()) {
        return Err(ToolError::InvalidParam {
            message: "the listen address (LABBY_MCP_HTTP_HOST or mcp.host) must not be empty"
                .into(),
            param: "LABBY_MCP_HTTP_HOST".into(),
        });
    }
    Ok(LocalAddress {
        host: probe_host(host.as_deref()),
        port: configured_local_port_at(service_root)?,
    })
}

/// A reachable address for the readiness probe: loopback for wildcard binds.
fn probe_host(bind: Option<&str>) -> String {
    match bind.map(str::trim) {
        None | Some("" | "0.0.0.0" | "::" | "[::]") => "127.0.0.1".to_string(),
        Some(host) if host.contains(':') && !host.starts_with('[') => format!("[{host}]"),
        Some(host) => host.to_string(),
    }
}

fn service_config_at(service_root: &Path) -> Result<crate::config::LabConfig, ToolError> {
    crate::config::load_toml_from_fixed_root(&[service_root.join("config.toml")]).map_err(|error| {
        ToolError::InvalidParam {
            message: format!("invalid host-service config: {error:#}"),
            param: "config.toml".into(),
        }
    })
}

fn configured_local_port_at(service_root: &Path) -> Result<u16, ToolError> {
    let env_file_port = env_file_value_at(&service_root.join(".env"), "LABBY_MCP_HTTP_PORT")?;
    let config_port = service_config_at(service_root)?.mcp.port;
    configured_local_port_from(env_file_port.as_deref(), config_port).map_err(|message| {
        ToolError::InvalidParam {
            message,
            param: "LABBY_MCP_HTTP_PORT".into(),
        }
    })
}

fn configured_local_port_from(
    service_env: Option<&str>,
    config_port: Option<u16>,
) -> Result<u16, String> {
    fn parse_port(value: &str, source: &str) -> Result<u16, String> {
        value
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| {
                format!("{source} LABBY_MCP_HTTP_PORT must be an integer from 1 through 65535")
            })
    }

    if let Some(value) = service_env {
        return parse_port(value, "service environment");
    }
    if let Some(port) = config_port {
        return (port != 0).then_some(port).ok_or_else(|| {
            "config.toml mcp.port must be an integer from 1 through 65535".to_string()
        });
    }
    Ok(8765)
}

fn env_file_value_at(path: &Path, key: &str) -> Result<Option<String>, ToolError> {
    let entries = match dotenvy::from_path_iter(path) {
        Ok(entries) => entries,
        Err(error) if error.not_found() => return Ok(None),
        Err(error) => {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "authoritative service environment is unreadable: {}",
                    labby_runtime::dotenv::describe_file_error(path, &error)
                ),
                param: "LABBY_MCP_HTTP_PORT".into(),
            });
        }
    };
    for entry in entries {
        let (name, value) = entry.map_err(|error| ToolError::InvalidParam {
            message: format!(
                "authoritative service environment is malformed: {}",
                labby_runtime::dotenv::describe_file_error(path, &error)
            ),
            param: "LABBY_MCP_HTTP_PORT".into(),
        })?;
        if name == key {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

async fn port_holder(port: u16) -> Result<Option<String>, ToolError> {
    match run_command("ss", &["-ltnp", &format!("sport = :{port}")]).await {
        Ok(output) => {
            let lines = output
                .stdout
                .lines()
                .filter(|line| !line.trim().is_empty() && !line.starts_with("State"))
                .collect::<Vec<_>>();
            if lines.is_empty() {
                Ok(None)
            } else {
                Ok(Some(lines.join("\n")))
            }
        }
        Err(err) if command_not_found(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn readiness_owner_matches(main_pid: Option<u32>, port: u16) -> Result<bool, ToolError> {
    let Some(pid) = main_pid else {
        return Ok(false);
    };
    let Some(holder) = port_holder(port).await? else {
        return Ok(false);
    };
    Ok(holder_contains_pid(&holder, pid)
        || process_listens_on_port(pid, port)
        || (!holder_contains_pid_data(&holder) && process_cmdline_is_labby(pid)))
}

fn holder_can_be_host_service_from(
    holder: &str,
    active_state: Option<&str>,
    main_pid: Option<u32>,
) -> bool {
    active_state == Some("active")
        && main_pid.is_some_and(|pid| {
            holder_contains_pid(holder, pid)
                || (!holder_contains_pid_data(holder) && process_cmdline_is_labby(pid))
        })
}

#[cfg(test)]
fn readiness_owner_matches_from(main_pid: Option<u32>, holder: Option<&str>) -> bool {
    let Some(pid) = main_pid else {
        return false;
    };
    holder.is_some_and(|holder| holder_contains_pid(holder, pid))
}

fn holder_contains_pid(holder: &str, pid: u32) -> bool {
    let needle = format!("pid={pid}");
    holder.match_indices(&needle).any(|(start, _)| {
        holder[start + needle.len()..]
            .chars()
            .next()
            .is_none_or(|next| !next.is_ascii_digit())
    })
}

fn holder_contains_pid_data(holder: &str) -> bool {
    holder.contains("pid=")
}

fn process_cmdline_is_labby(pid: u32) -> bool {
    let path = format!("/proc/{pid}/cmdline");
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let mut parts = bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty());
    let Some(program) = parts.next() else {
        return false;
    };
    program.ends_with(b"/labby") || program == b"labby"
}

fn process_listens_on_port(pid: u32, port: u16) -> bool {
    let inodes = listener_socket_inodes(port);
    !inodes.is_empty() && process_has_socket_inode(pid, &inodes)
}

fn listener_socket_inodes(port: u16) -> BTreeSet<String> {
    let mut inodes = BTreeSet::new();
    for inode in listener_socket_entries(port) {
        inodes.insert(inode);
    }
    inodes
}

fn listener_socket_entries(port: u16) -> Vec<String> {
    let mut entries = Vec::new();
    collect_listener_socket_entries("/proc/net/tcp", port, &mut entries);
    collect_listener_socket_entries("/proc/net/tcp6", port, &mut entries);
    entries
}

fn collect_listener_socket_entries(path: &str, port: u16, entries: &mut Vec<String>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for line in text.lines().skip(1) {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() <= 9 || fields[3] != "0A" {
            continue;
        }
        let Some((_, port_hex)) = fields[1].rsplit_once(':') else {
            continue;
        };
        if u16::from_str_radix(port_hex, 16).ok() == Some(port) {
            entries.push(fields[9].to_string());
        }
    }
}

fn process_has_socket_inode(pid: u32, inodes: &BTreeSet<String>) -> bool {
    let fd_dir = format!("/proc/{pid}/fd");
    let Ok(entries) = std::fs::read_dir(fd_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Ok(target) = std::fs::read_link(entry.path()) else {
            return false;
        };
        let Some(target) = target.to_str() else {
            return false;
        };
        let Some(inode) = target
            .strip_prefix("socket:[")
            .and_then(|rest| rest.strip_suffix(']'))
        else {
            return false;
        };
        inodes.contains(inode)
    })
}

async fn poll_ready(address: &LocalAddress) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    let mut last_err = String::new();
    while tokio::time::Instant::now() < deadline {
        match check_ready(address).await {
            Ok(true) => match systemctl_service_identity().await {
                Ok((active_state, main_pid)) if active_state.as_deref() == Some("active") => {
                    match readiness_owner_matches(main_pid, address.port).await {
                        Ok(true) => return Ok(()),
                        Ok(false) => {
                            last_err =
                                "ready endpoint responded, but the listener is not labby.service"
                                    .to_string();
                        }
                        Err(err) => last_err = err.user_message().to_string(),
                    }
                }
                Ok((active_state, _)) => {
                    last_err = format!(
                        "ready endpoint responded, but {SERVICE_NAME} is not active ({})",
                        active_state.unwrap_or_else(|| "unknown".to_string())
                    );
                }
                Err(err) => last_err = err.user_message().to_string(),
            },
            Ok(false) => last_err = "ready endpoint returned non-success".to_string(),
            Err(err) => last_err = err,
        }
        tokio::time::sleep(READY_POLL_INTERVAL).await;
    }
    Err(last_err)
}

async fn systemctl_service_identity() -> Result<(Option<String>, Option<u32>), ToolError> {
    let output = run_systemctl(&[
        "show",
        SERVICE_NAME,
        "--property=ActiveState,MainPID",
        "--no-pager",
    ])
    .await?;
    let props = parse_systemctl_show(&output.stdout);
    Ok((
        non_empty_prop(&props, "ActiveState"),
        parse_main_pid(&props),
    ))
}

async fn check_ready(address: &LocalAddress) -> Result<bool, String> {
    check_ready_at(&address.host, address.port).await
}

async fn check_ready_at(host: &str, port: u16) -> Result<bool, String> {
    // See api/state.rs::build_protected_mcp_http_client for why this call is
    // needed under "rustls-no-provider" -- idempotent, safe to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let url = format!("http://{host}:{port}/ready");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        // This host's own listener, never something a proxy can reach.
        .no_proxy()
        .build()
        .map_err(|err| err.to_string())?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    Ok(response.status().is_success())
}

fn process_exe(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

fn parse_systemctl_show(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.to_string(), value.to_string()))
        })
        .collect()
}

fn non_empty_prop(props: &BTreeMap<String, String>, key: &str) -> Option<String> {
    props
        .get(key)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_main_pid(props: &BTreeMap<String, String>) -> Option<u32> {
    non_empty_prop(props, "MainPID").and_then(|value| {
        let pid = value.parse::<u32>().ok()?;
        (pid != 0).then_some(pid)
    })
}

async fn run_systemctl(args: &[&str]) -> Result<CommandCapture, ToolError> {
    run_command("systemctl", args).await
}

/// Run a command and return its output whatever its exit status.
async fn run_command_capture(program: &str, args: &[&str]) -> Result<CommandCapture, ToolError> {
    let command_display = command_display(program, args);
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|err| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("failed to run `{command_display}`: {err}"),
    })?;
    let stdout = tokio::spawn(read_capped(child.stdout.take()));
    let stderr = tokio::spawn(read_capped(child.stderr.take()));
    let status = tokio::time::timeout(COMMAND_TIMEOUT, child.wait())
        .await
        .map_err(|_| ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!("command timed out after {COMMAND_TIMEOUT:?}: {command_display}"),
        })?
        .map_err(|err| ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!("failed to wait for `{command_display}`: {err}"),
        })?;
    let stdout = stdout
        .await
        .unwrap_or_else(|err| format!("failed to join command output reader: {err}"));
    let stderr = stderr
        .await
        .unwrap_or_else(|err| format!("failed to join command output reader: {err}"));
    Ok(CommandCapture {
        status,
        stdout,
        stderr,
    })
}

async fn run_command(program: &str, args: &[&str]) -> Result<CommandCapture, ToolError> {
    let command_display = command_display(program, args);
    let captured = run_command_capture(program, args).await?;
    if captured.status.success() {
        Ok(captured)
    } else {
        let stdout = redact_command_output(&captured.stdout);
        let stderr = redact_command_output(&captured.stderr);
        Err(ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!(
                "command failed: {command_display}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
                captured.status, stdout, stderr
            ),
        })
    }
}

async fn read_capped<R>(reader: Option<R>) -> String
where
    R: AsyncRead + Unpin,
{
    let Some(mut reader) = reader else {
        return String::new();
    };
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut chunk = [0; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                captured.extend_from_slice(&chunk[..n]);
                if captured.len() > CAPTURE_BYTES {
                    let excess = captured.len() - CAPTURE_BYTES;
                    captured.drain(..excess);
                    truncated = true;
                }
            }
            Err(err) => return format!("failed to read command output: {err}"),
        }
    }
    let mut text = String::from_utf8_lossy(&captured).to_string();
    if truncated {
        text.insert_str(0, "...[truncated]\n");
    }
    text
}

fn command_display(program: &str, args: &[&str]) -> String {
    std::iter::once(program)
        .chain(args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ")
}

fn redact_command_output(output: &str) -> String {
    const MAX_LINES: usize = 40;
    const MAX_BYTES: usize = 4096;
    let joined = output
        .lines()
        .rev()
        .take(MAX_LINES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let capped = if joined.len() > MAX_BYTES {
        let mut cut = MAX_BYTES;
        while cut > 0 && !joined.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}...[truncated]", &joined[..cut])
    } else {
        joined
    };
    labby_runtime::redact::redact_stdio_value(&capped)
        .lines()
        .map(|line| {
            if let Some((prefix, _)) = line.split_once("Authorization: Bearer ") {
                format!("{prefix}Authorization: Bearer [redacted]")
            } else if line.contains("TS_AUTHKEY=") {
                "TS_AUTHKEY=[redacted]".to_string()
            } else {
                // Canonical helper; the retired local copy's `tskey-` prefix
                // was folded into it, so Tailscale keys stay covered (the
                // shared marker is `[REDACTED]` rather than `[redacted]`).
                labby_runtime::redact::redact_secret_like_segments(line)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn path_to_str(path: &Path) -> Result<&str, ToolError> {
    path.to_str().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("path is not valid UTF-8: `{}`", path.display()),
    })
}

fn command_not_found(err: &ToolError) -> bool {
    let message = err.to_string();
    message.contains("failed to run `")
        && (message.contains("No such file or directory") || message.contains("os error 2"))
}

fn io_error(err: std::io::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: err.to_string(),
    }
}

#[cfg(test)]
#[path = "host_service/installer_lock_tests.rs"]
mod installer_lock_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_retention_publication_preserves_previous_recovery_pair() {
        for existing in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("previous");
            let old_manifest = b"active=inactive\nenabled=disabled\n";
            if existing {
                std::fs::create_dir(&root).unwrap();
                std::fs::write(root.join("labby"), b"older retained binary").unwrap();
                std::fs::write(root.join("manifest"), old_manifest).unwrap();
                std::fs::write(root.join("labby.service"), b"older retained unit").unwrap();
                std::fs::create_dir(root.join("labby.service.d")).unwrap();
                std::fs::write(
                    root.join("labby.service.d/10-old.conf"),
                    b"older retained drop-in",
                )
                .unwrap();
            }
            let error = persist_previous_host_release_with_checkpoint(
                &root,
                Some(b"newly retained binary"),
                Some((CapturedActiveState::Active, CapturedUnitFileState::Enabled)),
                Some(b"newly retained unit"),
                &DirectorySnapshot {
                    existed: false,
                    files: Vec::new(),
                },
                || {
                    assert_eq!(
                        std::fs::read(root.join("labby")).unwrap(),
                        b"newly retained binary"
                    );
                    Err(io_error(std::io::Error::other(
                        "injected manifest publication failure",
                    )))
                },
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("injected manifest publication failure")
            );
            if existing {
                assert_eq!(
                    std::fs::read(root.join("labby")).unwrap(),
                    b"older retained binary"
                );
                assert_eq!(std::fs::read(root.join("manifest")).unwrap(), old_manifest);
                assert_eq!(
                    std::fs::read(root.join("labby.service")).unwrap(),
                    b"older retained unit"
                );
                assert_eq!(
                    std::fs::read(root.join("labby.service.d/10-old.conf")).unwrap(),
                    b"older retained drop-in"
                );
            } else {
                assert!(!root.join("labby").exists());
                assert!(!root.join("manifest").exists());
                assert!(!root.join("labby.service").exists());
                assert!(!root.join("labby.service.d").exists());
            }
        }
    }

    #[test]
    fn failed_retention_restore_reports_both_causes_in_plain_words() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("previous");
        let error = persist_previous_host_release_with_checkpoint(
            &root,
            Some(b"newly retained binary"),
            None,
            None,
            &DirectorySnapshot {
                existed: false,
                files: Vec::new(),
            },
            || {
                // A directory in the manifest's place cannot be removed as a file.
                std::fs::create_dir(root.join("manifest")).unwrap();
                Err(io_error(std::io::Error::other(
                    "injected publication failure",
                )))
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), "host_service_previous_release_restore_failed");
        let message = error.user_message();
        assert!(
            message.starts_with(
                "previous release retention failed: injected publication failure; \
                 restoring retained release failed: retained manifest: "
            ),
            "{message}"
        );
        assert!(!message.contains('{'), "{message}");
    }

    #[test]
    fn a_failed_restore_command_is_collected_in_plain_words() {
        let mut failures = Vec::new();
        let denied = ToolError::Sdk {
            sdk_kind: "injected".into(),
            message: "reload denied".into(),
        };
        collect_async(&mut failures, "daemon-reload", Err(denied));
        assert_eq!(failures, ["daemon-reload: reload denied"]);
    }

    #[test]
    fn failed_release_rollback_names_what_was_restored() {
        let failure = |message: &str| ToolError::Sdk {
            sdk_kind: "injected".into(),
            message: message.into(),
        };
        let primary = failure("unit did not start");
        let restored = release_rollback_failure(&primary, Ok(()), Ok(()), Ok(()));
        assert_eq!(restored.kind(), "host_service_release_rollback_failed");
        assert_eq!(
            restored.user_message(),
            "previous host release activation failed: unit did not start; \
             the current release was restored"
        );
        let residual = release_rollback_failure(
            &primary,
            Err(failure("binary denied")),
            Err(failure("service denied")),
            Err(failure("journal denied")),
        );
        assert_eq!(residual.kind(), "host_service_release_rollback_failed");
        assert_eq!(
            residual.user_message(),
            "previous host release activation failed: unit did not start; \
             restoring the current release left residual failures: binary: binary denied; \
             service: service denied; journal: journal denied"
        );
    }

    #[test]
    fn retained_host_release_includes_the_service_generation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("previous");
        let dropins = DirectorySnapshot {
            existed: true,
            files: vec![(
                "10-env.conf".into(),
                b"[Service]\nEnvironment=OLD=1\n".to_vec(),
            )],
        };

        persist_previous_host_release_at(
            &root,
            Some(b"prior binary"),
            Some((CapturedActiveState::Active, CapturedUnitFileState::Enabled)),
            Some(b"prior unit"),
            &dropins,
        )
        .unwrap();

        assert_eq!(std::fs::read(root.join("labby")).unwrap(), b"prior binary");
        assert_eq!(
            std::fs::read(root.join("labby.service")).unwrap(),
            b"prior unit"
        );
        assert_eq!(
            std::fs::read(root.join("labby.service.d/10-env.conf")).unwrap(),
            b"[Service]\nEnvironment=OLD=1\n"
        );
        let retained = load_previous_host_release_at(&root).unwrap();
        assert_eq!(retained.binary.as_deref(), Some(b"prior binary".as_slice()));
        assert_eq!(retained.unit.as_deref(), Some(b"prior unit".as_slice()));
    }

    #[test]
    fn first_install_journal_restores_absent_components_after_each_phase() {
        for completed_phases in 0..=3 {
            let dir = tempfile::tempdir().unwrap();
            let journal = dir.path().join("journal");
            let binary = dir.path().join("live-labby");
            let unit = dir.path().join("live.service");
            let dropins = dir.path().join("live.service.d");
            let absent_dropins = DirectorySnapshot {
                existed: false,
                files: Vec::new(),
            };
            persist_previous_host_release_at(&journal, None, None, None, &absent_dropins).unwrap();
            if completed_phases >= 1 {
                restore_executable(&binary, Some(b"candidate")).unwrap();
            }
            if completed_phases >= 2 {
                atomic_write(&unit, b"candidate unit").unwrap();
            }
            if completed_phases >= 3 {
                DirectorySnapshot {
                    existed: true,
                    files: vec![("candidate.conf".into(), b"new".to_vec())],
                }
                .restore(&dropins)
                .unwrap();
            }
            let recovery = load_previous_host_release_at(&journal).unwrap();
            restore_retained_generation_files_at(&recovery, &binary, &unit).unwrap();
            assert!(!binary.exists());
            assert!(!unit.exists());
            assert_eq!(dropins.exists(), completed_phases >= 3);
            assert_eq!(recovery.active, CapturedActiveState::Inactive);
            assert_eq!(recovery.enabled, CapturedUnitFileState::Disabled);
        }
    }

    #[test]
    fn journal_preserves_partial_preexisting_component_presence() {
        for (binary, unit) in [
            (Some(b"old binary".as_slice()), None),
            (None, Some(b"old unit".as_slice())),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let journal = dir.path().join("journal");
            persist_previous_host_release_at(
                &journal,
                binary,
                None,
                unit,
                &DirectorySnapshot {
                    existed: false,
                    files: Vec::new(),
                },
            )
            .unwrap();
            let retained = load_previous_host_release_at(&journal).unwrap();
            assert_eq!(retained.binary.as_deref(), binary);
            assert_eq!(retained.unit.as_deref(), unit);
            assert_eq!(retained.active, CapturedActiveState::Inactive);
            assert_eq!(retained.enabled, CapturedUnitFileState::Disabled);
        }
    }

    #[test]
    fn first_install_journal_covers_watchdog_crash_phases() {
        for phase in ["watchdog-units", "watchdog-enable"] {
            let dir = tempfile::tempdir().unwrap();
            let journal = dir.path().join("journal");
            let snapshot = HostServiceSnapshot {
                unit: None,
                watchdog_service: None,
                watchdog_timer: None,
                watchdog_escalation: None,
                active: CapturedActiveState::Inactive,
                enabled: CapturedUnitFileState::Disabled,
                watchdog_active: CapturedActiveState::Inactive,
                watchdog_enabled: CapturedUnitFileState::Disabled,
                dropins: DirectorySnapshot {
                    existed: false,
                    files: Vec::new(),
                },
            };
            persist_full_recovery_journal(&journal, None, &snapshot).unwrap();
            std::fs::write(dir.path().join(phase), b"candidate mutation").unwrap();
            let (retained, recovery) = load_full_recovery_snapshot_at(&journal).unwrap();
            assert!(retained.binary.is_none() && recovery.unit.is_none());
            assert!(recovery.watchdog_service.is_none());
            assert!(recovery.watchdog_timer.is_none());
            assert!(recovery.watchdog_escalation.is_none());
        }
    }

    #[test]
    fn interrupted_full_journal_publication_never_exposes_a_partial_final() {
        for fail_after in [
            "base-manifest",
            "watchdog.service",
            "watchdog.timer",
            "watchdog-escalation.service",
            "full-manifest",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let journal = dir.path().join("journal");
            let snapshot = HostServiceSnapshot {
                unit: None,
                watchdog_service: Some(b"watchdog service".to_vec()),
                watchdog_timer: Some(b"watchdog timer".to_vec()),
                watchdog_escalation: Some(b"watchdog escalation".to_vec()),
                active: CapturedActiveState::Inactive,
                enabled: CapturedUnitFileState::Disabled,
                watchdog_active: CapturedActiveState::Active,
                watchdog_enabled: CapturedUnitFileState::Enabled,
                dropins: DirectorySnapshot {
                    existed: false,
                    files: Vec::new(),
                },
            };
            let error =
                persist_full_recovery_journal_with_checkpoint(&journal, None, &snapshot, |label| {
                    if label == fail_after {
                        Err(io_error(std::io::Error::other(
                            "injected publication interruption",
                        )))
                    } else {
                        Ok(())
                    }
                })
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("injected publication interruption")
            );
            assert!(!journal.exists());
            assert!(recovery_journal_staging_path(&journal).exists());
            remove_directory_if_present(&recovery_journal_staging_path(&journal)).unwrap();
        }
    }

    #[test]
    fn base_only_legacy_generation_is_not_treated_as_a_full_recovery_journal() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        persist_previous_host_release_at(
            &journal,
            Some(b"legacy binary"),
            None,
            None,
            &DirectorySnapshot {
                existed: false,
                files: Vec::new(),
            },
        )
        .unwrap();
        assert!(load_previous_host_release_at(&journal).is_ok());
        assert!(load_full_recovery_snapshot_at(&journal).is_err());
    }

    #[test]
    fn full_journal_publication_preserves_an_existing_valid_journal() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        std::fs::create_dir(&journal).unwrap();
        std::fs::write(journal.join("marker"), b"existing valid journal").unwrap();
        let snapshot = HostServiceSnapshot {
            unit: None,
            watchdog_service: None,
            watchdog_timer: None,
            watchdog_escalation: None,
            active: CapturedActiveState::Inactive,
            enabled: CapturedUnitFileState::Disabled,
            watchdog_active: CapturedActiveState::Inactive,
            watchdog_enabled: CapturedUnitFileState::Disabled,
            dropins: DirectorySnapshot {
                existed: false,
                files: Vec::new(),
            },
        };
        assert!(persist_full_recovery_journal(&journal, None, &snapshot).is_err());
        assert_eq!(
            std::fs::read(journal.join("marker")).unwrap(),
            b"existing valid journal"
        );
    }

    #[test]
    fn retained_host_release_rejects_an_interrupted_mixed_generation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("previous");
        let dropins = DirectorySnapshot {
            existed: false,
            files: Vec::new(),
        };
        persist_previous_host_release_at(
            &root,
            Some(b"prior binary"),
            Some((CapturedActiveState::Active, CapturedUnitFileState::Enabled)),
            Some(b"prior unit"),
            &dropins,
        )
        .unwrap();

        std::fs::write(root.join("labby.service"), b"partial next generation").unwrap();
        let error = load_previous_host_release_at(&root).unwrap_err();
        assert_eq!(error.kind(), "host_service_previous_generation_invalid");
        assert!(error.to_string().contains("unit_sha256 mismatch"));
    }

    #[test]
    fn host_service_transactions_serialize_two_actors() {
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("host-service.lock");
        let first = acquire_host_service_transaction_lock_at(&lock_path).unwrap();
        let (attempted_tx, attempted_rx) = mpsc::channel();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let second_path = lock_path.clone();
        let second = std::thread::spawn(move || {
            attempted_tx.send(()).unwrap();
            let _second = acquire_host_service_transaction_lock_at(&second_path).unwrap();
            acquired_tx.send(()).unwrap();
        });

        attempted_rx.recv().unwrap();
        assert!(
            acquired_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );
        drop(first);
        acquired_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn system_binary_mutations_contend_with_the_script_installer_lock() {
        let dir = tempfile::tempdir().unwrap();
        let install_dir = dir.path().join("usr-local-bin");
        let installer_lock = install_dir.join(".labby-install/transaction-lock");
        let host_lock = dir.path().join("host-service.lock");
        std::fs::create_dir_all(&installer_lock).unwrap();
        std::fs::write(
            installer_lock.join("pid"),
            format!("{}\n", std::process::id()),
        )
        .unwrap();

        let error = acquire_binary_transaction_locks_at(&installer_lock, &host_lock).unwrap_err();
        assert_eq!(error.kind(), "host_service_installer_transaction_busy");
        assert!(
            !host_lock.exists(),
            "installer lock must always be acquired first"
        );

        std::fs::remove_dir_all(&installer_lock).unwrap();
        let guards = acquire_binary_transaction_locks_at(&installer_lock, &host_lock).unwrap();
        assert!(installer_lock.exists());
        assert!(host_lock.exists());
        drop(guards);
        assert!(!installer_lock.exists());
    }

    #[test]
    fn installer_lock_stale_owner_protocol_matches_the_script() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join(".labby-install/transaction-lock");
        std::fs::create_dir_all(&lock).unwrap();
        assert_eq!(
            acquire_installer_transaction_lock_with(&lock, |_| InstallerOwnerProbe::Dead)
                .unwrap_err()
                .kind(),
            "host_service_installer_transaction_busy"
        );
        std::fs::write(lock.join("pid"), "12345\n").unwrap();
        let guard =
            acquire_installer_transaction_lock_with(&lock, |_| InstallerOwnerProbe::Dead).unwrap();
        assert_eq!(
            std::fs::read_to_string(lock.join("pid")).unwrap(),
            format!("{}\n", std::process::id())
        );
        drop(guard);

        std::fs::create_dir_all(&lock).unwrap();
        std::fs::write(lock.join("pid"), "12345\n").unwrap();
        let stale = PathBuf::from(format!("{}.stale.{}", lock.display(), std::process::id()));
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("contender"), b"owned").unwrap();
        assert_eq!(
            acquire_installer_transaction_lock_with(&lock, |_| InstallerOwnerProbe::Dead)
                .unwrap_err()
                .kind(),
            "host_service_installer_transaction_busy"
        );
        assert!(lock.exists());
    }

    #[test]
    fn installer_owner_probe_reclaims_only_confirmed_dead_processes() {
        for probe in [InstallerOwnerProbe::Alive, InstallerOwnerProbe::Unknown] {
            let dir = tempfile::tempdir().unwrap();
            let lock = dir.path().join("transaction-lock");
            std::fs::create_dir(&lock).unwrap();
            std::fs::write(lock.join("pid"), "12345\n").unwrap();
            assert_eq!(
                acquire_installer_transaction_lock_with(&lock, |_| probe)
                    .unwrap_err()
                    .kind(),
                "host_service_installer_transaction_busy"
            );
            assert!(lock.exists());
        }
    }

    #[test]
    fn installer_pid_write_failure_does_not_publish_acquisition() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("transaction-lock");
        let error = acquire_installer_transaction_lock_with_writer(
            &lock,
            |_| InstallerOwnerProbe::Dead,
            |_, _| Err(io_error(std::io::Error::other("injected PID sync failure"))),
        )
        .unwrap_err();
        assert!(error.to_string().contains("injected PID sync failure"));
        assert!(!lock.exists());
    }

    #[test]
    fn installer_guard_is_cleaned_if_host_lock_acquisition_fails() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("installer/transaction-lock");
        let host = dir.path().join("host-lock");
        std::fs::create_dir(&host).unwrap();
        assert!(acquire_binary_transaction_locks_at(&installer, &host).is_err());
        assert!(!installer.exists());
    }

    #[test]
    fn installer_lock_release_syncs_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("transaction-lock");
        std::fs::create_dir(&lock).unwrap();
        let mut synced = false;
        release_installer_transaction_lock_at(&lock, |parent| {
            assert_eq!(parent, dir.path());
            synced = true;
            Ok(())
        })
        .unwrap();
        assert!(synced && !lock.exists());
    }

    #[cfg(unix)]
    #[test]
    fn host_service_transaction_lock_rejects_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let lock = dir.path().join("lock");
        std::fs::write(&target, b"do not lock through this path").unwrap();
        symlink(&target, &lock).unwrap();
        let error = acquire_host_service_transaction_lock_at(&lock).unwrap_err();
        assert_eq!(error.kind(), "host_service_transaction_lock_unsafe");
    }

    #[test]
    fn interrupted_live_apply_is_restored_before_activation() {
        // Phases 4 and 5 model interruption after daemon-reload and activation;
        // neither may retire the journal before the operation commits.
        for completed_phases in 0..=5 {
            let dir = tempfile::tempdir().unwrap();
            let journal = dir.path().join("journal");
            let binary = dir.path().join("live-labby");
            let unit = dir.path().join("live.service");
            let dropins = dir.path().join("live.service.d");
            let candidate_dropins = DirectorySnapshot {
                existed: true,
                files: vec![("candidate.conf".into(), b"candidate drop-in".to_vec())],
            };
            persist_previous_host_release_at(
                &journal,
                Some(b"candidate binary"),
                Some((CapturedActiveState::Active, CapturedUnitFileState::Enabled)),
                Some(b"candidate unit"),
                &candidate_dropins,
            )
            .unwrap();
            restore_executable(&binary, Some(b"candidate binary")).unwrap();
            atomic_write(&unit, b"candidate unit").unwrap();
            candidate_dropins.restore(&dropins).unwrap();

            if completed_phases >= 1 {
                restore_executable(&binary, Some(b"previous binary")).unwrap();
            }
            if completed_phases >= 2 {
                atomic_write(&unit, b"previous unit").unwrap();
            }
            if completed_phases >= 3 {
                DirectorySnapshot {
                    existed: true,
                    files: vec![("previous.conf".into(), b"previous drop-in".to_vec())],
                }
                .restore(&dropins)
                .unwrap();
            }

            let recovery = load_previous_host_release_at(&journal).unwrap();
            restore_retained_generation_files_at(&recovery, &binary, &unit).unwrap();
            assert_eq!(std::fs::read(&binary).unwrap(), b"candidate binary");
            assert_eq!(std::fs::read(&unit).unwrap(), b"candidate unit");
            // Drop-ins are operator settings: whatever is live stays live.
            let live = if completed_phases >= 3 {
                "previous.conf"
            } else {
                "candidate.conf"
            };
            assert!(dropins.join(live).exists());
        }
    }

    #[test]
    fn failed_abort_cleanup_preserves_a_retryable_recovery_journal() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let garbage = dir.path().join("garbage");
        std::fs::create_dir(&journal).unwrap();
        std::fs::write(journal.join("manifest"), b"recovery marker").unwrap();
        std::fs::create_dir(&garbage).unwrap();
        assert!(retire_recovery_journal_at(&journal, &garbage).is_err());
        assert!(journal.join("manifest").exists());
        std::fs::remove_dir(&garbage).unwrap();
        retire_recovery_journal_at(&journal, &garbage).unwrap();
        assert!(!journal.exists());
        assert!(!garbage.exists());
    }

    /// Settles an unfinished change with `journaled`, `installed` and
    /// `retained` as binaries; reports the outcome and the retained binary.
    fn settle_fixture(
        journaled: Option<&[u8]>,
        installed: Option<&[u8]>,
        retained: Option<&[u8]>,
        restore_started: bool,
    ) -> (UnfinishedChange, Option<Vec<u8>>) {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let snapshot = HostServiceSnapshot {
            unit: Some(b"journaled unit".to_vec()),
            watchdog_service: None,
            watchdog_timer: None,
            watchdog_escalation: None,
            active: CapturedActiveState::Active,
            enabled: CapturedUnitFileState::Enabled,
            watchdog_active: CapturedActiveState::Inactive,
            watchdog_enabled: CapturedUnitFileState::Disabled,
            dropins: DirectorySnapshot {
                existed: false,
                files: Vec::new(),
            },
        };
        persist_full_recovery_journal(&path("journal"), journaled, &snapshot).unwrap();
        if restore_started {
            std::fs::write(path("journal").join(RESTORE_STARTED_MARKER), b"x").unwrap();
        }
        if let Some(retained) = retained {
            persist_full_recovery_journal(&path("previous"), Some(retained), &snapshot).unwrap();
        }
        if let Some(installed) = installed {
            // As left by a cut before the mode change.
            std::fs::write(path("labby"), installed).unwrap();
        }
        assert!(unfinished_change_at(&path("journal")).is_some());
        let change = settle_unfinished_change_at(
            &path("journal"),
            &path("restored-garbage"),
            &path("previous"),
            &path("previous-garbage"),
            &path("labby"),
        )
        .unwrap();
        assert_eq!(
            read_optional(&path("labby")).unwrap().as_deref(),
            installed,
            "settling must not replace the installed binary"
        );
        assert_eq!(
            unfinished_change_at(&path("journal")).is_some(),
            matches!(change, UnfinishedChange::RestoreDue(_)),
            "only a due restore keeps its journal"
        );
        #[cfg(unix)]
        if matches!(change, UnfinishedChange::Kept) && installed.is_some() {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(path("labby")).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o755);
        }
        let retained = path("previous")
            .exists()
            .then(|| load_previous_host_release_at(&path("previous")).unwrap())
            .and_then(|release| release.binary);
        (change, retained)
    }

    #[test]
    fn an_unfinished_upgrade_keeps_the_installed_release() {
        for (installed, retained) in [
            (Some(b"newer".as_slice()), None),
            (Some(b"newer".as_slice()), Some(b"oldest".as_slice())),
            // Replaced by hand since, or removed.
            (Some(b"other".as_slice()), None),
            (None, None),
        ] {
            let (change, retained) = settle_fixture(Some(b"older"), installed, retained, false);
            assert!(matches!(change, UnfinishedChange::Kept));
            assert_eq!(retained.as_deref(), Some(b"older".as_slice()));
        }
        // First installation: there was no release before it.
        let (change, retained) = settle_fixture(None, Some(b"first"), None, false);
        assert!(matches!(change, UnfinishedChange::Kept));
        assert_eq!(retained, None);
    }

    #[test]
    fn an_unfinished_change_that_replaced_nothing_is_dropped() {
        let (change, retained) =
            settle_fixture(Some(b"older"), Some(b"older"), Some(b"oldest"), false);
        assert!(matches!(change, UnfinishedChange::NotStarted));
        assert_eq!(retained.as_deref(), Some(b"oldest".as_slice()));
    }

    #[test]
    fn an_unfinished_rollback_can_be_finished() {
        let (change, retained) =
            settle_fixture(Some(b"newer"), Some(b"older"), Some(b"older"), false);
        assert!(matches!(change, UnfinishedChange::Kept));
        assert_eq!(retained.as_deref(), Some(b"older".as_slice()));
    }

    #[test]
    fn a_failed_change_finishes_its_restore() {
        let (change, _) = settle_fixture(Some(b"older"), Some(b"older"), None, true);
        let UnfinishedChange::RestoreDue(snapshot) = change else {
            panic!("the restore had put the binary back and is still due");
        };
        assert_eq!(snapshot.unit.as_deref(), Some(b"journaled unit".as_slice()));
        // The binary was never put back, or was replaced since.
        let (change, retained) = settle_fixture(Some(b"older"), Some(b"newer"), None, true);
        assert!(matches!(change, UnfinishedChange::Kept));
        assert_eq!(retained.as_deref(), Some(b"older".as_slice()));
    }

    #[test]
    fn phase_rename_sync_failure_keeps_a_recoverable_target() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let garbage = dir.path().join("garbage");
        std::fs::create_dir(&journal).unwrap();
        std::fs::write(journal.join("manifest"), b"recovery marker").unwrap();
        let error = rename_and_sync_parent_with(&journal, &garbage, |_| {
            Err(std::io::Error::other("injected sync failure"))
        })
        .unwrap_err();
        assert_eq!(error.kind(), "host_service_parent_sync_failed");
        assert!(!journal.exists());
        assert!(garbage.join("manifest").exists());
    }

    #[test]
    fn committed_rollback_uses_the_prepare_cleanup_path() {
        assert_eq!(
            recovery_garbage_path(Path::new(HOST_SERVICE_ROLLBACK_JOURNAL)),
            Path::new(HOST_SERVICE_RESTORED_GARBAGE)
        );
    }

    #[test]
    fn activated_upgrade_publication_resumes_between_directory_renames() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let previous = dir.path().join("previous");
        let garbage = dir.path().join("previous-garbage");
        std::fs::create_dir(&journal).unwrap();
        std::fs::write(journal.join("manifest"), b"immediate prior generation").unwrap();
        atomic_write(
            &journal.join(UPGRADE_ACTIVATED_MARKER),
            b"candidate-generation-active\n",
        )
        .unwrap();
        std::fs::create_dir(&previous).unwrap();
        std::fs::write(previous.join("manifest"), b"older retained generation").unwrap();

        // Simulate interruption after moving the old retained generation aside.
        std::fs::rename(&previous, &garbage).unwrap();
        commit_upgrade_journal_as_previous_at(&journal, &previous, &garbage).unwrap();

        assert_eq!(
            std::fs::read(previous.join("manifest")).unwrap(),
            b"immediate prior generation"
        );
        assert!(!journal.exists());
        assert!(!garbage.exists());
    }

    #[test]
    fn committed_rollback_cleanup_resumes_between_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let previous = dir.path().join("previous");
        std::fs::create_dir(&journal).unwrap();
        atomic_write(&journal.join("committed"), b"previous-generation-active\n").unwrap();
        // Simulate interruption after the previous generation was deleted but
        // before the journal cleanup committed.
        finish_committed_host_service_rollback_at(&journal, &previous).unwrap();
        assert!(!journal.exists());
        assert!(!previous.exists());
    }

    #[test]
    fn committed_rollback_cleanup_failure_remains_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let previous = dir.path().join("previous");
        std::fs::create_dir(&journal).unwrap();
        atomic_write(&journal.join("committed"), b"previous-generation-active\n").unwrap();
        // A non-directory at the cleanup target forces failure without losing
        // the durable marker needed by the next mutating invocation.
        std::fs::write(&previous, b"blocked cleanup").unwrap();
        assert!(finish_committed_host_service_rollback_at(&journal, &previous).is_err());
        assert!(journal.join("committed").exists());
    }

    #[test]
    fn restart_and_uninstall_join_the_host_service_transaction_boundary() {
        let source = include_str!("host_service.rs");
        for function in [
            "pub(crate) async fn restart()",
            "pub(crate) async fn uninstall()",
        ] {
            let body = &source[source.find(function).unwrap()..];
            let boundary = body.find("\n}").unwrap();
            let body = &body[..boundary];
            assert!(body.contains("acquire_host_service_transaction_lock()?"));
            assert!(body.contains("prepare_host_service_mutation().await?"));
        }
    }

    #[tokio::test]
    async fn self_install_rolls_back_activation_when_previous_release_retention_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("candidate");
        let destination = dir.path().join("labby");
        let unit = dir.path().join("labby.service");
        let retained = dir.path().join("previous");
        std::fs::write(&source, b"candidate binary").unwrap();
        std::fs::write(&destination, b"prior binary").unwrap();
        std::fs::write(&unit, b"prior service").unwrap();
        // A real filesystem failure after activation, without global hooks or
        // touching the machine's service manager.
        std::fs::write(&retained, b"not a directory").unwrap();
        let error = run_self_install_transaction(
            &destination,
            Some(b"prior binary"),
            async {
                install_executable(&source, &destination)?;
                std::fs::write(&unit, b"candidate service").map_err(io_error)?;
                persist_previous_host_release_at(
                    &retained,
                    Some(b"prior binary"),
                    Some((CapturedActiveState::Active, CapturedUnitFileState::Enabled)),
                    Some(b"prior service"),
                    &DirectorySnapshot {
                        existed: false,
                        files: Vec::new(),
                    },
                )?;
                panic!("retention must fail");
            },
            || async {
                assert_eq!(std::fs::read(&destination).unwrap(), b"prior binary");
                assert_eq!(std::fs::read(&unit).unwrap(), b"candidate service");
                std::fs::write(&unit, b"prior service").map_err(io_error)
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "host_service_upgrade_rolled_back");
        assert_eq!(std::fs::read(&destination).unwrap(), b"prior binary");
        assert_eq!(std::fs::read(&unit).unwrap(), b"prior service");
    }

    #[tokio::test]
    async fn restart_install_self_failure_is_serialized_and_restores_prior_generation() {
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("host-service.lock");
        let destination = dir.path().join("labby");
        let unit = dir.path().join("labby.service");
        std::fs::write(&destination, b"prior binary").unwrap();
        std::fs::write(&unit, b"prior unit").unwrap();
        let transaction = acquire_host_service_transaction_lock_at(&lock_path).unwrap();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let competing_path = lock_path.clone();
        let competing = std::thread::spawn(move || {
            let _guard = acquire_host_service_transaction_lock_at(&competing_path).unwrap();
            acquired_tx.send(()).unwrap();
        });

        let error = run_self_install_transaction(
            &destination,
            Some(b"prior binary"),
            async {
                restore_executable(&destination, Some(b"candidate binary"))?;
                atomic_write(&unit, b"candidate unit")?;
                Err(ToolError::Sdk {
                    sdk_kind: "restart_failed".into(),
                    message: "injected restart failure".into(),
                })
            },
            || async { atomic_write(&unit, b"prior unit") },
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "host_service_upgrade_rolled_back");
        assert_eq!(std::fs::read(&destination).unwrap(), b"prior binary");
        assert_eq!(std::fs::read(&unit).unwrap(), b"prior unit");
        assert!(acquired_rx.try_recv().is_err());
        drop(transaction);
        acquired_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        competing.join().unwrap();
    }

    #[tokio::test]
    async fn self_install_rolls_back_binary_when_permissions_fail_after_replacement() {
        for prior in [Some(b"prior binary".as_slice()), None] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("candidate");
            let destination = dir.path().join("labby");
            std::fs::write(&source, b"candidate binary").unwrap();
            if let Some(prior) = prior {
                std::fs::write(&destination, prior).unwrap();
            }
            let restored = std::cell::Cell::new(false);
            let error = run_self_install_transaction(
                &destination,
                prior,
                async {
                    install_executable_with_permissions(&source, &destination, |path| {
                        assert_eq!(std::fs::read(path).unwrap(), b"candidate binary");
                        Err(io_error(std::io::Error::other("injected chmod failure")))
                    })?;
                    panic!("activation must not follow failed executable installation");
                },
                || async {
                    assert_eq!(read_optional(&destination).unwrap().as_deref(), prior);
                    restored.set(true);
                    Ok(())
                },
            )
            .await
            .unwrap_err();
            assert_eq!(error.kind(), "host_service_upgrade_rolled_back");
            assert_eq!(
                error.user_message(),
                "host-service upgrade failed and the prior binary/service state was restored: \
                 injected chmod failure"
            );
            assert!(restored.get());
            assert_eq!(read_optional(&destination).unwrap().as_deref(), prior);
        }
    }

    #[tokio::test]
    async fn self_install_reports_service_rollback_failure_after_restoring_binary() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("labby");
        let error = run_self_install_transaction(
            &destination,
            Some(b"prior binary"),
            async {
                Err(io_error(std::io::Error::other(
                    "injected activation failure",
                )))
            },
            || async {
                assert_eq!(std::fs::read(&destination).unwrap(), b"prior binary");
                Err(io_error(std::io::Error::other(
                    "injected service rollback failure",
                )))
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "host_service_upgrade_rollback_failed");
        assert_eq!(
            error.user_message(),
            "host-service upgrade failed: injected activation failure; rollback residuals: \
             prior service snapshot: injected service rollback failure"
        );
    }

    #[test]
    fn atomic_write_surfaces_parent_directory_sync_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labby.service");
        let error = atomic_write_with_parent_sync(&path, b"new unit", |_| {
            Err(std::io::Error::other("injected directory fsync failure"))
        })
        .unwrap_err();

        assert_eq!(error.kind(), "host_service_parent_sync_failed");
        assert!(
            error
                .to_string()
                .contains("injected directory fsync failure")
        );
        assert!(
            error
                .to_string()
                .contains("verify the file before retrying")
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new unit");
    }

    #[test]
    fn transaction_failure_distinguishes_successful_and_failed_rollback() {
        let primary = ToolError::Sdk {
            sdk_kind: "probe_failed".into(),
            message: "readiness timed out".into(),
        };
        let restored = host_transaction_failure(&primary, None);
        assert_eq!(restored.kind(), "host_service_install_rolled_back");
        assert_eq!(
            restored.user_message(),
            "host-service activation failed and the prior unit/service state was restored: \
             readiness timed out"
        );
        let rollback = ToolError::Sdk {
            sdk_kind: "restore_failed".into(),
            message: "unit restore denied".into(),
        };
        let compound = host_transaction_failure(&primary, Some(&rollback));
        assert_eq!(compound.kind(), "host_service_install_rollback_failed");
        assert_eq!(
            compound.user_message(),
            "host-service activation failed: readiness timed out; rollback also failed: \
             unit restore denied; inspect the system unit and service state before retrying"
        );
    }

    /// Records each systemctl call that changes state.
    /// `failed` units report a retained failed state; `deny` fails that call.
    async fn uninstall_recorded(
        dir: &Path,
        failed: &str,
        deny: &str,
    ) -> (Result<HostServiceOutcome, ToolError>, Vec<String>) {
        use std::os::unix::process::ExitStatusExt as _;
        let mut calls = Vec::new();
        let result = uninstall_units_with(dir, |args| {
            let call = args.join(" ");
            let output = if deny == call {
                Err(io_error(std::io::Error::other(format!("{call} denied"))))
            } else {
                Ok(CommandCapture {
                    status: ExitStatus::from_raw(0),
                    stdout: match args[0].as_str() {
                        "show" if args[1] == failed => "failed\n".into(),
                        "show" => "inactive\n".into(),
                        _ => String::new(),
                    },
                    stderr: String::new(),
                })
            };
            if args[0] != "show" {
                calls.push(call);
            }
            std::future::ready(output)
        })
        .await;
        (result, calls)
    }

    fn write_units(dir: &Path, units: &[&str]) {
        for unit in units {
            std::fs::write(dir.join(unit), "unit").unwrap();
        }
    }

    const ALL_UNITS: [&str; 4] = [
        SERVICE_NAME,
        WATCHDOG_SERVICE_NAME,
        WATCHDOG_TIMER_NAME,
        WATCHDOG_ESCALATION_NAME,
    ];

    #[tokio::test]
    async fn uninstall_removes_the_watchdog_units_before_the_service() {
        let root = tempfile::tempdir().unwrap();
        write_units(root.path(), &ALL_UNITS);
        write_units(root.path(), &["unrelated.timer"]);
        let (outcome, calls) = uninstall_recorded(root.path(), WATCHDOG_SERVICE_NAME, "").await;
        let outcome = outcome.unwrap();
        let left: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["unrelated.timer"]);
        assert_eq!(
            calls,
            [
                "stop labby-watchdog.timer",
                "disable labby-watchdog.timer",
                "daemon-reload",
                "stop labby-watchdog-escalation.service",
                "disable labby-watchdog-escalation.service",
                "daemon-reload",
                "stop labby-watchdog.service",
                "reset-failed labby-watchdog.service",
                "disable labby-watchdog.service",
                "daemon-reload",
                "disable --now labby.service",
                "daemon-reload",
            ]
        );
        assert!(outcome.changed);
        assert_eq!(
            outcome.message,
            "labby.service disabled and removed; also removed labby-watchdog.timer, \
             labby-watchdog-escalation.service, labby-watchdog.service"
        );
    }

    #[tokio::test]
    async fn uninstall_removes_watchdog_units_left_without_the_service() {
        let root = tempfile::tempdir().unwrap();
        write_units(root.path(), &ALL_UNITS[1..]);
        let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
        let outcome = outcome.unwrap();
        assert!(outcome.changed);
        assert!(
            outcome
                .message
                .starts_with("labby.service is not installed; also removed")
        );
        assert!(!calls.iter().any(|call| call.ends_with(" labby.service")));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);

        let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
        let outcome = outcome.unwrap();
        assert!(!outcome.changed);
        assert_eq!(outcome.message, "labby.service is not installed");
        assert_eq!(calls, Vec::<String>::new());
    }

    #[tokio::test]
    async fn uninstall_without_a_watchdog_touches_only_the_service() {
        let root = tempfile::tempdir().unwrap();
        write_units(root.path(), &[SERVICE_NAME]);
        let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
        assert_eq!(
            outcome.unwrap().message,
            "labby.service disabled and removed"
        );
        assert_eq!(calls, ["disable --now labby.service", "daemon-reload"]);
        assert!(!root.path().join(SERVICE_NAME).exists());
    }

    #[tokio::test]
    async fn uninstall_can_be_repeated_after_a_watchdog_step_fails() {
        for deny in [
            "stop labby-watchdog.timer",
            "disable labby-watchdog.timer",
            "stop labby-watchdog.service",
            "daemon-reload",
        ] {
            let root = tempfile::tempdir().unwrap();
            write_units(root.path(), &ALL_UNITS);
            let (outcome, calls) = uninstall_recorded(root.path(), "", deny).await;
            let error = outcome.unwrap_err().to_string();
            assert!(error.contains(&format!("{deny} denied")), "{error}");
            assert!(
                error.contains("labby.service is still installed"),
                "{error}"
            );
            assert!(root.path().join(SERVICE_NAME).exists());
            assert!(!calls.iter().any(|call| call.ends_with(" labby.service")));
            let (outcome, _) = uninstall_recorded(root.path(), "", "").await;
            outcome.unwrap();
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn uninstall_reports_a_failed_step_without_naming_an_absent_service() {
        let root = tempfile::tempdir().unwrap();
        write_units(root.path(), &[WATCHDOG_TIMER_NAME]);
        let deny = "stop labby-watchdog.timer";
        let (outcome, calls) = uninstall_recorded(root.path(), "", deny).await;
        let error = outcome.unwrap_err().to_string();
        assert!(
            error.contains("uninstall stopped at labby-watchdog.timer; fix the cause"),
            "{error}"
        );
        assert!(!error.contains("still installed"), "{error}");
        assert!(root.path().join(WATCHDOG_TIMER_NAME).exists());
        assert!(!calls.iter().any(|call| call == "daemon-reload"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uninstall_accepts_unit_links_that_disable_already_removed() {
        use std::os::unix::process::ExitStatusExt as _;
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        write_units(elsewhere.path(), &ALL_UNITS);
        for unit in ALL_UNITS {
            std::os::unix::fs::symlink(elsewhere.path().join(unit), root.path().join(unit))
                .unwrap();
        }
        let outcome = uninstall_units_with(root.path(), |args| {
            if args[0] == "disable" {
                std::fs::remove_file(root.path().join(args.last().unwrap())).unwrap();
            }
            std::future::ready(Ok(CommandCapture {
                status: ExitStatus::from_raw(0),
                stdout: "inactive\n".into(),
                stderr: String::new(),
            }))
        })
        .await
        .unwrap();
        assert!(outcome.changed);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 4);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uninstall_removes_masked_units_and_keeps_going_past_dangling_links() {
        let root = tempfile::tempdir().unwrap();
        write_units(root.path(), &[SERVICE_NAME]);
        std::os::unix::fs::symlink("/dev/null", root.path().join(WATCHDOG_TIMER_NAME)).unwrap();
        std::os::unix::fs::symlink("/absent/unit", root.path().join(WATCHDOG_SERVICE_NAME))
            .unwrap();
        let (outcome, calls) = uninstall_recorded(root.path(), "", "").await;
        assert_eq!(
            outcome.unwrap().message,
            "labby.service disabled and removed; also removed labby-watchdog.timer"
        );
        assert!(std::fs::symlink_metadata(root.path().join(WATCHDOG_TIMER_NAME)).is_err());
        assert!(
            !calls
                .iter()
                .any(|call| call.ends_with("labby-watchdog.service"))
        );
        assert!(!root.path().join(SERVICE_NAME).exists());
    }

    #[test]
    fn opt_in_watchdog_is_bounded_and_maintenance_aware() {
        let service = watchdog_service_text("127.0.0.1", 8765).unwrap();
        assert!(service.contains("ConditionPathExists=!/run/labby-maintenance"));
        assert!(service.contains("TimeoutStartSec=60"));
        assert!(service.contains("--max-time 3"));
        assert!(service.contains("restart labby.service"));
        assert!(service.contains("Result,NRestarts,ActiveState"));
        assert!(service.contains("OnFailure=labby-watchdog-escalation.service"));
        assert!(watchdog_escalation_text().contains("recovery-failures.log"));
        assert!(
            !watchdog_escalation_text().contains(SERVICE_INSTALLATION_ROOT),
            "a root-owned record inside the state directory breaks export and restore"
        );
        assert!(watchdog_escalation_text().contains("systemd-cat -t labby-watchdog-escalation"));
        let timer = watchdog_timer_text();
        assert!(timer.contains("OnUnitActiveSec=30s"));
        assert!(unit_text().contains("StartLimitBurst=5"));
    }

    #[test]
    fn watchdog_behavior_covers_success_hang_exhaustion_backoff_and_maintenance() {
        let (ok, delays) = exercise_watchdog(false, &[1, 2, 4, 8], || true, || panic!());
        assert!(ok);
        assert_eq!(delays, Vec::<u64>::new());

        let mut probes = 0;
        let (ok, delays) = exercise_watchdog(
            false,
            &[1, 2, 4, 8],
            || {
                probes += 1;
                probes == 4
            },
            || true,
        );
        assert!(ok);
        assert_eq!(delays, vec![1, 2, 4]);

        let (ok, delays) = exercise_watchdog(false, &[1, 2, 4, 8], || false, || true);
        assert!(!ok);
        assert_eq!(delays, vec![1, 2, 4, 8]);

        let (ok, _) = exercise_watchdog(false, &[1, 2, 4, 8], || false, || false);
        assert!(
            !ok,
            "restart/start-limit exhaustion must fail synchronously"
        );
        let (ok, delays) = exercise_watchdog(true, &[1], || panic!(), || panic!());
        assert!(ok);
        assert_eq!(delays, Vec::<u64>::new());

        for _ in 0..5 {
            assert!(!exercise_watchdog(false, &[1], || false, || false).0);
        }
    }

    #[cfg(unix)]
    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn generated_watchdog_shell_executes_restart_backoff_and_exhaustion() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::process::CommandExt as _;
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let log = root.path().join("calls");
        let count = root.path().join("count");
        let hung_pid = root.path().join("hung.pid");
        let write_exe = |name: &str, body: &str| {
            let path = bin.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let curl = write_exe(
            "curl",
            "#!/bin/sh\ncase \" $* \" in *' --max-time 3 '*) ;; *) exit 64;; esac\nif [ \"${HANG:-0}\" = 1 ]; then /bin/sleep 30 & child=$!; echo $child >\"$HUNG_PID\"; (/bin/sleep 0.05; kill $child 2>/dev/null || :) & timer=$!; wait $child 2>/dev/null || :; wait $timer; echo curl:bounded-timeout >>\"$CALLS\"; exit 28; fi\nn=$(cat \"$COUNT\" 2>/dev/null || echo 0); n=$((n+1)); echo $n >\"$COUNT\"; echo curl >>\"$CALLS\"; test $n -ge ${SUCCEED_AT:-999}\n",
        );
        let systemctl = write_exe(
            "systemctl",
            "#!/bin/sh\necho systemctl:$* >>\"$CALLS\"; test \"${RESTART_OK:-1}\" = 1\n",
        );
        let sleep = write_exe("sleep", "#!/bin/sh\necho sleep:$1 >>\"$CALLS\"\n");
        let line = watchdog_service_text("127.0.0.1", 8765)
            .unwrap()
            .lines()
            .find_map(|line| {
                line.strip_prefix("ExecStart=/bin/sh -c '")
                    .and_then(|v| v.strip_suffix('\''))
                    .map(ToOwned::to_owned)
            })
            .unwrap();
        let script = line
            .replace("/usr/bin/curl", curl.to_str().unwrap())
            .replace("systemctl ", &format!("{} ", systemctl.display()))
            .replace("sleep ", &format!("{} ", sleep.display()))
            .replace("$$", "$");
        let run = |succeed_at: &str, hang: bool| {
            drop(std::fs::remove_file(&log));
            drop(std::fs::remove_file(&count));
            let mut child = std::process::Command::new("sh")
                .args(["-c", &script])
                .process_group(0)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("CALLS", &log)
                .env("COUNT", &count)
                .env("SUCCEED_AT", succeed_at)
                .env("HANG", if hang { "1" } else { "0" })
                .env("HUNG_PID", &hung_pid)
                .spawn()
                .unwrap();
            // Process launches contend with the rest of the suite. Bound each
            // scenario independently instead of treating total scheduler time
            // as the mocked curl timeout. The mock verifies --max-time and its
            // child termination is asserted below.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    return status;
                }
                if std::time::Instant::now() >= deadline {
                    // The scenario owns this process group, including mock curl
                    // timers and sleepers; settle them before failing the test.
                    drop(
                        std::process::Command::new("/bin/kill")
                            .args(["-KILL", &format!("-{}", child.id())])
                            .status(),
                    );
                    drop(child.kill());
                    drop(child.wait());
                    panic!(
                        "watchdog scenario exceeded 10s (succeed_at={succeed_at}, hang={hang}); calls: {}",
                        std::fs::read_to_string(&log).unwrap_or_default()
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        assert!(run("1", false).success());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(!calls.contains("systemctl:restart"));
        assert!(run("3", false).success());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("systemctl:restart labby.service"));
        assert!(calls.contains("sleep:1"));
        assert!(!run("999", true).success());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("curl:bounded-timeout"));
        let pid = std::fs::read_to_string(&hung_pid).unwrap();
        let status = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .status()
            .unwrap();
        assert!(!status.success(), "hung curl child survived its timeout");
        for delay in ["sleep:1", "sleep:2", "sleep:4", "sleep:8"] {
            assert!(calls.contains(delay), "missing {delay}: {calls}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn watchdog_probes_the_address_the_service_listens_on() {
        let probed = |unit: &str, env: &[(&str, &str)]| {
            let script = unit
                .lines()
                .find_map(|line| line.strip_prefix("ExecStart=/bin/sh -c '"))
                .and_then(|line| line.split_once("; /usr/bin/curl"))
                .unwrap()
                .0
                .replace("$$", "$");
            let output = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("{script}; printf %s \"$url\"")])
                .env_clear()
                .envs(env.iter().copied())
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        for (host, port, env, expected) in [
            ("127.0.0.1", 9321, vec![], "127.0.0.1:9321"),
            ("192.168.1.10", 8765, vec![], "192.168.1.10:8765"),
            ("0.0.0.0", 8765, vec![], "127.0.0.1:8765"),
            ("::", 8765, vec![], "127.0.0.1:8765"),
            ("[::]", 8765, vec![], "127.0.0.1:8765"),
            ("fd00::5", 8765, vec![], "[fd00::5]:8765"),
            ("[fd00::5]", 8765, vec![], "[fd00::5]:8765"),
            (
                "127.0.0.1",
                9321,
                vec![
                    ("LABBY_MCP_HTTP_HOST", "192.168.1.10"),
                    ("LABBY_MCP_HTTP_PORT", "9500"),
                ],
                "192.168.1.10:9500",
            ),
            (
                "192.168.1.10",
                9321,
                vec![("LABBY_MCP_HTTP_HOST", "$(id)")],
                "$(id):9321",
            ),
        ] {
            let unit = watchdog_service_text(host, port).unwrap();
            assert_eq!(probed(&unit, &env), format!("http://{expected}/ready"));
            if env.is_empty() {
                let mapped = probe_host(Some(host));
                assert_eq!(format!("{mapped}:{port}"), expected);
            }
        }
        for host in ["", "a b", "$(id)", "a'b", "a;b", "fe80::1%eth0", "a\nb"] {
            assert!(watchdog_service_text(host, 8765).is_err(), "{host:?}");
        }
    }

    #[test]
    fn an_installed_watchdog_follows_the_configuration() {
        let units = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let service = units.path().join(WATCHDOG_SERVICE_NAME);
        let configure = |text: &str| std::fs::write(root.path().join("config.toml"), text).unwrap();
        configure("[mcp]\nport = 9321\n");
        let write = |requested| write_watchdog_units(units.path(), root.path(), requested);

        assert!(!write(false).unwrap(), "the watchdog stays opt-in");
        assert!(!service.exists());
        assert!(write(true).unwrap());
        assert!(
            std::fs::read_to_string(&service)
                .unwrap()
                .contains(":-9321}/ready")
        );
        assert!(!write(false).unwrap(), "nothing changed");
        configure("[mcp]\nport = 9400\nhost = \"192.168.1.10\"\n");
        assert!(write(false).unwrap());
        let text = std::fs::read_to_string(&service).unwrap();
        assert!(text.contains(":-9400}/ready") && text.contains(":-192.168.1.10}"));
        configure("[mcp]\nhost = \"$(id)\"\n");
        assert!(write(false).is_err());
        assert_eq!(std::fs::read_to_string(&service).unwrap(), text);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_real_earlier_watchdog_record_is_handed_over() {
        use std::os::unix::fs::{MetadataExt as _, symlink};
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let record = state.join("watchdog");
        std::fs::create_dir(&state).unwrap();
        let owner = std::fs::metadata(&state).unwrap().uid();
        assert_eq!(earlier_watchdog_record(&state, owner), None);
        std::fs::create_dir(&record).unwrap();
        assert_eq!(earlier_watchdog_record(&state, owner), Some(record.clone()));
        assert_eq!(earlier_watchdog_record(&state, owner + 1), None);

        let linked_state = dir.path().join("linked");
        symlink(&state, &linked_state).unwrap();
        assert_eq!(earlier_watchdog_record(&linked_state, owner), None);
        std::fs::remove_dir(&record).unwrap();
        symlink(dir.path(), &record).unwrap();
        assert_eq!(earlier_watchdog_record(&state, owner), None);
    }

    #[test]
    fn optional_unit_restore_is_exact_and_removes_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("watchdog.timer");
        restore_optional(&path, Some(b"prior\n")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"prior\n");
        restore_optional(&path, None).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn directory_snapshot_restores_exact_files_and_removes_transaction_additions() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("dropins");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("prior.conf"), b"prior\n").unwrap();
        let snapshot = DirectorySnapshot::capture(&path).unwrap();
        std::fs::write(path.join("prior.conf"), b"candidate\n").unwrap();
        std::fs::write(path.join("new.conf"), b"new\n").unwrap();
        snapshot.restore(&path).unwrap();
        assert_eq!(std::fs::read(path.join("prior.conf")).unwrap(), b"prior\n");
        assert!(!path.join("new.conf").exists());
    }

    #[test]
    fn restoring_a_release_writes_only_its_own_units() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join("journal");
        let units = root.path().join("system");
        let dropins = units.join("labby.service.d");
        std::fs::create_dir_all(&dropins).unwrap();
        std::fs::write(dropins.join("10-prior.conf"), b"prior setting").unwrap();
        let snapshot = HostServiceSnapshot {
            unit: Some(b"prior unit".to_vec()),
            watchdog_service: Some(b"prior watchdog".to_vec()),
            watchdog_timer: None,
            watchdog_escalation: Some(b"prior escalation".to_vec()),
            active: CapturedActiveState::Active,
            enabled: CapturedUnitFileState::Enabled,
            watchdog_active: CapturedActiveState::Inactive,
            watchdog_enabled: CapturedUnitFileState::Disabled,
            dropins: DirectorySnapshot::capture(&dropins).unwrap(),
        };
        persist_full_recovery_journal(&journal, Some(b"prior binary"), &snapshot).unwrap();

        for name in [
            SERVICE_NAME,
            WATCHDOG_SERVICE_NAME,
            WATCHDOG_TIMER_NAME,
            WATCHDOG_ESCALATION_NAME,
            "other.service",
        ] {
            std::fs::write(units.join(name), b"current").unwrap();
        }
        std::fs::write(dropins.join("10-prior.conf"), b"current setting").unwrap();
        std::fs::write(dropins.join("20-added.conf"), b"added setting").unwrap();

        let (_, retained) = load_full_recovery_snapshot_at(&journal).unwrap();
        for restored in [&snapshot, &retained] {
            let mut failures = Vec::new();
            restored.restore_unit_files_at(&units, &mut failures);
            assert_eq!(failures, Vec::<String>::new());
            for (name, expected) in [
                (SERVICE_NAME, Some(b"prior unit".as_slice())),
                (WATCHDOG_SERVICE_NAME, Some(b"prior watchdog".as_slice())),
                (WATCHDOG_TIMER_NAME, None),
                (
                    WATCHDOG_ESCALATION_NAME,
                    Some(b"prior escalation".as_slice()),
                ),
                ("other.service", Some(b"current".as_slice())),
                (
                    "labby.service.d/10-prior.conf",
                    Some(b"current setting".as_slice()),
                ),
                (
                    "labby.service.d/20-added.conf",
                    Some(b"added setting".as_slice()),
                ),
            ] {
                assert_eq!(
                    read_optional(&units.join(name)).unwrap().as_deref(),
                    expected,
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn release_rollback_reports_changed_dropins() {
        let dropins = |files: &[(&str, &str)]| DirectorySnapshot {
            existed: true,
            files: files
                .iter()
                .map(|(name, text)| (name.into(), text.as_bytes().to_vec()))
                .collect(),
        };
        let retained = dropins(&[("10-a.conf", "A"), ("20-b.conf", "B")]);
        for (current, changed) in [
            (dropins(&[("20-b.conf", "B"), ("10-a.conf", "A")]), false),
            (dropins(&[("10-a.conf", "A"), ("20-b.conf", "C")]), true),
            (dropins(&[("10-a.conf", "A")]), true),
        ] {
            let message = release_rollback_message(&retained, &current).unwrap();
            assert!(message.contains(".env, config.toml and service drop-ins were left"));
            assert_eq!(message.contains(SERVICE_DROPIN_DIR), changed);
        }
    }

    #[test]
    fn retained_release_holds_no_service_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let snapshot = HostServiceSnapshot {
            unit: Some(b"prior unit".to_vec()),
            watchdog_service: None,
            watchdog_timer: None,
            watchdog_escalation: None,
            active: CapturedActiveState::Active,
            enabled: CapturedUnitFileState::Enabled,
            watchdog_active: CapturedActiveState::Inactive,
            watchdog_enabled: CapturedUnitFileState::Disabled,
            dropins: DirectorySnapshot {
                existed: false,
                files: Vec::new(),
            },
        };
        persist_full_recovery_journal(&journal, Some(b"prior binary"), &snapshot).unwrap();
        assert!(!journal.join("service.env").exists());
        assert!(!journal.join("env-backups.json").exists());

        // A release retained by an earlier Labby carries them. They are ignored.
        std::fs::write(journal.join("service.env"), b"TOKEN=earlier").unwrap();
        let manifest = std::fs::read_to_string(journal.join("full-manifest")).unwrap();
        // An earlier Labby reads an absent marker as an error, not as an
        // instruction to delete the live file.
        assert!(!manifest.contains("service_env_present"));
        std::fs::write(
            journal.join("full-manifest"),
            format!(
                "{manifest}service_env_present=true\nservice_env_sha256=0\nenv_backups_sha256=0\n"
            ),
        )
        .unwrap();
        let (retained, snapshot) = load_full_recovery_snapshot_at(&journal).unwrap();
        assert_eq!(retained.binary.as_deref(), Some(b"prior binary".as_slice()));
        assert_eq!(snapshot.unit.as_deref(), Some(b"prior unit".as_slice()));
    }

    #[test]
    fn every_host_activation_boundary_can_be_fault_injected() {
        for label in [
            "unit-write",
            "unit-verify",
            "daemon-reload",
            "enable",
            "watchdog-units",
            "watchdog-reload",
            "watchdog-enable",
            "credential-provision",
            "sandbox-prepare",
            "restart",
            "readiness",
        ] {
            assert_eq!(
                host_checkpoint_from(Some(label), label).unwrap_err().kind(),
                "host_service_injected_failure"
            );
        }
        assert!(host_checkpoint_from(None, "restart").is_ok());
    }

    #[test]
    fn capture_requires_both_systemd_authorities() {
        assert_eq!(
            parse_captured_systemd_state("ActiveState=active\nUnitFileState=enabled\n", "x")
                .unwrap(),
            (CapturedActiveState::Active, CapturedUnitFileState::Enabled)
        );
        assert_eq!(
            parse_captured_systemd_state("ActiveState=inactive\nUnitFileState=disabled\n", "x")
                .unwrap(),
            (
                CapturedActiveState::Inactive,
                CapturedUnitFileState::Disabled
            )
        );
        assert_eq!(
            parse_captured_systemd_state(
                "ActiveState=failed\nUnitFileState=enabled-runtime\n",
                "x"
            )
            .unwrap(),
            (
                CapturedActiveState::Failed,
                CapturedUnitFileState::EnabledRuntime
            )
        );
        assert_eq!(
            parse_captured_systemd_state("ActiveState=active\n", "x")
                .unwrap_err()
                .kind(),
            "host_service_state_capture_failed"
        );
    }

    #[test]
    fn retained_host_release_manifest_preserves_exact_systemd_states() {
        for (active, enabled) in [
            (CapturedActiveState::Active, CapturedUnitFileState::Enabled),
            (
                CapturedActiveState::Inactive,
                CapturedUnitFileState::EnabledRuntime,
            ),
            (CapturedActiveState::Failed, CapturedUnitFileState::Disabled),
        ] {
            let text = format!("active={}\nenabled={}\n", active.as_str(), enabled.as_str());
            assert_eq!(
                parse_previous_host_manifest(&text).unwrap(),
                (active, enabled)
            );
        }
    }

    #[test]
    fn executable_restore_reinstates_prior_bytes_or_absence() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("labby");
        restore_executable(&destination, Some(b"previous")).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"previous");
        restore_executable(&destination, None).unwrap();
        assert!(!destination.exists());
    }

    #[test]
    fn rollback_aggregates_every_independent_failure() {
        let error = rollback_result(vec![
            "main unit: denied".into(),
            "daemon reload: timeout".into(),
            "watchdog activity: exhausted".into(),
        ])
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("main unit: denied"));
        assert!(message.contains("daemon reload: timeout"));
        assert!(message.contains("watchdog activity: exhausted"));
    }

    #[tokio::test]
    async fn absent_snapshot_skips_only_confirmed_missing_units() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(WATCHDOG_TIMER_NAME);
        let mut calls = Vec::new();
        settle_created_unit_with(WATCHDOG_TIMER_NAME, &path, |args| {
            calls.push(args);
            std::future::ready(Ok("not-found\n".into()))
        })
        .await
        .unwrap();
        assert_eq!(
            calls,
            vec![vec![
                "show",
                "labby-watchdog.timer",
                "--property=LoadState",
                "--value",
                "--no-pager",
            ]]
        );
        for output in [
            Ok(String::new()),
            Err(io_error(std::io::Error::other("bus unavailable"))),
        ] {
            let mut result = Some(output);
            let error = settle_created_unit_with(WATCHDOG_TIMER_NAME, &path, |_| {
                std::future::ready(result.take().unwrap())
            })
            .await
            .unwrap_err();
            assert!(
                error.to_string().contains("LoadState")
                    || error.to_string().contains("bus unavailable")
            );
        }
    }

    #[tokio::test]
    async fn absent_snapshot_settles_created_timer_and_first_install_main_before_removal() {
        for unit in [WATCHDOG_TIMER_NAME, SERVICE_NAME] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join(unit);
            std::fs::write(&path, "transaction-created unit").unwrap();
            let mut calls = Vec::new();
            let mut active = true;
            let mut enabled = true;
            settle_created_unit_with(unit, &path, |args| {
                assert!(path.exists(), "settle the unit before removing its file");
                match args[0].as_str() {
                    "stop" => active = false,
                    "disable" => enabled = false,
                    "show" => assert!(!active),
                    other => panic!("unexpected command: {other}"),
                }
                let output = if args[0] == "show" { "inactive\n" } else { "" };
                calls.push(args);
                std::future::ready(Ok(output.into()))
            })
            .await
            .unwrap();
            assert_eq!(
                calls,
                vec![
                    vec!["stop", unit],
                    vec![
                        "show",
                        unit,
                        "--property=ActiveState",
                        "--value",
                        "--no-pager"
                    ],
                    vec!["disable", unit]
                ]
            );
            assert!(!active && !enabled);
            restore_optional(&path, None).unwrap();
            assert!(!path.exists());
        }
    }

    #[tokio::test]
    async fn absent_snapshot_keeps_real_stop_failures_and_attempts_other_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(SERVICE_NAME);
        std::fs::write(&path, "transaction-created unit").unwrap();
        let mut calls = Vec::new();
        let error = settle_created_unit_with(SERVICE_NAME, &path, |args| {
            let result = if args[0] == "stop" {
                Err(io_error(std::io::Error::other("stop denied")))
            } else if args[0] == "show" {
                Ok("inactive\n".into())
            } else {
                Ok(String::new())
            };
            calls.push(args);
            std::future::ready(result)
        })
        .await
        .unwrap_err();
        assert_eq!(
            error.user_message(),
            "host-service rollback left residual failures: stop: stop denied"
        );
        assert_eq!(
            calls,
            vec![
                vec!["stop", "labby.service"],
                vec![
                    "show",
                    "labby.service",
                    "--property=ActiveState",
                    "--value",
                    "--no-pager"
                ],
                vec!["disable", "labby.service"],
            ]
        );
    }

    #[tokio::test]
    async fn absent_snapshot_resets_failed_units_before_disable_and_preserves_errors() {
        for failure in [None, Some("show"), Some("reset-failed"), Some("disable")] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join(SERVICE_NAME);
            std::fs::write(&path, "transaction-created unit").unwrap();
            let mut calls = Vec::new();
            let result = settle_created_unit_with(SERVICE_NAME, &path, |args| {
                let action = args[0].clone();
                calls.push(action.clone());
                std::future::ready(if failure == Some(action.as_str()) {
                    Err(io_error(std::io::Error::other(format!("{action} denied"))))
                } else if action == "show" {
                    Ok("failed\n".into())
                } else {
                    Ok(String::new())
                })
            })
            .await;
            if let Some(action) = failure {
                let step = if action == "show" {
                    "activity probe"
                } else {
                    action
                };
                assert_eq!(
                    result.unwrap_err().user_message(),
                    format!(
                        "host-service rollback left residual failures: {step}: {action} denied"
                    )
                );
            } else {
                result.unwrap();
            }
            let expected = if failure == Some("show") {
                vec!["stop", "show", "disable"]
            } else {
                vec!["stop", "show", "reset-failed", "disable"]
            };
            assert_eq!(calls, expected);
        }
    }

    #[test]
    fn unit_uses_hardened_system_binary_and_lab_env() {
        let unit = unit_text();

        assert!(unit.contains("Description=Labby host gateway"));
        assert!(unit.contains("User=labby"));
        assert!(unit.contains("Group=labby"));
        assert!(unit.contains("ExecStart=/usr/local/bin/labby serve"));
        assert!(unit.contains("ExecReload=/bin/kill -USR1 $MAINPID"));
        assert!(unit.contains("WorkingDirectory=/home/labby"));
        assert!(unit.contains("Environment=HOME=/home/labby"));
        assert!(
            unit.contains("Environment=PATH=/home/labby/.local/bin:/usr/local/bin:/usr/bin:/bin")
        );
        assert!(unit.contains("EnvironmentFile=-/home/labby/.labby/.env"));
        assert!(unit.contains("WantedBy=multi-user.target"));
        assert!(!unit.contains("%h"));
    }

    #[test]
    fn unit_keeps_rolling_logs_and_master_lock_inside_its_writable_state_directory() {
        let unit = unit_text();
        let log_dir = unit
            .lines()
            .find_map(|line| line.strip_prefix("Environment=LABBY_LOG_DIR="))
            .expect("hardened service must explicitly place its rolling logs");
        assert_eq!(log_dir, "/home/labby/.labby/logs");
        let writable = unit
            .lines()
            .find_map(|line| line.strip_prefix("ReadWritePaths="))
            .expect("writable state directory");
        assert_eq!(writable, "/home/labby/.labby");
        assert!(Path::new(log_dir).starts_with(writable));
        let labby_home = unit
            .lines()
            .find_map(|line| line.strip_prefix("Environment=LABBY_HOME="))
            .expect("hardened service must explicitly place its master lock");
        assert_eq!(labby_home, "/home/labby/.labby");
        assert!(
            Path::new(labby_home)
                .join(".local/state/labby")
                .starts_with(writable)
        );
        assert!(unit.contains("Environment=HOME=/home/labby"));
        assert!(unit.contains("Environment=XDG_CACHE_HOME=/home/labby/.cache"));
        assert!(unit.contains("Environment=XDG_CONFIG_HOME=/home/labby/.config"));
        assert!(unit.contains("Environment=XDG_DATA_HOME=/home/labby/.local/share"));
        assert!(unit.contains("ProtectSystem=strict"));
        assert!(unit.contains("ProtectHome=read-only"));
    }

    #[test]
    fn unit_does_not_hard_code_public_bind_or_port() {
        let unit = unit_text();

        assert!(!unit.contains("--host 0.0.0.0"));
        assert!(!unit.contains("--port 8765"));
    }

    #[test]
    fn authoritative_service_dotenv_uses_dotenv_parser_and_reports_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "LABBY_MCP_HTTP_PORT='9123'\n").unwrap();
        assert_eq!(
            env_file_value_at(&path, "LABBY_MCP_HTTP_PORT")
                .unwrap()
                .as_deref(),
            Some("9123")
        );
        std::fs::write(&path, "MALFORMED LINE\n").unwrap();
        assert!(env_file_value_at(&path, "LABBY_MCP_HTTP_PORT").is_err());
    }

    #[test]
    fn daemon_port_uses_one_fixed_service_root_for_dotenv_and_toml() {
        let service = tempfile::tempdir().unwrap();
        std::fs::write(service.path().join("config.toml"), "[mcp]\nport = 9001\n").unwrap();
        assert_eq!(configured_local_port_at(service.path()).unwrap(), 9001);

        std::fs::write(service.path().join(".env"), "LABBY_MCP_HTTP_PORT=9002\n").unwrap();
        assert_eq!(configured_local_port_at(service.path()).unwrap(), 9002);
    }

    #[test]
    fn readiness_uses_the_address_the_service_listens_on() {
        for (env, toml, expected) in [
            ("", "", "127.0.0.1:8765"),
            (
                "LABBY_MCP_HTTP_HOST=192.168.1.10\n",
                "",
                "192.168.1.10:8765",
            ),
            (
                "",
                "[mcp]\nhost = \"192.168.1.10\"\nport = 9321\n",
                "192.168.1.10:9321",
            ),
            (
                "LABBY_MCP_HTTP_HOST=127.0.0.1\n",
                "[mcp]\nhost = \"192.168.1.10\"\n",
                "127.0.0.1:8765",
            ),
            ("LABBY_MCP_HTTP_HOST=0.0.0.0\n", "", "127.0.0.1:8765"),
            ("LABBY_MCP_HTTP_HOST=::\n", "", "127.0.0.1:8765"),
            ("LABBY_MCP_HTTP_HOST=::1\n", "", "[::1]:8765"),
            ("LABBY_MCP_HTTP_HOST=[fd00::5]\n", "", "[fd00::5]:8765"),
            ("LABBY_MCP_HTTP_HOST=gateway.lan\n", "", "gateway.lan:8765"),
        ] {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join(".env"), env).unwrap();
            std::fs::write(root.path().join("config.toml"), toml).unwrap();
            let address = configured_local_address_at(root.path()).unwrap();
            assert_eq!(format!("{}:{}", address.host, address.port), expected);
        }
        for (env, toml) in [("LABBY_MCP_HTTP_HOST=\n", ""), ("", "[mcp]\nhost = \"\"\n")] {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join(".env"), env).unwrap();
            std::fs::write(root.path().join("config.toml"), toml).unwrap();
            assert_eq!(
                configured_local_address_at(root.path()).unwrap_err().kind(),
                "invalid_param",
                "`labby serve` refuses an empty listen address"
            );
        }
    }

    #[test]
    fn unit_contains_restart_limit_settings() {
        let unit = unit_text();

        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("RestartSec=3"));
        assert!(unit.contains("StartLimitIntervalSec=60"));
        assert!(unit.contains("StartLimitBurst=5"));
        assert!(unit.contains("KillSignal=SIGINT"));
        // systemd takes the listener only from the main process, into this store.
        assert!(unit.contains("NotifyAccess=main\nFileDescriptorStoreMax=1\n"));
    }

    #[test]
    fn unit_contains_hardening_baseline() {
        let unit = unit_text();

        for directive in [
            "NoNewPrivileges=true",
            "ProtectSystem=strict",
            "ProtectHome=read-only",
            "PrivateTmp=true",
            "RestrictNamespaces=true",
            "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX",
            "RestrictSUIDSGID=true",
            "LockPersonality=true",
            "ProtectKernelTunables=true",
            "ProtectKernelModules=true",
            "CapabilityBoundingSet=",
            "SystemCallFilter=@system-service",
            "TasksMax=1000",
            "MemoryMax=4G",
            // One greedy agent ends alone, not with Labby and all sessions.
            "OOMPolicy=continue",
        ] {
            assert!(unit.contains(directive), "missing {directive}");
        }
    }

    #[test]
    fn unit_denies_agent_credential_stores_and_limits_writable_state() {
        let unit = unit_text();
        let writable = unit
            .lines()
            .find(|line| line.starts_with("ReadWritePaths="))
            .expect("writable-path policy");
        for forbidden in [".codex", ".claude", ".gemini", ".config", ".npm"] {
            assert!(
                !writable.contains(forbidden),
                "agent or broad config path remained writable: {forbidden}"
            );
        }
        assert_eq!(writable, "ReadWritePaths=/home/labby/.labby");
        assert!(unit.contains(
            "InaccessiblePaths=-/home/labby/.codex -/home/labby/.claude -/home/labby/.gemini"
        ));
        assert!(unit.contains("Environment=LABBY_STDIO_SANDBOX_REQUIRED=1"));
    }

    #[test]
    fn unit_path_lives_under_systemd_system_dir() {
        assert_eq!(
            unit_path(),
            PathBuf::from("/etc/systemd/system/labby.service")
        );
    }

    #[test]
    fn parses_systemctl_show_properties() {
        let props = parse_systemctl_show(
            "LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=123\n",
        );

        assert_eq!(
            non_empty_prop(&props, "ActiveState").as_deref(),
            Some("active")
        );
        assert_eq!(non_empty_prop(&props, "MainPID").as_deref(), Some("123"));
        assert_eq!(parse_main_pid(&props), Some(123));
    }

    #[test]
    fn lifecycle_port_uses_only_persisted_daemon_sources() {
        assert_eq!(
            configured_local_port_from(Some("9876"), Some(7777)),
            Ok(9876)
        );
        assert_eq!(configured_local_port_from(None, Some(7777)), Ok(7777));
        assert_eq!(configured_local_port_from(None, None), Ok(8765));
    }

    #[test]
    fn conflicting_invoking_process_port_cannot_change_daemon_default() {
        const CHILD: &str = "LABBY_TEST_HOST_PORT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(std::env::var("LABBY_MCP_HTTP_PORT").unwrap(), "65534");
            assert_eq!(configured_local_port_from(None, None), Ok(8765));
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "dispatch::setup::host_service::tests::conflicting_invoking_process_port_cannot_change_daemon_default",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("LABBY_MCP_HTTP_PORT", "65534")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn invalid_higher_precedence_ports_fail_closed() {
        assert_eq!(
            configured_local_port_from(Some("bad"), Some(7777)),
            Err(
                "service environment LABBY_MCP_HTTP_PORT must be an integer from 1 through 65535"
                    .to_string()
            )
        );
        assert_eq!(
            configured_local_port_from(Some("0"), None),
            Err(
                "service environment LABBY_MCP_HTTP_PORT must be an integer from 1 through 65535"
                    .to_string()
            )
        );
    }

    #[test]
    fn detects_port_holder_pid() {
        let holder = r#"LISTEN 0 4096 127.0.0.1:8765 0.0.0.0:* users:(("labby",pid=12345,fd=17))"#;

        assert!(holder_contains_pid(holder, 12345));
        assert!(!holder_contains_pid(holder, 1234));
        assert!(holder_contains_pid_data(holder));
    }

    #[test]
    fn detects_redacted_port_holder_without_pid_data() {
        let holder = "LISTEN 0 128 127.0.0.1:8765 0.0.0.0:*";

        assert!(!holder_contains_pid_data(holder));
    }

    #[test]
    fn a_listener_kept_by_systemd_is_not_another_program() {
        let row = |users: &str| format!("LISTEN 0 1024 0.0.0.0:8765 0.0.0.0:* users:({users})");
        assert!(held_only_by_systemd(&row("(\"systemd\",pid=1,fd=45)")));
        assert!(!held_only_by_systemd(&row("(\"nginx\",pid=17,fd=6)")));
        assert!(!held_only_by_systemd(&row(
            "(\"nginx\",pid=17,fd=6),(\"systemd\",pid=1,fd=45)"
        )));
        assert!(!held_only_by_systemd(
            "LISTEN 0 1024 0.0.0.0:8765 0.0.0.0:*"
        ));
    }

    #[test]
    fn a_port_of_a_socket_unit_is_not_labbys_kept_listener() {
        let sockets = "[::]:9090              cockpit.socket cockpit.service\n\
                       127.0.0.1:631          cups.socket    cups.service\n\
                       /run/systemd/journal/x x.socket       x.service\n";
        assert!(socket_unit_listens_on(sockets, 9090));
        assert!(socket_unit_listens_on(sockets, 631));
        assert!(!socket_unit_listens_on(sockets, 90));
        assert!(!socket_unit_listens_on(sockets, 8765));
    }

    #[test]
    fn preflight_blocks_foreign_port_holder() {
        let holder = r#"LISTEN 0 4096 127.0.0.1:8765 0.0.0.0:* users:(("other",pid=54321,fd=17))"#;
        let err = preflight_decision("restart", 8765, Some(holder), Some("active"), Some(12345))
            .unwrap_err();

        assert_eq!(err.kind(), "conflict");
        assert!(
            err.to_string()
                .contains("local port 8765 is already in use")
        );
    }

    #[test]
    fn preflight_allows_active_service_pid_holder() {
        let holder = r#"LISTEN 0 4096 127.0.0.1:8765 0.0.0.0:* users:(("labby",pid=12345,fd=17))"#;

        preflight_decision("restart", 8765, Some(holder), Some("active"), Some(12345)).unwrap();
    }

    #[test]
    fn readiness_from_non_service_pid_is_not_owned() {
        let holder = r#"LISTEN 0 4096 127.0.0.1:8765 0.0.0.0:* users:(("other",pid=54321,fd=17))"#;

        assert!(!readiness_owner_matches_from(Some(12345), Some(holder)));
        assert!(readiness_owner_matches_from(Some(54321), Some(holder)));
        assert!(!readiness_owner_matches_from(None, Some(holder)));
    }
}
