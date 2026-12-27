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
mod tests;
