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
