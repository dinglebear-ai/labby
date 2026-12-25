//! Offline, installation-locked operator consent. This is not an HTTP action.
use crate::access::{AccessStore, owner_link::OwnerLinkApproval};
use crate::config::cli::invalid;
use crate::dispatch::helpers::path_input_error;
use crate::installation::{InstallationLifecycleLock, InstallationPaths};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) async fn prepare(approval_file: PathBuf) -> anyhow::Result<Value> {
    let paths = InstallationPaths::resolve()?;
    // Before the lock, which creates a missing installation root.
    let approval = read_approval(&approval_file)?;
    let _lease = InstallationLifecycleLock::acquire_offline(&paths)?;
    // Existing identity must exist; preparing consent never bootstraps an installation.
    let installation = crate::installation::identity::existing_installation_id(&paths)?;
    if approval.installation_id != installation {
        return Err(invalid(format!(
            "--approval-file {}: the approval is for another Labby installation",
            approval_file.display()
        ))
        .into());
    }
    let result =
        json!({"prepared":true,"approvalId":approval.approval_id,"expiresAt":approval.expires_at});
    AccessStore::open_existing_current(paths.access_db())
        .await?
        .prepare_owner_link(approval)
        .await?;
    Ok(result)
}

fn read_approval(file: &Path) -> anyhow::Result<OwnerLinkApproval> {
    let bytes = super::secure_file::read_private(file).map_err(|error| {
        path_input_error(
            "--approval-file",
            file,
            anyhow::Error::from(error)
                .context("the approval must be a regular file that only you can read and write"),
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        invalid(format!(
            "--approval-file {}: not a valid owner approval: {error}",
            file.display()
        ))
        .into()
    })
}
