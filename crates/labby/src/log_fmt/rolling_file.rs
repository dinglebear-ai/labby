//! Daily log files with a limit on their total size.
//!
//! A day starts in `lab.YYYY-MM-DD.log` and continues in
//! `lab.YYYY-MM-DD.N.log` each time a file reaches [`SEGMENT_BYTES`]. Whenever
//! a file is opened, the oldest ones are deleted until at most [`MAX_DAYS`]
//! days and [`MAX_TOTAL_BYTES`] remain. Several Labby processes may append to
//! the same directory.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::civil::Date;

use crate::runtime_health::{LOG_FILE_UNAVAILABLE, SubsystemHealth};

const SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_DAYS: usize = 7;

/// The day and position a log file name stands for. Names that Labby does not
/// write give `None`, so files of other programs are never touched.
pub(crate) fn parse_log_name(name: &str) -> Option<(Date, u32)> {
    let rest = name.strip_prefix("lab.")?.strip_suffix(".log")?;
    let (day, segment) = match rest.split_once('.') {
        Some((day, segment)) => (day, segment.parse::<u32>().ok().filter(|n| *n > 0)?),
        None => (rest, 0),
    };
    Some((day.parse().ok()?, segment))
}

pub(crate) fn log_name(day: Date, segment: u32) -> String {
    if segment == 0 {
        format!("lab.{day}.log")
    } else {
        format!("lab.{day}.{segment}.log")
    }
}

#[derive(Clone, Copy)]
struct Limits {
    segment_bytes: u64,
    total_bytes: u64,
    days: usize,
}

struct StoredLog {
    key: (Date, u32),
    path: PathBuf,
    bytes: u64,
}

fn stored_logs(dir: &Path) -> io::Result<Vec<StoredLog>> {
    let mut logs = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(key) = entry.file_name().to_str().and_then(parse_log_name) else {
            continue;
        };
        // Another process may delete it meanwhile. A symlink is not ours.
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_file() {
            logs.push(StoredLog {
                key,
                path: entry.path(),
                bytes: metadata.len(),
            });
        }
    }
    logs.sort_by_key(|log| log.key);
    Ok(logs)
}

fn prune(dir: &Path, current: (Date, u32), limits: Limits) -> io::Result<()> {
    let logs = stored_logs(dir)?;
    let mut days = logs.iter().map(|log| log.key.0).collect::<Vec<_>>();
    days.dedup();
    let oldest_kept = days.iter().rev().nth(limits.days - 1).copied();
    // The current file may still grow to a full segment.
    let budget = limits.total_bytes.saturating_sub(limits.segment_bytes);
    let mut total = logs.iter().map(|log| log.bytes).sum::<u64>();
    for log in logs {
        let expired = oldest_kept.is_some_and(|oldest| log.key.0 < oldest);
        if log.key == current || !(expired || total > budget) {
            continue;
        }
        match std::fs::remove_file(&log.path) {
            Ok(()) => total = total.saturating_sub(log.bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                total = total.saturating_sub(log.bytes);
            }
            Err(_) => {}
        }
    }
    Ok(())
}

struct OpenLog {
    day: Date,
    file: File,
}

impl OpenLog {
    /// Whether another file has to be opened for the next line.
    fn is_spent(&self, today: Date, limits: Limits) -> bool {
        if self.day != today {
            return true;
        }
        let Ok(metadata) = self.file.metadata() else {
            return true;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            // Another process pruned it, or an operator deleted it.
            if metadata.nlink() == 0 {
                return true;
            }
        }
        metadata.len() >= limits.segment_bytes
    }
}

/// Writer behind the file layer. Each `write` call is one whole log line.
pub(crate) struct RollingLog {
    dir: PathBuf,
    limits: Limits,
    today: fn() -> Date,
    open: Option<OpenLog>,
    /// The last write failed and may have left part of a line behind.
    failing: bool,
    warned: bool,
    warn_on_console: bool,
    health: Arc<SubsystemHealth>,
}

