//! What a device needs beside its own settings: Labby, and a kit of Node.js
//! with the Claude and Codex adapters and programs.
//!
//! The first device of a kind has this machine download its kit, from the same
//! places and with the same checks as a device would (`scripts/device-setup.sh`
//! holds the versions). It is kept in `<root>/agent-host/device-downloads/` for
//! the next one, so a device itself needs no way to the internet. Claude's
//! license does not let anybody pass its program on in a release, so none of
//! this is ever part of one.

use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use sha2::Digest as _;

use super::ssh::{self, failed};
use super::{CHANNEL, INSTALL, INSTALL_LIMIT, LATEST, SERVICE, SETUP, VERSION, said_error};
use crate::dispatch::error::ToolError;

/// The systems a device can have, as the setup script calls them.
pub(super) const PLATFORMS: [&str; 3] = ["linux-x64", "linux-arm64", "darwin-arm64"];
/// The most kept here. What was used longest ago goes first.
const LIMIT: u64 = 2 << 30;
/// How long the newest release is taken to be the newest.
const NEWEST_FOR: Duration = Duration::from_hours(24);
/// The lines of the setup script that decide what is in a kit.
const PINS: [&str; 5] = [
    "KIT_FORMAT=",
    "NODE_VERSION=",
    "CLAUDE_ACP=",
    "CODEX_ACP=",
    "NPM_BEFORE=",
];

/// Changes with the versions a kit holds, and with nothing else.
static KIT: LazyLock<String> = LazyLock::new(|| {
    let mut digest = sha2::Sha256::new();
    for line in SETUP.lines() {
        if PINS.iter().any(|pin| line.starts_with(pin)) {
            digest.update(line);
            digest.update("\n");
        }
    }
    hex::encode(&digest.finalize()[..6])
});

/// A file to send, and its SHA-256.
#[derive(Debug)]
pub(super) struct Parcel {
    pub(super) file: File,
    pub(super) digest: String,
}

impl Parcel {
    pub(super) fn open(path: &Path) -> std::io::Result<Self> {
        let mut file = File::open(path)?;
        let mut digest = sha2::Sha256::new();
        let mut buffer = vec![0; 1 << 20];
        while let read @ 1.. = file.read(&mut buffer)? {
            digest.update(&buffer[..read]);
        }
        file.rewind()?;
        let digest = hex::encode(digest.finalize());
        Ok(Self { file, digest })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Downloads {
    directory: PathBuf,
    /// Runs the setup script here.
    pub(super) shell: PathBuf,
    /// For each file, held while it is looked up or downloaded, so it is so
    /// only once. Others need not wait for it.
    busy: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    limit: Duration,
}

impl Downloads {
    pub(super) fn open(directory: PathBuf) -> Self {
        let this = Self {
            directory,
            shell: "sh".into(),
            busy: Arc::default(),
            limit: INSTALL_LIMIT,
        };
        // An older Labby's, or of a download that was cut off. Only now is none
        // under way.
        for platform in PLATFORMS {
            for name in names(platform) {
                delete(&part_of(&this.directory.join(name)));
            }
        }
        this.tidy(LIMIT, None);
        this
    }

    /// The kit for a device of PLATFORM.
    pub(super) async fn kit(&self, platform: &str) -> Result<Parcel, ToolError> {
        let args = ["kit", platform];
        let kit = self.get(kit_name(platform), None, SETUP, &args).await?;
        kit.ok_or_else(|| {
            failed(
                "device_unsupported",
                format!("there is nothing to download for {platform}"),
            )
        })
    }

    /// The released Labby of VERSION for a device of PLATFORM, or none when
    /// there is no such release.
    pub(super) async fn labby(
        &self,
        version: &str,
        platform: &str,
    ) -> Result<Option<Parcel>, ToolError> {
        let fresh = (version == LATEST).then_some(NEWEST_FOR);
        let args = ["release", version, CHANNEL, platform];
        self.get(
            labby_name(version, CHANNEL, platform),
            fresh,
            INSTALL,
            &args,
        )
        .await
    }

    /// The file NAME, which SCRIPT makes with ARGS and its path unless it is
    /// here, whole, and no older than FRESH.
    async fn get(
        &self,
        name: String,
        fresh: Option<Duration>,
        script: &str,
        args: &[&str],
    ) -> Result<Option<Parcel>, ToolError> {
        let one = {
            let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
            busy.entry(name.clone()).or_default().clone()
        };
        let _one = one.lock().await;
        let path = self.directory.join(&name);
        let kept = path.clone();
        if let Some(parcel) = blocking(move || Ok(kept_whole(&kept, fresh))).await? {
            return Ok(Some(parcel));
        }
        let directory = self.directory.clone();
        blocking(
            move || match crate::installation::secure_file::create_private_dir(&directory) {
                Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
                _ => Ok(()),
            },
        )
        .await?;
        tracing::info!(service = SERVICE, name, "downloading what a device needs");
        let started = std::time::Instant::now();
        let (mut said, mut missing) = (None, false);
        let path_arg = path.to_string_lossy();
        let args: Vec<&str> = args.iter().copied().chain([&*path_arg]).collect();
        let done = ssh::run_here(&self.shell, script, &args, self.limit, |line| {
            missing |= line.starts_with("unreleased ");
            said = said_error(line).or(said.take());
        })
        .await;
        if done.is_err() {
            // A shell that was stopped leaves what it worked with.
            let part = part_of(&path);
            blocking(move || {
                delete(&part);
                Ok(())
            })
            .await?;
        }
        if missing {
            return Ok(None);
        }
        done.map_err(|error| said.unwrap_or(error))?;
        let this = self.clone();
        let parcel = blocking(move || {
            let parcel = Parcel::open(&path)?;
            std::fs::write(digest_of(&path), &parcel.digest)?;
            this.tidy(LIMIT, Some(&path));
            Ok(parcel)
        })
        .await?;
        tracing::info!(
            service = SERVICE,
            name,
            elapsed_ms = started.elapsed().as_millis(),
            bytes = parcel.file.metadata().map_or(0, |meta| meta.len()),
            "downloaded what a device needs"
        );
        Ok(Some(parcel))
    }

    /// Delete what this Labby has no use for, and then what was used longest
    /// ago until LIMIT holds the rest. NEW stays.
    fn tidy(&self, limit: u64, new: Option<&Path>) {
        let useful: Vec<String> = PLATFORMS.into_iter().flat_map(names).collect();
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        let mut kept = Vec::new();
        for entry in entries.flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            let name = name.to_string_lossy();
            let is_digest = name
                .strip_suffix(DIGEST)
                .is_some_and(|of| useful.iter().any(|name| name == of));
            // Another download that is under way.
            let is_part = name
                .strip_suffix(PART)
                .is_some_and(|of| useful.iter().any(|name| name == of));
            if is_part || (is_digest && path.with_extension("").exists()) {
                continue;
            }
            match entry.metadata() {
                Ok(meta) if useful.iter().any(|useful| *useful == name) => {
                    let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    kept.push((new != Some(&path), used, meta.len(), path));
                }
                _ => delete(&path),
            }
        }
        // The new one first, then the last used.
        kept.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut total = 0;
        for (index, (_, _, size, path)) in kept.iter().enumerate() {
            total += size;
            if index > 0 && total > limit {
                total -= size;
                tracing::info!(service = SERVICE, path = %path.display(), "deleted a download for devices to make room");
                delete(path);
                delete(&digest_of(path));
            }
        }
    }

    /// How much is kept here, and the most there can be.
    pub(super) fn view(&self) -> Value {
        let sizes = std::fs::read_dir(&self.directory).map_or(0, |entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .filter(std::fs::Metadata::is_file)
                .map(|meta| meta.len())
                .sum()
        });
        json!({ "bytes": sizes, "limit_bytes": LIMIT })
    }
}

