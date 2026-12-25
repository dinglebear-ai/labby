//! The watcher behind an `ahp-resource-watch:` channel.
//!
//! The OS's events are merged per file and sent in batches. The task here
//! owns the watcher and ends when the host drops the watch
//! (`host/state/watches.rs`).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ahp_types::commands::CreateResourceWatchParams;
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use notify::event::{CreateKind, ModifyKind, RenameMode};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use super::place::{Fence, Id, Last, ambient_id, failed, id_of};
use super::{invalid, rpc_error};
use crate::host::dispatchable::{file_uri, new_watch_uri};
use crate::host::server::Dispatcher;
use crate::host::state::{ConnId, RpcError};

/// How long changes are gathered before they are sent.
const BATCH: Duration = Duration::from_millis(100);

/// Most files in one batch, and most bytes of their paths. With more, the watched root is reported as
/// updated instead, which tells the client to look again.
const MAX_CHANGES: usize = 1000;
const MAX_CHANGED_BYTES: usize = 256 << 10;

/// Most files looked at in new directories for one batch.
const MAX_SEEN: usize = 20_000;

/// Most patterns in `includes` or `excludes`, and the longest one.
const MAX_PATTERNS: usize = 256;
const MAX_PATTERN: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Added,
    /// Moved in, perhaps over a file that was there.
    Moved,
    Updated,
    Deleted,
}

/// Changes not sent yet, by path below the root.
#[derive(Default)]
struct Pending {
    changes: BTreeMap<PathBuf, Change>,
    /// Of the paths added since the last batch.
    bytes: usize,
    /// What may be new directories. The OS says nothing of what was put in
    /// them before they were watched too.
    fresh: BTreeSet<PathBuf>,
    /// Some changes were lost or were too many.
    look_again: bool,
}

impl Pending {
    fn add(&mut self, path: PathBuf, change: Change) {
        if self.look_again {
            return;
        }
        if !self.changes.contains_key(&path) {
            self.bytes += path.as_os_str().len();
            if self.changes.len() >= MAX_CHANGES || self.bytes > MAX_CHANGED_BYTES {
                self.lost();
                return;
            }
        }
        match self.changes.entry(path) {
            Entry::Vacant(entry) => {
                entry.insert(change);
            }
            Entry::Occupied(mut entry) => match (*entry.get(), change) {
                (Change::Added | Change::Moved, Change::Updated) => {}
                // It came and went: nobody saw it.
                (Change::Added, Change::Deleted) => {
                    entry.remove();
                }
                (Change::Deleted, Change::Added | Change::Moved) => {
                    entry.insert(Change::Updated);
                }
                _ => {
                    entry.insert(change);
                }
            },
        }
    }

    fn lost(&mut self) {
        self.changes.clear();
        self.fresh.clear();
        self.look_again = true;
    }
}

/// Whether a pattern is for `path` or for a directory it is in.
fn matches(set: &GlobSet, path: &Path) -> bool {
    path.ancestors()
        .any(|part| part != Path::new("") && set.is_match(part))
}

/// What a watch reports, and the changes it has yet to send.
struct Watched {
    /// The watched directory, free of links, as the OS names it.
    real: PathBuf,
    /// Which directory that was at first.
    id: Id,
    recursive: bool,
    /// The file watched in it, when the client named a file.
    only: Option<OsString>,
    /// The path the client asked for, which its changes are named under.
    asked: PathBuf,
    /// Labby's own state, which is never reported.
    private: Option<PathBuf>,
    includes: Option<GlobSet>,
    excludes: Option<GlobSet>,
    pending: Mutex<Pending>,
    ready: Notify,
}

