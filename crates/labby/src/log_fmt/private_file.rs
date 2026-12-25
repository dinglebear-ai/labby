//! Owner-only creation of the daily log files.
//!
//! `tracing-appender` opens each day's file with the process umask. Labby's log
//! holds operational detail about every caller and upstream, so the file is
//! created owner-only first and the appender then opens the existing one.

use std::io::Write;
use std::path::{Path, PathBuf};

use jiff::civil::Date;

pub(crate) const FILENAME_PREFIX: &str = "lab";
pub(crate) const FILENAME_SUFFIX: &str = "log";

/// Create the log files the appender may open at this moment.
///
/// The appender picks the UTC day itself, a moment after this runs; just before
/// midnight the next day's file is created too, so that it never makes its own.
pub(crate) fn prepare(directory: &Path) -> Date {
    let now = jiff::Timestamp::now();
    let day = now.to_zoned(jiff::tz::TimeZone::UTC).date();
    create(directory, day);
    if let Ok(soon) = now.checked_add(jiff::SignedDuration::from_secs(2)) {
        let next = soon.to_zoned(jiff::tz::TimeZone::UTC).date();
        if next != day {
            create(directory, next);
            return next;
        }
    }
    day
}

fn create(directory: &Path, day: Date) {
    let path = directory.join(format!("{FILENAME_PREFIX}.{day}.{FILENAME_SUFFIX}"));
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    // An existing file keeps the mode its operator gave it, and an unwritable
    // directory is reported by the appender itself.
    drop(options.open(path));
}

/// Writes through to the rolling appender, preparing each new day's file first.
pub(crate) struct PrivateDailyWriter<W> {
    inner: W,
    directory: PathBuf,
    prepared: Date,
}

impl<W> PrivateDailyWriter<W> {
    /// PREPARED is what [`prepare`] returned before INNER opened its file.
    pub(crate) const fn new(inner: W, directory: PathBuf, prepared: Date) -> Self {
        Self {
            inner,
            directory,
            prepared,
        }
    }
}

impl<W: Write> Write for PrivateDailyWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let soon = jiff::Timestamp::now()
            .checked_add(jiff::SignedDuration::from_secs(1))
            .unwrap_or(jiff::Timestamp::MAX);
        if soon.to_zoned(jiff::tz::TimeZone::UTC).date() != self.prepared {
            self.prepared = prepare(&self.directory);
        }
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(all(test, unix))]
mod tests {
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
}
