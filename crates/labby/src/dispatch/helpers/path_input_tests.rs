use super::*;
use std::io::ErrorKind;
use std::path::Path;

#[test]
fn a_wrong_path_is_invalid_input_and_a_failing_disk_is_not() {
    let refused = |error| path_input_error("--bundle", Path::new("/backup"), error);
    for mistake in [
        anyhow::Error::from(std::io::Error::from(ErrorKind::NotFound)),
        anyhow::Error::from(std::io::Error::from(ErrorKind::NotFound)).context("open"),
        anyhow::Error::from(std::io::Error::other("not a regular file")),
        anyhow::anyhow!("symlink path rejected"),
    ] {
        let error = refused(mistake);
        let error = error.downcast_ref::<ToolError>().expect("typed error");
        assert_eq!(error.kind(), "invalid_param");
        assert!(error.user_message().starts_with("--bundle /backup: "));
    }

    let disk = refused(std::io::Error::from(ErrorKind::StorageFull).into());
    assert!(disk.downcast_ref::<ToolError>().is_none());
    assert!(format!("{disk:#}").starts_with("--bundle /backup: "));
}
