//! The files and folders that an "@" in a message can name.
//!
//! The names below a folder come from `git`, which knows what is ignored, or
//! else from a walk that has limits. They are kept for a few seconds, since a
//! client asks again with each letter. A name is only a hint: each one that is
//! shown is looked up through the [`Fence`] first, so it is there, and not behind
//! a link that leads out of the folder.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cap_std::fs::Dir;
use tokio::sync::{Semaphore, watch};

use super::Files;
use super::changesets::git::{self, Failure};
use super::changesets::{FOLDER_PATIENCE, patiently};
use super::place::{Closed, Fence, Last, Place, step};
use crate::host::dispatchable::file_uri;
use crate::host::mentions::is_unseen;
use crate::host::state::{ConnId, Grant};

/// Most bytes of names below one folder. Half a million files have about that.
const MOST_BYTES: u64 = 32 << 20;

/// Most names of a walk, and how long it goes on.
const MOST_WALKED: usize = 100_000;
const WALK: Duration = Duration::from_secs(5);

/// Most repositories inside a folder that are listed too.
const MOST_NESTED: usize = 32;

/// How long the lists of those may take together.
const NESTED: Duration = Duration::from_secs(20);

/// How long a list counts as new. A slow one counts ten times as long as it took.
const FRESH: Duration = Duration::from_secs(3);

/// How long a client waits for a first list, and for a newer one than there is.
/// The list goes on without it, so the next letter finds it.
const FIRST_WAIT: Duration = Duration::from_secs(2);
const NEXT_WAIT: Duration = Duration::from_millis(150);

/// Lists that are kept, their bytes together, and how long unused ones stay.
const MOST_KEPT: usize = 16;
const MOST_KEPT_BYTES: usize = 64 << 20;
const UNUSED: Duration = Duration::from_mins(10);

/// How many of the best names are looked up for each one asked for: the others
/// can be gone.
const SPARE: usize = 4;

/// Lists made at once, and searches at once, for the whole host. A list gives up
/// on a disk that hangs, and a search asks none: a few such disks would else take
/// the places from every other folder.
static LISTS: Semaphore = Semaphore::const_new(2);
static SEARCHES: Semaphore = Semaphore::const_new(4);

/// A file or folder that a message can name.
pub(in crate::host) struct Mention {
    /// Its path in its folder, after the folder's name for one that is not the
    /// first.
    pub(in crate::host) label: String,
    pub(in crate::host) uri: String,
    pub(in crate::host) is_dir: bool,
}

/// The paths below a folder, each once, folders too.
#[derive(Default)]
struct Names {
    text: String,
    /// Where each ends in `text`.
    ends: Vec<usize>,
}

impl Names {
    /// The names in `lists`, each below its folder and ended by NUL, as far as
    /// there is room: an index can hold paths so deep that their folders alone
    /// take far more than the paths do.
    fn of(lists: &[(String, Vec<u8>)]) -> Self {
        let mut names = Self::default();
        for (below, list) in lists {
            let mut known: HashSet<&str> = HashSet::new();
            let listed = list.split(|byte| *byte == 0);
            for path in listed.filter_map(|path| std::str::from_utf8(path).ok()) {
                let mut path = path.trim_end_matches('/');
                // Its folders too, which `git` does not list.
                while !path.is_empty() && known.insert(path) {
                    if names.bytes() + below.len() + path.len() > MOST_KEPT_BYTES {
                        return names;
                    }
                    names.push(below, path);
                    path = path.rsplit_once('/').map_or("", |(folder, _)| folder);
                }
            }
        }
        names
    }

    fn push(&mut self, below: &str, path: &str) {
        self.text.push_str(below);
        self.text.push_str(path);
        self.ends.push(self.text.len());
    }

    fn get(&self, at: usize) -> &str {
        let start = at.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.text[start..self.ends[at]]
    }

    fn bytes(&self) -> usize {
        self.text.len() + self.ends.len() * size_of::<usize>()
    }
}

/// The names below one folder, as last listed.
struct Listed {
    names: Option<(Arc<Names>, Instant, Duration)>,
    /// Closes when the list that is being made is there.
    making: Option<watch::Receiver<()>>,
    used: Instant,
}

/// The lists of the host's folders, by their paths free of links.
#[derive(Default)]
pub(in crate::host) struct Lists(Mutex<HashMap<PathBuf, Listed>>);

