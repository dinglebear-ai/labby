use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};

use super::control::Control;
use super::door::Door;
use super::{order, state_copy};

/// What a starting server has to do with updates.
pub(crate) struct Startup {
    pub(crate) door: Arc<Door>,
    /// Answers the controller for as long as it is kept.
    pub(crate) control: Option<Control>,
}

/// Read the order an update left, if any, and carry out its first part: copy
/// the state. The caller owns the installation's lifecycle lock and has opened
/// nothing in it yet.
pub(crate) async fn start(root: &Path, extra: Vec<PathBuf>) -> Result<Startup> {
    let order = match order::read(root) {
        Ok(order) => order,
        Err(error) => {
            // Left by somebody else, or damaged. Serving matters more.
            tracing::warn!(error = %format!("{error:#}"), "ignoring an unusable update order");
            None
        }
    };
    let digest = tokio::task::spawn_blocking(order::own_digest)
        .await
        .context("read the running program")??;
    let Some(order) = order else {
        let door = Door::open();
        return Ok(Startup {
            control: listen(root, &door, digest).await,
            door,
        });
    };
    if order.sha256 != digest {
        // The update did not take, and this is the program from before it. The
        // state may already be the newer program's. Without a copy that never
        // started, and the controller may be about to put it in place: the
        // order is then left for it.
        let from = root.to_path_buf();
        let undone = tokio::task::spawn_blocking(move || {
            let undone = state_copy::put_back(&from, &order.id)?;
            if undone {
                order::retire(&from)?;
            }
            anyhow::Ok(undone)
        })
        .await
        .context("undo an unfinished update")??;
        if undone {
            tracing::warn!("undid an update that never came up");
        }
        let door = Door::open();
        return Ok(Startup {
            control: listen(root, &door, digest).await,
            door,
        });
    }
    let door = Door::held(root);
    let control = Control::start(root, Arc::clone(&door), digest)
        .await
        .context("answer the update controller")?;
    let from = root.to_path_buf();
    let copied = tokio::task::spawn_blocking(move || state_copy::take(&from, &order.id, &extra))
        .await
        .context("copy the state before an update")??;
    tracing::info!(
        files = copied.files,
        bytes = copied.bytes,
        elapsed_ms = copied.elapsed.as_millis(),
        reused = copied.reused,
        "copied the state before an update opens it"
    );
    door.copied();
    Ok(Startup {
        door,
        control: Some(control),
    })
}

/// Outside an update, a server that cannot be asked about its work still
/// serves; the controller then says so.
async fn listen(root: &Path, door: &Arc<Door>, digest: String) -> Option<Control> {
    match Control::start(root, Arc::clone(door), digest).await {
        Ok(control) => Some(control),
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "an update cannot ask whether work runs");
            None
        }
    }
}

#[cfg(test)]
mod tests;
