//! Whether another process has a Claude chat open.
//!
//! Each running Claude Code writes `<config>/sessions/<pid>.json` with the id
//! of its chat. Two that go on with one chat both write its transcript, and
//! each loses what the other wrote. The Claude adapter can refuse the second
//! one itself (`sessionWriterGuard`), but only for a client that declares
//! itself to be JetBrains AIR, which then gets other tool calls, subagents and
//! plans than the mapper reads. So the host reads the records itself, by the
//! same rules.
//!
//! The format is not documented. A record that cannot be read or tells too
//! little says nothing, and the chat then starts as it did before.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// A record older than this counts only when it names its process's start.
const STALE: Duration = Duration::from_hours(24);

/// How many parents up a process is looked for: Claude Code runs right under
/// the adapter, or under a launcher or two.
const MAX_DEPTH: usize = 16;

/// What tells one live process from another with the same id later on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Process {
    parent: u32,
    group: u32,
    /// The start time in the form Claude Code records it.
    start: String,
}

/// Where Claude Code keeps its files, given the adapter's environment.
pub(super) fn config_dir(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |name| var(name).filter(|value| !value.is_empty());
    set("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| Path::new(&home).join(".claude")))
}

/// Whether a live Claude Code that `adapter` did not start has `session` open.
/// Reads files, and runs `ps` where there is no `/proc`.
pub(crate) fn held_elsewhere(config: &Path, session: &str, adapter: Option<u32>) -> bool {
    writer(config, session, adapter).is_some()
}

/// The live writer's own status, when present.
pub(super) fn writer(config: &Path, session: &str, adapter: Option<u32>) -> Option<Value> {
    let records = records(&config.join("sessions"), session);
    if records.is_empty() {
        return None;
    }
    let processes = system::Processes::read();
    records
        .into_iter()
        .find_map(|(pid, record)| is_other(pid, &record, adapter, &processes).then_some(record))
}

/// The records of `session`, with the process each one is of.
fn records(dir: &Path, session: &str) -> Vec<(u32, Value)> {
    let Ok(files) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter_map(|file| {
            let path = file.path();
            // Never opens the key files beside the records.
            if path.extension()? != "json" {
                return None;
            }
            let pid: u32 = path.file_stem()?.to_str()?.parse().ok()?;
            let record = read(&path)?;
            (record["pid"] == pid && record["sessionId"] == session).then_some((pid, record))
        })
        .collect()
}

/// Read a record, once more if Claude Code was just writing it.
fn read(path: &Path) -> Option<Value> {
    (0..2).find_map(|_| serde_json::from_slice(&std::fs::read(path).ok()?).ok())
}

fn is_other(pid: u32, record: &Value, adapter: Option<u32>, processes: &system::Processes) -> bool {
    // Its ids are of another machine or container, so they say nothing here.
    if record["pidDomain"]
        .as_str()
        .is_some_and(|domain| system::domain().is_none_or(|own| own != domain))
    {
        return false;
    }
    let Some(process) = processes.get(pid) else {
        return false;
    };
    let current = match record["procStart"].as_str() {
        Some(start) => one_spaced(start) == process.start,
        None => is_recent(record),
    };
    current && !adapter.is_some_and(|adapter| is_under(pid, adapter, processes))
}

fn is_recent(record: &Value) -> bool {
    let seen = ["updatedAt", "statusUpdatedAt", "startedAt"]
        .iter()
        .filter_map(|key| record[key].as_u64())
        .max()
        .unwrap_or(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    now.saturating_sub(Duration::from_millis(seen)) <= STALE
}

/// Whether `adapter` started `pid`. Each adapter leads a process group of its
/// own, and what it starts is in that group or below it.
fn is_under(pid: u32, adapter: u32, processes: &system::Processes) -> bool {
    let mut next = pid;
    for _ in 0..MAX_DEPTH {
        if next == adapter {
            return true;
        }
        let Some(process) = processes.get(next) else {
            return false;
        };
        if process.group == adapter {
            return true;
        }
        next = process.parent;
    }
    false
}

fn one_spaced(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(target_os = "linux")]
mod system {
    use super::Process;

    /// The live processes, read from `/proc` as they are asked for.
    pub(super) struct Processes;

    impl Processes {
        pub(super) fn read() -> Self {
            Self
        }

        pub(super) fn get(&self, pid: u32) -> Option<Process> {
            super::from_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
        }
    }

    /// The machine and process namespace, as Claude Code writes them.
    pub(super) fn domain() -> Option<String> {
        let machine = std::fs::read_to_string("/etc/machine-id").unwrap_or_default();
        let namespace = std::fs::read_link("/proc/self/ns/pid").unwrap_or_default();
        Some(format!(
            "linux:{}:{}",
            machine.trim(),
            namespace.to_string_lossy()
        ))
    }
}

/// A line of `/proc/<pid>/stat`. A zombie has ended.
#[cfg(any(target_os = "linux", test))]
fn from_stat(stat: &str) -> Option<Process> {
    // The command's name comes first, in parentheses, and can hold any text.
    let (_, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if matches!(*fields.first()?, "Z" | "X") {
        return None;
    }
    Some(Process {
        parent: fields.get(1)?.parse().ok()?,
        group: fields.get(2)?.parse().ok()?,
        start: (*fields.get(19)?).to_owned(),
    })
}

#[cfg(all(unix, not(target_os = "linux")))]
mod system {
    use std::collections::HashMap;

    use super::Process;

    /// The live processes, as one `ps` told them.
    pub(super) struct Processes(HashMap<u32, Process>);

    impl Processes {
        pub(super) fn read() -> Self {
            let listed = std::process::Command::new("/bin/ps")
                .args(["-axo", "pid=,ppid=,pgid=,stat=,lstart="])
                .env_clear()
                .env("LC_ALL", "C")
                .env("TZ", "UTC")
                .output();
            Self(listed.map_or_else(
                |_| HashMap::new(),
                |listed| super::from_ps(&String::from_utf8_lossy(&listed.stdout)),
            ))
        }

        pub(super) fn get(&self, pid: u32) -> Option<Process> {
            self.0.get(&pid).cloned()
        }
    }

    /// The platform, as Claude Code writes it.
    pub(super) fn domain() -> Option<String> {
        cfg!(target_os = "macos").then(|| "darwin".to_owned())
    }
}

/// `ps -o pid=,ppid=,pgid=,stat=,lstart=`. A zombie has ended.
#[cfg(any(all(unix, not(target_os = "linux")), test))]
fn from_ps(listed: &str) -> std::collections::HashMap<u32, Process> {
    listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            let group = fields.next()?.parse().ok()?;
            if fields.next()?.starts_with('Z') {
                return None;
            }
            let start = fields.collect::<Vec<_>>().join(" ");
            Some((
                pid,
                Process {
                    parent,
                    group,
                    start,
                },
            ))
        })
        .collect()
}

/// Nothing here tells a process's parent, so no chat counts as open.
#[cfg(not(unix))]
mod system {
    use super::Process;

    pub(super) struct Processes;

    impl Processes {
        pub(super) fn read() -> Self {
            Self
        }

        pub(super) fn get(&self, _pid: u32) -> Option<Process> {
            None
        }
    }

    pub(super) fn domain() -> Option<String> {
        None
    }
}

#[cfg(test)]
#[path = "writers_tests.rs"]
mod tests;