/// A folder to list.
struct Top {
    dir: Dir,
    path: PathBuf,
    closed: Closed,
    /// Labby's own state.
    private: Option<PathBuf>,
    /// The folder is one that Labby made in it for the session. That is no
    /// project, and a repository around Labby's own state says nothing of it.
    is_own: bool,
}

impl Top {
    /// The names below a folder that `git` lists.
    async fn ask_git(&self, folder: &Path) -> Result<Vec<u8>, Failure> {
        let private = self.private.as_deref().ok_or(Failure::NoFolder)?;
        let own = self.is_own.then_some(self.path.as_path());
        git::list_files(folder, private, own, MOST_BYTES).await
    }

    /// The names below the folder `below`, and the repositories in it: from `git`,
    /// or from a walk where nothing says what is ignored. When `git` fails for
    /// another reason there are none: a walk would offer what the person ignores.
    async fn list(&self, below: &str) -> (Vec<u8>, Vec<String>) {
        let asked = if self.is_own && below.is_empty() {
            Err(Failure::NoFolder)
        } else {
            self.ask_git(&self.path.join(below)).await
        };
        match asked {
            Ok(listed) => {
                let folders = listed.split(|byte| *byte == 0);
                let folders = folders.filter_map(|path| path.strip_suffix(b"/"));
                let folders = folders.filter_map(|path| std::str::from_utf8(path).ok());
                let nested = folders.map(str::to_owned).collect();
                (listed, nested)
            }
            Err(why) if why.knows_no_ignored() => {
                let (dir, closed, below) = (self.dir.try_clone(), self.closed, below.to_owned());
                let folder = self.path.join(&below);
                let walked = patiently(&folder, FOLDER_PATIENCE, move || {
                    let top = dir.and_then(|dir| down(&dir, &below, closed));
                    Ok(top.map(|top| walk(&top, closed)).unwrap_or_default())
                });
                walked.await.unwrap_or_default()
            }
            Err(why) => {
                tracing::debug!(surface = "agent_host", %why, "git lists no files");
                (Vec::new(), Vec::new())
            }
        }
    }
}

impl Lists {
    fn lock(&self) -> MutexGuard<'_, HashMap<PathBuf, Listed>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The names below `top`: new ones, or the last ones while those take long.
    async fn names(self: &Arc<Self>, top: Top) -> Option<Arc<Names>> {
        let path = top.path.clone();
        let (last, mut made) = {
            let mut all = self.lock();
            let listed = all.entry(path.clone()).or_insert_with(|| Listed {
                names: None,
                making: None,
                used: Instant::now(),
            });
            listed.used = Instant::now();
            if let Some((names, at, took)) = &listed.names
                && at.elapsed() < FRESH.max(*took * 10)
            {
                return Some(Arc::clone(names));
            }
            let last = listed.names.as_ref().map(|(names, ..)| Arc::clone(names));
            // One whose sender is gone ended in a bug.
            let making = listed.making.clone();
            let making = making.filter(|made| made.has_changed().is_ok());
            let made = making.unwrap_or_else(|| {
                let (done, made) = watch::channel(());
                listed.making = Some(made.clone());
                let lists = Arc::clone(self);
                tokio::spawn(async move {
                    lists.make(top).await;
                    drop(done);
                });
                made
            });
            (last, made)
        };
        let wait = if last.is_some() {
            NEXT_WAIT
        } else {
            FIRST_WAIT
        };
        let _late = tokio::time::timeout(wait, made.changed()).await;
        let all = self.lock();
        let names = all.get(&path).and_then(|listed| listed.names.as_ref());
        names.map(|(names, ..)| Arc::clone(names)).or(last)
    }

    async fn make(&self, top: Top) {
        let Ok(_one) = LISTS.acquire().await else {
            return;
        };
        let (path, began) = (top.path.clone(), Instant::now());
        let names = Arc::new(list(top).await);
        let took = began.elapsed();
        tracing::debug!(
            surface = "agent_host",
            names = names.ends.len(),
            took_ms = took.as_millis(),
            "listed a folder's files for mentions"
        );
        let mut all = self.lock();
        if let Some(listed) = all.get_mut(&path) {
            listed.names = Some((names, Instant::now(), took));
            listed.making = None;
        }
        tidy(&mut all, &path);
    }
}

