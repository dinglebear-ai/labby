use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use super::record::{self, Phase, Record};
use super::{RestartPhase, SettingsRestartState, internal};
use crate::dispatch::error::ToolError;
use crate::in_place::door::Door;

/// How long somebody has to reach the restarted Labby.
const TRIAL: Duration = Duration::from_mins(3);
/// The same when they have to sign in again for it.
const TRIAL_WITH_SIGN_IN: Duration = Duration::from_mins(10);
/// How long a restart waits for what runs.
const PATIENCE: Duration = Duration::from_mins(30);
/// The answer to the request for the restart gets out in this time.
const ANSWERED: Duration = Duration::from_millis(500);

static RUNNING: OnceLock<Running> = OnceLock::new();
/// When the trial that this process is on ends.
static TRIAL_ENDS: OnceLock<Instant> = OnceLock::new();
/// This process stops for its settings. Set under the lock of the record, and
/// what is saved after it would never be tried out.
static LEAVING: AtomicBool = AtomicBool::new(false);

/// The server that this process runs.
pub(crate) struct Running {
    door: Arc<Door>,
    bound: Option<SocketAddr>,
    /// Cancelled when the process is to stop and be started again.
    stop: CancellationToken,
    now: AtomicBool,
    progress: Mutex<Progress>,
}

#[derive(Debug, Default)]
struct Progress {
    phase: Option<RestartPhase>,
    /// Why the last restart did not come about.
    gave_up: Option<String>,
    ends: Option<Instant>,
}

