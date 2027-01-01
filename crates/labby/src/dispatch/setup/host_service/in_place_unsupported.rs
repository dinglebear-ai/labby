//! Only Linux has the service that is updated in place.

use super::*;

pub(super) struct Handoff;

impl Handoff {
    pub(super) fn restart(_: Wait) -> Self {
        Self
    }

    pub(super) fn update(_: Wait, _: &Path) -> Result<Self, ToolError> {
        Ok(Self)
    }

    pub(super) fn installs(&self) -> bool {
        false
    }

    pub(super) fn replaced(&self) -> bool {
        true
    }

    pub(super) fn released(&self) -> bool {
        false
    }

    pub(super) fn stuck(&self) -> bool {
        false
    }

    pub(super) async fn wait(&self) -> Result<(), ToolError> {
        Ok(())
    }

    pub(super) async fn run(&self) -> Result<CommandCapture, ToolError> {
        let restarted = run_systemctl(&["restart", SERVICE_NAME]).await?;
        host_checkpoint("restart")?;
        Ok(restarted)
    }

    pub(super) async fn undo(&self) -> Result<(), ToolError> {
        Ok(())
    }
}

pub(super) fn is_updating(_: &Path) -> Result<bool, ToolError> {
    Ok(false)
}

pub(super) fn forget_unstarted(_: &Path) -> Result<(), ToolError> {
    Ok(())
}

pub(super) async fn undo_unfinished(_: &Path) -> Result<(), ToolError> {
    Ok(())
}
