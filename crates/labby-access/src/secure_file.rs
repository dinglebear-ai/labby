//! Restrictive, non-overwriting bootstrap artifact publication.

#[cfg(not(windows))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::Path;

use sha2::{Digest as _, Sha256};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Identity of a protected installation file and its verified parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrepareFileIdentity {
    pub path: PathBuf,
    pub digest_hex: String,
    #[cfg(unix)]
    pub device: u64,
    #[cfg(unix)]
    pub inode: u64,
    #[cfg(unix)]
    pub parent_device: u64,
    #[cfg(unix)]
    pub parent_inode: u64,
    #[cfg(unix)]
    pub owner: u32,
    #[cfg(unix)]
    pub mode: u32,
    #[cfg(unix)]
    pub links: u64,
    #[cfg(windows)]
    #[serde(default)]
    pub volume: u64,
    #[cfg(windows)]
    #[serde(default)]
    pub file_id: [u8; 16],
    #[cfg(windows)]
    #[serde(default)]
    pub parent_volume: u64,
    #[cfg(windows)]
    #[serde(default)]
    pub parent_file_id: [u8; 16],
    #[cfg(windows)]
    #[serde(default)]
    pub links: u32,
}

/// Bootstrap proofs, credentials, identity files and journals are each bounded
/// to 1 MiB, including when reading a locally modified or corrupt artifact.
const MAX_ARTIFACT_BYTES: usize = 1024 * 1024;

fn validate_size(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bootstrap artifact exceeds 1 MiB",
        ))
    } else {
        Ok(())
    }
}

fn read_bounded_private(path: &Path, file: &mut File) -> io::Result<Vec<u8>> {
    // Verify the exact file type, owner, ACL and link count before reading.
    identity(path, file, &[])?;
    let mut bytes = Vec::new();
    file.take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    validate_size(&bytes)?;
    Ok(bytes)
}

#[cfg(not(windows))]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)?;
    reject_insecure_dir(path)
}

#[cfg(windows)]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let parents =
                labby_winjob::fs::AncestorGuard::for_file(&path.join(".permission-check"))?;
            return parents.verify_parent_acl();
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("directory has no parent"))?;
    create_private_dir(parent)?;
    let parents = labby_winjob::fs::AncestorGuard::for_file(path)?;
    parents.verify_parent_acl()?;
    match fs::create_dir(path) {
        Ok(()) => {}
        // A concurrent creator owns its directory; validate but never rewrite.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return create_private_dir(path);
        }
        Err(error) => return Err(error),
    }
    let directory = labby_winjob::fs::open_directory(path)?;
    labby_auth::util::harden_secret_file(path).map_err(io::Error::other)?;
    labby_winjob::fs::set_created_owner(path, &directory, true)?;
    labby_winjob::fs::verify_directory_acl(&directory)
}

#[cfg(windows)]
pub fn publish_new(path: &Path, bytes: &[u8]) -> io::Result<PrepareFileIdentity> {
    validate_size(bytes)?;
    let _parents = labby_winjob::fs::AncestorGuard::for_file(path)?;
    _parents.verify_parent_acl()?;
    let temporary = write_private_temporary(path, bytes, |file| file.sync_all())?;
    let original = labby_winjob::fs::identity(&temporary.file, false)?;
    // The shared restricted creator refuses delete sharing, so release its
    // handle before the atomic, non-overwriting Windows rename.
    let PrivateTemporary {
        file,
        path: temporary,
    } = temporary;
    drop(file);
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    let file = labby_winjob::fs::open_read(path, false)?;
    if labby_winjob::fs::identity(&file, false)? != original {
        return Err(io::Error::other("published artifact was replaced"));
    }
    identity(path, &file, bytes)
}

#[cfg(windows)]
struct PrivateTemporary {
    // Rust drops fields in declaration order: close the no-delete-sharing
    // handle before TempPath attempts cleanup, including on any early error.
    file: File,
    path: tempfile::TempPath,
}

