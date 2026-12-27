#[cfg(unix)]
use super::*;

/// A reconnect must fail rather than wait when `.env` became a directory.
#[cfg(unix)]
#[test]
fn credential_lookups_end_when_the_dotenv_path_is_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let bearer =
            super::super::super::configured_bearer_token_from_dotenv_path("EXAMPLE_TOKEN", &path);
        tx.send((bearer, header_value_from_dotenv("EXAMPLE_TOKEN", &path)))
    });
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(20)),
        Ok((None, None))
    );
}