impl Watched {
    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The path of `path` below the root, unless it is closed or excluded.
    fn below<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        if self.private.as_ref().is_some_and(|p| path.starts_with(p)) {
            return None;
        }
        let below = path.strip_prefix(&self.real).ok()?;
        (!self
            .excludes
            .as_ref()
            .is_some_and(|set| matches(set, below)))
        .then_some(below)
    }

    /// The path below the root to report for `path`, if it is to be.
    fn reported(&self, path: &Path) -> Option<PathBuf> {
        let below = self.below(path)?;
        if let Some(only) = &self.only {
            return (below == Path::new(only)).then(PathBuf::new);
        }
        if below == Path::new("") {
            return Some(PathBuf::new());
        }
        let wanted = self.includes.as_ref().is_none_or(|set| matches(set, below));
        wanted.then(|| below.to_owned())
    }

    fn handle(&self, event: notify::Result<Event>) {
        let mut pending = self.pending();
        match event {
            Ok(event) if !event.need_rescan() => {
                for path in &event.paths {
                    let change = match event.kind {
                        EventKind::Create(_) => Change::Added,
                        // Saving a file often puts a new one in its place.
                        EventKind::Modify(ModifyKind::Name(RenameMode::To))
                            if self.only.is_none() =>
                        {
                            Change::Moved
                        }
                        EventKind::Remove(_)
                        | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => Change::Deleted,
                        // Its two halves came on their own.
                        EventKind::Modify(ModifyKind::Name(RenameMode::Both))
                        | EventKind::Access(_) => continue,
                        EventKind::Modify(ModifyKind::Name(
                            RenameMode::Any | RenameMode::Other,
                        )) if path.symlink_metadata().is_err() => Change::Deleted,
                        _ => Change::Updated,
                    };
                    let known_file = event.kind == EventKind::Create(CreateKind::File);
                    if self.recursive
                        && matches!(change, Change::Added | Change::Moved)
                        && !known_file
                        && let Some(below) = self.below(path)
                    {
                        pending.fresh.insert(below.to_owned());
                    }
                    // A directory moved away may have held files that are
                    // wanted, and nobody can tell which.
                    if self.includes.is_some()
                        && matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)))
                        && change == Change::Deleted
                        && self.below(path).is_some()
                        && self.reported(path).is_none()
                    {
                        pending.lost();
                    }
                    if let Some(path) = self.reported(path) {
                        pending.add(path, change);
                    }
                }
            }
            // The OS dropped events, or the watcher failed at some of them.
            Ok(_) | Err(_) => pending.lost(),
        }
        if pending.look_again || !pending.changes.is_empty() || !pending.fresh.is_empty() {
            self.ready.notify_one();
        }
    }

    /// Whether the watched directory is still where it was.
    fn in_place(&self) -> bool {
        ambient_id(&self.real).is_ok_and(|id| id == self.id)
    }

    /// Add what is in the new directories.
    fn look_into(&self, pending: &mut Pending) {
        let mut look: Vec<PathBuf> = std::mem::take(&mut pending.fresh)
            .into_iter()
            .map(|below| self.real.join(below))
            .filter(|path| path.symlink_metadata().is_ok_and(|meta| meta.is_dir()))
            .collect();
        let mut seen = 0;
        while let Some(dir) = look.pop() {
            // One that is gone again, or unreadable, has nothing to report.
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                seen += 1;
                if seen > MAX_SEEN {
                    pending.lost();
                }
                if pending.look_again {
                    return;
                }
                if self.below(&path).is_none() {
                    continue;
                }
                if let Some(below) = self.reported(&path)
                    && !pending.changes.contains_key(&below)
                {
                    pending.add(below, Change::Added);
                }
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    look.push(path);
                }
            }
        }
    }

    /// The changes to send now, in AHP's form, and whether they are the last.
    fn take(&self) -> (Vec<Value>, bool) {
        let mut pending = std::mem::take(&mut *self.pending());
        let one = |kind| vec![json!({"uri": file_uri(&self.asked), "type": kind})];
        if !self.in_place() {
            // It would go on to report files that are elsewhere now.
            return (one("deleted"), true);
        }
        self.look_into(&mut pending);
        if pending.look_again {
            return (one("updated"), false);
        }
        let changes = pending
            .changes
            .into_iter()
            .map(|(path, change)| {
                let path = if path == Path::new("") {
                    self.asked.clone()
                } else {
                    self.asked.join(path)
                };
                let kind = match change {
                    Change::Added | Change::Moved => "added",
                    Change::Updated => "updated",
                    Change::Deleted => "deleted",
                };
                json!({"uri": file_uri(&path), "type": kind})
            })
            .collect();
        (changes, false)
    }
}

/// `{"items": [pattern]}` as one matcher; `None` when it is left out.
fn patterns(list: Option<&Value>, what: &str) -> Result<Option<GlobSet>, RpcError> {
    let Some(list) = list.filter(|list| !list.is_null()) else {
        return Ok(None);
    };
    let bad = || invalid(format!("{what} must be {{\"items\": [pattern]}}"));
    let items = list["items"].as_array().ok_or_else(bad)?;
    if items.len() > MAX_PATTERNS {
        return Err(invalid(format!(
            "{what} has more than {MAX_PATTERNS} items"
        )));
    }
    let mut set = GlobSetBuilder::new();
    for item in items {
        let item = item.as_str().ok_or_else(bad)?;
        if item.len() > MAX_PATTERN {
            return Err(invalid(format!("{what} has too long a pattern")));
        }
        let relative = item.trim_start_matches("./").trim_end_matches('/');
        // A plain path is taken too, and may have brackets in its names.
        for pattern in [relative, &globset::escape(relative)] {
            let glob = GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .map_err(|error| invalid(format!("{what}: {error}")))?;
            set.add(glob);
        }
    }
    let set = set
        .build()
        .map_err(|error| invalid(format!("{what}: {error}")))?;
    Ok(Some(set))
}

