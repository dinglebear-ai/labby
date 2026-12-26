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
use cap_std::ambient_authority;
use cap_std::fs::Dir;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use notify::event::{CreateKind, ModifyKind, RenameMode};
use notify::{
    Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher as _,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use super::place::{Closed, Fence, Id, Last, ambient_id, failed, id_of, step};
use super::{invalid, rpc_error};
use crate::host::dispatchable::{file_uri, new_watch_uri};
use crate::host::server::Dispatcher;
use crate::host::state::{ConnId, RpcError};

/// How long changes are gathered before they are sent.
const BATCH: Duration = Duration::from_millis(100);

/// How often a watch looks by itself. The OS does not tell it when a directory
/// above the watched one is moved or a link to it changes.
const CHECK: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 10_000 });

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
    /// It came and went. macOS can say so of a file that is there.
    Passed,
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
    /// What a client did not ask for, but may have held what it did, moved away.
    left: BTreeSet<PathBuf>,
    /// The watched directory was deleted. Another one may be there now, and
    /// even have its inode.
    gone: bool,
    /// The watcher may have missed a directory, so a new one is needed.
    watch_again: bool,
    /// What it could not watch, if it said so.
    error: Option<notify::Error>,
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
                (Change::Added | Change::Passed, Change::Deleted) => {
                    entry.insert(Change::Passed);
                }
                (Change::Passed, Change::Updated) => {}
                (Change::Passed, _) => {
                    entry.insert(Change::Added);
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
        self.left.clear();
        self.look_again = true;
    }

    fn unwatched(&mut self) {
        self.lost();
        self.watch_again = true;
    }

    /// Leave nothing but that the watched directory went.
    fn forget(&mut self) {
        *self = Self {
            gone: self.gone,
            ..Self::default()
        };
    }
}