#[cfg(windows)]
fn write_private_temporary(
    path: &Path,
    bytes: &[u8],
    finish: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<PrivateTemporary> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("artifact has no parent"))?;
    let temporary = parent.join(format!(".bootstrap-{}", uuid::Uuid::new_v4()));
    let file =
        labby_auth::util::create_restricted_secret_file(&temporary).map_err(io::Error::other)?;
    let mut temporary = PrivateTemporary {
        file,
        path: tempfile::TempPath::try_from_path(temporary)?,
    };
    labby_winjob::fs::set_created_owner(&temporary.path, &temporary.file, false)?;
    labby_winjob::fs::verify_private_acl(&temporary.file)?;
    temporary.file.write_all(bytes)?;
    finish(&temporary.file)?;
    Ok(temporary)
}

#[cfg(not(windows))]
pub fn publish_new(path: &Path, bytes: &[u8]) -> io::Result<PrepareFileIdentity> {
    publish_new_with_writer(path, bytes, |file| {
        file.write_all(bytes)?;
        file.sync_all()
    })
}

#[cfg(not(windows))]
fn publish_new_with_writer(
    path: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<PrepareFileIdentity> {
    validate_size(bytes)?;
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "output path must be absolute",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "output has no parent"))?;
    reject_insecure_dir(parent)?;
    // Publish complete bytes, never a visible empty/partial credential or ID.
    // NamedTempFile defaults to owner-only mode; no-clobber publication keeps
    // an existing destination (including a symlink) untouched.
    let mut temporary = tempfile::Builder::new()
        .prefix(".bootstrap-publication-")
        .tempfile_in(parent)?;
    write(temporary.as_file_mut())?;
    let file = temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    let identity = identity(path, &file, bytes)?;
    sync_parent(parent)?;
    Ok(identity)
}

pub fn replace_journal(path: &Path, bytes: &[u8]) -> io::Result<()> {
    validate_size(bytes)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("journal has no parent"))?;
    create_private_dir(parent)?;
    #[cfg(windows)]
    {
        let _parents = labby_winjob::fs::AncestorGuard::for_file(path)?;
        _parents.verify_parent_acl()?;
        // Refuse an unsafe existing destination; a valid journal is replaced
        // atomically, never opened with truncate or followed through a reparse.
        match labby_winjob::fs::open_read(path, false) {
            Ok(file) => {
                identity(path, &file, &[])?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let PrivateTemporary {
            file,
            path: temporary,
        } = write_private_temporary(path, bytes, |file| file.sync_all())?;
        drop(file);
        temporary.persist(path).map_err(|error| error.error)?;
        return sync_parent(parent);
    }
    #[cfg(not(windows))]
    {
        let mut temporary = tempfile::Builder::new()
            .prefix(".bootstrap-journal-")
            .tempfile_in(parent)?;
        temporary.write_all(bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        sync_parent(parent)
    }
}

pub fn verify_identity(expected: &PrepareFileIdentity) -> io::Result<()> {
    read_verified(expected).map(drop)
}

pub fn read_private(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    let _parents = labby_winjob::fs::AncestorGuard::for_file(path)?;
    #[cfg(windows)]
    _parents.verify_parent_acl()?;
    #[cfg(windows)]
    let mut file = labby_winjob::fs::open_read(path, false)?;
    #[cfg(not(windows))]
    let mut file = {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
        }
        options.open(path)?
    };
    let bytes = read_bounded_private(path, &mut file)?;
    identity(path, &file, &bytes)?;
    Ok(bytes)
}

pub fn read_verified(expected: &PrepareFileIdentity) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    let _parents = labby_winjob::fs::AncestorGuard::for_file(&expected.path)?;
    #[cfg(windows)]
    _parents.verify_parent_acl()?;
    #[cfg(windows)]
    let mut file = labby_winjob::fs::open_read(&expected.path, false)?;
    #[cfg(not(windows))]
    let mut file = {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
        }
        options.open(&expected.path)?
    };
    let bytes = read_bounded_private(&expected.path, &mut file)?;
    let actual = identity(&expected.path, &file, &bytes)?;
    if &actual != expected {
        return Err(io::Error::other("prepared file identity changed"));
    }
    Ok(bytes)
}

