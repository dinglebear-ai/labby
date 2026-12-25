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
mod tests;
