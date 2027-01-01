use std::path::Path;

use super::record::{self, Phase, Record};

/// What a starting process has to do.
#[derive(Debug, PartialEq)]
pub(super) enum Start {
    Go,
    /// The old values are back in the files, but this process was started with
    /// the new ones.
    Again(Record),
}

/// Take note that the process on trial starts, or put the old values back if
/// one has started before and ended. Call it before anything reads a setting:
/// whatever the new values break, this has to come first. Does nothing unless a
/// restart is on trial and this is the service that is.
pub fn before_start() {
    let Some(unit) = super::running::own_unit() else {
        return;
    };
    let Ok(root) = super::root() else { return };
    // Tracing is not set up yet.
    match at(&root, &unit) {
        Ok(Start::Go) => super::running::watch_trial(root, &unit),
        Ok(Start::Again(record)) => {
            eprintln!("labby: did not start with the changed settings; the old ones are back");
            again(&record);
        }
        Err(error) => eprintln!("labby: cannot check the changed settings: {error:#}"),
    }
}

pub(super) fn at(root: &Path, own_unit: &str) -> anyhow::Result<Start> {
    // The lock makes a file, which nobody needs who never changed a setting.
    if record::read(root)?.is_none() {
        return Ok(Start::Go);
    }
    let _lock = record::lock(root)?;
    let Some(mut record) = record::read(root)? else {
        return Ok(Start::Go);
    };
    match &mut record.phase {
        // Somebody else restarted Labby, and the new values hold from now on.
        Phase::Saved => record::remove(root)?,
        Phase::Trying { unit, started } if unit == own_unit => {
            if !*started {
                *started = true;
                record::write(root, &record)?;
                return Ok(Start::Go);
            }
            undo(root, &mut record, "Labby did not start with them.")?;
            return Ok(Start::Again(record));
        }
        Phase::Trying { .. } | Phase::Undone { .. } => {}
    }
    Ok(Start::Go)
}

/// Put the old values back, and say why. The caller holds the lock.
pub(super) fn undo(root: &Path, record: &mut Record, why: &str) -> anyhow::Result<()> {
    let put_back = record.put_back(root);
    // Also when that failed: another try would fail as well, forever.
    record.phase = Phase::Undone {
        why: match &put_back {
            Ok(()) => why.to_owned(),
            Err(error) => format!("{why} Some old values could not be put back: {error:#}"),
        },
    };
    record::write(root, record)?;
    put_back
}

/// Start over with the old values in the environment. In the same process, so
/// that systemd does not count another failed start.
#[cfg(unix)]
fn again(record: &Record) {
    use std::os::unix::process::CommandExt as _;

    let mut arguments = std::env::args_os();
    let mut command = std::process::Command::new("/proc/self/exe");
    if let Some(name) = arguments.next() {
        command.arg0(name);
    }
    command.args(arguments);
    for change in &record.changes {
        if change.place != super::Place::Dotenv {
            continue;
        }
        match change.old.as_ref().and_then(serde_json::Value::as_str) {
            Some(old) => command.env(&change.name, old),
            None => command.env_remove(&change.name),
        };
    }
    let error = command.exec();
    eprintln!("labby: cannot start over: {error}");
    std::process::exit(super::AGAIN.into());
}

#[cfg(not(unix))]
fn again(_: &Record) {}
