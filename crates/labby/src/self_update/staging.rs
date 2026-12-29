//! Verified candidate staging is separate from the live installer transaction.
//! A deferred update must not change the binary a supervisor will launch.
use super::*;
use std::{io::Read as _, path::PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const STAGED_PREFIX: &str = ".labby-rolling-stage-";
const STAGED_DIRECTORY: &str = ".labby-rolling-stage";
const GENERATION_FILE: &str = "rolling-generation.json";

#[derive(Debug, Deserialize, Serialize)]
struct Generation {
    tag: String,
    channel: String,
    previous_sha256: Option<String>,
    candidate_sha256: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct StagedRelease {
    pub channel: UpdateChannel,
    pub version: String,
    pub candidate: PathBuf,
    pub sha256: String,
    pub previous_sha256: Option<String>,
    pub installed: bool,
    pub deferred: bool,
    pub reason: &'static str,
}

fn digest(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        bail!("Update candidate or installed binary is not a regular file");
    }
    digest_reader(fs::File::open(path)?)
}

pub(crate) fn digest_reader(mut reader: impl std::io::Read) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = [0; 64 * 1024];
    loop {
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(crate) async fn digest_async(path: PathBuf) -> Result<String> {
    tokio::task::spawn_blocking(move || digest(&path)).await?
}

fn read_small_private_file(path: &Path) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 4096 {
        bail!("Invalid staged update metadata");
    }
    let mut contents = Vec::new();
    fs::File::open(path)?
        .take(4097)
        .read_to_end(&mut contents)?;
    if contents.len() > 4096 {
        bail!("Staged update metadata exceeded its size limit");
    }
    Ok(contents)
}

fn verified_receipt(stage: &Path, tag: &str) -> Result<String> {
    let candidate = stage.join("labby");
    let receipt = String::from_utf8(read_small_private_file(
        &stage.join(".labby-install/receipt"),
    )?)?;
    let field = |name: &str| {
        let mut matches = receipt.lines().filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key == name).then_some(value)
        });
        let value = matches.next()?;
        matches.next().is_none().then_some(value)
    };
    let sha256 = digest(&candidate)?;
    let archive =
        field("artifact_sha256").context("Staged release receipt has no artifact identity")?;
    if field("format") != Some("1")
        || field("source") != Some("release")
        || field("requested_version") != Some(tag)
        || field("resolved_version") != Some(tag)
        || field("sha256") != Some(sha256.as_str())
        || archive.len() != 64
        || !archive
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || digest(
            &stage
                .join(".labby-install/artifacts")
                .join(archive)
                .join("labby"),
        )? != sha256
    {
        bail!("Staged candidate does not match its verified release receipt");
    }
    Ok(sha256)
}

async fn verified_receipt_async(stage: PathBuf, tag: String) -> Result<String> {
    tokio::task::spawn_blocking(move || verified_receipt(&stage, &tag)).await?
}

async fn installed_version_bounded(path: &Path) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(path)
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() || output.stdout.len() > 4096 {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?.trim();
    version(text).ok()?;
    Some(text.strip_prefix("labby ").unwrap_or(text).to_owned())
}