/// The OS's watcher, unless none could be made.
#[derive(Default)]
struct Eye {
    watcher: Option<RecommendedWatcher>,
    /// It does not see everything, so the client is told to look now and then.
    blind: bool,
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
    /// Which directory that was at first. It is not held open: the OS tells of
    /// a deleted directory only once nobody has it open.
    id: Id,
    closed: Closed,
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
        let mut wake = false;
        match event {
            Ok(event) if !event.need_rescan() => {
                let renamed = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
                if event.kind == renamed
                    && let [from, to] = event.paths.as_slice()
                    && !to.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                    && let Some(from) = self.below(from)
                {
                    // It was only a file.
                    pending.left.remove(from);
                }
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
                        )) => match path.symlink_metadata() {
                            Err(_) => Change::Deleted,
                            Ok(_) if self.only.is_none() => Change::Moved,
                            Ok(_) => Change::Updated,
                        },
                        _ => Change::Updated,
                    };
                    // The watched directory itself went: `take` looks.
                    if change == Change::Deleted && *path == self.real {
                        wake = true;
                        pending.gone |= matches!(event.kind, EventKind::Remove(_));
                    }
                    let moved = matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)));
                    let came = change != Change::Deleted
                        && (moved || change == Change::Added)
                        && event.kind != EventKind::Create(CreateKind::File);
                    if self.recursive
                        && !pending.look_again
                        && let Some(below) = self.below(path)
                    {
                        if came {
                            pending.fresh.insert(below.to_owned());
                        } else if moved && self.reported(path).is_none() {
                            pending.left.insert(below.to_owned());
                        }
                        if pending.fresh.len() + pending.left.len() > MAX_CHANGES {
                            pending.lost();
                        }
                    }
                    if let Some(path) = self.reported(path) {
                        pending.add(path, change);
                    }
                }
            }
            // The OS dropped events, or the watcher failed at some of them.
            Ok(_) => pending.unwatched(),
            Err(error) => {
                pending.unwatched();
                pending.error = Some(error);
            }
        }
        let some =
            !(pending.changes.is_empty() && pending.fresh.is_empty() && pending.left.is_empty());
        if wake || some || pending.look_again {
            self.ready.notify_one();
        }
    }

    /// A new watcher, and whether it could watch everything.
    fn watcher(self: &Arc<Self>) -> notify::Result<(RecommendedWatcher, notify::Result<()>)> {
        let sink = Arc::clone(self);
        // Links are not followed: they can lead out of the session's folder.
        // Without `CORE` it would also hear of each file that is opened.
        let config = Config::default()
            .with_follow_symlinks(false)
            .with_event_kinds(EventKindMask::CORE);
        let mut watcher = RecommendedWatcher::new(move |event| sink.handle(event), config)?;
        let mut watching = watcher.watch(&self.real, self.mode());
        let mut pending = self.pending();
        if let Some(error) = pending.error.take() {
            // It goes on with the rest when it cannot watch a directory below.
            pending.forget();
            watching = watching.and(Err(error));
        }
        drop(pending);
        Ok((watcher, watching))
    }

    const fn mode(&self) -> RecursiveMode {
        if self.recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        }
    }

    /// Whether the path the client asked for still leads to the watched
    /// directory, or to the watched file in it.
    fn in_place(&self) -> bool {
        let leads_here = match (std::fs::canonicalize(&self.asked), &self.only) {
            (Ok(found), None) => found == self.real,
            (Ok(found), Some(only)) => found == self.real.join(only),
            // A watched file may be away for a while.
            (Err(error), Some(_)) => {
                error.kind() == std::io::ErrorKind::NotFound
                    && self.asked.parent().is_some_and(Path::exists)
            }
            (Err(_), None) => false,
        };
        leads_here && ambient_id(&self.real).is_ok_and(|id| id == self.id)
    }

    /// Whether `path`, as `reported` gives it, is there now. `None` if the OS
    /// does not say.
    fn exists(&self, path: &Path) -> Option<bool> {
        let path = match &self.only {
            Some(only) => Path::new(only),
            None => path,
        };
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Some(true);
        };
        let found = self.open(parent).and_then(|dir| dir.symlink_metadata(name));
        match found {
            Ok(_) => Some(true),
            Err(error) => {
                let gone = matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) || error.raw_os_error()
                    == Some(rustix::io::Errno::LOOP.raw_os_error());
                gone.then_some(false)
            }
        }
    }

    /// What to say of `path`, now that the dust has settled.
    fn settled(&self, path: &Path, change: Change) -> Option<&'static str> {
        Some(match (change, self.exists(path)) {
            (Change::Passed | Change::Deleted, Some(true)) => "updated",
            // Nobody saw it.
            (Change::Passed, _) | (Change::Added, Some(false)) => return None,
            (Change::Moved | Change::Updated, Some(false)) | (Change::Deleted, _) => "deleted",
            (Change::Added | Change::Moved, _) => "added",
            (Change::Updated, _) => "updated",
        })
    }

    /// Open a directory below the root, through no link and nothing closed.
    fn open(&self, below: &Path) -> std::io::Result<Dir> {
        let mut dir = Dir::open_ambient_dir(&self.real, ambient_authority())?;
        if id_of(&dir.dir_metadata()?) != self.id {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        for part in below.components() {
            dir = step(&dir, part.as_ref(), self.closed)?.0;
        }
        Ok(dir)
    }

    /// Add what is in the new directories.
    fn look_into(&self, pending: &mut Pending) {
        let mut look: Vec<PathBuf> = std::mem::take(&mut pending.fresh).into_iter().collect();
        let mut seen = 0;
        while let Some(at) = look.pop() {
            let entries = self.open(&at).and_then(|dir| dir.entries());
            // One that is a file or gone again has nothing to add.
            for entry in entries.into_iter().flatten().flatten() {
                let below = at.join(entry.file_name());
                let path = self.real.join(&below);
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
                if self.reported(&path).is_some()
                    && matches!(pending.changes.get(&below), None | Some(Change::Deleted))
                {
                    pending.add(below.clone(), Change::Added);
                }
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    look.push(below);
                }
            }
        }
    }

    /// The changes to send now, in AHP's form, and whether they are the last.
    /// `check` when it is time to look without a reason.
    fn take(self: &Arc<Self>, eye: &mut Eye, check: bool) -> (Vec<Value>, bool) {
        let mut pending = std::mem::take(&mut *self.pending());
        let one = |kind| vec![json!({"uri": file_uri(&self.asked), "type": kind})];
        if let Some(watcher) = &mut eye.watcher
            && !pending.fresh.is_empty()
        {
            // Its answer comes once it watches the new directories.
            drop(watcher.configure(Config::default()));
        }
        if pending.gone || !self.in_place() {
            // It would go on to report files that are elsewhere now.
            return (one("deleted"), true);
        }
        if !pending.left.is_empty() {
            pending.lost();
        }
        self.look_into(&mut pending);
        if pending.watch_again || (check && eye.blind) {
            eye.watcher = None;
            // What the old one still said can be of files elsewhere.
            self.pending().forget();
            let watching = self.watcher().and_then(|(watcher, watching)| {
                eye.watcher = Some(watcher);
                watching
            });
            // Once: it is tried again at every check.
            if let Err(error) = &watching
                && !eye.blind
            {
                tracing::warn!(
                    surface = "agent_host",
                    action = "watch",
                    %error,
                    "a file watch stopped seeing changes; Labby looks for them itself until it works again"
                );
            }
            eye.blind = watching.is_err();
            if !self.in_place() {
                return (one("deleted"), true);
            }
            pending.look_again = true;
        }
        if pending.look_again {
            return (one("updated"), false);
        }
        let changes = pending.changes.iter().filter_map(|(path, change)| {
            let kind = self.settled(path, *change)?;
            let path = if path == Path::new("") {
                self.asked.clone()
            } else {
                self.asked.join(path)
            };
            Some(json!({"uri": file_uri(&path), "type": kind}))
        });
        (changes.collect(), false)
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
    let target = found.clone();
    let (real, only) = match (found.parent(), found.file_name()) {
        (Some(parent), Some(name)) if !place.is_dir() => (parent.to_owned(), Some(name.to_owned())),
        _ => (found, None),
    };
    let root = if only.is_some() {
        place.dir.try_clone()
    } else {
        place.open_dir()
    }
    .map_err(fail)?;
    let id = id_of(&root.dir_metadata().map_err(fail)?);
    let recursive = p.recursive == Some(true);
    let watched = Arc::new(Watched {
        real,
        id,
        closed: fence.closed(),
        recursive: recursive && only.is_none(),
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
    let (watcher, watching) = watched
        .watcher()
        .map_err(|error| not_watched(&error, &p.uri))?;
    watching.map_err(|error| not_watched(&error, &p.uri))?;
    let eye = Eye {
        watcher: Some(watcher),
        blind: false,
    };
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
        .add_watch(conn, uri.clone(), (place.grant, target), state, stop)?;
    tokio::spawn(run(dispatcher.clone(), uri.clone(), watched, eye, stopped));
    Ok(json!({"channel": uri}))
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
        _ => rpc_error(
            rpc_codes::INTERNAL_ERROR,
            format!("could not watch {uri}: {error}"),
        ),
    }
}

/// Send a watch's changes until it is dropped.
async fn run(
    dispatcher: Dispatcher,
    uri: String,
    watched: Arc<Watched>,
    mut eye: Eye,
    mut stopped: oneshot::Receiver<()>,
) {
    let send = async {
        let mut checks = tokio::time::interval_at(tokio::time::Instant::now() + CHECK, CHECK);
        checks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let check = tokio::select! {
                () = watched.ready.notified() => false,
                _ = checks.tick() => true,
            };
            tokio::time::sleep(BATCH).await;
            while dispatcher.lock().watch_is_behind(&uri) {
                tokio::time::sleep(BATCH).await;
            }
            let look = Arc::clone(&watched);
            let taken = tokio::task::spawn_blocking(move || {
                let taken = look.take(&mut eye, check);
                (eye, taken)
            });
            let taken = taken.await;
            let mut core = dispatcher.lock();
            let Ok((back, (changes, last))) = taken else {
                core.end_watch(&uri);
                break;
            };
            eye = back;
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
}

#[cfg(test)]
mod tests {
    use notify::event::{DataChange, Flag, RemoveKind};

    use super::*;

    #[test]
    fn a_watch_that_fails_says_why() {
        let error = notify::Error::generic("inotify is not there");
        let answer = not_watched(&error, "file:///tmp/work");
        assert!(
            answer.message.contains("inotify is not there"),
            "{}",
            answer.message
        );
        assert!(
            answer.message.contains("file:///tmp/work"),
            "{}",
            answer.message
        );
        let error = std::io::Error::from_raw_os_error(5);
        let answer = failed(&error, "file:///tmp/work");
        assert!(answer.message.contains("os error 5"), "{}", answer.message);
    }

    fn watched(real: &Path) -> Arc<Watched> {
        let real = real.canonicalize().unwrap();
        Arc::new(Watched {
            id: ambient_id(&real).unwrap(),
            asked: real.clone(),
            real,
            closed: Closed::default(),
            recursive: true,
            only: None,
            private: None,
            includes: None,
            excludes: None,
            pending: Mutex::default(),
            ready: Notify::new(),
        })
    }

    fn say(watched: &Watched, kind: EventKind, path: &str) {
        let path = watched.real.join(path);
        watched.handle(Ok(Event::new(kind).add_path(path)));
    }

    fn kinds(watched: &Arc<Watched>, eye: &mut Eye) -> Vec<String> {
        let (changes, _) = watched.take(eye, false);
        let kinds = changes.iter().map(|change| change["type"].as_str());
        kinds.map(|kind| kind.unwrap().to_owned()).collect()
    }

    /// macOS merges what happened to a file, so only the disk tells the end.
    #[test]
    fn merged_events_are_settled_by_what_is_on_disk() {
        let top = tempfile::tempdir().unwrap();
        std::fs::write(top.path().join("there"), "").unwrap();
        let created = EventKind::Create(CreateKind::File);
        let removed = EventKind::Remove(RemoveKind::File);
        let renamed = EventKind::Modify(ModifyKind::Name(RenameMode::Any));
        let written = EventKind::Modify(ModifyKind::Data(DataChange::Content));
        let watched = watched(top.path());
        for (events, path, expected) in [
            (&[created, removed][..], "there", Some("updated")),
            (&[created, removed, written], "there", Some("updated")),
            (&[created, removed], "gone", None),
            (&[removed, written], "there", Some("updated")),
            (&[removed, written], "gone", Some("deleted")),
            (&[written], "gone", Some("deleted")),
            (&[renamed], "there", Some("added")),
            (&[renamed, written], "there", Some("added")),
            (&[renamed], "gone", Some("deleted")),
        ] {
            for kind in events {
                say(&watched, *kind, path);
            }
            let heard = kinds(&watched, &mut Eye::default());
            assert_eq!(heard, Vec::from_iter(expected), "{events:?} {path}");
        }
    }

    /// Whether events of `watched` arrive for a file made in `folder`.
    fn sees(watched: &Arc<Watched>, eye: &mut Eye, folder: &str) -> bool {
        std::fs::write(watched.real.join(folder).join("seen"), "").unwrap();
        (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            !kinds(watched, eye).is_empty()
        })
    }

    #[test]
    fn lost_events_or_a_failed_watch_make_the_watcher_anew() {
        let top = tempfile::tempdir().unwrap();
        std::fs::create_dir(top.path().join("in")).unwrap();
        let watched = watched(top.path());
        for event in [
            Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)),
        ] {
            // One that watches nothing, as after such a failure.
            let mut eye = Eye {
                watcher: Some(RecommendedWatcher::new(|_| {}, Config::default()).unwrap()),
                blind: false,
            };
            watched.handle(event);
            assert_eq!(kinds(&watched, &mut eye), ["updated"]);
            assert!(!eye.blind);
            assert!(sees(&watched, &mut eye, "in"));
            std::fs::remove_file(top.path().join("in/seen")).unwrap();
        }
    }

    #[test]
    fn a_watch_that_does_not_see_all_keeps_saying_so() {
        let top = tempfile::tempdir().unwrap();
        let watched = watched(top.path());
        let mut eye = Eye {
            watcher: None,
            blind: true,
        };
        assert_eq!(watched.take(&mut eye, false).0.len(), 0);
        assert_eq!(watched.take(&mut eye, true).0[0]["type"], "updated");
        // It worked this time.
        assert!(!eye.blind);
        assert_eq!(watched.take(&mut eye, true).0.len(), 0);
    }

    #[test]
    fn a_link_in_place_of_a_new_folder_is_not_looked_through() {
        let top = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(top.path().join("in")).unwrap();
        std::fs::create_dir_all(top.path().join("out/sub")).unwrap();
        std::fs::write(top.path().join("out/sub/secret"), "").unwrap();
        std::os::unix::fs::symlink("../out", top.path().join("in/new")).unwrap();
        let watched = watched(&top.path().join("in"));
        for path in ["new", "new/sub"] {
            say(&watched, EventKind::Create(CreateKind::Folder), path);
        }
        let (changes, _) = watched.take(&mut Eye::default(), false);
        let told: Vec<_> = changes.iter().map(|change| &change["uri"]).collect();
        assert_eq!(told, [&json!(file_uri(&watched.real.join("new")))]);
    }
}
