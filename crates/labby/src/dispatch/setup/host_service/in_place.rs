//! The controller's side of an update in place; see [`crate::in_place`].

use std::cell::Cell;
use std::collections::BTreeMap;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;

use super::*;
use crate::in_place::control::{self, Answer, Ask};
use crate::in_place::door::Position;
use crate::in_place::order::{self, Order};
use crate::in_place::state_copy;

const LOOK: Duration = Duration::from_millis(100);
/// How often a new version that does not answer is looked at.
const CHECK: Duration = Duration::from_millis(500);
/// How often the person is told what is waited for.
const REMIND: Duration = Duration::from_secs(60);

/// How long the new version may take, step by step.
#[derive(Clone, Copy, Debug)]
struct Patience {
    /// Without an answer from it.
    silent: Duration,
    copying: Duration,
    /// From the copied state to being ready.
    starting: Duration,
}

const PATIENCE: Patience = Patience {
    silent: Duration::from_secs(30),
    copying: Duration::from_mins(10),
    starting: Duration::from_mins(2),
};

/// One restart of the service.
pub(super) struct Handoff {
    root: PathBuf,
    /// Until when Labby may go on with its work; `None` cuts it off.
    until: Option<tokio::time::Instant>,
    /// Set with a new version.
    order: Option<Order>,
    /// The new program, and the installed one it replaces.
    program: Option<(PathBuf, PathBuf)>,
    replaced: Cell<bool>,
    released: Cell<bool>,
    stuck: Cell<bool>,
}

impl Handoff {
    pub(super) fn restart(wait: Wait) -> Self {
        Self {
            root: PathBuf::from(SERVICE_INSTALLATION_ROOT),
            until: match wait {
                Wait::Not => None,
                Wait::UpTo(limit) => Some(tokio::time::Instant::now() + limit),
            },
            order: None,
            program: None,
            replaced: Cell::new(false),
            released: Cell::new(false),
            stuck: Cell::new(false),
        }
    }

    /// A restart that brings up the program `source`. It takes the place of an
    /// installed one only right before the restart, and after the order: were
    /// it there earlier, and the service restarted for another reason, it would
    /// change the state with nothing to go back to.
    pub(super) fn update(wait: Wait, source: &Path) -> Result<Self, ToolError> {
        let mut handoff = Self::restart(wait);
        if handoff.root.is_dir() {
            refuse_unfinished(&handoff.root)?;
            let digest = order::digest(source).map_err(|error| failed(&error))?;
            let installed = Path::new(SYSTEM_BINARY);
            if !installed.exists()
                || order::digest(installed).map_err(|error| failed(&error))? != digest
            {
                handoff.order = Some(Order::new(digest));
            }
            if installed.exists() {
                handoff.program = Some((source.to_path_buf(), installed.to_path_buf()));
            }
        }
        Ok(handoff)
    }

    /// Whether [`Self::run`] puts the new program in place.
    pub(super) fn installs(&self) -> bool {
        self.program.is_some()
    }

    /// Whether the service was restarted, or may have been.
    pub(super) fn replaced(&self) -> bool {
        self.replaced.get()
    }

    /// Whether the new version may have answered a request. The state from
    /// before it is then out of date. Certain only after [`Self::undo`].
    pub(super) fn released(&self) -> bool {
        self.released.get()
    }

    /// Whether the state is still that of the new version, and nothing may start
    /// on it.
    pub(super) fn stuck(&self) -> bool {
        self.stuck.get()
    }

    /// Wait until nothing runs. More can start afterwards, but what takes time
    /// is best prepared when there is little to do.
    pub(super) async fn wait(&self) -> Result<(), ToolError> {
        self.wait_for(Ask::Status, |answer| answer.running.is_empty())
            .await
    }

    /// Wait until nothing runs, and let nothing new start. A version that an
    /// earlier command left held has let nothing in.
    async fn close(&self) -> Result<(), ToolError> {
        self.wait_for(Ask::Close, |answer| answer.door != Position::Open)
            .await
    }

    async fn wait_for(&self, ask: Ask, done: fn(&Answer) -> bool) -> Result<(), ToolError> {
        let Some(until) = self.until else {
            return Ok(());
        };
        let mut remind = tokio::time::Instant::now();
        loop {
            let state = match control::ask(&self.root, ask).await {
                Ok(answer) if done(&answer) => return Ok(()),
                Ok(answer) => format!("is still at work ({})", in_words(&answer.running)),
                Err(error) if nobody_listens(&error) => {
                    // Said once, at the first look.
                    if ask == Ask::Status {
                        eprintln!(
                            "Not waiting, since Labby cannot be asked what it does: {error:#}"
                        );
                    }
                    return Ok(());
                }
                // It may be busy with the very work that this waits for.
                Err(error) => format!("does not say what it does ({error:#})"),
            };
            let now = tokio::time::Instant::now();
            if now >= until {
                return Err(ToolError::Sdk {
                    sdk_kind: "host_service_busy".into(),
                    message: format!(
                        "Labby {state}, so it was not restarted and nothing was changed; try later, wait longer with --wait, or cut off what runs with --now"
                    ),
                });
            }
            if now >= remind {
                eprintln!("Waiting until Labby has nothing to do: it {state}");
                remind = now + REMIND;
            }
            tokio::time::sleep(LOOK).await;
        }
    }

