//! Whether this process takes requests.

#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use labby_runtime::work::{self, Kind, Work};
use tokio_util::sync::CancellationToken;

/// A closed door opens by itself after this: the controller is gone, or
/// systemd never stopped the process.
const CLOSED_FOR: Duration = Duration::from_secs(20);
/// How long a request waits at a held door. The process before this one would
/// have given it as long to finish.
const WAITS: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Position {
    Open,
    /// The old version: about to be stopped.
    Closed,
    /// The new version: its state is being copied.
    Copying,
    /// The new version: not released yet.
    Held,
}

#[derive(Debug)]
struct Inner {
    position: Position,
    closed_at: Instant,
}

#[derive(Debug)]
pub(crate) struct Door {
    inner: Mutex<Inner>,
    released: CancellationToken,
    /// Where the update order lies that holds the door.
    #[cfg(target_os = "linux")]
    root: Option<PathBuf>,
}

/// What became of a request at the door.
pub(crate) enum Entry {
    Admitted(Work),
    /// Labby is about to restart. Nothing of the request was looked at.
    Refused,
}

impl Door {
    pub(crate) fn open() -> Arc<Self> {
        let released = CancellationToken::new();
        released.cancel();
        Arc::new(Self {
            inner: Mutex::new(Inner {
                position: Position::Open,
                closed_at: Instant::now(),
            }),
            released,
            #[cfg(target_os = "linux")]
            root: None,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.position == Position::Closed && inner.closed_at.elapsed() >= CLOSED_FOR {
            tracing::warn!("nobody stopped Labby for the update; serving again");
            inner.position = Position::Open;
        }
        inner
    }

    /// Let a request in, or have it wait until the new version is released.
    pub(crate) async fn enter(&self) -> Entry {
        if let Some(entry) = self.try_enter() {
            return entry;
        }
        drop(tokio::time::timeout(WAITS, self.released.cancelled()).await);
        self.try_enter().unwrap_or(Entry::Refused)
    }

    /// `None` when the request has to wait.
    fn try_enter(&self) -> Option<Entry> {
        let inner = self.lock();
        match inner.position {
            // Counted under the lock, so that the door never closes on it.
            Position::Open => Some(Entry::Admitted(work::begin(Kind::Request))),
            Position::Closed => Some(Entry::Refused),
            Position::Copying | Position::Held => None,
        }
    }

    pub(crate) fn is_released(&self) -> bool {
        self.released.is_cancelled()
    }

    /// Wait until this process may act on its own, such as start the turns of
    /// its automations. At once, unless an update holds it.
    pub(crate) async fn released(&self) {
        self.released.cancelled().await;
    }
}

/// What the controller has the door do.
#[cfg(target_os = "linux")]
impl Door {
    pub(crate) fn held(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                position: Position::Copying,
                closed_at: Instant::now(),
            }),
            released: CancellationToken::new(),
            root: Some(root.to_path_buf()),
        })
    }

    pub(crate) fn copied(&self) {
        self.lock().position = Position::Held;
    }

    pub(crate) fn position(&self) -> Position {
        self.lock().position
    }

    /// Close the door if nothing runs. Returns whether it is closed.
    pub(crate) fn close_if_idle(&self) -> bool {
        let mut inner = self.lock();
        if inner.position == Position::Open && work::running().is_empty() {
            inner.position = Position::Closed;
            inner.closed_at = Instant::now();
        }
        inner.position == Position::Closed
    }

    /// Serve: after all, or for the first time.
    pub(crate) fn release(&self) -> anyhow::Result<()> {
        let mut inner = self.lock();
        match inner.position {
            Position::Open => return Ok(()),
            Position::Closed => {}
            Position::Copying => anyhow::bail!("the state is still being copied"),
            // From here on the copied state is out of date, and nobody may put
            // it back. So the order goes first.
            Position::Held => {
                if let Some(root) = &self.root {
                    super::order::retire(root)?;
                }
            }
        }
        inner.position = Position::Open;
        drop(inner);
        self.released.cancel();
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
