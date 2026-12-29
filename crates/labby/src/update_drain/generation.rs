//! Installation-owned rolling generation evidence.
//!
//! A live generation is always open (unsettled) until an exact committed
//! admission fence and all actual owner shutdown receipts have been observed.
//! A crash, legacy/missing history, or fenced-but-not-settled generation is
//! not a clean baseline. Never infer clean history from an empty live queue.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{valid_digest, valid_id};
use crate::installation::{InstallationLifecycleLock, InstallationPaths, secure_file};

pub(crate) const RECORD_FILE: &str = "rolling-generation.json";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    installation: String,
    generation: String,
    image: Option<String>,
    baseline_known: bool,
    phase: Phase,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Open,
    Fenced {
        transaction: String,
        candidate: String,
        #[serde(default)]
        maintenance: bool,
    },
    Settled {
        transaction: String,
        candidate: String,
        #[serde(default)]
        maintenance: bool,
    },
}

#[derive(Debug)]
pub(super) struct GenerationOwner {
    path: PathBuf,
    record: Record,
    uncertain: bool,
}

pub(super) struct CandidateGeneration<'a> {
    pub(super) transaction: &'a str,
    pub(super) image: &'a str,
}

impl Record {
    fn validate(&self) -> bool {
        self.version == 1
            && valid_id(&self.installation)
            && valid_id(&self.generation)
            && self.image.as_deref().is_none_or(valid_digest)
            && match &self.phase {
                Phase::Open => true,
                Phase::Fenced {
                    transaction,
                    candidate,
                    maintenance,
                }
                | Phase::Settled {
                    transaction,
                    candidate,
                    maintenance,
                } => {
                    self.baseline_known
                        && self.image.is_some()
                        && valid_id(transaction)
                        && valid_digest(candidate)
                        && (!*maintenance || self.image.as_deref() == Some(candidate.as_str()))
                }
            }
    }
}