    /// Restart the service once nothing runs, and return when it serves again.
    pub(super) async fn run(&self) -> Result<CommandCapture, ToolError> {
        // A lost terminal no longer ends this halfway.
        drop(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::hangup(),
        ));
        let _quiet = quiet_watchdog(Path::new(UPDATE_LOCK));
        self.close().await?;
        let restarted = async {
            self.put_in_place()?;
            self.replaced.set(true);
            run_systemctl(&["restart", SERVICE_NAME]).await
        }
        .await?;
        host_checkpoint("restart")?;
        // An earlier command may have been cut off between the order and this.
        let order = match &self.order {
            Some(order) => Some(order.clone()),
            None => left_order(&self.root, Path::new(SYSTEM_BINARY))?,
        };
        if let Some(order) = &order {
            let (_, started) = systemctl_service_identity().await?;
            let runs = async || {
                systemctl_service_identity()
                    .await
                    .is_ok_and(|(_, pid)| pid.is_some() && pid == started)
            };
            release(&self.root, &order.sha256, PATIENCE, runs, &self.released).await?;
        }
        Ok(restarted)
    }

    /// Leave the order, and then the program it is about.
    fn put_in_place(&self) -> Result<(), ToolError> {
        if let Some(order) = &self.order {
            order::write(&self.root, order).map_err(|error| failed(&error))?;
        }
        if let Some((source, installed)) = &self.program {
            install_executable(source, installed)?;
            host_checkpoint("binary-install")?;
        }
        // An older program that started in between has taken the order back.
        // From here on only the new one can start.
        if let Some(order) = &self.order
            && read_order(&self.root)?.is_none()
        {
            order::write(&self.root, order).map_err(|error| failed(&error))?;
        }
        Ok(())
    }

    /// Put back the state that the new version found, unless that has served.
    pub(super) async fn undo(&self) -> Result<(), ToolError> {
        if !self.replaced() {
            if self.order.is_some() {
                order::retire(&self.root).map_err(|error| failed(&error))?;
            }
            // Only closed, if that.
            if self.until.is_some() {
                drop(control::ask(&self.root, Ask::Open).await);
            }
            return Ok(());
        }
        if self.order.is_none() {
            return Ok(());
        }
        match undo_unfinished(&self.root).await {
            Ok(Undone::Yes) => {
                self.released.set(false);
                Ok(())
            }
            // It released itself just before it was stopped. Whether it starts
            // again or not, the older version cannot come back on its state.
            Ok(Undone::Served) => {
                self.released.set(true);
                if let Err(error) = run_systemctl(&["start", SERVICE_NAME]).await {
                    tracing::warn!(kind = error.kind(), "the new version did not start again");
                }
                Ok(())
            }
            Err(error) => {
                self.released.set(false);
                self.stuck.set(true);
                Err(error)
            }
        }
    }
}

/// Whether Labby does not run, or is from before there was the socket.
fn nobody_listens(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};

    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|cause| matches!(cause.kind(), NotFound | ConnectionRefused))
}

/// The order that an earlier command left for the program `installed`.
fn left_order(root: &Path, installed: &Path) -> Result<Option<Order>, ToolError> {
    if !root.is_dir() || !installed.exists() {
        return Ok(None);
    }
    let Some(order) = read_order(root)? else {
        return Ok(None);
    };
    let digest = order::digest(installed).map_err(|error| failed(&error))?;
    Ok((order.sha256 == digest).then_some(order))
}

/// Whether an update put the installed program in place and is not over.
pub(super) fn is_updating(root: &Path) -> Result<bool, ToolError> {
    Ok(left_order(root, Path::new(SYSTEM_BINARY))?.is_some())
}

/// Take back the order for a program that was never put in place.
pub(super) fn forget_unstarted(root: &Path) -> Result<(), ToolError> {
    if !root.is_dir() {
        return Ok(());
    }
    let Some(order) = read_order(root)? else {
        return Ok(());
    };
    if !state_copy::is_taken(root, &order.id).map_err(|error| failed(&error))? {
        order::retire(root).map_err(|error| failed(&error))?;
    }
    Ok(())
}