/// Forget lists that nobody uses, and the least used ones when they take too
/// much, but not that of `newest`.
fn tidy(all: &mut HashMap<PathBuf, Listed>, newest: &Path) {
    all.retain(|_, listed| listed.making.is_some() || listed.used.elapsed() < UNUSED);
    let bytes = |listed: &Listed| listed.names.as_ref().map_or(0, |(names, ..)| names.bytes());
    while all.len() > MOST_KEPT || all.values().map(bytes).sum::<usize>() > MOST_KEPT_BYTES {
        let others = all
            .iter()
            .filter(|(path, listed)| *path != newest && listed.making.is_none());
        let Some(oldest) = others
            .min_by_key(|(_, listed)| listed.used)
            .map(|(path, _)| path.clone())
        else {
            return;
        };
        all.remove(&oldest);
    }
}

/// List what is below a folder: what `git` does not ignore, and the same of the
/// repositories in it.
async fn list(top: Top) -> Names {
    let (listed, nested) = top.list("").await;
    let mut lists = vec![(String::new(), listed)];
    let until = Instant::now() + NESTED;
    let mut left = MOST_BYTES;
    for below in nested.into_iter().take(MOST_NESTED) {
        if Instant::now() > until {
            break;
        }
        let (listed, _) = top.list(&below).await;
        left = left.saturating_sub(listed.len() as u64);
        if left == 0 {
            break;
        }
        lists.push((format!("{below}/"), listed));
    }
    tokio::task::spawn_blocking(move || Names::of(&lists))
        .await
        .unwrap_or_default()
}

/// The folder `below` `top`, through no link.
fn down(top: &Dir, below: &str, closed: Closed) -> std::io::Result<Dir> {
    let mut parts = Path::new(below).components();
    parts.try_fold(top.try_clone()?, |dir, part| {
        Ok(step(&dir, part.as_ref(), closed)?.0)
    })
}

/// The names below `top`, the closest first and each ended by NUL, and the
/// repositories among them, which are not gone into.
fn walk(top: &Dir, closed: Closed) -> (Vec<u8>, Vec<String>) {
    let until = Instant::now() + WALK;
    let (mut names, mut nested) = (Vec::new(), Vec::new());
    let mut count = 0;
    let mut folders = VecDeque::from([String::new()]);
    while let Some(folder) = folders.pop_front() {
        if count >= MOST_WALKED || Instant::now() > until {
            break;
        }
        // Down from the top each time: an open directory for each folder that
        // waits would be too many.
        let dir = down(top, &folder, closed);
        let Ok(entries) = dir.and_then(|dir| dir.entries()) else {
            continue;
        };
        let mut found = Vec::new();
        let mut is_repository = false;
        for entry in entries.flatten().take(MOST_WALKED - count) {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == ".git" {
                is_repository = true;
            } else {
                found.push((name, entry.file_type().is_ok_and(|kind| kind.is_dir())));
            }
        }
        if is_repository && !folder.is_empty() {
            nested.push(folder);
            continue;
        }
        count += found.len();
        found.sort();
        for (name, is_dir) in found {
            let path = if folder.is_empty() {
                name
            } else {
                format!("{folder}/{name}")
            };
            names.extend_from_slice(path.as_bytes());
            names.push(0);
            if is_dir {
                folders.push_back(path);
            }
        }
    }
    (names, nested)
}

/// How well `path` fits `typed`, both in lower case: 0 is best.
fn rank(path: &str, typed: &str) -> Option<u8> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.starts_with(typed) || (typed.contains('/') && path.starts_with(typed)) {
        Some(0)
    } else if name.contains(typed) {
        Some(1)
    } else if path.contains(typed) {
        Some(2)
    } else {
        // In a whole path almost any letters are somewhere.
        let place = if typed.contains('/') { path } else { name };
        has_in_order(place, typed).then_some(3)
    }
}

/// Whether `text` has all letters of `typed` in their order.
fn has_in_order(text: &str, typed: &str) -> bool {
    let mut letters = text.chars();
    typed.chars().all(|wanted| letters.any(|c| c == wanted))
}

/// A folder of the chat, with what its names are shown under.
struct Folder {
    fence: Fence,
    grant: Grant,
    below: String,
    names: Arc<Names>,
}