/// Start a watch and return its channel.
pub(super) fn create(
    dispatcher: &Dispatcher,
    conn: ConnId,
    fence: &Fence,
    p: &CreateResourceWatchParams,
) -> Result<Value, RpcError> {
    let includes = patterns(p.includes.as_ref(), "includes")?;
    let excludes = patterns(p.excludes.as_ref(), "excludes")?;
    let place = fence.existing(&p.uri, Last::Follow)?;
    dispatcher.lock().watch_room(conn)?;

    // A file is watched through its directory: editors replace files, and a
    // watch on the file itself would stay with the old one.
    let fail = |error: std::io::Error| failed(&error, &p.uri);
    // As the disk spells it, which on macOS may not be how the client does.
    let found = std::fs::canonicalize(&place.path).map_err(fail)?;
    let (real, only) = match (found.parent(), found.file_name()) {
        (Some(parent), Some(name)) if !place.is_dir() => (parent.to_owned(), Some(name.to_owned())),
        _ => (found, None),
    };
    let id = match (&only, &place.meta) {
        (None, Some(meta)) => id_of(meta),
        _ => id_of(&place.dir.dir_metadata().map_err(fail)?),
    };
    let recursive = p.recursive == Some(true);
    let mode = if recursive && only.is_none() {
        RecursiveMode::Recursive
    } else {
        RecursiveMode::NonRecursive
    };
    let watched = Arc::new(Watched {
        real: real.clone(),
        id,
        recursive: mode == RecursiveMode::Recursive,
        only,
        asked: Fence::path(&p.uri)?,
        private: fence
            .private_path()
            .filter(|_| !place.grant.is_own())
            .map(Path::to_owned),
        includes,
        excludes,
        pending: Mutex::default(),
        ready: Notify::new(),
    });
    let sink = Arc::clone(&watched);
    // Links are not followed: they can lead out of the session's folder.
    let config = Config::default().with_follow_symlinks(false);
    let mut watcher = RecommendedWatcher::new(move |event| sink.handle(event), config)
        .map_err(|error| not_watched(&error, &p.uri))?;
    let mut tries = 0;
    while let Err(error) = watcher.watch(&real, mode) {
        // A directory inside can go away while it is being added.
        tries += 1;
        if tries == 3 || !is_missing(&error) || !watched.in_place() {
            return Err(not_watched(&error, &p.uri));
        }
    }
    if !watched.in_place() {
        return Err(fail(std::io::ErrorKind::NotFound.into()));
    }

    let uri = new_watch_uri();
    let mut state = json!({"root": p.uri, "recursive": recursive});
    for (key, list) in [("includes", &p.includes), ("excludes", &p.excludes)] {
        if let Some(list) = list {
            state[key] = json!({"items": list["items"]});
        }
    }
    let (stop, stopped) = oneshot::channel();
    dispatcher
        .lock()
        .add_watch(conn, uri.clone(), place.grant, state, stop)?;
    tokio::spawn(run(
        dispatcher.clone(),
        uri.clone(),
        watched,
        watcher,
        stopped,
    ));
    Ok(json!({"channel": uri}))
}

fn is_missing(error: &notify::Error) -> bool {
    match &error.kind {
        notify::ErrorKind::PathNotFound => true,
        notify::ErrorKind::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

fn not_watched(error: &notify::Error, uri: &str) -> RpcError {
    match &error.kind {
        notify::ErrorKind::PathNotFound => failed(&std::io::ErrorKind::NotFound.into(), uri),
        notify::ErrorKind::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            rpc_error(
                ahp_codes::PERMISSION_DENIED,
                format!("Labby has no access to a folder in it, so it cannot be watched: {uri}"),
            )
        }
        notify::ErrorKind::Io(error) => failed(error, uri),
        notify::ErrorKind::MaxFilesWatch => rpc_error(
            rpc_codes::INTERNAL_ERROR,
            "this machine allows no more file watches; watch a smaller folder",
        ),
        _ => rpc_error(rpc_codes::INTERNAL_ERROR, format!("could not watch: {uri}")),
    }
}

/// Send a watch's changes until it is dropped.
async fn run(
    dispatcher: Dispatcher,
    uri: String,
    watched: Arc<Watched>,
    watcher: RecommendedWatcher,
    mut stopped: oneshot::Receiver<()>,
) {
    let send = async {
        loop {
            watched.ready.notified().await;
            tokio::time::sleep(BATCH).await;
            while dispatcher.lock().watch_is_behind(&uri) {
                tokio::time::sleep(BATCH).await;
            }
            let look = Arc::clone(&watched);
            let taken = tokio::task::spawn_blocking(move || look.take()).await;
            let (changes, last) = taken.unwrap_or_default();
            let mut core = dispatcher.lock();
            if !changes.is_empty() && !core.watch_changed(&uri, &changes) {
                break;
            }
            if last {
                core.end_watch(&uri);
                break;
            }
        }
    };
    tokio::select! {
        () = send => {}
        _ = &mut stopped => {}
    }
    drop(watcher);
}