impl Running {
    /// Tell which server runs.
    pub(crate) fn announce(door: Arc<Door>, bound: Option<SocketAddr>) {
        let running = RUNNING.get_or_init(|| Self {
            door,
            bound,
            stop: CancellationToken::new(),
            now: AtomicBool::new(false),
            progress: Mutex::default(),
        });
        let Ok(root) = super::root() else { return };
        match (record::read(&root), own_unit()) {
            (Ok(Some(record)), Some(own)) if on_trial(&record, &own) => {
                let ends = TRIAL_ENDS.get().copied();
                running.progress().ends = ends;
                tracing::info!(
                    settings = ?record.names(),
                    seconds = ends.map(|ends| ends.saturating_duration_since(Instant::now()).as_secs()),
                    "restarted with changed settings; the old ones return unless this is confirmed"
                );
            }
            // Started by hand, by a container or by launchd, after which the saved
            // values hold. With systemd, `before_start` has seen to that.
            (Ok(Some(record)), None) => {
                if let Err(error) = started_unsupervised(&root, &record) {
                    tracing::warn!(error = %format!("{error:#}"), "cannot forget a settings change");
                }
            }
            (Err(error), _) => {
                tracing::warn!(error = %format!("{error:#}"), "cannot read the settings change");
            }
            _ => {}
        }
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait until nothing runs, then stop.
    async fn restart(&self, root: std::path::PathBuf, unit: String) {
        tokio::time::sleep(ANSWERED).await;
        let since = Instant::now();
        while !self.now.load(Ordering::Acquire) && !self.close_if_idle() {
            if since.elapsed() >= PATIENCE {
                return self.give_up("Labby was busy for 30 minutes, so it did not restart.");
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let mut progress = self.progress();
        // An update may have begun in the meantime, and then the door is its.
        let begun = if update_under_way(&root) {
            Err(anyhow::anyhow!("an update of Labby is under way"))
        } else {
            record::lock(&root).and_then(|_lock| {
                begin_trial(&root, unit)?;
                LEAVING.store(true, Ordering::Release);
                Ok(())
            })
        };
        match begun {
            Ok(()) => {
                progress.phase = Some(RestartPhase::Restarting);
                tracing::info!("restarting for changed settings");
                self.stop.cancel();
            }
            Err(error) => {
                drop(progress);
                self.open_again(&root);
                self.give_up(&format!("Labby did not restart: {error:#}"));
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn close_if_idle(&self) -> bool {
        self.door.close_if_idle()
    }

    /// Only Linux has a service that [`supervised`] accepts.
    #[cfg(not(target_os = "linux"))]
    fn close_if_idle(&self) -> bool {
        self.door.is_released()
    }

    #[cfg(target_os = "linux")]
    fn open_again(&self, root: &Path) {
        if !update_under_way(root)
            && let Err(error) = self.door.release()
        {
            tracing::error!(error = %format!("{error:#}"), "cannot serve again");
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn open_again(&self, _: &Path) {}

    fn give_up(&self, why: &str) {
        tracing::warn!(why, "no restart for the changed settings");
        let mut progress = self.progress();
        progress.phase = None;
        progress.gave_up = Some(why.to_owned());
    }
}

/// Put the old values back when the trial of this process is over, if it is on
/// one. The clock runs in a thread of its own and from the very start, because
/// the new values may keep Labby from ever serving, or hang its runtime.
pub(super) fn watch_trial(root: std::path::PathBuf, own: &str) {
    let record = match record::read(&root) {
        Ok(Some(record)) if on_trial(&record, own) => record,
        _ => return,
    };
    let given = given(&record);
    TRIAL_ENDS.get_or_init(|| Instant::now() + given);
    let watch = std::thread::Builder::new()
        .name("settings-trial".into())
        .spawn(move || {
            std::thread::sleep(given);
            trial_is_over(&root, &record.id);
        });
    if let Err(error) = watch {
        eprintln!("labby: cannot watch over the changed settings: {error}");
    }
}

fn trial_is_over(root: &Path, id: &str) {
    let Some(running) = RUNNING.get() else {
        if take_back(root, id, &LEAVING) {
            eprintln!("labby: does not serve with the changed settings; the old ones are back");
            std::process::exit(super::AGAIN.into());
        }
        return;
    };
    let mut progress = running.progress();
    if take_back(root, id, &LEAVING) {
        progress.phase = Some(RestartPhase::Restarting);
        progress.ends = None;
        running.stop.cancel();
    }
}

/// Undo the trial `id`, unless it was confirmed. Whether Labby has to restart.
pub(super) fn take_back(root: &Path, id: &str, leaving: &AtomicBool) -> bool {
    // A save that is refused during the trial holds the lock only briefly.
    let locked = (0..6).find_map(|_| record::lock(root).ok());
    if locked.is_none() {
        tracing::error!("cannot lock the settings change; the old settings return without it");
    }
    let mut record = match record::read(root) {
        Ok(Some(record)) if record.id == id && matches!(record.phase, Phase::Trying { .. }) => {
            record
        }
        _ => return false,
    };
    tracing::warn!("nobody reached Labby with the changed settings; the old ones return");
    let why = "Nobody could reach Labby with them in time.";
    if let Err(error) = super::start::undo(root, &mut record, why) {
        tracing::error!(error = %format!("{error:#}"), "cannot put the old settings back");
    }
    leaving.store(true, Ordering::Release);
    true
}

/// Nothing waits for a restart anymore. A trial is the unit's that is on it.
pub(super) fn started_unsupervised(root: &Path, record: &Record) -> anyhow::Result<()> {
    let _lock = record::lock(root)?;
    // Not one that was saved since this server began.
    if record.phase == Phase::Saved && record::read(root)?.as_ref() == Some(record) {
        record::remove(root)?;
    }
    Ok(())
}

fn on_trial(record: &Record, own: &str) -> bool {
    matches!(&record.phase, Phase::Trying { unit, .. } if unit == own)
}

fn given(record: &Record) -> Duration {
    let signs_in = |name: &String| {
        name == "public_urls.app"
            || name == "LABBY_PUBLIC_URL"
            || name.starts_with("LABBY_AUTH_")
            || name.starts_with("auth.")
    };
    if record.names().iter().any(signs_in) {
        TRIAL_WITH_SIGN_IN
    } else {
        TRIAL
    }
}

/// The caller holds the lock.
pub(super) fn begin_trial(root: &Path, unit: String) -> anyhow::Result<()> {
    if let Some(mut record) = record::read(root)?
        && record.phase == Phase::Saved
    {
        record.phase = Phase::Trying {
            unit,
            started: false,
        };
        record::write(root, &record)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn update_under_way(root: &Path) -> bool {
    // One that cannot be read counts as well.
    !matches!(crate::in_place::order::read(root), Ok(None))
}

#[cfg(not(target_os = "linux"))]
fn update_under_way(_: &Path) -> bool {
    false
}

/// Ends when this process is to stop and be started again.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) async fn requested() {
    match RUNNING.get() {
        Some(running) => running.stop.cancelled().await,
        None => std::future::pending().await,
    }
}

/// The code that a server which stopped in good order exits with.
pub(crate) fn exit_code() -> std::process::ExitCode {
    let Some(running) = RUNNING.get() else {
        return std::process::ExitCode::SUCCESS;
    };
    if running.stop.is_cancelled() {
        return super::AGAIN.into();
    }
    // Stopped by somebody else during the trial, which says nothing about the
    // new values: the next process gets its own trial.
    if let Ok(root) = super::root()
        && let Some(own) = own_unit()
        && let Err(error) = start_trial_over(&root, &own)
    {
        tracing::warn!(error = %format!("{error:#}"), "cannot start the trial over");
    }
    std::process::ExitCode::SUCCESS
}

pub(super) fn start_trial_over(root: &Path, own: &str) -> anyhow::Result<()> {
    if record::read(root)?.is_none() {
        return Ok(());
    }
    let _lock = record::lock(root)?;
    if let Some(mut record) = record::read(root)?
        && let Phase::Trying { unit, started } = &mut record.phase
        && unit == own
    {
        *started = false;
        record::write(root, &record)?;
    }
    Ok(())
}

/// The systemd service whose main process this is.
#[cfg(target_os = "linux")]
pub(super) fn own_unit() -> Option<String> {
    let main = std::env::var("SYSTEMD_EXEC_PID").ok()?;
    if main.parse() != Ok(std::process::id()) {
        return None;
    }
    unit_in(&std::fs::read_to_string("/proc/self/cgroup").ok()?)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn own_unit() -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub(super) fn unit_in(cgroups: &str) -> Option<String> {
    cgroups
        .lines()
        .filter_map(|line| line.rsplit('/').next())
        .find(|name| name.ends_with(".service"))
        .map(str::to_owned)
}

/// The own unit, if systemd starts it again after a failure.
fn supervised() -> Result<String, &'static str> {
    const BY_HAND: &str = "This Labby is not run by systemd, so it can't restart itself. Restart it where you started it.";
    let unit = own_unit().ok_or(BY_HAND)?;
    let shown = std::process::Command::new("systemctl")
        .args(["show", &unit, "--property=MainPID,Restart", "--no-pager"])
        .output()
        .map_err(|_| BY_HAND)?;
    let shown = String::from_utf8_lossy(&shown.stdout);
    let value = |name: &str| {
        shown
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
    };
    if value("MainPID").and_then(|it| it.parse().ok()) != Some(std::process::id()) {
        return Err(BY_HAND);
    }
    if !matches!(value("Restart"), Some("on-failure" | "always")) {
        return Err(
            "systemd doesn't start this Labby again after it stops. Run `labby host service restart` on its machine.",
        );
    }
    Ok(unit)
}

fn in_order(record: Option<&Record>) -> RestartPhase {
    match record.map(|record| &record.phase) {
        None => RestartPhase::None,
        Some(Phase::Saved) => RestartPhase::Saved,
        Some(Phase::Trying { .. }) => RestartPhase::Trying,
        Some(Phase::Undone { .. }) => RestartPhase::Undone,
    }
}

pub(in crate::dispatch::setup) fn state() -> Result<SettingsRestartState, ToolError> {
    let root = super::root()?;
    let record = record::read(&root).map_err(internal)?;
    let supervised = RUNNING
        .get()
        .ok_or("No Labby runs here.")
        .and_then(|_| supervised());
    let (phase, gave_up, ends) = RUNNING.get().map_or((None, None, None), |running| {
        let progress = running.progress();
        (progress.phase, progress.gave_up.clone(), progress.ends)
    });
    let phase = phase.unwrap_or_else(|| in_order(record.as_ref()));
    let undone = match record.as_ref().map(|record| &record.phase) {
        Some(Phase::Undone { why }) => Some(why.clone()),
        _ => None,
    };
    Ok(SettingsRestartState {
        phase,
        settings: record.as_ref().map(Record::names).unwrap_or_default(),
        id: record.map(|record| record.id),
        can_restart: supervised.is_ok(),
        message: undone
            .or(gave_up)
            .or_else(|| supervised.err().map(str::to_owned)),
        running: if phase == RestartPhase::Waiting {
            labby_runtime::work::running()
                .into_iter()
                .map(|(kind, count)| (format!("{kind:?}").to_lowercase(), count))
                .collect()
        } else {
            Default::default()
        },
        seconds_left: ends
            .filter(|_| phase == RestartPhase::Trying)
            .map(|ends| ends.saturating_duration_since(Instant::now()).as_secs()),
    })
}

/// Restart once nothing runs, or at once.
pub(in crate::dispatch::setup) fn restart(now: bool) -> Result<SettingsRestartState, ToolError> {
    let conflict = |message: &str| ToolError::Conflict {
        message: message.to_owned(),
        existing_id: "settings.restart".into(),
    };
    let running = RUNNING
        .get()
        .ok_or_else(|| conflict("No Labby runs here."))?;
    let unit = supervised().map_err(conflict)?;
    let root = super::root()?;
    if update_under_way(&root) {
        return Err(conflict(
            "An update of Labby is under way; try again after it.",
        ));
    }
    changeable(&root)?;
    let first = {
        let mut progress = running.progress();
        if now {
            running.now.store(true, Ordering::Release);
        }
        if progress.phase.is_none() {
            running.now.store(now, Ordering::Release);
            progress.phase = Some(RestartPhase::Waiting);
            progress.gave_up = None;
            true
        } else {
            false
        }
    };
    if first {
        tokio::runtime::Handle::current().spawn(running.restart(root, unit));
    }
    state()
}

/// Somebody reached Labby with the new values, or has read that they are gone.
pub(in crate::dispatch::setup) fn confirm(id: &str) -> Result<SettingsRestartState, ToolError> {
    let root = super::root()?;
    {
        let mut progress = RUNNING.get().map(Running::progress);
        let _lock = record::lock(&root).map_err(internal)?;
        take_as_read(&root, id)?;
        if let Some(progress) = &mut progress {
            progress.ends = None;
        }
    }
    state()
}

/// End the trial `id`, or the notice that it came to nothing. The caller holds
/// the lock.
pub(super) fn take_as_read(root: &Path, id: &str) -> Result<(), ToolError> {
    let record = record::read(root).map_err(internal)?;
    let message = match record.filter(|record| record.id == id).map(|it| it.phase) {
        Some(Phase::Trying { started: true, .. } | Phase::Undone { .. }) => {
            return record::remove(root).map_err(internal);
        }
        // Whoever asks has reached the Labby from before, which is about to stop.
        Some(Phase::Trying { started: false, .. }) => {
            "Labby has not started with these settings yet; try again"
        }
        Some(Phase::Saved) | None => "These settings are no longer waiting to be confirmed",
    };
    Err(ToolError::Conflict {
        message: message.into(),
        existing_id: id.to_owned(),
    })
}

/// Refuse a change while it is unclear which values stay. Before a write, the
/// caller holds the lock.
pub(in crate::dispatch::setup) fn changeable(root: &Path) -> Result<(), ToolError> {
    if LEAVING.load(Ordering::Acquire) {
        return Err(ToolError::Conflict {
            message: "Labby is restarting for its settings; try again after it".into(),
            existing_id: "settings.restart".into(),
        });
    }
    match record::read(root).map_err(internal)? {
        Some(Record {
            phase: Phase::Trying { .. },
            id,
            ..
        }) => Err(ToolError::Conflict {
            message: "Labby is still trying out the last change; confirm it first".into(),
            existing_id: id,
        }),
        _ => Ok(()),
    }
}

/// Refuse an address that Labby could not listen on. Both parts as they are to
/// be; does nothing unless this process is the server.
pub(in crate::dispatch::setup) fn check_listen(host: &str, port: u16) -> Result<(), ToolError> {
    let Some(bound) = RUNNING.get().and_then(|running| running.bound) else {
        return Ok(());
    };
    listenable(host, port, bound.port())
}

pub(super) fn listenable(host: &str, port: u16, own: u16) -> Result<(), ToolError> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let invalid = |param: &str, message: String| ToolError::InvalidParam {
        message,
        param: param.into(),
    };
    // Labby holds its own port, so only the host can be tried on that one.
    let tried = if port == own { 0 } else { port };
    match std::net::TcpListener::bind((host, tried)) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => Err(invalid(
            "port",
            format!("another program on Labby's machine uses port {port}"),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Err(invalid(
            "port",
            format!("Labby may not use port {port}; take one from 1024 up"),
        )),
        Err(_) => Err(invalid(
            "host",
            format!("`{host}` is not an address of Labby's machine"),
        )),
    }
}
