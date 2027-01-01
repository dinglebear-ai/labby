//! A copy of the installation's state, taken before a new version opens it.
//!
//! A new version upgrades its databases as it starts, and an older one cannot
//! read them afterwards. The copy lies beside the state, on the same file
//! system, which often shares the blocks instead of writing them twice.
//!
//! What Labby builds again by itself is left out, and so is what it cannot
//! read: it cannot change that either.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub(crate) const FOLDER: &str = crate::durable_state::UPDATE_COPY;
/// Written last: without it there is no copy.
const LIST: &str = "list.json";
const FILES: &str = "files";
const COPIERS: usize = 4;
/// How often files that change while they are copied are copied again.
const TRIES: usize = 4;
/// After this long, what was written to a file is on disk.
const SETTLED: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(crate) struct Copied {
    pub(crate) files: usize,
    pub(crate) bytes: u64,
    pub(crate) elapsed: Duration,
    /// An earlier start of the same update had made it.
    pub(crate) reused: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct List {
    version: u8,
    /// The update it was made for.
    order: String,
    /// Folders and files whose content is state.
    tops: Vec<PathBuf>,
    folders: BTreeMap<PathBuf, u32>,
    links: BTreeMap<PathBuf, PathBuf>,
    /// The copy of a file has its place in this list as its name.
    files: Vec<Copy>,
    /// What was not looked at.
    unread: BTreeSet<PathBuf>,
}

impl List {
    /// Whether the copy knows nothing about `path`: it, or a folder that holds
    /// it, could not be read. It may be readable by now.
    fn is_unread(&self, path: &Path) -> bool {
        path.ancestors().any(|place| self.unread.contains(place))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Copy {
    from: PathBuf,
    mode: u32,
    /// The file as it was when it was copied.
    stamp: Stamp,
}

/// Any change of a file changes this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    device: u64,
    inode: u64,
    bytes: u64,
    changed: (i64, i64),
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.len(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

/// Copy the state in `root` and in `extra` for the update `order`. The caller
/// owns the installation's lifecycle lock.
pub(crate) fn take(root: &Path, order: &str, extra: &[PathBuf]) -> Result<Copied> {
    let start = Instant::now();
    let folder = root.join(FOLDER);
    if let Some(list) = read(&folder)?
        && list.order == order
    {
        return Ok(Copied {
            bytes: list.files.iter().map(|file| file.stamp.bytes).sum(),
            files: list.files.len(),
            elapsed: start.elapsed(),
            reused: true,
        });
    }
    // Of an earlier update, or never finished.
    remove(&folder)?;
    let tops = each_once(root, extra)?;
    let mut list = look(root, &tops)?;
    list.order = order.to_owned();
    let bytes: u64 = list.files.iter().map(|file| file.stamp.bytes).sum();
    let free = free_bytes(root)?;
    ensure!(
        free / 10 * 9 > bytes,
        "copying the state before the update takes {} MB, and only {} MB are free in {}",
        bytes >> 20,
        free >> 20,
        root.display()
    );
    fs::DirBuilder::new().mode(0o700).create(&folder)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(folder.join(FILES))?;
    copy_files(&folder, &mut list)?;
    // On disk before the state is touched: a loss of power is no reason to
    // lose both.
    rustix::fs::syncfs(fs::File::open(&folder)?).context("write the copied state to disk")?;
    let mut end = tempfile::NamedTempFile::new_in(&folder)?;
    end.write_all(&serde_json::to_vec(&list)?)?;
    end.as_file().sync_all()?;
    end.persist(folder.join(LIST))
        .map_err(|error| error.error)?;
    fs::File::open(&folder)?.sync_all()?;
    Ok(Copied {
        files: list.files.len(),
        bytes,
        elapsed: start.elapsed(),
        reused: false,
    })
}

/// `root`, and what of `extra` lies outside it. Each place counts once, also
/// when links in its path give it several names: put back by one name, it would
/// be changed by the next.
fn each_once(root: &Path, extra: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let real = fs::canonicalize(root)?;
    let mut places: Vec<PathBuf> = extra
        .iter()
        .filter(|path| path.is_absolute())
        .map(|path| {
            // The last part may be a link that is state itself, or be missing.
            let parent = path.parent().and_then(|parent| parent.canonicalize().ok());
            match (parent, path.file_name()) {
                (Some(parent), Some(name)) => parent.join(name),
                _ => path.clone(),
            }
        })
        .collect();
    // What holds others comes before them.
    places.sort();
    let mut tops = vec![root.to_path_buf()];
    for place in places {
        let covered = |top: &PathBuf| place.starts_with(top);
        if !place.starts_with(&real) && !tops.iter().any(covered) {
            tops.push(place);
        }
    }
    Ok(tops)
}

/// Whether the new version of the update `order` has copied the state, and so
/// may have changed it.
pub(crate) fn is_taken(root: &Path, order: &str) -> Result<bool> {
    Ok(read(&root.join(FOLDER))?.is_some_and(|list| list.order == order))
}

/// Make the state again what it was when the copy for the update `order` was
/// taken. Without one, the new version never opened the state. Repeating this
/// after an interruption finishes it.
pub(crate) fn put_back(root: &Path, order: &str) -> Result<bool> {
    let folder = root.join(FOLDER);
    let Some(list) = read(&folder)?.filter(|list| list.order == order) else {
        return Ok(false);
    };
    let now = look(root, &list.tops)?;
    let kept: BTreeSet<&Path> = list.files.iter().map(|file| file.from.as_path()).collect();
    for file in now.files.iter().map(|file| &file.from) {
        if !kept.contains(file.as_path()) && !list.is_unread(file) {
            fs::remove_file(file).with_context(|| format!("remove {}", file.display()))?;
        }
    }
    for link in now.links.keys() {
        if list.links.get(link) != now.links.get(link) && !list.is_unread(link) {
            fs::remove_file(link).with_context(|| format!("remove {}", link.display()))?;
        }
    }
    // The deepest first, and only what is empty by now.
    for path in now.folders.keys().rev() {
        if !list.folders.contains_key(path) && !list.is_unread(path) {
            drop(fs::remove_dir(path));
        }
    }
    for (path, mode) in &list.folders {
        match fs::DirBuilder::new().mode(*mode).create(path) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(error).with_context(|| format!("make {}", path.display()));
            }
            _ => {}
        }
    }
    let present: BTreeMap<&Path, Stamp> = now
        .files
        .iter()
        .map(|file| (file.from.as_path(), file.stamp))
        .collect();
    // A process that still has the newer database open would write its log into
    // the file it knows. So a database with a log gets a new file in any case.
    let logged = |path: &Path| {
        let mut log = path.as_os_str().to_owned();
        log.push("-wal");
        let log = Path::new(&log);
        present.contains_key(log) || kept.contains(log)
    };
    for (at, file) in list.files.iter().enumerate() {
        if present.get(file.from.as_path()) == Some(&file.stamp) && !logged(&file.from) {
            continue;
        }
        let parent = file.from.parent().context("a file without a folder")?;
        // Reserves a name; the copy then keeps the shared blocks.
        let new = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
        fs::copy(copy_of(&folder, at), &new)
            .and_then(|_| fs::set_permissions(&new, fs::Permissions::from_mode(file.mode)))
            .with_context(|| format!("put back {}", file.from.display()))?;
        new.persist(&file.from).map_err(|error| error.error)?;
    }
    for (link, target) in &list.links {
        if now.links.get(link) != Some(target) {
            std::os::unix::fs::symlink(target, link)
                .with_context(|| format!("put back {}", link.display()))?;
        }
    }
    let folders = list.folders.keys().map(PathBuf::as_path);
    write_out(folders.chain(kept)).context("write the state to disk")?;
    Ok(true)
}

/// Have every file system that one of `paths` is on write to disk what it was
/// given. Returns how many those are.
fn write_out<'a>(paths: impl Iterator<Item = &'a Path>) -> Result<usize> {
    let mut written = BTreeSet::new();
    for path in paths {
        if written.insert(fs::symlink_metadata(path)?.dev()) {
            fs::File::open(path)
                .and_then(|open| Ok(rustix::fs::syncfs(open)?))
                .with_context(|| path.display().to_string())?;
        }
    }
    Ok(written.len())
}

fn copy_of(folder: &Path, at: usize) -> PathBuf {
    folder.join(FILES).join(at.to_string())
}

fn read(folder: &Path) -> Result<Option<List>> {
    let text = match fs::read(folder.join(LIST)) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read the copied state"),
    };
    let list: List = serde_json::from_slice(&text).context("read the list of the copied state")?;
    ensure!(list.version == 1, "a copy of the state in an unknown form");
    Ok(Some(list))
}

