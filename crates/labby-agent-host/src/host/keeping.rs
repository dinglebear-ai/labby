//! Hands the artifacts that agents make to whoever keeps them.
//!
//! What a chat shows as a [canvas](super::state::canvases) ends with the host or
//! when its file goes. A [`Keeper`] gets a copy of each version, also while no
//! client is connected.

use std::fs::File;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc;

use super::state::canvases::ShownFile;
use crate::OwnerId;

/// Most versions that wait for the keeper. Each one is a file on disk.
const QUEUE: usize = 256;
/// All of them together have at most the bytes of this many of the largest.
const QUEUE_OF_LARGEST: u64 = 4;

/// One version of an artifact, for a [`Keeper`].
#[derive(Debug)]
pub struct MadeArtifact {
    /// Whose agent made it.
    pub owner: OwnerId,
    /// Names the artifact among all others, the same for each version of it and
    /// after a restart. Its canvas has it as `instanceId`.
    pub id: String,
    /// The `ahp-session:` URI of the session that lists the chat.
    pub session: String,
    /// The `ahp-chat:` URI of its chat.
    pub chat: String,
    /// The agent: `claude`, `codex` or the name of a configured one.
    pub agent: &'static str,
    /// What its agent calls it.
    pub title: String,
    /// The name of its file.
    pub name: String,
    /// Its media type, if known.
    pub content_type: Option<&'static str>,
    /// What it was when the agent showed it.
    pub file: File,
    /// The size of that.
    pub size: u64,
}

/// Keeps the artifacts that agents make.
pub trait Keeper: Send + Sync + 'static {
    /// The most bytes an artifact may have to be kept.
    fn max_bytes(&self) -> u64;

    /// Keep this version. It is called for one at a time, in the order they were
    /// made, and says in the log itself what it could not keep.
    fn keep(&self, made: MadeArtifact) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// A version on its way to the keeper.
pub(in crate::host) struct Waiting {
    pub(in crate::host) about: About,
    pub(in crate::host) content: Content,
}

/// The content of a version and its size: a copy of a file that its agent can
/// change, or the open file of a Code Mode run, which stays readable when the
/// run is deleted.
pub(in crate::host) type Content = (File, u64);

/// What is known of a version before its content is read.
pub(in crate::host) struct About {
    pub(in crate::host) owner: OwnerId,
    pub(in crate::host) id: String,
    pub(in crate::host) session: String,
    pub(in crate::host) chat: String,
    pub(in crate::host) agent: &'static str,
    pub(in crate::host) title: String,
    pub(in crate::host) name: String,
    pub(in crate::host) content_type: Option<&'static str>,
}

/// The way to the keeper.
#[derive(Clone)]
pub(in crate::host) struct Keeping {
    waiting: mpsc::Sender<Waiting>,
    waiting_bytes: Arc<AtomicU64>,
    max_bytes: u64,
}

impl Keeping {
    /// Start to hand versions to `keeper`, until the last of these is dropped.
    pub(in crate::host) fn start(keeper: Arc<dyn Keeper>) -> Self {
        let (waiting, mut versions) = mpsc::channel::<Waiting>(QUEUE);
        let max_bytes = keeper.max_bytes();
        let waiting_bytes = Arc::new(AtomicU64::new(0));
        let kept_bytes = Arc::clone(&waiting_bytes);
        tokio::spawn(async move {
            while let Some(Waiting { about, content }) = versions.recv().await {
                let (file, size) = content;
                let made = MadeArtifact {
                    owner: about.owner,
                    id: about.id,
                    session: about.session,
                    chat: about.chat,
                    agent: about.agent,
                    title: about.title,
                    name: about.name,
                    content_type: about.content_type,
                    file,
                    size,
                };
                keeper.keep(made).await;
                kept_bytes.fetch_sub(size, Ordering::Relaxed);
            }
        });
        Self {
            waiting,
            waiting_bytes,
            max_bytes,
        }
    }

    pub(in crate::host) const fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Whether the keeper will get it.
    pub(in crate::host) fn hand_over(&self, waiting: Waiting) -> bool {
        let size = waiting.content.1;
        let before = self.waiting_bytes.fetch_add(size, Ordering::Relaxed);
        if before.saturating_add(size) > self.max_bytes.saturating_mul(QUEUE_OF_LARGEST) {
            self.waiting_bytes.fetch_sub(size, Ordering::Relaxed);
            not_kept(&waiting.about.session, "too many others wait to be saved");
            return false;
        }
        if let Err(error) = self.waiting.try_send(waiting) {
            self.waiting_bytes.fetch_sub(size, Ordering::Relaxed);
            let (mpsc::error::TrySendError::Full(refused)
            | mpsc::error::TrySendError::Closed(refused)) = error;
            not_kept(&refused.about.session, "too many others wait to be saved");
            return false;
        }
        true
    }
}

/// `why` can name a file, so only the debug log has it.
pub(in crate::host) fn not_kept(session: &str, why: &str) {
    tracing::warn!(
        surface = "agent_host",
        session,
        "an agent's artifact could not be read and is not saved"
    );
    tracing::debug!(surface = "agent_host", session, why, "why it is not saved");
}

/// The ID of the artifact that a session's agent has at `file`. It tells nobody
/// the path.
pub(in crate::host) fn id_of(session: &str, file: &ShownFile) -> String {
    let (kind, place) = match &file.saved {
        Some(saved) => ("saved", saved.path.as_str()),
        None => ("shown", file.uri.as_str()),
    };
    let mut hash = Sha256::new();
    for part in ["labby-artifact-v1", session, kind, place] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let hash = hash.finalize();
    let mut id = [0_u8; 16];
    id.copy_from_slice(&hash[..16]);
    uuid::Builder::from_custom_bytes(id).into_uuid().to_string()
}

/// Open the file of a Code Mode run, which nothing writes again.
#[cfg(unix)]
pub(in crate::host) fn open(file: &ShownFile, max_bytes: u64) -> Result<Content, String> {
    super::resources::open_saved(file, max_bytes)
}

#[cfg(not(unix))]
pub(in crate::host) fn open(_: &ShownFile, _: u64) -> Result<Content, String> {
    Err("this needs Unix".to_owned())
}

/// Copy what an agent shows from one of its `folders`, before it changes.
#[cfg(unix)]
pub(in crate::host) fn copy(
    folders: Vec<PathBuf>,
    file: &ShownFile,
    max_bytes: u64,
) -> Result<Content, String> {
    use std::io::{Read as _, Seek as _};
    let mut from = super::resources::open_shown(folders, file)?;
    let failed = |error: std::io::Error| error.to_string();
    let mut copy = tempfile::tempfile().map_err(failed)?;
    let size = std::io::copy(
        &mut (&mut from).take(max_bytes.saturating_add(1)),
        &mut copy,
    )
    .map_err(failed)?;
    if size > max_bytes {
        return Err(too_large(max_bytes));
    }
    copy.rewind().map_err(failed)?;
    Ok((copy, size))
}

#[cfg(not(unix))]
pub(in crate::host) fn copy(_: Vec<PathBuf>, _: &ShownFile, _: u64) -> Result<Content, String> {
    Err("this needs Unix".to_owned())
}

pub(in crate::host) fn too_large(max_bytes: u64) -> String {
    format!("it is larger than {max_bytes} bytes")
}

#[cfg(test)]
mod tests;
