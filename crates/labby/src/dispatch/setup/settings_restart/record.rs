use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const FILE: &str = "settings-restart.json";
const LONGEST: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dispatch::setup) enum Place {
    Dotenv,
    ConfigToml,
}

/// A changed setting, and what it was before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::dispatch::setup) struct Change {
    pub(in crate::dispatch::setup) place: Place,
    /// The variable, or the config.toml key.
    pub(in crate::dispatch::setup) name: String,
    /// `None` if it was not set.
    pub(in crate::dispatch::setup) old: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "phase")]
pub(super) enum Phase {
    Saved,
    Trying {
        /// The systemd unit that is on trial. Another `labby` leaves it alone.
        unit: String,
        /// Whether a process has started with the new values.
        started: bool,
    },
    Undone {
        why: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    version: u8,
    pub(super) id: String,
    #[serde(flatten)]
    pub(super) phase: Phase,
    pub(super) changes: Vec<Change>,
}

impl Record {
    /// What a changed setting was before: `None` if it is not among them.
    pub(super) fn old(&self, place: Place, name: &str) -> Option<Option<&Value>> {
        self.changes
            .iter()
            .find(|change| change.place == place && change.name == name)
            .map(|change| change.old.as_ref())
    }

    pub(super) fn names(&self) -> Vec<String> {
        self.changes
            .iter()
            .map(|change| change.name.clone())
            .collect()
    }

    /// Put the old values back into their files.
    pub(super) fn put_back(&self, root: &Path) -> Result<()> {
        for change in self.changes.iter().filter(|it| it.place == Place::Dotenv) {
            crate::config::env_merge::restore_key(
                &root.join(".env"),
                &change.name,
                change.old.as_ref().and_then(Value::as_str),
            )
            .with_context(|| format!("put back {}", change.name))?;
        }
        let patches: Vec<_> = self
            .changes
            .iter()
            .filter(|change| change.place == Place::ConfigToml)
            .filter_map(|change| {
                let value = super::scalar(change.old.as_ref())?;
                Some(crate::config::ConfigScalarPatch::new(&change.name, value))
            })
            .collect();
        if !patches.is_empty() {
            crate::config::patch_config_scalars(&root.join("config.toml"), &patches)?;
        }
        Ok(())
    }
}

/// Held from a look at the record until what follows from it is written, so that
/// a save, a restart, an undo and a confirmation never mix. Other programs wait
/// as well: a save can come from the command line.
pub(in crate::dispatch::setup) fn lock(
    root: &Path,
) -> Result<crate::config::host_write::HostConfigLock> {
    const LONGEST_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
    crate::config::host_write::HostConfigLock::acquire_with_timeout(&root.join(FILE), LONGEST_WAIT)
        .context("another change of the settings is under way")
}

pub(super) fn read(root: &Path) -> Result<Option<Record>> {
    let path = root.join(FILE);
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    let mut text = String::new();
    file.take(LONGEST).read_to_string(&mut text)?;
    let record: Record =
        serde_json::from_str(&text).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        record.version == 1,
        "{} is of another version",
        path.display()
    );
    Ok(Some(record))
}

pub(super) fn write(root: &Path, record: &Record) -> Result<()> {
    // Private from the start: a temporary file is made with mode 0600.
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    file.write_all(&serde_json::to_vec(record)?)?;
    file.as_file().sync_all()?;
    file.persist(root.join(FILE)).map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

pub(super) fn remove(root: &Path) -> Result<()> {
    match fs::remove_file(root.join(FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Remember what `changes` replace, before they are written. The value that
/// holds now wins over one that was saved since the last restart. Returns the
/// record from before, for [`Remembered::forget`].
pub(in crate::dispatch::setup) fn remember(
    root: &Path,
    changes: Vec<(Change, Option<Value>)>,
) -> Result<Remembered> {
    let before = read(root)?;
    let mut record = match before.clone() {
        Some(record) if record.phase == Phase::Saved => record,
        _ => Record {
            version: 1,
            id: ulid::Ulid::new().to_string(),
            phase: Phase::Saved,
            changes: Vec::new(),
        },
    };
    for (change, new) in changes {
        let known = record
            .changes
            .iter()
            .position(|it| it.place == change.place && it.name == change.name);
        match known {
            // Back to what holds: nothing waits anymore.
            Some(at) if record.changes[at].old == new => {
                record.changes.remove(at);
            }
            Some(_) => {}
            None if change.old == new => {}
            None => record.changes.push(change),
        }
    }
    if record.changes.is_empty() {
        // An earlier attempt that was undone stays to be read.
        if before.as_ref().is_some_and(|it| it.phase == Phase::Saved) {
            remove(root)?;
        }
    } else {
        write(root, &record)?;
    }
    Ok(Remembered { before })
}

pub(in crate::dispatch::setup) struct Remembered {
    before: Option<Record>,
}

impl Remembered {
    /// The change was not written after all.
    pub(in crate::dispatch::setup) fn forget(self, root: &Path) {
        let done = match &self.before {
            Some(record) => write(root, record),
            None => remove(root),
        };
        if let Err(error) = done {
            tracing::warn!(error = %format!("{error:#}"), "cannot forget a settings change");
        }
    }
}