fn remove(folder: &Path) -> Result<()> {
    // First what makes it a copy.
    for step in [
        fs::remove_file(folder.join(LIST)),
        fs::remove_dir_all(folder),
    ] {
        match step {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("remove {}", folder.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

fn free_bytes(root: &Path) -> Result<u64> {
    let system = rustix::fs::statvfs(root)?;
    Ok(system.f_bavail.saturating_mul(system.f_frsize))
}

/// List what is in `tops`.
fn look(root: &Path, tops: &[PathBuf]) -> Result<List> {
    let mut list = List {
        version: 1,
        order: String::new(),
        tops: tops.to_vec(),
        folders: BTreeMap::new(),
        links: BTreeMap::new(),
        files: Vec::new(),
        unread: BTreeSet::new(),
    };
    for top in tops {
        look_at(root, top, &mut list)?;
    }
    Ok(list)
}

fn look_at(root: &Path, path: &Path, list: &mut List) -> Result<()> {
    if path.strip_prefix(root).is_ok_and(is_left_out) {
        return Ok(());
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("look at {}", path.display())),
    };
    let kind = metadata.file_type();
    if kind.is_symlink() {
        list.links.insert(path.to_path_buf(), fs::read_link(path)?);
    } else if kind.is_dir() {
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                list.unread.insert(path.to_path_buf());
                return Ok(());
            }
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        list.folders
            .insert(path.to_path_buf(), metadata.mode() & 0o7777);
        for entry in entries {
            look_at(root, &entry?.path(), list)?;
        }
    } else if kind.is_file() {
        if rustix::fs::access(path, rustix::fs::Access::READ_OK).is_err() {
            list.unread.insert(path.to_path_buf());
            return Ok(());
        }
        list.files.push(Copy {
            from: path.to_path_buf(),
            mode: metadata.mode() & 0o7777,
            stamp: Stamp::of(&metadata),
        });
    }
    // Sockets and the like belong to a process that runs.
    Ok(())
}

/// What this module and the locks keep in the installation's folder, and what
/// Labby builds again.
fn is_left_out(relative: &Path) -> bool {
    relative == Path::new(super::order::FILE)
        || relative.extension() == Some(OsStr::new("lock"))
        || crate::durable_state::is_recreated(relative)
}

/// Copy every file of the list. One that another process changed meanwhile, or
/// removed, is looked at again.
fn copy_files(folder: &Path, list: &mut List) -> Result<()> {
    let mut due: Vec<usize> = (0..list.files.len()).collect();
    for _ in 0..TRIES {
        copy_some(folder, &list.files, &due)?;
        due.clear();
        let mut gone = BTreeSet::new();
        for (at, file) in list.files.iter_mut().enumerate() {
            match fs::symlink_metadata(&file.from) {
                Ok(metadata) => {
                    let stamp = Stamp::of(&metadata);
                    if stamp != file.stamp {
                        file.stamp = stamp;
                        due.push(at);
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    gone.insert(at);
                }
                Err(error) => return Err(error.into()),
            }
        }
        if due.is_empty() {
            if !gone.is_empty() {
                forget(folder, list, &gone)?;
            }
            return Ok(());
        }
    }
    let busy = due.first().map(|at| list.files[*at].from.clone());
    bail!(
        "{} keeps changing; stop what writes to it and update again",
        busy.unwrap_or_default().display()
    )
}

/// Drop files that are gone, and close the gaps they leave in the numbers.
fn forget(folder: &Path, list: &mut List, gone: &BTreeSet<usize>) -> Result<()> {
    let mut to = 0;
    for from in 0..list.files.len() {
        if gone.contains(&from) {
            continue;
        }
        if from != to {
            fs::rename(copy_of(folder, from), copy_of(folder, to))?;
            list.files.swap(from, to);
        }
        to += 1;
    }
    list.files.truncate(to);
    Ok(())
}

fn copy_some(folder: &Path, files: &[Copy], due: &[usize]) -> Result<()> {
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..COPIERS {
            scope.spawn(|| {
                while let Some(at) = due.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let from = &files[*at].from;
                    match copy_one(&files[*at], &copy_of(folder, *at)) {
                        Err(error) if error.kind() != ErrorKind::NotFound => {
                            let error = anyhow::Error::new(error)
                                .context(format!("copy {}", from.display()));
                            if let Ok(mut failed) = failed.lock() {
                                failed.get_or_insert(error);
                            }
                            return;
                        }
                        _ => {}
                    }
                }
            });
        }
    });
    match failed.into_inner() {
        Ok(None) => Ok(()),
        Ok(Some(error)) => Err(error),
        Err(_) => bail!("a thread that copied the state failed"),
    }
}

/// Copy one file, sharing its blocks where the file system can. ZFS makes that
/// wait until they are on disk, which took 20 seconds on a busy one, so a file
/// that was written just now is read instead.
fn copy_one(file: &Copy, to: &Path) -> std::io::Result<()> {
    let old = SystemTime::now()
        .duration_since(fs::symlink_metadata(&file.from)?.modified()?)
        .is_ok_and(|age| age >= SETTLED);
    if old {
        return fs::copy(&file.from, to).map(drop);
    }
    let mut from = fs::File::open(&file.from)?;
    let mut to = fs::File::create(to)?;
    let mut buffer = vec![0; 256 * 1024];
    // Not `io::copy`, which would share the blocks too.
    loop {
        match from.read(&mut buffer)? {
            0 => return Ok(()),
            read => to.write_all(&buffer[..read])?,
        }
    }
}

#[cfg(test)]
mod tests;
