//! The private socket on which the update controller talks to Labby.
//!
//! One line of JSON each way. Only the user that runs Labby and root get an
//! answer; no HTTP or MCP route leads here.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use labby_runtime::work::{self, Kind};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};

use super::door::{Door, Position};

pub(crate) const SOCKET: &str = crate::durable_state::UPDATE_SOCKET;
const LONGEST: u64 = 4096;
const ANSWER_TIME: Duration = Duration::from_secs(5);
/// A new version that is ready serves on its own once the controller has been
/// silent for this long: better the new version than none.
const ABANDONED: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ask {
    Status,
    /// Close the door if nothing runs.
    Close,
    /// Open it: the update is off, or the new version is good.
    Open,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Answer {
    pub(crate) sha256: String,
    pub(crate) door: Position,
    /// Whether it could serve.
    pub(crate) ready: bool,
    /// What it is doing, for a person to read; kinds may be added.
    pub(crate) running: BTreeMap<String, usize>,
}

type Ready = Box<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

struct Shared {
    door: Arc<Door>,
    sha256: String,
    ready: OnceLock<Ready>,
    heard: Mutex<Instant>,
}

pub(crate) struct Control {
    shared: Arc<Shared>,
    path: PathBuf,
    inode: u64,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl Control {
    /// Listen in `root`, whose lifecycle lock the caller owns.
    pub(crate) async fn start(root: &Path, door: Arc<Door>, sha256: String) -> Result<Self> {
        let folder = fs::symlink_metadata(root)?;
        // Neither the group nor others have any right.
        ensure!(
            folder.is_dir() && folder.mode().trailing_zeros() >= 6,
            "{} is not private",
            root.display()
        );
        let path = root.join(SOCKET);
        if let Ok(old) = fs::symlink_metadata(&path) {
            ensure!(
                old.file_type().is_socket(),
                "{} is not a socket",
                path.display()
            );
            fs::remove_file(&path)?;
        }
        let listener =
            UnixListener::bind(&path).with_context(|| format!("listen on {}", path.display()))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let shared = Arc::new(Shared {
            door,
            sha256,
            ready: OnceLock::new(),
            heard: Mutex::new(Instant::now()),
        });
        let answering = Arc::clone(&shared);
        let owner = folder.uid();
        let answers = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    // One at a time: there is one controller.
                    Ok((stream, _)) => {
                        let answered = answer(stream, &answering, owner);
                        match tokio::time::timeout(ANSWER_TIME, answered).await {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => {
                                tracing::debug!(%error, "an update request was not answered");
                            }
                            Err(_) => tracing::debug!("an update request took too long"),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "cannot accept an update request");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
        let alone = tokio::spawn(serve_if_abandoned(Arc::clone(&shared), ABANDONED));
        Ok(Self {
            inode: fs::symlink_metadata(&path)?.ino(),
            shared,
            path,
            tasks: [answers, alone],
        })
    }

    /// Tell how to find out whether the server could serve. Until then it
    /// could not.
    pub(crate) fn ready_when(
        &self,
        ready: impl Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync + 'static,
    ) {
        drop(self.shared.ready.set(Box::new(ready)));
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if fs::symlink_metadata(&self.path).is_ok_and(|found| found.ino() == self.inode) {
            drop(fs::remove_file(&self.path));
        }
    }
}

impl Shared {
    async fn is_ready(&self) -> bool {
        match self.ready.get() {
            Some(ready) => tokio::time::timeout(ANSWER_TIME / 2, ready())
                .await
                .unwrap_or(false),
            None => false,
        }
    }

    fn silence(&self) -> Duration {
        self.heard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }
}

async fn serve_if_abandoned(shared: Arc<Shared>, after: Duration) {
    while matches!(shared.door.position(), Position::Copying | Position::Held) {
        tokio::time::sleep(after / 20).await;
        if shared.silence() < after || !shared.is_ready().await {
            continue;
        }
        tracing::warn!("the update controller went away; serving, since this version is ready");
        if let Err(error) = shared.door.release() {
            tracing::error!(error = %format!("{error:#}"), "cannot take over from the update controller");
        }
    }
}

async fn answer(stream: UnixStream, shared: &Shared, owner: u32) -> Result<()> {
    let peer = stream.peer_cred()?.uid();
    ensure!(
        peer == owner || peer == 0,
        "user {peer} may not ask about updates"
    );
    let mut stream = BufReader::new(stream);
    let mut line = Vec::new();
    (&mut stream)
        .take(LONGEST)
        .read_until(b'\n', &mut line)
        .await?;
    let ask: Ask = serde_json::from_slice(&line)?;
    *shared.heard.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    match ask {
        Ask::Status => {}
        Ask::Close => {
            if shared.door.close_if_idle() {
                tracing::info!("nothing runs; closed for an update");
            }
        }
        Ask::Open => {
            shared.door.release()?;
            tracing::info!("the update controller opened the door");
        }
    }
    let answer = Answer {
        sha256: shared.sha256.clone(),
        door: shared.door.position(),
        ready: shared.is_ready().await,
        running: work::running()
            .into_iter()
            .map(|(kind, count)| (name(kind).to_owned(), count))
            .collect(),
    };
    let mut line = serde_json::to_vec(&answer)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    Ok(())
}

/// One of these, in words.
const fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::Request => "request",
        Kind::Script => "Code Mode script",
        Kind::Agent => "agent turn",
        Kind::Delivery => "event delivery",
        Kind::Terminal => "terminal command",
    }
}

/// Ask the Labby that runs in `root`.
pub(crate) async fn ask(root: &Path, ask: Ask) -> Result<Answer> {
    let path = root.join(SOCKET);
    let asking = async {
        let owner = fs::symlink_metadata(root)?.uid();
        let stream = UnixStream::connect(&path).await?;
        ensure!(
            stream.peer_cred()?.uid() == owner,
            "{} belongs to somebody else",
            path.display()
        );
        let mut stream = BufReader::new(stream);
        let mut line = serde_json::to_vec(&ask)?;
        line.push(b'\n');
        stream.write_all(&line).await?;
        line.clear();
        stream.take(LONGEST).read_until(b'\n', &mut line).await?;
        ensure!(line.ends_with(b"\n"), "no answer");
        Ok::<_, anyhow::Error>(serde_json::from_slice(&line)?)
    };
    tokio::time::timeout(ANSWER_TIME + Duration::from_secs(1), asking)
        .await
        .context("Labby did not answer in time")?
        .with_context(|| format!("ask the running Labby at {}", path.display()))
}

#[cfg(test)]
mod tests;
