use super::{host_config_open_error, host_write::HostWriteError};
use std::path::Path;

#[test]
fn open_diagnostic_identifies_requested_config_without_inventing_a_path_reason() {
    let path = Path::new("made-up/config.toml");
    let error = host_config_open_error(path, HostWriteError::UnsafePath);
    assert_eq!(
        error.to_string(),
        format!("could not open config {}", path.display())
    );
    assert!(format!("{error:#}").contains("unsafe configuration path"));
    assert!(matches!(
        error.downcast_ref::<HostWriteError>(),
        Some(HostWriteError::UnsafePath)
    ));
}

#[cfg(unix)]
#[test]
fn a_linked_config_is_refused_with_its_path_and_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("dotfiles.toml");
    std::fs::write(&target, "[mcp]\nport = 9876\n").unwrap();
    let path = dir.path().join("config.toml");
    std::os::unix::fs::symlink(&target, &path).unwrap();

    let error = super::load_toml(std::slice::from_ref(&path)).unwrap_err();
    let shown = format!("{error:#}");
    assert!(shown.contains(&path.display().to_string()), "{shown}");
    assert!(shown.contains("config.toml is a symbolic link"), "{shown}");

    // `labby config check` reads without the lock.
    let error = super::host_write::read_config_snapshot(&path).unwrap_err();
    assert!(matches!(error, HostWriteError::SymbolicLink(_)), "{error}");
}
