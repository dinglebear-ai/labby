//! Where a file request may reach.
//!
//! A client reaches the folders of its own sessions and nothing else. A path
//! is resolved inside the folder it names with `cap-std`, which refuses any
//! link or `..` that leads out of it. The resolved path, free of links, is
//! then walked one directory handle at a time without following links, and
//! the request works on the last handle and one name. So swapping a directory
//! for a link while a request runs makes it fail, not go elsewhere.
//!
//! Labby's own state (logins, the session index, other sessions' own folders)
//! can lie inside a session's folder, for example when that is the home
//! folder. It is recognised by device and inode, not by name, so another
//! spelling on a case-insensitive disk does not get past. Linux's `/proc` is
//! closed too: it shows Labby's own environment and memory as files.

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};

use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use cap_fs_ext::{DirExt as _, MetadataExt as _};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata};

use crate::host::dispatchable::uri_path;
use crate::host::state::{Grant, RpcError, rpc_error};

/// Longest path taken, as Linux's own limit.
const MAX_PATH: usize = 4096;

/// A file's device and inode.
pub(super) type Id = (u64, u64);

pub(super) fn id_of(meta: &Metadata) -> Id {
    (meta.dev(), meta.ino())
}

/// What a request does about a link in the last part of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Last {
    /// Go where it leads.
    Follow,
    /// The link itself.
    Link,
}

/// Labby's own folder, and the folders above it.
struct Private {
    path: PathBuf,
    /// Its own first.
    above: Vec<Id>,
}

impl Private {
    fn find(folder: &Path) -> io::Result<Option<Self>> {
        let path = match std::fs::canonicalize(folder) {
            Ok(path) => path,
            // Nothing there to keep anyone from.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let above = path.ancestors().map(ambient_id).collect::<Result<_, _>>()?;
        Ok(Some(Self { path, above }))
    }
}

/// Directories nothing may enter: Labby's own, and any in `/proc`.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Closed {
    private: Option<Id>,
    proc: Option<u64>,
}

impl Closed {
    fn covers(self, id: Id) -> bool {
        self.private == Some(id) || self.proc == Some(id.0)
    }

    /// Whether the open directory `dir` is one of them.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    fn is(self, dir: &Dir, id: Id) -> io::Result<bool> {
        // `/proc` can be mounted a second time, as another device.
        #[cfg(target_os = "linux")]
        if rustix::fs::fstatfs(dir)?.f_type == rustix::fs::PROC_SUPER_MAGIC {
            return Ok(true);
        }
        Ok(self.covers(id))
    }

    /// Whether `dir` is one of them or somewhere below one. Asks the OS for
    /// the directories above the open one, so no path is trusted here.
    fn holds(self, dir: &Dir) -> io::Result<bool> {
        let mut at = id_of(&dir.dir_metadata()?);
        if self.is(dir, at)? {
            return Ok(true);
        }
        let mut up = PathBuf::new();
        loop {
            if self.covers(at) {
                return Ok(true);
            }
            up.push("..");
            let stat = rustix::fs::statat(dir, &up, rustix::fs::AtFlags::empty())?;
            // Their types differ between systems.
            #[allow(clippy::cast_sign_loss, trivial_numeric_casts)]
            let above = (stat.st_dev as u64, stat.st_ino as u64);
            if above == at {
                return Ok(false);
            }
            at = above;
        }
    }
}

pub(super) fn ambient_id(path: &Path) -> io::Result<Id> {
    let meta = std::fs::metadata(path)?;
    Ok((
        std::os::unix::fs::MetadataExt::dev(&meta),
        std::os::unix::fs::MetadataExt::ino(&meta),
    ))
}

/// The folders one request may use.
pub(super) struct Fence {
    grants: Vec<Grant>,
    private: Option<Private>,
    closed: Closed,
}