impl RollingLog {
    /// Open today's file in `dir`, which must exist.
    pub(crate) fn open(dir: PathBuf, warn_on_console: bool) -> io::Result<Self> {
        let mut log = Self {
            dir,
            limits: Limits {
                segment_bytes: SEGMENT_BYTES,
                total_bytes: MAX_TOTAL_BYTES,
                days: MAX_DAYS,
            },
            today: || {
                jiff::Timestamp::now()
                    .to_zoned(jiff::tz::TimeZone::UTC)
                    .date()
            },
            open: None,
            failing: false,
            warned: false,
            warn_on_console,
            health: SubsystemHealth::process(),
        };
        log.current_file()?;
        Ok(log)
    }

    fn current_file(&mut self) -> io::Result<&mut File> {
        let today = (self.today)();
        if self
            .open
            .as_ref()
            .is_none_or(|open| open.is_spent(today, self.limits))
        {
            self.open = None;
            self.open = Some(self.open_segment(today)?);
        }
        Ok(&mut self.open.as_mut().expect("opened above").file)
    }

    fn open_segment(&self, today: Date) -> io::Result<OpenLog> {
        let segment = stored_logs(&self.dir)?
            .into_iter()
            .rfind(|log| log.key.0 == today)
            .map_or(0, |last| {
                last.key.1 + u32::from(last.bytes >= self.limits.segment_bytes)
            });
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        // Owner-only when created; an existing file keeps the mode its operator
        // gave it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(self.dir.join(log_name(today, segment)))?;
        // Housekeeping never stops logging.
        drop(prune(&self.dir, (today, segment), self.limits));
        Ok(OpenLog { day: today, file })
    }

    fn write_line(&mut self, line: &[u8]) -> io::Result<()> {
        let failing = self.failing;
        let file = self.current_file()?;
        if failing {
            // End what the failed write left, so this line stays parseable.
            file.write_all(&[b"\n", line].concat())
        } else {
            file.write_all(line)
        }
    }

    #[allow(clippy::print_stderr)]
    fn record_failure(&mut self, error: &io::Error) {
        self.failing = true;
        let detail = format!(
            "log records are not being written to {}: {error}",
            self.dir.display()
        );
        // Not a tracing event: that would come back to this writer.
        if !self.warned && self.warn_on_console {
            eprintln!("Warning: {detail}");
        }
        self.warned = true;
        self.health.record_degraded(LOG_FILE_UNAVAILABLE, detail);
    }
}

