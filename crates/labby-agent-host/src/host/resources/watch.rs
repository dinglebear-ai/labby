//! The watcher behind an `ahp-resource-watch:` channel.
//!
//! The OS's events are merged per file and sent in batches. The task here
//! owns the watcher and ends when the host drops the watch
//! (`host/state/watches.rs`).

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ahp_types::commands::CreateResourceWatchParams;
use ahp_types::errors::json_rpc_error_codes as rpc_codes;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use notify::event::{ModifyKind, RenameMode};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use super::place::{Fence, Last, failed};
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

/// Most patterns in `includes` or `excludes`, and the longest one.
const MAX_PATTERNS: usize = 256;
const MAX_PATTERN: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Added,
    Updated,
    Deleted,
}

/// Changes not sent yet, by path below the root.
#[derive(Default)]
struct Pending {
    changes: BTreeMap<PathBuf, Change>,
    /// Of the paths added since the last batch.
    bytes: usize,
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
                (Change::Added, Change::Updated) => {}
                // It came and went: nobody saw it.
                (Change::Added, Change::Deleted) => {
                    entry.remove();
                }
                (Change::Deleted, Change::Added) => {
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
        self.look_again = true;
    }
}

/// What a watch reports, and the changes it has yet to send.
struct Watched {
    /// The watched directory, free of links, as the OS names it.
    real: PathBuf,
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

    /// The path below the root to report for `path`, if it is to be.
    fn reported(&self, path: &Path) -> Option<PathBuf> {
        if self.private.as_ref().is_some_and(|p| path.starts_with(p)) {
            return None;
        }
        let below = path.strip_prefix(&self.real).ok()?;
        if let Some(only) = &self.only {
            return (below == Path::new(only)).then(PathBuf::new);
        }
        if below == Path::new("") {
            return Some(PathBuf::new());
        }
        // A pattern for a directory also stands for what is in it.
        let matches = |set: &GlobSet| {
            below
                .ancestors()
                .any(|part| part != Path::new("") && set.is_match(part))
        };
        let wanted = self.includes.as_ref().is_none_or(matches)
            && !self.excludes.as_ref().is_some_and(matches);
        wanted.then(|| below.to_owned())
    }

    fn handle(&self, event: notify::Result<Event>) {
        let mut pending = self.pending();
        match event {
            Ok(event) if !event.need_rescan() => {
                let there = |path: &PathBuf| match path.symlink_metadata() {
                    Ok(_) => Change::Updated,
                    Err(_) => Change::Deleted,
                };
                for path in &event.paths {
                    let change = match event.kind {
                        EventKind::Create(_)
                        | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => Change::Added,
                        EventKind::Remove(_)
                        | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => Change::Deleted,
                        // Its two halves came on their own.
                        EventKind::Modify(ModifyKind::Name(RenameMode::Both))
                        | EventKind::Access(_) => continue,
                        EventKind::Modify(ModifyKind::Name(_)) => there(path),
                        _ => Change::Updated,
                    };
                    if let Some(path) = self.reported(path) {
                        pending.add(path, change);
                    }
                }
            }
            // The OS dropped events, or the watcher failed at some of them.
            Ok(_) | Err(_) => pending.lost(),
        }
        if pending.look_again || !pending.changes.is_empty() {
            self.ready.notify_one();
        }
    }

    /// The changes to send now, in AHP's form.
    fn take(&self) -> Vec<Value> {
        let pending = std::mem::take(&mut *self.pending());
        if pending.look_again {
            return vec![json!({"uri": file_uri(&self.asked), "type": "updated"})];
        }
        pending
            .changes
            .into_iter()
            .map(|(path, change)| {
                let path = if path == Path::new("") {
                    self.asked.clone()
                } else {
                    self.asked.join(path)
                };
                let kind = match change {
                    Change::Added => "added",
                    Change::Updated => "updated",
                    Change::Deleted => "deleted",
                };
                json!({"uri": file_uri(&path), "type": kind})
            })
            .collect()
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
        let glob = GlobBuilder::new(relative)
            .literal_separator(true)
            .build()
            .map_err(|error| invalid(format!("{what}: {error}")))?;
        set.add(glob);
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
    let (real, only) = match (&place.name, place.is_dir()) {
        (Some(name), false) => (
            place.path.parent().unwrap_or(&place.path).to_owned(),
            Some(name.clone()),
        ),
        _ => (place.path.clone(), None),
    };
    let recursive = p.recursive == Some(true);
    let mode = if recursive && only.is_none() {
        RecursiveMode::Recursive
    } else {
        RecursiveMode::NonRecursive
    };
    let watched = Arc::new(Watched {
        real: real.clone(),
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
    let watcher = RecommendedWatcher::new(move |event| sink.handle(event), config)
        .and_then(|mut watcher| watcher.watch(&real, mode).map(|()| watcher))
        .map_err(|error| not_watched(&error, &p.uri))?;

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

fn not_watched(error: &notify::Error, uri: &str) -> RpcError {
    match &error.kind {
        notify::ErrorKind::PathNotFound => failed(&std::io::ErrorKind::NotFound.into(), uri),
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
            let changes = watched.take();
            if !changes.is_empty() && !dispatcher.lock().watch_changed(&uri, &changes) {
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
