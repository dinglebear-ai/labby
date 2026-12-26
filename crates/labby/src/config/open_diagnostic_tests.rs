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