const DIGEST: &str = ".sha256";
/// What the setup script works in, beside the file it makes.
const PART: &str = ".part";

fn kit_name(platform: &str) -> String {
    format!("kit-{}-{platform}", *KIT)
}

fn labby_name(version: &str, channel: &str, platform: &str) -> String {
    format!("labby-{version}-{channel}-{platform}")
}

/// The files that this Labby can use for a device of PLATFORM.
fn names(platform: &str) -> [String; 3] {
    [
        kit_name(platform),
        labby_name(VERSION, CHANNEL, platform),
        labby_name(LATEST, CHANNEL, platform),
    ]
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn digest_of(path: &Path) -> PathBuf {
    beside(path, DIGEST)
}

fn part_of(path: &Path) -> PathBuf {
    beside(path, PART)
}

/// PATH as it was downloaded, no longer than FRESH ago, or nothing.
fn kept_whole(path: &Path, fresh: Option<Duration>) -> Option<Parcel> {
    let digest = digest_of(path);
    // The digest is written once; the file's own time is that of its last use.
    let made = std::fs::metadata(&digest).ok()?.modified().ok()?;
    if fresh.is_some_and(|fresh| made.elapsed().is_ok_and(|age| age > fresh)) {
        return None;
    }
    let wanted = std::fs::read_to_string(&digest).ok()?;
    let parcel = Parcel::open(path).ok()?;
    if parcel.digest != wanted {
        tracing::warn!(service = SERVICE, path = %path.display(), "a download for devices changed on disk: it is downloaded again");
        return None;
    }
    if let Err(error) = File::options()
        .append(true)
        .open(path)
        .and_then(|file| file.set_modified(SystemTime::now()))
    {
        tracing::debug!(service = SERVICE, %error, "the last use of a download was not noted");
    }
    Some(parcel)
}

fn delete(path: &Path) {
    let deleted = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if let Err(error) = deleted
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(service = SERVICE, path = %path.display(), %error, "an old download for devices was not deleted");
    }
}

/// Files here are large, and must not hold up what else this thread runs.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, ToolError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ToolError::internal_message(error.to_string()))?
        .map_err(|error| {
            ToolError::internal_message(format!("what a device needs could not be kept: {error}"))
        })
}

#[cfg(all(test, unix))]
pub(super) mod tests;