/// A place in a session's folder: an open directory and a name in it.
pub(super) struct Place {
    /// The directory, reached without following a link.
    pub(super) dir: Dir,
    /// The name in it; `None` for the session's folder itself.
    pub(super) name: Option<OsString>,
    /// What is there now, a link not followed.
    pub(super) meta: Option<Metadata>,
    /// Its absolute path, free of links.
    pub(super) path: PathBuf,
    /// The session's folder, and this place's path in it.
    pub(super) root: Dir,
    pub(super) inside: PathBuf,
    /// The session's folder and each directory down to `dir`.
    pub(super) trail: Vec<Id>,
    pub(super) grant: Grant,
    closed: Closed,
}

impl Place {
    pub(super) fn is_dir(&self) -> bool {
        self.meta.as_ref().is_some_and(Metadata::is_dir)
    }

    /// Look again at what is here, now that nothing else changes it.
    pub(super) fn refresh(&mut self) -> io::Result<()> {
        if let Some(name) = &self.name {
            self.meta = match self.dir.symlink_metadata(name) {
                Ok(meta) => Some(meta),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
        }
        Ok(())
    }

    /// Open the directory that is here.
    pub(super) fn open_dir(&self) -> io::Result<Dir> {
        match &self.name {
            None => self.dir.try_clone(),
            Some(name) => step(&self.dir, name.as_ref(), self.closed).map(|(dir, _)| dir),
        }
    }

    /// The name here, which the session's folder itself does not give.
    pub(super) fn named(&self) -> Result<&Path, RpcError> {
        self.name.as_deref().map(Path::new).ok_or_else(|| {
            rpc_error(
                ahp_codes::PERMISSION_DENIED,
                "a session's own folder cannot be moved, replaced or deleted",
            )
        })
    }
}

/// Open a directory in `dir` without following a link.
pub(super) fn step(dir: &Dir, name: &Path, closed: Closed) -> io::Result<(Dir, Id)> {
    let next = dir.open_dir_nofollow(name)?;
    let id = id_of(&next.dir_metadata()?);
    if closed.is(&next, id)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok((next, id))
}

fn denied(uri: &str) -> RpcError {
    rpc_error(
        ahp_codes::PERMISSION_DENIED,
        format!("only files in the folders of your own sessions can be used: {uri}"),
    )
}

/// An OS error as the client sees it.
pub(super) fn failed(error: &io::Error, uri: &str) -> RpcError {
    use io::ErrorKind as Kind;
    let (code, what) = match error.kind() {
        Kind::NotFound => (ahp_codes::NOT_FOUND, "not found"),
        Kind::PermissionDenied => return denied_by(uri),
        Kind::AlreadyExists => (ahp_codes::ALREADY_EXISTS, "already exists"),
        Kind::NotADirectory => (rpc_codes::INVALID_PARAMS, "not a directory"),
        Kind::IsADirectory => (rpc_codes::INVALID_PARAMS, "is a directory"),
        Kind::DirectoryNotEmpty => (rpc_codes::INVALID_PARAMS, "the directory is not empty"),
        Kind::InvalidInput | Kind::InvalidFilename => (rpc_codes::INVALID_PARAMS, "not possible"),
        Kind::CrossesDevices => (
            rpc_codes::INVALID_PARAMS,
            "on another disk; copy it and delete the original",
        ),
        Kind::StorageFull | Kind::QuotaExceeded => (rpc_codes::INTERNAL_ERROR, "the disk is full"),
        _ => {
            return rpc_error(rpc_codes::INTERNAL_ERROR, format!("{error}: {uri}"));
        }
    };
    rpc_error(code, format!("{what}: {uri}"))
}

fn denied_by(uri: &str) -> RpcError {
    rpc_error(
        ahp_codes::PERMISSION_DENIED,
        format!("no access, or a link leads out of the session's folder: {uri}"),
    )
}

impl Fence {
    pub(super) fn new(grants: Vec<Grant>, private: Option<&Path>) -> Result<Self, RpcError> {
        let private = private
            .map(Private::find)
            .transpose()
            .map_err(|error| {
                rpc_error(
                    rpc_codes::INTERNAL_ERROR,
                    format!("could not look at Labby's own folder: {error}"),
                )
            })?
            .flatten();
        let closed = Closed {
            private: private.as_ref().map(|private| private.above[0]),
            proc: cfg!(target_os = "linux")
                .then(|| ambient_id("/proc".as_ref()).ok())
                .flatten()
                .map(|(device, _)| device),
        };
        Ok(Self {
            grants,
            private,
            closed,
        })
    }

