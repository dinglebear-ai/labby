//! The one durable identity of a Labby installation.

use super::InstallationPaths;
use super::secure_file::{publish_new, read_private};

pub const INSTALLATION_ID_FILE: &str = "installation-id";

pub fn installation_id_path(paths: &InstallationPaths) -> std::path::PathBuf {
    paths.root().join(INSTALLATION_ID_FILE)
}

/// Load the one durable installation identity. Daemon callers hold the existing
/// installation lifecycle lock; atomic publication also handles concurrent creators.
pub fn installation_id(paths: &InstallationPaths) -> anyhow::Result<String> {
    match existing_installation_id(paths) {
        Ok(value) => Ok(value),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let id = ulid::Ulid::new().to_string();
            publish_installation_id(paths, id)
        }
        Err(error) => Err(error.into()),
    }
}

fn publish_installation_id(paths: &InstallationPaths, id: String) -> anyhow::Result<String> {
    let path = paths.root().join(INSTALLATION_ID_FILE);
    match publish_new(&path, id.as_bytes()) {
        Ok(_) => Ok(id),
        // Windows no-clobber rename can report a sharing violation while a
        // concurrent winner is held open for verification, not AlreadyExists.
        // Accept only a complete winner through the same owner/ACL/type and
        // content validation as a normal read. Otherwise retain the write error.
        Err(error) => recover_identity_publication(paths, error),
    }
}

fn recover_identity_publication(
    paths: &InstallationPaths,
    error: std::io::Error,
) -> anyhow::Result<String> {
    if error.kind() == std::io::ErrorKind::AlreadyExists
        || (cfg!(windows) && error.raw_os_error() == Some(32))
    {
        existing_installation_id(paths).map_err(|read_error| {
            anyhow::Error::new(error).context(format!(
                "cannot read winning installation identity: {read_error}"
            ))
        })
    } else {
        Err(error.into())
    }
}

// Concurrent Windows no-clobber renames can briefly hold the destination with
// incompatible sharing, including after a losing rename reported AlreadyExists.
// Retry only that transient OS error. Every attempt still validates the exact
// file owner, ACL, type and bounds; permanent errors remain fail-closed.
#[cfg(any(windows, test))]
fn read_identity_with_sharing_retry(
    mut read: impl FnMut() -> std::io::Result<Vec<u8>>,
) -> std::io::Result<Vec<u8>> {
    for attempt in 0..50 {
        match read() {
            Err(error) if error.raw_os_error() == Some(32) && attempt < 49 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => return result,
        }
    }
    unreachable!("the final attempt always returns")
}

/// The identity, when the installation has one.
pub fn existing_installation_id(paths: &InstallationPaths) -> std::io::Result<String> {
    let path = installation_id_path(paths);
    #[cfg(windows)]
    let bytes = read_identity_with_sharing_retry(|| read_private(&path))?;
    #[cfg(not(windows))]
    let bytes = read_private(&path)?;
    let value = std::str::from_utf8(&bytes)
        .map_err(|_| std::io::Error::other("installation ID is not UTF-8"))?
        .trim();
    validate_public_id("installation_id", value)
        .map_err(|_| std::io::Error::other("installation ID is invalid"))?;
    Ok(value.to_owned())
}

/// Refuse an id that is not short, plain ASCII.
pub fn validate_public_id(field: &str, value: &str) -> anyhow::Result<()> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        anyhow::bail!("invalid {field}");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
