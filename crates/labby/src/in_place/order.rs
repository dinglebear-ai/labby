//! What the controller tells the process that starts next.
//!
//! The file exists only between the moment the controller restarts the service
//! and the moment the new process may serve, so finding one means that an
//! update is not over.

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

pub(crate) const FILE: &str = "update-order.json";
const LONGEST: u64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Order {
    version: u8,
    pub(crate) id: String,
    /// The program that is to come up.
    pub(crate) sha256: String,
}

impl Order {
    pub(crate) fn new(sha256: String) -> Self {
        Self {
            version: 1,
            id: ulid::Ulid::new().to_string(),
            sha256,
        }
    }
}

/// Leave `order` for the owner of `root`, who may be another user than this one.
pub(crate) fn write(root: &Path, order: &Order) -> Result<()> {
    let owner = fs::symlink_metadata(root)?;
    ensure!(owner.is_dir(), "{} is not a folder", root.display());
    let mut file = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(root)?;
    file.write_all(&serde_json::to_vec(order)?)?;
    std::os::unix::fs::fchown(file.as_file(), Some(owner.uid()), Some(owner.gid()))?;
    file.as_file().sync_all()?;
    file.persist(root.join(FILE)).map_err(|error| error.error)?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

pub(crate) fn read(root: &Path) -> Result<Option<Order>> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let path = root.join(FILE);
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path);
    let file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    let metadata = file.metadata()?;
    // Neither the group nor others have any right.
    ensure!(
        metadata.is_file() && metadata.mode().trailing_zeros() >= 6 && metadata.len() <= LONGEST,
        "{} is not a private update order",
        path.display()
    );
    let mut text = String::new();
    file.take(LONGEST).read_to_string(&mut text)?;
    let order: Order = serde_json::from_str(&text).context("read the update order")?;
    ensure!(order.version == 1, "an update order of an unknown version");
    Ok(Some(order))
}

/// Take the order back, for good.
pub(crate) fn retire(root: &Path) -> Result<()> {
    match fs::remove_file(root.join(FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).context("take back the update order")
        }
        _ => Ok(fs::File::open(root)?.sync_all()?),
    }
}

/// The digest of the program that runs, which may no longer be the installed
/// one.
pub(crate) fn own_digest() -> Result<String> {
    #[cfg(target_os = "linux")]
    let program = Path::new("/proc/self/exe").to_path_buf();
    #[cfg(not(target_os = "linux"))]
    let program = std::env::current_exe()?;
    digest(&program)
}

pub(crate) fn digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(hex::encode(digest.finalize())),
            read => digest.update(&buffer[..read]),
        }
    }
}

#[cfg(test)]
mod tests;