    pub(super) const fn closed(&self) -> Closed {
        self.closed
    }

    pub(super) fn private_path(&self) -> Option<&Path> {
        self.private.as_ref().map(|private| private.path.as_path())
    }

    /// Whether Labby's own state is `id` or somewhere below it.
    pub(super) fn holds_private(&self, id: Id) -> bool {
        self.private
            .as_ref()
            .is_some_and(|private| private.above.contains(&id))
    }

    /// Whether the folder of one of the owner's sessions is `id` or somewhere
    /// below it.
    pub(super) fn holds_session(&self, id: Id) -> bool {
        self.grants.iter().any(|grant| {
            std::fs::canonicalize(&grant.folder).is_ok_and(|real| {
                real.ancestors()
                    .any(|above| ambient_id(above).is_ok_and(|above| above == id))
            })
        })
    }

    /// The path a request names, if it could be one.
    pub(super) fn path(uri: &str) -> Result<PathBuf, RpcError> {
        if uri.len() > 3 * MAX_PATH {
            return Err(rpc_error(rpc_codes::INVALID_PARAMS, "the path is too long"));
        }
        let path = uri_path(uri).ok_or_else(|| {
            rpc_error(
                ahp_codes::NOT_FOUND,
                format!("this host serves only file: URIs of its own files: {uri}"),
            )
        })?;
        let bytes = path.as_os_str().as_encoded_bytes();
        if bytes.len() > MAX_PATH || bytes.contains(&0) {
            return Err(rpc_error(rpc_codes::INVALID_PARAMS, "not a valid path"));
        }
        if path.components().any(|part| part == Component::ParentDir) {
            return Err(denied(uri));
        }
        // Drops `.` and doubled slashes.
        Ok(path.components().collect())
    }

    /// The closest folder `path` is in, that folder free of links, and the
    /// rest of the path. `path` may name the folder either way.
    fn folder_of<'a>(&'a self, path: &'a Path) -> Option<(&'a Grant, PathBuf, &'a Path)> {
        self.grants
            .iter()
            .filter_map(|grant| {
                let real = if grant.is_own() {
                    // Not through a link the agent may have put in its place.
                    let parent = std::fs::canonicalize(grant.folder.parent()?).ok()?;
                    parent.join(grant.folder.file_name()?)
                } else {
                    std::fs::canonicalize(&grant.folder).ok()?
                };
                let rest = [&grant.folder, &real]
                    .into_iter()
                    .filter_map(|folder| path.strip_prefix(folder).ok())
                    .min_by_key(|rest| rest.as_os_str().len())?;
                Some((grant, real, rest))
            })
            .min_by_key(|(grant, _, rest)| (rest.as_os_str().len(), !grant.is_own()))
    }

    /// Open a session's folder. It may not be inside Labby's own state, unless
    /// Labby made it there for that session.
    fn open(&self, grant: &Grant, real: &Path) -> io::Result<Dir> {
        if grant.is_own()
            && let (Some(parent), Some(name)) = (real.parent(), real.file_name())
        {
            return Dir::open_ambient_dir(parent, ambient_authority())?.open_dir_nofollow(name);
        }
        let dir = Dir::open_ambient_dir(real, ambient_authority())?;
        if self.closed.holds(&dir)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(dir)
    }

