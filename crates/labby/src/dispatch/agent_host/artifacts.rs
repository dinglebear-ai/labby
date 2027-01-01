//! Saves the artifacts that hosted agents make to their owner's Stash.
//!
//! The agent host hands over each version, in order and with nobody connected.
//! It becomes the owner's own item, checked as if the owner saved it. Agents may
//! use it, as one made it, until the owner turns it off.

use std::io::{Read as _, Seek as _};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use labby_agent_host::OwnerId;
use labby_agent_host::host::{Keeper, MadeArtifact};
use sha2::{Digest as _, Sha256};

use super::automations::AdministratorGate;
use crate::access::{AccessRuntime, AuthorityCeiling, FileStashOwnerAuthorization};
use crate::dispatch::error::ToolError;
use crate::dispatch::file_stash::{
    ArtifactFile, FileStashService, authorize_owner, map_principal_resolution,
};
use crate::file_stash::{FileStashRuntime, FileStashStatus, NewArtifact};

/// How often a version is tried while the Stash is busy, waiting longer each
/// time.
const TRIES: u32 = 6;
const FIRST_WAIT: Duration = Duration::from_millis(200);
/// A minute of those.
const RECOVERY_LOOKS: u32 = 300;

pub(super) struct StashKeeper {
    gate: AdministratorGate,
    access: Arc<AccessRuntime>,
    stash: Arc<FileStashRuntime>,
}

impl StashKeeper {
    pub(super) const fn new(
        gate: AdministratorGate,
        access: Arc<AccessRuntime>,
        stash: Arc<FileStashRuntime>,
    ) -> Self {
        Self {
            gate,
            access,
            stash,
        }
    }

    /// Save this version. `None` when the item has it already.
    async fn save(&self, made: MadeArtifact) -> Result<Option<String>, ToolError> {
        let MadeArtifact {
            owner,
            id,
            session,
            chat,
            agent,
            title,
            name,
            content_type,
            file,
            size,
        } = made;
        let is_text = matches!(content_type, Some("text/markdown" | "text/plain"));
        let (file, digest, is_utf8) = tokio::task::spawn_blocking(move || digest(file))
            .await
            .map_err(unreadable)?
            .map_err(unreadable)?;
        let artifact = NewArtifact {
            artifact_id: id,
            title,
            agent: agent.to_owned(),
            session,
            chat,
            digest,
        };
        // Stash gives these types out as text, which must be UTF-8.
        let content_type = content_type.filter(|_| !is_text || is_utf8);
        let service = FileStashService::new(
            Arc::clone(&self.stash),
            Arc::clone(&self.access),
            self.stash.page_limit(),
            self.stash.max_query_bytes(),
        );
        self.recovered().await;
        let mut wait = FIRST_WAIT;
        for tries in 1.. {
            let content = ArtifactFile {
                name: name.clone(),
                content_type: content_type.unwrap_or("application/octet-stream").into(),
                file: again(&file).map_err(unreadable)?,
                size,
            };
            let saved = async {
                let authority = self.authority(&owner).await?;
                let principal = (*authority).clone();
                let check = async move {
                    let current = authority.validate_before_commit().await;
                    current.map_err(map_principal_resolution)?;
                    Ok(authority)
                };
                service
                    .save_artifact(&principal, artifact.clone(), content, check)
                    .await
            };
            match saved.await {
                Err(error) if error.kind() == "busy" && tries < TRIES => {
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                done => return done,
            }
        }
        Ok(None)
    }

    /// Wait a while for a Stash that still looks through its files after a start.
    async fn recovered(&self) {
        for _ in 0..RECOVERY_LOOKS {
            if self.stash.status().await != FileStashStatus::Recovering {
                return;
            }
            tokio::time::sleep(FIRST_WAIT).await;
        }
    }

    /// What the owner may do in their own Stash now, no more than a schedule of
    /// theirs may.
    async fn authority(&self, owner: &OwnerId) -> Result<FileStashOwnerAuthorization, ToolError> {
        let identity = self.gate.identity(owner).await.map_err(|why| {
            ToolError::Sdk {
                // Another request can hold the store.
                sdk_kind: "busy".into(),
                message: why.into(),
            }
        })?;
        let identity = identity.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: "this owner has no sign-in that a Stash belongs to".into(),
        })?;
        authorize_owner(
            &self.access,
            identity,
            AuthorityCeiling::durable_execution(),
            None,
            None,
            "stash.upload",
        )
        .await
    }
}

impl Keeper for StashKeeper {
    fn max_bytes(&self) -> u64 {
        self.stash.max_file_bytes()
    }

    fn keep(&self, made: MadeArtifact) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let (session, size) = (made.session.clone(), made.size);
            match self.save(made).await {
                Ok(Some(file_id)) => tracing::info!(
                    surface = "agent_host",
                    service = "stash",
                    action = "artifact.save",
                    %session,
                    object_id = file_id,
                    byte_count = size,
                    "an agent's artifact was saved to its owner's Stash"
                ),
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    surface = "agent_host",
                    service = "stash",
                    action = "artifact.save",
                    %session,
                    byte_count = size,
                    kind = error.kind(),
                    "an agent's artifact was not saved to its owner's Stash; it shows only beside its chat"
                ),
            }
        })
    }
}

fn unreadable(error: impl std::fmt::Display) -> ToolError {
    tracing::debug!(surface = "agent_host", %error, "an artifact could not be read");
    ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: "the artifact could not be read".into(),
    }
}

/// The SHA-256 of a file, and whether all of it is UTF-8.
fn digest(mut file: std::fs::File) -> std::io::Result<(std::fs::File, String, bool)> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let (mut is_utf8, mut held) = (true, 0);
    loop {
        // What is held is the start of a character that the last read cut off.
        let read = file.read(&mut buffer[held..])?;
        if read == 0 {
            return Ok((file, hex::encode(hash.finalize()), is_utf8 && held == 0));
        }
        hash.update(&buffer[held..held + read]);
        let end = held + read;
        held = 0;
        if let Err(error) = std::str::from_utf8(&buffer[..end])
            && is_utf8
        {
            if error.error_len().is_some() {
                is_utf8 = false;
            } else {
                held = end - error.valid_up_to();
                buffer.copy_within(error.valid_up_to()..end, 0);
            }
        }
    }
}

/// The same file from its start.
fn again(file: &std::fs::File) -> std::io::Result<std::fs::File> {
    let mut file = file.try_clone()?;
    file.rewind()?;
    Ok(file)
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