/// A private disposable installation directory permits the canonical installer
/// to verify and exercise the candidate, without replacing the running
/// installation's pathname or its receipts. No setup or local-source fallback.
async fn stage_with_catalog(
    directory: &Path,
    requested: &str,
    named: Option<UpdateChannel>,
    only_newer: bool,
    catalog: impl Future<Output = Result<Vec<Release>>>,
    install: impl AsyncFnOnce(&Path, &str, fs::File, UpdateChannel) -> Result<()>,
) -> Result<Option<StagedRelease>> {
    fs::create_dir_all(directory)?;
    let update_lock = acquire_update_lock(directory)?;
    validate_requested_release(requested, requested_channel(directory, named)?)?;
    let releases = catalog.await?;
    let _transaction = acquire_installer_transaction(directory)?;
    match fs::symlink_metadata(directory.join(".labby-install/rolling-update-pending")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => bail!("An unfinished rolling update requires operator recovery before another stage"),
    }
    let channel = requested_channel(directory, named)?;
    validate_requested_release(requested, channel)?;
    // Never mutate or recover the live installation just to prepare a release.
    if directory
        .join(".labby-install/activation-journal")
        .try_exists()?
    {
        bail!("An interrupted installation requires operator recovery before staging an update");
    }
    let binary = directory.join("labby");
    let previous_sha256 = if binary.try_exists()? {
        Some(digest_async(binary.clone()).await?)
    } else {
        None
    };
    let previous = if previous_sha256.is_some() {
        installed_version_bounded(&binary).await
    } else {
        None
    };
    let asset = host_release_asset()?;
    let tag = if only_newer {
        let current = version(
            previous
                .as_deref()
                .context("Cannot read installed Labby version")?,
        )?;
        let Some(tag) = select_release_for_asset(&releases, Some(current), channel, asset) else {
            return Ok(None);
        };
        tag.to_owned()
    } else if requested == "latest" {
        latest_requested(&releases, previous.as_deref(), named, channel, asset)?.to_owned()
    } else {
        find_requested_release(&releases, requested, channel, asset)?.to_owned()
    };

    let retained = directory.join(STAGED_DIRECTORY);
    let sha256 = match fs::symlink_metadata(&retained) {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                bail!("Previously staged update path is not a private staging directory");
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if metadata.uid() != nix::unistd::Uid::effective().as_raw()
                    || metadata.mode() & 0o077 != 0
                {
                    bail!("Previously staged update directory is not private");
                }
            }
            let generation: Generation =
                serde_json::from_slice(&read_small_private_file(&retained.join(GENERATION_FILE))?)?;
            let sha256 = verified_receipt_async(retained.clone(), tag.clone()).await?;
            if generation.tag != tag
                || generation.channel != channel.as_str()
                || generation.previous_sha256 != previous_sha256
                || generation.candidate_sha256 != sha256
            {
                bail!(
                    "Previously staged update differs from the requested release or current installation; remove the retained staging directory explicitly before staging another"
                );
            }
            sha256
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = tempfile::Builder::new();
            builder.prefix(STAGED_PREFIX);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                builder.permissions(fs::Permissions::from_mode(0o700));
            }
            let stage = builder.tempdir_in(directory)?;
            install(stage.path(), &tag, update_lock.try_clone()?, channel).await?;
            let sha256 = verified_receipt_async(stage.path().to_path_buf(), tag.clone()).await?;
            fs::write(
                stage.path().join(GENERATION_FILE),
                serde_json::to_vec(&Generation {
                    tag: tag.clone(),
                    channel: channel.as_str().to_owned(),
                    previous_sha256: previous_sha256.clone(),
                    candidate_sha256: sha256.clone(),
                })?,
            )?;
            // One retained private candidate. Never overwrite the installed binary
            // or another operator's already verified staging directory.
            fs::File::open(stage.path().join(GENERATION_FILE))?.sync_all()?;
            #[cfg(unix)]
            fs::File::open(stage.path())?.sync_all()?;
            fs::rename(stage.path(), &retained)?;
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            sha256
        }
        Err(error) => return Err(error.into()),
    };
    let candidate = retained.join("labby");
    Ok(Some(StagedRelease {
        channel,
        version: tag,
        candidate,
        sha256,
        previous_sha256,
        installed: false,
        deferred: true,
        reason: "Live activation requires verified work quiescence, durable-state compatibility and recovery evidence; no live binary was changed",
    }))
}

async fn install_candidate(
    directory: &Path,
    tag: &str,
    lock: fs::File,
    channel: UpdateChannel,
) -> Result<()> {
    let script_dir = tempfile::tempdir()?;
    let script = script_dir.path().join("install.sh");
    fs::write(&script, INSTALL_SCRIPT)?;
    install_release(&script, tag, directory, lock, channel).await
}

/// Recheck a staged candidate under the caller's live installation transaction
/// lock before replacing any executable. Never trust an arbitrary candidate path.
pub(crate) async fn revalidate(directory: &Path, stage: &StagedRelease) -> Result<()> {
    let retained = directory.join(STAGED_DIRECTORY);
    if stage.candidate != retained.join("labby") {
        bail!("Unexpected staging path");
    }
    let metadata = fs::symlink_metadata(&retained)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("Staged update path is not a private directory");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != nix::unistd::Uid::effective().as_raw() || metadata.mode() & 0o077 != 0
        {
            bail!("Staged update directory is not private");
        }
    }
    let generation: Generation =
        serde_json::from_slice(&read_small_private_file(&retained.join(GENERATION_FILE))?)?;
    let candidate_sha256 = verified_receipt_async(retained, stage.version.clone()).await?;
    let previous_sha256 = digest_async(directory.join("labby")).await?;
    if generation.tag != stage.version
        || generation.channel != stage.channel.as_str()
        || generation.candidate_sha256 != stage.sha256
        || candidate_sha256 != stage.sha256
        || generation.previous_sha256.as_deref() != Some(previous_sha256.as_str())
        || stage.previous_sha256.as_deref() != Some(previous_sha256.as_str())
    {
        bail!(
            "Staged update no longer matches the exact prior installation and verified candidate"
        );
    }
    Ok(())
}

pub(crate) async fn requested(
    directory: &Path,
    tag: &str,
    channel: Option<UpdateChannel>,
) -> Result<StagedRelease> {
    stage_with_catalog(
        directory,
        tag,
        channel,
        false,
        fetch_releases(),
        install_candidate,
    )
    .await?
    .context("No requested release candidate was staged")
}

#[cfg(unix)]
pub(crate) async fn automatic_probe(binary: &Path) -> Result<Value> {
    let directory = install_directory(binary)?;
    match stage_with_catalog(
        directory,
        "latest",
        None,
        true,
        fetch_releases(),
        install_candidate,
    )
    .await?
    {
        Some(stage) => Ok(json!({
            "installed": false, "deferred": true, "version": stage.version,
            "sha256": stage.sha256, "reason": stage.reason,
            "candidate": stage.candidate,
        })),
        None => {
            Ok(json!({"installed": false, "reason": "No newer selected-channel Labby release"}))
        }
    }
}

#[cfg(test)]
mod tests;