impl Write for RollingLog {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        match self.write_line(line) {
            Ok(()) => {
                if self.failing {
                    self.failing = false;
                    self.health.clear_degraded(LOG_FILE_UNAVAILABLE);
                }
                Ok(line.len())
            }
            Err(error) => {
                self.record_failure(&error);
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Limits = Limits {
        segment_bytes: 100,
        total_bytes: 500,
        days: 3,
    };

    fn log_in(dir: &Path, today: fn() -> Date) -> RollingLog {
        RollingLog {
            dir: dir.to_path_buf(),
            limits: SMALL,
            today,
            open: None,
            failing: false,
            warned: false,
            warn_on_console: false,
            health: Arc::default(),
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut logs = stored_logs(dir).unwrap();
        logs.sort_by_key(|log| log.key);
        logs.iter()
            .map(|log| log.path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect()
    }

    fn christmas() -> Date {
        Date::constant(2026, 12, 25)
    }

    #[test]
    fn only_labbys_own_names_are_recognized() {
        assert_eq!(parse_log_name("lab.2026-12-25.log"), Some((christmas(), 0)));
        assert_eq!(
            parse_log_name("lab.2026-12-25.12.log"),
            Some((christmas(), 12))
        );
        for other in [
            "lab.log",
            "lab.2026-12-25.0.log",
            "lab.2026-13-25.log",
            "lab.2026-12-25.1.2.log",
            "lab.2026-12-25.log.gz",
            "labels.2026-12-25.log",
        ] {
            assert_eq!(parse_log_name(other), None, "{other}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn new_files_are_owner_only_and_existing_ones_keep_their_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let path = |dir: &tempfile::TempDir| dir.path().join(log_name(christmas(), 0));

        let created = tempfile::tempdir().unwrap();
        log_in(created.path(), christmas)
            .write_all(b"line\n")
            .unwrap();
        assert_eq!(mode(&path(&created)), 0o600);

        let kept = tempfile::tempdir().unwrap();
        std::fs::write(path(&kept), "").unwrap();
        std::fs::set_permissions(path(&kept), std::fs::Permissions::from_mode(0o640)).unwrap();
        log_in(kept.path(), christmas).write_all(b"line\n").unwrap();
        assert_eq!(mode(&path(&kept)), 0o640);
    }

    #[test]
    fn a_flood_stays_under_the_total_limit_and_keeps_the_newest_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("other.log"), [0; 1000]).unwrap();
        std::fs::write(dir.path().join("lab.2026-12-24.log"), [b'x'; 90]).unwrap();
        let mut log = log_in(dir.path(), christmas);
        for index in 0..200 {
            log.write_all(format!("{index:019}\n").as_bytes()).unwrap();
            let total = stored_logs(dir.path())
                .unwrap()
                .iter()
                .map(|log| log.bytes)
                .sum::<u64>();
            assert!(total <= SMALL.total_bytes, "{total}");
        }
        let kept = names(dir.path());
        assert_eq!(kept.last().unwrap(), "lab.2026-12-25.39.log");
        assert!(!kept.contains(&"lab.2026-12-24.log".to_owned()));
        let newest = std::fs::read_to_string(dir.path().join(kept.last().unwrap())).unwrap();
        assert!(newest.ends_with("199\n"));
        assert!(dir.path().join("other.log").exists());
    }

    #[test]
    fn old_days_are_removed_and_a_restart_continues_the_last_file() {
        let dir = tempfile::tempdir().unwrap();
        for day in ["2026-12-20", "2026-12-22", "2026-12-24"] {
            std::fs::write(dir.path().join(format!("lab.{day}.log")), "x\n").unwrap();
        }
        std::fs::write(dir.path().join("lab.2026-12-25.log"), [b'x'; 100]).unwrap();
        std::fs::write(dir.path().join("lab.2026-12-25.1.log"), "first\n").unwrap();
        log_in(dir.path(), christmas)
            .write_all(b"second\n")
            .unwrap();
        assert_eq!(
            names(dir.path()),
            [
                "lab.2026-12-22.log",
                "lab.2026-12-24.log",
                "lab.2026-12-25.log",
                "lab.2026-12-25.1.log",
            ]
        );
        let last = std::fs::read_to_string(dir.path().join("lab.2026-12-25.1.log")).unwrap();
        assert_eq!(last, "first\nsecond\n");
    }

    #[cfg(unix)]
    #[test]
    fn two_writers_share_a_directory_and_survive_each_others_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let mut idle = log_in(dir.path(), christmas);
        idle.write_all(b"idle\n").unwrap();
        let mut busy = log_in(dir.path(), christmas);
        for _ in 0..100 {
            busy.write_all(&[b'x'; 50]).unwrap();
        }
        assert!(!dir.path().join("lab.2026-12-25.log").exists());
        idle.write_all(b"after pruning\n").unwrap();
        let last = names(dir.path()).pop().unwrap();
        let last = std::fs::read_to_string(dir.path().join(last)).unwrap();
        assert!(last.contains("after pruning"));
    }

    #[test]
    fn failed_writes_are_a_degradation_until_a_line_is_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("logs");
        let mut log = log_in(&missing, christmas);
        assert!(log.write_all(b"lost\n").is_err());
        assert_eq!(log.health.degraded_codes(), [LOG_FILE_UNAVAILABLE]);
        std::fs::create_dir(&missing).unwrap();
        log.write_all(b"kept\n").unwrap();
        assert_eq!(log.health.degraded_codes(), Vec::<&str>::new());
        let text = std::fs::read_to_string(missing.join("lab.2026-12-25.log")).unwrap();
        assert_eq!(text, "\nkept\n");
    }

    /// `/dev/full` accepts opens and fails every write with `ENOSPC`.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path(), christmas);
        log.open = Some(OpenLog {
            day: christmas(),
            file: OpenOptions::new().append(true).open("/dev/full").unwrap(),
        });
        let error = log.write_all(b"lost\n").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(log.health.degraded_codes(), [LOG_FILE_UNAVAILABLE]);
    }
}
