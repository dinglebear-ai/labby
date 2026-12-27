//! The one durable identity of a Labby installation.

use super::InstallationPaths;
use super::secure_file::{publish_new, read_private};

pub(crate) const INSTALLATION_ID_FILE: &str = "installation-id";

pub(crate) fn installation_id_path(paths: &InstallationPaths) -> std::path::PathBuf {
    paths.root().join(INSTALLATION_ID_FILE)
}

/// Load the one durable installation identity. Daemon callers hold the existing
/// installation lifecycle lock; atomic publication also handles concurrent creators.
pub(crate) fn installation_id(paths: &InstallationPaths) -> anyhow::Result<String> {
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
pub(crate) fn existing_installation_id(paths: &InstallationPaths) -> std::io::Result<String> {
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
pub(crate) fn validate_public_id(field: &str, value: &str) -> anyhow::Result<()> {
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
mod tests {
    use std::fs;

    use super::super::secure_file::create_private_dir;
    use super::*;

    #[test]
    fn identity_read_retries_only_bounded_windows_sharing_conflicts() {
        let mut attempts = 0;
        let bytes = read_identity_with_sharing_retry(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::from_raw_os_error(32))
            } else {
                Ok(b"complete-winner".to_vec())
            }
        })
        .unwrap();
        assert_eq!(bytes, b"complete-winner");
        assert_eq!(attempts, 3);

        attempts = 0;
        let error = read_identity_with_sharing_retry(|| {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(5))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
        assert_eq!(attempts, 1);

        attempts = 0;
        let error = read_identity_with_sharing_retry(|| {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(32))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(32));
        assert_eq!(attempts, 50);
    }

    #[test]
    fn installation_identity_concurrent_creators_share_complete_winner() {
        let directory = tempfile::tempdir().unwrap();
        create_private_dir(directory.path()).unwrap();
        let paths = InstallationPaths::from_root(directory.path()).unwrap();
        let barrier = std::sync::Barrier::new(8);
        let identities = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let paths = &paths;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        installation_id(paths).unwrap()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_ne!(identities[0], "");
        assert!(identities.iter().all(|identity| identity == &identities[0]));
        assert_eq!(installation_id(&paths).unwrap(), identities[0]);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn losing_identity_publication_reads_open_winner_without_replacing_it() {
        let directory = tempfile::tempdir().unwrap();
        create_private_dir(directory.path()).unwrap();
        let paths = InstallationPaths::from_root(directory.path()).unwrap();
        let winner = installation_id(&paths).unwrap();
        let path = paths.root().join(INSTALLATION_ID_FILE);
        #[cfg(windows)]
        let _reader = labby_winjob::fs::open_read(&path, false).unwrap();
        #[cfg(not(windows))]
        let _reader = fs::File::open(&path).unwrap();
        assert_eq!(
            publish_installation_id(&paths, "loser".into()).unwrap(),
            winner
        );
        assert_eq!(existing_installation_id(&paths).unwrap(), winner);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn losing_identity_publication_does_not_accept_invalid_winner() {
        let directory = tempfile::tempdir().unwrap();
        create_private_dir(directory.path()).unwrap();
        let paths = InstallationPaths::from_root(directory.path()).unwrap();
        let path = paths.root().join(INSTALLATION_ID_FILE);
        publish_new(&path, b"invalid identity").unwrap();
        assert!(publish_installation_id(&paths, "loser".into()).is_err());
        assert_eq!(read_private(&path).unwrap(), b"invalid identity");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn identity_publication_preserves_non_collision_error_with_readable_file() {
        let directory = tempfile::tempdir().unwrap();
        create_private_dir(directory.path()).unwrap();
        let paths = InstallationPaths::from_root(directory.path()).unwrap();
        installation_id(&paths).unwrap();
        let error = recover_identity_publication(
            &paths,
            std::io::Error::other("directory synchronization failed"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "directory synchronization failed");
    }

    #[test]
    fn invalid_existing_installation_identity_is_preserved() {
        let directory = tempfile::tempdir().unwrap();
        create_private_dir(directory.path()).unwrap();
        let paths = InstallationPaths::from_root(directory.path()).unwrap();
        let path = paths.root().join(INSTALLATION_ID_FILE);
        publish_new(&path, b"invalid identity").unwrap();
        assert!(installation_id(&paths).is_err());
        assert_eq!(read_private(&path).unwrap(), b"invalid identity");
    }
}