/// A new identity is necessary, not sufficient: absence of every persisted
/// runtime artifact must also be established under the lifecycle owner.
/// External identity stores or Stash paths are not a fresh known baseline.
pub(crate) fn fresh_installation(
    paths: &InstallationPaths,
    config: &crate::config::LabConfig,
) -> bool {
    let Ok(auth) = crate::config::resolve_auth_for_config(config) else {
        return false;
    };
    if !auth.sqlite_path.starts_with(paths.root()) || !auth.key_path.starts_with(paths.root()) {
        return false;
    }
    if config.file_stash.root.is_some()
        && !crate::config::file_stash_root_path(config)
            .is_ok_and(|path| path.starts_with(paths.root()))
    {
        return false;
    }
    let Ok(entries) = fs::read_dir(paths.root()) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let Ok(kind) = entry.file_type() else {
            return false;
        };
        let name = entry.file_name();
        match name.to_str() {
            Some(
                "config.toml"
                | "config.toml.lock"
                | ".env"
                | ".env.lock"
                | "lifecycle.lock"
                | "bridge-admission.lock"
                | "bridge-store.lock"
                | "rolling-local-cli.lock",
            ) if kind.is_file() => {}
            Some("logs") if kind.is_dir() => {}
            Some("rolling-update.sock") => {
                use std::os::unix::fs::FileTypeExt as _;
                if !kind.is_socket() {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

/// An unavailable write may not leave a previously terminal receipt usable
/// while ordinary work opens. Only positively absent/nonterminal history
/// permits continuing without qualification.
pub(crate) fn definitely_unsettled(paths: &InstallationPaths) -> bool {
    match secure_file::read_private(&paths.root().join(RECORD_FILE)) {
        Err(error) if error.kind() == ErrorKind::NotFound => true,
        Ok(raw) => serde_json::from_slice::<Record>(&raw).is_ok_and(|record| {
            record.validate() && !matches!(record.phase, Phase::Settled { .. })
        }),
        _ => false,
    }
}

impl GenerationOwner {
    /// The caller already holds the installation lifecycle. A previously
    /// fenced clean receipt is invalidated before a new runtime can open.
    pub(super) fn begin(
        lifecycle: &InstallationLifecycleLock,
        installation: &str,
        fresh: bool,
        image: Option<String>,
        candidate: Option<CandidateGeneration<'_>>,
    ) -> Result<Self> {
        let paths = lifecycle.paths();
        ensure!(
            crate::installation::identity::existing_installation_id(paths)? == installation,
            "generation installation identity mismatch"
        );
        let path = paths.root().join(RECORD_FILE);
        let previous = match secure_file::read_private(&path) {
            Ok(raw) => {
                let record: Record = serde_json::from_slice(&raw)?;
                ensure!(
                    record.validate() && record.installation == installation,
                    "rolling generation record invalid"
                );
                Some(record)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        #[cfg(target_os = "linux")]
        let external_clean = if candidate.is_some() {
            super::external_local::clean(paths.root(), installation)
        } else {
            // Only a genuinely fresh baseline may initialize the first
            // clean external-owner journal. Existing missing history stays
            // unknown, including installations from an older binary.
            // The ordinary daemon may still start with an unknown source.
            // Overwrite its generation as Open/unknown below rather than
            // refuse existing behavior due to unavailable coordination.
            super::external_local::initialize(paths, installation, fresh && previous.is_none())
                .unwrap_or(false)
        };
        #[cfg(not(target_os = "linux"))]
        let external_clean = true;
        let known = external_clean
            && image.as_deref().is_some_and(valid_digest)
            && match (&previous, candidate) {
                (None, None) => fresh,
                (Some(prior), Some(next)) => match &prior.phase {
                    Phase::Settled {
                        transaction,
                        candidate,
                        maintenance: false,
                    } => {
                        transaction == next.transaction
                            && image.as_deref() == Some(next.image)
                            && (candidate == next.image
                                || prior.image.as_deref() == Some(next.image))
                    }
                    _ => false,
                },
                (Some(prior), None) => {
                    matches!(
                        prior.phase,
                        Phase::Settled {
                            maintenance: true,
                            ..
                        }
                    ) && prior.image == image
                }
                _ => false,
            };
        let record = Record {
            version: 1,
            installation: installation.to_owned(),
            generation: ulid::Ulid::new().to_string(),
            image,
            baseline_known: known,
            phase: Phase::Open,
        };
        ensure!(record.validate(), "rolling generation identity unavailable");
        secure_file::replace_journal(&path, &serde_json::to_vec(&record)?)?;
        Ok(Self {
            path,
            record,
            uncertain: false,
        })
    }

    pub(super) fn root(&self) -> &Path {
        self.path
            .parent()
            .expect("generation journal has installation parent")
    }

    #[cfg(target_os = "linux")]
    pub(super) fn external_local_clear(&self) -> bool {
        super::external_local::clean(self.root(), &self.record.installation)
    }

    pub(super) fn baseline_known(&self) -> bool {
        self.record.baseline_known && !self.uncertain
    }

    fn replace(&mut self, phase: Phase) -> Result<()> {
        let result = (|| {
            let current: Record = serde_json::from_slice(&secure_file::read_private(&self.path)?)?;
            ensure!(current == self.record, "rolling generation record changed");
            let mut next = self.record.clone();
            next.phase = phase;
            ensure!(next.validate(), "rolling generation transition invalid");
            secure_file::replace_journal(&self.path, &serde_json::to_vec(&next)?)?;
            self.record = next;
            Ok(())
        })();
        if result.is_err() {
            self.uncertain = true;
        }
        result
    }

    pub(super) fn known_image(&self) -> Option<String> {
        self.baseline_known()
            .then(|| self.record.image.clone())
            .flatten()
    }

    pub(super) fn fence(&mut self, id: &str, next: &str, running: &str) -> Result<()> {
        self.fence_kind(id, next, running, false)
    }

    pub(super) fn maintenance_fence(&mut self, id: &str, image: &str) -> Result<()> {
        self.fence_kind(id, image, image, true)
    }

    fn fence_kind(&mut self, id: &str, next: &str, running: &str, maintenance: bool) -> Result<()> {
        ensure!(
            self.baseline_known() && self.record.image.as_deref() == Some(running),
            "rolling generation baseline or image unverified"
        );
        let fence = Phase::Fenced {
            transaction: id.to_owned(),
            candidate: next.to_owned(),
            maintenance,
        };
        if self.record.phase == fence {
            let current: Record = serde_json::from_slice(&secure_file::read_private(&self.path)?)?;
            if current != self.record {
                self.uncertain = true;
                anyhow::bail!("rolling generation record changed");
            }
            return Ok(());
        }
        ensure!(
            matches!(self.record.phase, Phase::Open),
            "rolling generation not open"
        );
        self.replace(fence)
    }

    pub(super) fn reopen(&mut self) -> Result<()> {
        ensure!(
            matches!(self.record.phase, Phase::Fenced { .. }) && !self.uncertain,
            "rolling generation fence unverified"
        );
        self.replace(Phase::Open)
    }

    pub(super) fn settle(&mut self, id: &str, next: &str) -> Result<()> {
        let Phase::Fenced {
            transaction,
            candidate,
            maintenance,
        } = &self.record.phase
        else {
            anyhow::bail!("rolling generation not fenced");
        };
        ensure!(
            self.baseline_known() && transaction == id && candidate == next,
            "rolling generation fence does not match shutdown"
        );
        self.replace(Phase::Settled {
            transaction: id.to_owned(),
            candidate: next.to_owned(),
            maintenance: *maintenance,
        })
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn verify_stopped_generation(
    root: &Path,
    uid: nix::unistd::Uid,
    transaction: &str,
    old: &str,
    candidate: &str,
) -> Result<()> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    // Controller may run as root: same verified service-user-owned descriptor
    // for both identity and record, never a write or a followed link.
    let read = |name: &str| -> Result<Vec<u8>> {
        let path = root.join(name);
        let expected = fs::symlink_metadata(&path)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&path)?;
        let actual = file.metadata()?;
        ensure!(
            expected.is_file()
                && actual.is_file()
                && expected.dev() == actual.dev()
                && expected.ino() == actual.ino()
                && actual.uid() == uid.as_raw()
                && actual.mode() & 0o077 == 0
                && actual.nlink() == 1,
            "rolling generation service owner unverified"
        );
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 4096, "rolling generation receipt oversized");
        Ok(bytes)
    };
    let identity = read(crate::installation::identity::INSTALLATION_ID_FILE)?;
    let installation = std::str::from_utf8(&identity)?.trim();
    let record: Record =
        serde_json::from_slice(&read(RECORD_FILE)?).context("read stopped generation receipt")?;
    ensure!(
        record.validate()
            && record.installation == installation
            && record.image.as_deref() == Some(old)
            && record.baseline_known
            && record.phase
                == (Phase::Settled {
                    transaction: transaction.to_owned(),
                    candidate: candidate.to_owned(),
                    maintenance: false,
                }),
        "stopped generation settlement receipt unverified"
    );
    ensure!(
        super::external_local::valid_clean_bytes(
            &read(super::external_local::RECORD_FILE)?,
            installation,
        ),
        "stopped generation local CLI ownership unsettled"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
