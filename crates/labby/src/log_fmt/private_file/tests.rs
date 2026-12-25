use super::*;
use std::os::unix::fs::PermissionsExt as _;
use tracing_appender::rolling::{RollingFileAppender, Rotation};

fn modes(directory: &Path) -> Vec<(String, u32)> {
    let mut files: Vec<_> = std::fs::read_dir(directory)
        .expect("log directory")
        .map(|entry| {
            let entry = entry.expect("log entry");
            let mode = entry.metadata().expect("metadata").permissions().mode() & 0o777;
            (entry.file_name().to_string_lossy().into_owned(), mode)
        })
        .collect();
    files.sort();
    files
}

fn appender(directory: &Path) -> RollingFileAppender {
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(FILENAME_PREFIX)
        .filename_suffix(FILENAME_SUFFIX)
        .build(directory)
        .expect("appender")
}

#[test]
fn the_appender_writes_into_the_owner_only_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prepared = prepare(dir.path());
    let mut writer =
        PrivateDailyWriter::new(appender(dir.path()), dir.path().to_path_buf(), prepared);
    writer.write_all(b"record\n").expect("write");
    writer.flush().expect("flush");

    let files = modes(dir.path());
    assert!(files.iter().all(|(_, mode)| *mode == 0o600), "{files:?}");
    let written: String = files
        .iter()
        .map(|(name, _)| std::fs::read_to_string(dir.path().join(name)).expect("read"))
        .collect();
    assert_eq!(
        written, "record\n",
        "both sides must agree on the file name"
    );
}

#[test]
fn a_new_day_is_prepared_before_its_first_record() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = PrivateDailyWriter::new(
        Vec::new(),
        dir.path().to_path_buf(),
        jiff::civil::date(2020, 1, 1),
    );
    writer.write_all(b"record\n").expect("write");
    let files = modes(dir.path());
    assert!(
        !files.is_empty() && files.iter().all(|(_, mode)| *mode == 0o600),
        "{files:?}"
    );
}

#[test]
fn an_existing_file_keeps_its_mode_and_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    let day = prepare(dir.path());
    let path = dir.path().join(format!("lab.{day}.log"));
    std::fs::write(&path, "kept").expect("seed");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    create(dir.path(), day);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "kept");
    assert_eq!(
        std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777,
        0o640
    );
}
