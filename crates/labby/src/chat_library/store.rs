//! Write what chats get to folders that never change.
//!
//! A folder's name comes from all that is in it, so the same files are written
//! once, and an agent that is running keeps its files when others come in.

use std::path::Path;

use sha2::Digest as _;

/// Directory under `$LABBY_HOME` that holds them.
pub(super) const LIBRARY_DIR: &str = "agent-library";
/// Changes when the same input would be written another way.
const FORMAT: &str = "1";

/// Names a folder after what is in it.
pub(super) struct Hash(sha2::Sha256);

impl Hash {
    pub(super) fn new(kind: &str) -> Self {
        let mut hash = Self(sha2::Sha256::new());
        hash.add(FORMAT.as_bytes());
        hash.add(kind.as_bytes());
        hash
    }

    /// Each part goes in with its length, so no two inputs read the same.
    pub(super) fn add(&mut self, part: &[u8]) {
        self.0.update((part.len() as u64).to_le_bytes());
        self.0.update(part);
    }

    pub(super) fn name(self) -> String {
        let mut name = hex::encode(self.0.finalize());
        name.truncate(32);
        name
    }
}

/// Fill a new folder and only then give it its name, so that none is ever there
/// in part. Only Labby's user can read it: a repository may be private.
pub(super) fn write_new(
    folder: &Path,
    fill: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let library = folder.parent().unwrap_or(folder);
    std::fs::create_dir_all(library)?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(library)?;
    fill(staging.path())?;
    let staged = staging.keep();
    std::fs::rename(&staged, folder).inspect_err(|_| {
        drop(std::fs::remove_dir_all(&staged));
    })
}

pub(super) fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, bytes)
}