    /// Find `path`. What is there may be missing, but not its directory.
    pub(super) fn find(&self, path: &Path, last: Last, uri: &str) -> Result<Place, RpcError> {
        let (grant, real, rest) = self.folder_of(path).ok_or_else(|| denied(uri))?;
        let fail = |error: io::Error| failed(&error, uri);
        let root = self.open(grant, &real).map_err(|_| denied(uri))?;
        let inside = resolve(&root, rest, last).map_err(|error| {
            // Say the same for all of a closed directory, there or not.
            let deepest = rest.ancestors().find_map(|part| {
                root.open_dir(if part == Path::new("") {
                    Path::new(".")
                } else {
                    part
                })
                .ok()
            });
            let closed = !grant.is_own()
                && deepest.is_some_and(|dir| self.closed.holds(&dir).unwrap_or(true));
            if closed { denied_by(uri) } else { fail(error) }
        })?;

        let mut dir = root.try_clone().map_err(fail)?;
        let mut trail = vec![id_of(&dir.dir_metadata().map_err(fail)?)];
        if let Some(parent) = inside.parent() {
            for part in parent.components() {
                let (next, id) = step(&dir, part.as_ref(), self.closed).map_err(fail)?;
                dir = next;
                trail.push(id);
            }
        }
        let name = inside.file_name().map(ToOwned::to_owned);
        let meta = match &name {
            None => Some(dir.dir_metadata().map_err(fail)?),
            Some(name) => match dir.symlink_metadata(name) {
                Ok(meta) => Some(meta),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(fail(error)),
            },
        };
        if let Some(meta) = &meta {
            // A link here either leads nowhere or was put here just now.
            let link = last == Last::Follow && meta.is_symlink();
            if link || (self.closed.covers(id_of(meta))) {
                return Err(denied_by(uri));
            }
        }
        Ok(Place {
            dir,
            name,
            meta,
            path: real.join(&inside),
            root,
            inside,
            trail,
            grant: grant.clone(),
            closed: self.closed,
        })
    }

    /// Like [`Self::find`], for something that must be there.
    pub(super) fn existing(&self, uri: &str, last: Last) -> Result<Place, RpcError> {
        let place = self.find(&Self::path(uri)?, last, uri)?;
        if place.meta.is_none() {
            return Err(failed(&io::ErrorKind::NotFound.into(), uri));
        }
        Ok(place)
    }

    /// The deepest part of `uri` that exists, and the names missing below it.
    pub(super) fn nearest(&self, uri: &str) -> Result<(Place, Vec<OsString>), RpcError> {
        let path = Self::path(uri)?;
        let mut missing = Vec::new();
        let mut at = path.as_path();
        loop {
            match self.find(at, Last::Follow, uri) {
                Ok(place) if place.meta.is_some() => {
                    missing.reverse();
                    return Ok((place, missing));
                }
                Err(error) if error.code != ahp_codes::NOT_FOUND => return Err(error),
                Ok(_) | Err(_) => {}
            }
            let (Some(name), Some(parent)) = (at.file_name(), at.parent()) else {
                return Err(denied(uri));
            };
            missing.push(name.to_owned());
            at = parent;
        }
    }
}

/// `rest` inside `root`, free of links. Its last part may be missing.
fn resolve(root: &Dir, rest: &Path, last: Last) -> io::Result<PathBuf> {
    let Some(name) = rest.file_name() else {
        return Ok(PathBuf::new());
    };
    // A pipe, socket or device is its own end, as a missing file is.
    let odd = |meta: Metadata| !(meta.is_file() || meta.is_dir() || meta.is_symlink());
    if last == Last::Follow && !root.symlink_metadata(rest).is_ok_and(odd) {
        match real(root, rest) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            found => return found,
        }
    }
    let parent = match rest.parent() {
        Some(parent) if parent != Path::new("") => real(root, parent)?,
        _ => PathBuf::new(),
    };
    Ok(parent.join(name))
}

/// The path of a file or directory in `root`, free of links.
fn real(root: &Dir, path: &Path) -> io::Result<PathBuf> {
    // On macOS `canonicalize` opens what it finds, which waits on a pipe.
    let meta = root.metadata(path)?;
    if !meta.is_file() && !meta.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    root.canonicalize(path).map(|path| plain(&path))
}

/// Only the names of a path, without a `.`.
fn plain(path: &Path) -> PathBuf {
    path.components()
        .filter(|part| matches!(part, Component::Normal(_)))
        .collect()
}