fn refuse_unfinished(root: &Path) -> Result<(), ToolError> {
    if read_order(root)?.is_none() {
        return Ok(());
    }
    Err(ToolError::Conflict {
        message: format!(
            "an earlier update of {SERVICE_NAME} never finished; `labby host service rollback` returns to the version and the state from before it"
        ),
        existing_id: order::FILE.into(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Undone {
    Yes,
    /// There is nothing to undo: the version in place has served.
    Served,
}

/// If the version in place was never released, stop it and put back the state
/// from before it.
pub(super) async fn undo_unfinished(root: &Path) -> Result<Undone, ToolError> {
    if !root.is_dir() || read_order(root)?.is_none() {
        return Ok(Undone::Served);
    }
    run_systemctl(&["stop", SERVICE_NAME]).await?;
    // It may have ended so often that systemd starts nothing more for now.
    drop(run_systemctl(&["reset-failed", SERVICE_NAME]).await);
    // It may have released itself until it was stopped.
    let Some(order) = read_order(root)? else {
        return Ok(Undone::Served);
    };
    if root.join(state_copy::FOLDER).exists() {
        put_back_as_owner(root, &order.id).await?;
    }
    order::retire(root).map_err(|error| failed(&error))?;
    Ok(Undone::Yes)
}

fn read_order(root: &Path) -> Result<Option<Order>, ToolError> {
    order::read(root).map_err(|error| failed(&error))
}

/// The state is the service user's, and so is what lies in its folders: root
/// does not follow it there. This same program does it as that user.
async fn put_back_as_owner(root: &Path, order: &str) -> Result<(), ToolError> {
    let owner = std::fs::metadata(root).map_err(io_error)?;
    // By descriptor, since the user may have no way to its path. It has to
    // stay open in the child, so it is not opened with `File`.
    let program = nix::fcntl::open(
        "/proc/self/exe",
        nix::fcntl::OFlag::O_RDONLY,
        nix::sys::stat::Mode::empty(),
    )
    .map_err(|error| io_error(error.into()))?;
    let mut command = Command::new(format!("/proc/self/fd/{}", program.as_raw_fd()));
    if nix::unistd::Uid::effective().is_root() {
        command.uid(owner.uid()).gid(owner.gid());
    }
    let output = command
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", root.parent().unwrap_or(root))
        .env("LABBY_HOME", root)
        .current_dir("/")
        .args(["internal", "put-back-state", order])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(io_error)?;
    if output.status.success() {
        return Ok(());
    }
    let again = std::env::current_exe().map_err(io_error)?;
    Err(failed(&anyhow::anyhow!(
        "the state from before the update could not be put back, so Labby stays stopped; once the cause is gone, `{} host service restart --yes` brings the old version back: {}",
        again.display(),
        redact_command_output(&String::from_utf8_lossy(&output.stderr))
    )))
}

/// Wait until the new version could serve, then have it serve. `runs` tells
/// whether the process that was started still does.
async fn release(
    root: &Path,
    sha256: &str,
    patience: Patience,
    runs: impl AsyncFn() -> bool,
    released: &Cell<bool>,
) -> Result<(), ToolError> {
    let start = tokio::time::Instant::now();
    let mut heard = start;
    let mut checked = start;
    let mut copied = None;
    let mut opening = None;
    loop {
        let now = tokio::time::Instant::now();
        if now - checked >= CHECK {
            checked = now;
            if !runs().await {
                return Err(not_up("it ended while it started"));
            }
        }
        match control::ask(root, Ask::Status).await {
            Ok(answer) if answer.sha256 != sha256 => {
                return Err(not_up("another version answers"));
            }
            Ok(answer) => {
                heard = now;
                match answer.door {
                    Position::Copying if now - start >= patience.copying => {
                        return Err(not_up("copying the state took too long"));
                    }
                    Position::Copying | Position::Closed => {}
                    Position::Open => {
                        released.set(true);
                        return Ok(());
                    }
                    Position::Held if answer.ready => {
                        // It says itself that it does not serve yet, also when
                        // it was asked to before.
                        released.set(false);
                        if now - *opening.get_or_insert(now) >= patience.silent {
                            return Err(not_up(
                                "it is ready, but cannot take the update's order back",
                            ));
                        }
                        // From here on it may serve, whatever we hear.
                        released.set(true);
                        match control::ask(root, Ask::Open).await {
                            Ok(_) => continue,
                            Err(error) => {
                                tracing::warn!(error = %format!("{error:#}"), "asking again whether the new version serves");
                            }
                        }
                    }
                    Position::Held => {
                        let since = *copied.get_or_insert(now);
                        if now - since >= patience.starting {
                            return Err(not_up("it did not become ready"));
                        }
                    }
                }
            }
            Err(error) if now - heard >= patience.silent => {
                return Err(not_up(&format!("it does not answer: {error:#}")));
            }
            Err(_) => {}
        }
        tokio::time::sleep(LOOK).await;
    }
}

fn not_up(why: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "host_service_new_version_failed".into(),
        message: format!("the new version did not come up: {why}"),
    }
}

fn failed(error: &anyhow::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("{error:#}"),
    }
}

fn in_words(running: &BTreeMap<String, usize>) -> String {
    let parts: Vec<String> = running
        .iter()
        .map(|(kind, count)| {
            let more = match (*count, kind.strip_suffix('y')) {
                (1, _) => kind.clone(),
                (_, Some(stem)) => format!("{stem}ies"),
                _ => format!("{kind}s"),
            };
            format!("{count} {more}")
        })
        .collect();
    parts.join(", ")
}

/// Keep the optional watchdog from restarting a version that does not answer
/// yet, for as long as the result is kept. A lock ends with its process, so a
/// controller that is killed does not leave the watchdog off.
fn quiet_watchdog(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

#[cfg(test)]
mod tests;