#[cfg(unix)]
pub fn delete_exact(expected: &PrepareFileIdentity) -> io::Result<()> {
    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::Mode;
    use nix::unistd::{UnlinkatFlags, unlinkat};
    use std::os::unix::fs::OpenOptionsExt as _;

    let parent = expected
        .path
        .parent()
        .ok_or_else(|| io::Error::other("artifact has no parent"))?;
    let name = expected
        .path
        .file_name()
        .ok_or_else(|| io::Error::other("artifact has no basename"))?;
    reject_insecure_dir(parent)?;
    let parent_file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(parent)?;
    {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = parent_file.metadata()?;
        if metadata.dev() != expected.parent_device || metadata.ino() != expected.parent_inode {
            return Err(io::Error::other(
                "prepared artifact parent identity changed",
            ));
        }
    }
    let child_fd = openat(
        &parent_file,
        name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        Mode::empty(),
    )
    .map_err(io::Error::other)?;
    let mut child = File::from(child_fd);
    let bytes = read_bounded_private(&expected.path, &mut child)?;
    let actual = identity(&expected.path, &child, &bytes)?;
    if &actual != expected {
        return Err(io::Error::other("prepared file identity changed"));
    }
    unlinkat(&parent_file, name, UnlinkatFlags::NoRemoveDir).map_err(io::Error::other)?;
    match fs::symlink_metadata(parent.join(name)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(io::Error::other("artifact path still exists after unlink")),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
pub fn delete_exact(expected: &PrepareFileIdentity) -> io::Result<()> {
    let _parents = labby_winjob::fs::AncestorGuard::for_file(&expected.path)?;
    _parents.verify_parent_acl()?;
    let mut file = labby_winjob::fs::open_read(&expected.path, true)?;
    let bytes = read_bounded_private(&expected.path, &mut file)?;
    let actual = identity(&expected.path, &file, &bytes)?;
    if &actual != expected {
        return Err(io::Error::other("prepared file identity changed"));
    }
    labby_winjob::fs::delete_on_close(&file)?;
    drop(file);
    match fs::symlink_metadata(&expected.path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(io::Error::other(
            "artifact path still exists after verified deletion",
        )),
        Err(error) => Err(error),
    }
}

#[cfg(not(any(unix, windows)))]
pub fn delete_exact(_expected: &PrepareFileIdentity) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "verified handle deletion is unavailable on this platform",
    ))
}

fn identity(path: &Path, file: &File, bytes: &[u8]) -> io::Result<PrepareFileIdentity> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("prepared artifact is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("artifact has no parent"))?;
        let parent_metadata = fs::metadata(parent)?;
        if metadata.uid() != nix::unistd::Uid::effective().as_raw()
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(io::Error::other("prepared artifact metadata is insecure"));
        }
        Ok(PrepareFileIdentity {
            path: path.to_path_buf(),
            digest_hex: hex::encode(Sha256::digest(bytes)),
            device: metadata.dev(),
            inode: metadata.ino(),
            parent_device: parent_metadata.dev(),
            parent_inode: parent_metadata.ino(),
            owner: metadata.uid(),
            mode: metadata.mode() & 0o777,
            links: metadata.nlink(),
        })
    }
    #[cfg(windows)]
    {
        let parents = labby_winjob::fs::AncestorGuard::for_file(path)?;
        let parent = parents.parent_identity()?;
        let file_identity = labby_winjob::fs::identity(file, false)?;
        labby_winjob::fs::verify_private_acl(file)?;
        Ok(PrepareFileIdentity {
            path: path.to_path_buf(),
            digest_hex: hex::encode(Sha256::digest(bytes)),
            volume: file_identity.volume,
            file_id: file_identity.id,
            parent_volume: parent.volume,
            parent_file_id: parent.id,
            links: file_identity.links,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(PrepareFileIdentity {
            path: path.to_path_buf(),
            digest_hex: hex::encode(Sha256::digest(bytes)),
        })
    }
}

#[cfg(not(windows))]
fn reject_insecure_dir(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::other("output parent is not a secure directory"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("output parent is a reparse point"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != nix::unistd::Uid::effective().as_raw() || metadata.mode() & 0o022 != 0
        {
            return Err(io::Error::other(
                "output parent is writable by another user",
            ));
        }
    }
    Ok(())
}

fn sync_parent(parent: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

#[cfg(test)]
mod tests;