impl Folder {
    /// The `most` first of `fits`, places in a search and names here, that are
    /// still there.
    fn look_up(&self, fits: &[(usize, usize)], most: usize) -> Vec<(usize, Mention)> {
        let there = fits.iter().filter_map(|&(place, at)| {
            let name = self.names.get(at);
            // A quote or a line break would end it in the message.
            if name.contains(|c: char| c == '"' || is_unseen(c)) {
                return None;
            }
            let uri = file_uri(&self.grant.folder.join(name));
            let found = self.fence.existing(&uri, Last::Follow).ok()?;
            let is_file = found.meta.as_ref().is_some_and(|meta| meta.is_file());
            (is_file || found.is_dir()).then(|| {
                let mention = Mention {
                    label: format!("{}{name}", self.below),
                    is_dir: found.is_dir(),
                    uri,
                };
                (place, mention)
            })
        });
        there.take(most).collect()
    }
}

/// The names in `folders` that fit `typed` best, each as its folder and its place
/// there: some more than `most`, since they can be gone. Of those that fit as
/// well, the ones closest to the top come first, and then the shortest.
fn search(folders: &[Folder], typed: &str, most: usize) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut path = String::new();
    for (of, folder) in folders.iter().enumerate() {
        for at in 0..folder.names.ends.len() {
            let name = folder.names.get(at);
            path.clear();
            if name.is_ascii() && folder.below.is_ascii() {
                path.push_str(&folder.below);
                path.push_str(name);
                path.make_ascii_lowercase();
            } else {
                path.push_str(&folder.below.to_lowercase());
                path.push_str(&name.to_lowercase());
            }
            if let Some(rank) = rank(&path, typed) {
                let depth = name.bytes().filter(|byte| *byte == b'/').count();
                found.push((rank, depth, name.len(), of, at));
            }
        }
    }
    let candidates = most * SPARE;
    if found.len() > candidates {
        found.select_nth_unstable(candidates);
        found.truncate(candidates);
    }
    found.sort_unstable();
    found.into_iter().map(|(.., of, at)| (of, at)).collect()
}

/// Open one of the chat's folders.
fn open(grant: Grant, private: Option<PathBuf>) -> Option<(Fence, Grant, Top)> {
    let fence = Fence::new(vec![grant.clone()], private.as_deref()).ok()?;
    let uri = file_uri(&grant.folder);
    let place: Place = fence.existing(&uri, Last::Follow).ok()?;
    let top = Top {
        dir: place.open_dir().ok()?,
        path: place.path,
        closed: fence.closed(),
        private: fence.private_path().map(Path::to_owned),
        is_own: grant.is_own(),
    };
    Some((fence, grant, top))
}

/// The files and folders where the chat or session `channel` works that fit
/// `typed`, in lower case, best first.
pub(in crate::host) async fn find(
    files: &Files,
    conn: ConnId,
    channel: &str,
    typed: &str,
    most: usize,
) -> Vec<Mention> {
    let grants = {
        let core = files.dispatcher.lock();
        core.folders_of(conn, channel, files.workspaces.as_deref())
    };
    let mut folders = Vec::new();
    for (at, grant) in grants.into_iter().enumerate() {
        let (private, folder) = (files.private.clone(), grant.folder.clone());
        let opened = patiently(&folder, FOLDER_PATIENCE, move || Ok(open(grant, private))).await;
        let Ok(Some((fence, grant, top))) = opened else {
            continue;
        };
        let name = top.path.file_name().map(|name| name.to_string_lossy());
        let below = name.filter(|_| at > 0).map(|name| format!("{name}/"));
        if let Some(names) = files.lists.names(top).await {
            folders.push(Folder {
                fence,
                grant,
                below: below.unwrap_or_default(),
                names,
            });
        }
    }
    let typed = typed.strip_prefix("./").unwrap_or(typed).to_owned();
    let searched = {
        let Ok(_one) = SEARCHES.acquire().await else {
            return Vec::new();
        };
        tokio::task::spawn_blocking(move || (search(&folders, &typed, most), folders)).await
    };
    let Ok((fits, folders)) = searched else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (of, folder) in folders.into_iter().enumerate() {
        let here = fits.iter().enumerate().filter(|(_, fit)| fit.0 == of);
        let here: Vec<_> = here.map(|(place, fit)| (place, fit.1)).collect();
        let path = folder.grant.folder.clone();
        let looked = patiently(&path, FOLDER_PATIENCE, move || {
            Ok(folder.look_up(&here, most))
        });
        found.extend(looked.await.unwrap_or_default());
    }
    found.sort_unstable_by_key(|(place, _)| *place);
    let found = found.into_iter().map(|(_, mention)| mention);
    found.take(most).collect()
}

#[cfg(test)]
mod tests;
