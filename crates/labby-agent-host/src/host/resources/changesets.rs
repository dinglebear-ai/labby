//! Changesets: what a session's folders have that their last commit does not,
//! and discarding such a change.
//!
//! Each working directory of a session has one changeset
//! (`host/state/changesets.rs`). While a client watches one, a task here asks
//! `git` again and again and sends what is different; a poll also sees what a
//! file watch would miss, such as a commit, and needs no watcher for each
//! folder of a build tree.
//!
//! The only operation is `revert`, on one file. It goes ahead only when the
//! file, its staged copy and its committed copy are all as the client was last
//! told, so an edit made since is never lost unseen. That is also why there is
//! no operation on a whole changeset: it names no nonces.

pub(crate) mod git;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use ahp_types::commands::{ChangesetOperationTarget, InvokeChangesetOperationParams};
use ahp_types::common::ROOT_RESOURCE_URI as ROOT;
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cap_std::fs::{MetadataExt as _, OpenOptions, Permissions, PermissionsExt as _};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::Semaphore;

use self::git::{Change, Failure, Repo};
use super::place::{Fence, Last, Place, failed};
use super::{Files, WAITING, etag, invalid, mkdir, open_file};
use crate::host::dispatchable::file_uri;
use crate::host::server::params;
use crate::host::state::{Changes, ChangesetSource as Source, ConnId, REVERT, RpcError, rpc_error};

/// The shortest time between two looks at a folder. A slow look is followed by
/// a pause ten times as long.
const PAUSE: Duration = Duration::from_secs(2);

/// Folders looked at at once, for the whole host.
pub(in crate::host) static LOOKS: Semaphore = Semaphore::const_new(8);
/// Those of them that can be at folders nobody watches, so that some are left
/// for the changesets that somebody does.
static UNWATCHED: Semaphore = Semaphore::const_new(4);

/// How long a disk may take to show a folder, and then the changed files in it.
pub(super) const FOLDER_PATIENCE: Duration = Duration::from_secs(10);
const FILES_PATIENCE: Duration = Duration::from_secs(60);

/// The folders with a look that was given up and has not come back.
static HANGING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// How long one slow client can hold up a changeset.
const SLOWEST: Duration = Duration::from_secs(30);

/// Largest new file whose lines are counted.
const MAX_COUNTED: u64 = 1 << 20;

/// Largest committed file that is put back.
const MAX_REVERT: u64 = 64 << 20;

/// The scheme of a file's committed content, which `resourceRead` serves.
const BLOB_PREFIX: &str = "labby-changeset-blob:/";

/// One changed file, as last looked at.
struct Found {
    change: Change,
    /// Its URI below the session's working directory.
    uri: String,
    /// Its etag, or `None` when it is gone from the disk.
    etag: Option<String>,
    size: Option<u64>,
    /// Lines of a file that `git` does not track.
    added: Option<i64>,
    /// Something else is where the file should be, such as a folder.
    replaced: bool,
    /// What is there is a link.
    is_link: bool,
}

impl Found {
    /// Changes whenever the file, its staged copy or its committed copy does.
    fn nonce(&self) -> String {
        let id = |blob: &Option<git::Blob>| {
            blob.as_ref()
                .map_or_else(|| "-".to_owned(), |b| format!("{}:{:o}", b.id, b.mode))
        };
        format!(
            "{} {} {}",
            self.etag.as_deref().unwrap_or("-"),
            id(&self.change.staged),
            id(&self.change.before)
        )
    }

    /// The AHP `ChangesetFile`.
    fn to_file(&self, changeset: &str) -> Value {
        let mut edit = json!({});
        if let Some(before) = &self.change.before {
            let id = changeset.rsplit('/').next().unwrap_or_default();
            edit["before"] = json!({
                "uri": self.uri,
                "content": {"uri": format!("{BLOB_PREFIX}{id}/{}", before.id), "nonce": before.id},
            });
        }
        if let Some(etag) = &self.etag {
            edit["after"] = json!({
                "uri": self.uri,
                "content": {"uri": self.uri, "sizeHint": self.size, "nonce": etag},
            });
        }
        if let Some((added, removed)) = self.change.lines {
            edit["diff"] = json!({"added": added, "removed": removed});
        } else if let Some(added) = self.added {
            edit["diff"] = json!({"added": added, "removed": 0});
        }
        json!({"id": self.uri, "edit": edit, "nonce": self.nonce()})
    }
}

/// The error of a look that failed, as AHP's `ErrorInfo`.
fn error_info(kind: &str, message: &str) -> Value {
    json!({"errorType": kind, "message": message})
}

/// A look at one changeset's folder.
struct Look {
    repo: Repo,
    fence: Fence,
    found: Vec<Found>,
}

async fn open(fence: &Fence, folder: &Path) -> Result<Repo, Failure> {
    Repo::open(folder, fence.private_path().ok_or(Failure::NoFolder)?).await
}

/// Look at the changes in `source`'s folder.
async fn look(files: &Files, source: &Source) -> Result<Look, Value> {
    let failure = |failure: Failure| error_info(failure.kind(), &failure.to_string());
    let folder = source.grant.folder.clone();
    let grant = source.grant.clone();
    let private = files.private.clone();
    let (fence, real) = patiently(&source.grant.folder, FOLDER_PATIENCE, move || {
        let fence = Fence::new(vec![grant], private.as_deref())?;
        let place = fence.existing(&file_uri(&folder), Last::Follow)?;
        Ok((fence, place.path))
    })
    .await?;
    let repo = open(&fence, &real).await.map_err(failure)?;
    let changes = repo.changes().await.map_err(failure)?;
    let folder = source.grant.folder.clone();
    let top = repo.top.clone();
    let (fence, found) = patiently(&source.grant.folder, FILES_PATIENCE, move || {
        let found = changes
            .into_iter()
            .filter_map(|change| find(&fence, &folder, &real, &top, change).transpose())
            .collect::<Result<Vec<_>, _>>()?;
        Ok((fence, found))
    })
    .await?;
    Ok(Look { repo, fence, found })
}

/// Run file work for a look at `folder`, but wait no longer than `limit`. A disk
/// that hangs, as when its server is gone, keeps the thread that asked it. So the
/// folder is asked nothing more until that comes back, and holds up no other.
pub(in crate::host) async fn patiently<T: Send + 'static>(
    folder: &Path,
    limit: Duration,
    work: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, Value> {
    let hanging = || HANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let hangs = || {
        let why = "this folder does not answer, as when its disk or server is gone; Labby looks at it again once it does";
        error_info("timedOut", why)
    };
    if hanging().contains(folder) {
        return Err(hangs());
    }
    let mut work = Box::pin(blocking(work));
    if let Ok(done) = tokio::time::timeout(limit, &mut work).await {
        return done.map_err(|error| error_info("permissionDenied", &error.message));
    }
    let folder = folder.to_owned();
    hanging().insert(folder.clone());
    tokio::spawn(async move {
        drop(work.await);
        hanging().remove(&folder);
    });
    Err(hangs())
}

/// Run file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| {
        Err(rpc_error(
            rpc_codes::INTERNAL_ERROR,
            "looking at the files failed",
        ))
    })
}

/// What is on disk for `change`; `None` for Labby's own state. `folder` is the
/// working directory as the session names it, and `real` the same without
/// links.
fn find(
    fence: &Fence,
    folder: &Path,
    real: &Path,
    top: &Path,
    change: Change,
) -> Result<Option<Found>, RpcError> {
    let path = top.join(&change.path);
    if fence.private_path().is_some_and(|p| path.starts_with(p)) {
        return Ok(None);
    }
    let below = path.strip_prefix(real).unwrap_or(&change.path);
    let uri = file_uri(&folder.join(below));
    let mut found = Found {
        change,
        uri,
        etag: None,
        size: None,
        added: None,
        replaced: false,
        is_link: false,
    };
    let place = match fence.find(&path, Last::Link, &found.uri) {
        Ok(place) => place,
        // A folder on the way is gone, or is not one any more.
        Err(error) if error.code == ahp_codes::NOT_FOUND => return Ok(Some(found)),
        Err(_) => {
            found.replaced = true;
            return Ok(Some(found));
        }
    };
    if place.path != path {
        // A folder on the way is a link now, so this is another file.
        found.replaced = true;
        return Ok(Some(found));
    }
    let Some(meta) = &place.meta else {
        return Ok(Some(found));
    };
    if meta.is_dir() {
        found.replaced = true;
        return Ok(Some(found));
    }
    found.etag = Some(etag(meta));
    found.size = Some(meta.len());
    found.is_link = meta.is_symlink();
    if found.change.before.is_none() && found.change.lines.is_none() && meta.len() <= MAX_COUNTED {
        found.added = count_lines(&place, &found.uri);
    }
    Ok(Some(found))
}

/// The lines of a text file, as `git` counts them.
fn count_lines(place: &Place, uri: &str) -> Option<i64> {
    use std::io::Read as _;
    let mut options = OpenOptions::new();
    options.read(true);
    let name = place.named().ok()?;
    let (file, _) = open_file(&place.dir, name, place.meta.as_ref(), options, uri).ok()?;
    let mut data = Vec::new();
    file.take(MAX_COUNTED).read_to_end(&mut data).ok()?;
    if data.contains(&0) {
        return None;
    }
    i64::try_from(String::from_utf8(data).ok()?.lines().count()).ok()
}

/// What a look says of the whole folder. `None` when it failed, as with too many
/// changed files.
fn counted(looked: &Result<Look, Value>) -> Option<Changes> {
    let look = match looked {
        Ok(look) => look,
        Err(error) if error["errorType"] == Failure::NotARepository.kind() => {
            return Some(Changes::NoRepository);
        }
        Err(_) => return None,
    };
    let (mut additions, mut deletions) = (0, 0);
    for found in &look.found {
        let lines = found.change.lines;
        let (added, removed) = lines.unwrap_or_else(|| (found.added.unwrap_or(0), 0));
        additions += added;
        deletions += removed;
    }
    Some(Changes::Counted {
        folder: look.repo.folder(),
        top: look.repo.top.clone(),
        files: i64::try_from(look.found.len()).unwrap_or(i64::MAX),
        additions,
        deletions,
    })
}

/// Look at a folder that nobody watches, for the list of sessions. Also returns
/// how long that took, without the wait for its turn.
pub(in crate::host) async fn count(files: &Files, source: &Source) -> (Option<Changes>, Duration) {
    let turns = (UNWATCHED.acquire().await, LOOKS.acquire().await);
    let started = Instant::now();
    let looked = look(files, source).await;
    let took = started.elapsed();
    drop(turns);
    (counted(&looked), took)
}

/// How long a folder is left alone after a look that took this long.
pub(in crate::host) fn pause(took: Duration) -> Duration {
    PAUSE.max(took * 10)
}

/// Keep every changeset that has a watcher, and no task yet, up to date.
/// Called after each message that can subscribe to one.
pub(in crate::host) fn follow(files: &Files) {
    let new = files.dispatcher.lock().unfollowed_changesets();
    for source in new {
        let files = files.clone();
        tokio::spawn(async move {
            while files.dispatcher.lock().changeset_watched(&source) {
                catch_up(&files, &source).await;
                // Held for the look only.
                let Ok(turn) = LOOKS.acquire().await else {
                    return;
                };
                let started = Instant::now();
                let looked = look(&files, &source).await;
                let changes = counted(&looked);
                let outcome = looked.map(|look| {
                    let to_file = |found: &Found| found.to_file(&source.uri);
                    look.found.iter().map(to_file).collect::<Vec<_>>()
                });
                drop(turn);
                {
                    let mut core = files.dispatcher.lock();
                    core.changeset_looked(&source, outcome);
                    core.changeset_counted(&source, changes);
                }
                tokio::select! {
                    () = tokio::time::sleep(pause(started.elapsed())) => {}
                    () = source.look.notified() => {}
                }
            }
        });
    }
}

/// Wait until the subscribers have taken most of what was sent to them: each
/// list can be large, and they are not to pile up. One that does not is
/// dropped after a while, so that it cannot hold up the others.
async fn catch_up(files: &Files, source: &Source) {
    let deadline = Instant::now() + SLOWEST;
    loop {
        {
            let mut core = files.dispatcher.lock();
            let behind = core.changeset_behind(source, WAITING);
            if behind.is_empty() {
                return;
            }
            if Instant::now() >= deadline {
                for conn in behind {
                    core.drop_client(conn, "does not take a changeset's files");
                }
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn changed(uri: &str) -> RpcError {
    rpc_error(
        ahp_codes::CONFLICT,
        format!("this file has changed since it was shown; look at it again: {uri}"),
    )
}

/// `invokeChangesetOperation`.
pub(super) fn invoke(
    files: &Files,
    conn: ConnId,
    p: &InvokeChangesetOperationParams,
) -> Result<Value, RpcError> {
    let dispatcher = &files.dispatcher;
    // One after another: the second then sees what the first has done.
    let turn = dispatcher.lock().changeset_turn(conn, &p.channel)?;
    let _turn = turn.blocking_lock();
    let (source, uri, nonce) = {
        let core = dispatcher.lock();
        let (resource, side, asked) = match &p.target {
            Some(ChangesetOperationTarget::Resource {
                resource,
                side,
                nonce,
            }) => (Some(resource), side.as_deref(), nonce.as_deref()),
            Some(ChangesetOperationTarget::Range { .. }) => {
                core.changeset_operation(conn, &p.channel, &p.operation_id, "range")?;
                (None, None, None)
            }
            Some(ChangesetOperationTarget::Unknown(_)) => {
                return Err(invalid("unknown kind of target"));
            }
            None => {
                core.changeset_operation(conn, &p.channel, &p.operation_id, "changeset")?;
                (None, None, None)
            }
        };
        let source = core.changeset_operation(conn, &p.channel, &p.operation_id, "resource")?;
        let resource = resource.ok_or_else(|| invalid("this operation needs a file"))?;
        if side.is_some_and(|side| !matches!(side, "before" | "after")) {
            return Err(invalid("side must be \"before\" or \"after\""));
        }
        let shown = core
            .changeset_nonce(&p.channel, resource)
            .ok_or_else(|| invalid(format!("not a changed file of this changeset: {resource}")))?;
        if asked.is_some_and(|asked| asked != shown) {
            return Err(changed(resource));
        }
        (source, resource.clone(), shown)
    };
    dispatcher.lock().changeset_running(&source, REVERT);
    let outcome = Handle::current().block_on(revert(files, &source, &uri, &nonce));
    let error = outcome.as_ref().err();
    let error = error.map(|error| error_info("operationFailed", &error.message));
    dispatcher.lock().changeset_ran(&source, REVERT, error);
    source.look.notify_one();
    outcome.map(|()| json!({}))
}

/// Make the file `uri` as the last commit has it, if it is still as `nonce`
/// says.
async fn revert(files: &Files, source: &Source, uri: &str, nonce: &str) -> Result<(), RpcError> {
    let refused = |failure: &Failure| {
        rpc_error(
            rpc_codes::INVALID_REQUEST,
            format!("nothing was changed: {failure}"),
        )
    };
    let Look { repo, fence, found } = look(files, source).await.map_err(|error| {
        rpc_error(
            rpc_codes::INTERNAL_ERROR,
            error["message"].as_str().unwrap_or_default(),
        )
    })?;
    let file = found.into_iter().find(|found| found.uri == uri);
    let file = file
        .filter(|found| found.nonce() == nonce)
        .ok_or_else(|| changed(uri))?;
    let change = &file.change;
    let is_plain = |blob: &Option<git::Blob>| blob.as_ref().is_none_or(git::Blob::is_file);
    // A link in the place of a committed file goes, and the file comes back.
    let is_new_link = change.before.is_none() && (file.is_link || !is_plain(&change.staged));
    let not_possible = if change.conflicted {
        Some("a merge left this file with conflicts; settle the merge first")
    } else if file.replaced {
        Some("something other than a file is in this file's place")
    } else if change.path.to_str().is_none() {
        Some("this file's name is not text")
    } else if is_new_link || !is_plain(&change.before) {
        Some("this is a link, and only plain files can be put back or deleted")
    } else {
        None
    };
    if let Some(why) = not_possible {
        return Err(rpc_error(rpc_codes::INVALID_REQUEST, why));
    }
    let content = match &change.before {
        None => None,
        Some(blob) => Some((
            repo.checked_out(&change.path, blob, MAX_REVERT)
                .await
                .map_err(|failure| refused(&failure))?,
            blob.is_executable(),
        )),
    };
    // First, as it fails when another `git` is at work, and then nothing has
    // changed yet.
    if change.staged != change.before || (change.tracked && change.before.is_none()) {
        repo.unstage(change)
            .await
            .map_err(|failure| refused(&failure))?;
    }
    let was_staged = change.staged != change.before;
    let path = repo.top.join(&change.path);
    let files = files.clone();
    let uri = uri.to_owned();
    blocking(move || put_back(&files, &fence, &path, &uri, file.etag.as_deref(), content))
        .await
        .map_err(|mut error| {
            if was_staged {
                error.message += " (it is no longer staged)";
            }
            error
        })
}

/// What is at the place of a file that could not be put back: `was` is its etag
/// before that, and `now` what it has since.
fn left_as(was: Option<&str>, now: Option<&str>) -> &'static str {
    match (was, now) {
        _ if was == now => "the file is as it was",
        (_, None) => "the changed file is deleted, and the committed one is not in its place",
        _ => "the file is neither as it was nor as it was committed",
    }
}

/// Make the file at `path` have `content`, or delete it when there is none, if
/// its etag is still `seen`. The file requests' own code does the writing.
fn put_back(
    files: &Files,
    fence: &Fence,
    path: &Path,
    uri: &str,
    seen: Option<&str>,
    content: Option<(Vec<u8>, bool)>,
) -> Result<(), RpcError> {
    let target = file_uri(path);
    if content.is_some()
        && seen.is_none()
        && let Some(folder) = path.parent()
    {
        mkdir(
            fence,
            &params(&json!({"channel": ROOT, "uri": file_uri(folder)}))?,
        )?;
    }
    let was = seen;
    let mut seen = seen;
    let mut had = None;
    {
        let _writing = files.writing();
        let place = fence.find(path, Last::Link, uri)?;
        // A folder on the way that is a link now leads to another file.
        if place.path != path || place.meta.as_ref().map(etag).as_deref() != seen {
            return Err(changed(uri));
        }
        if let Some(meta) = &place.meta {
            if meta.is_file() {
                had = Some(meta.permissions().mode() & 0o777);
            }
            // Writing would change what a link leads to, or the file's other
            // names, and cannot be done to a read-only one.
            let plain = meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o200 != 0;
            if content.is_none() || !plain {
                let name = place.named()?;
                let removed = place.dir.remove_file(name);
                removed.map_err(|error| failed(&error, uri))?;
                seen = None;
            }
        }
    }
    let Some((data, executable)) = content else {
        return Ok(());
    };
    let mut write = json!({
        "channel": ROOT, "uri": target, "data": STANDARD.encode(data), "encoding": "base64",
    });
    match seen {
        Some(etag) => write["ifMatch"] = json!(etag),
        None => write["createOnly"] = json!(true),
    }
    files.write(fence, &params(&write)?).map_err(|mut error| {
        let now = fence.find(path, Last::Link, uri).ok();
        let now = now.and_then(|place| place.meta.as_ref().map(etag));
        let left = left_as(was, now.as_deref());
        error.message = format!("{left}: {}", error.message);
        error
    })?;
    set_mode(fence, &target, uri, had, executable).map_err(|mut error| {
        let left = "the file has its committed content again, but not its permissions";
        error.message = format!("{left}: {}", error.message);
        error
    })
}

/// As `git` does: who may read a file stays as in `had`, and whether it can be run
/// is the commit's to say.
fn set_mode(
    fence: &Fence,
    target: &str,
    uri: &str,
    had: Option<u32>,
    executable: bool,
) -> Result<(), RpcError> {
    let place = fence.existing(target, Last::Link)?;
    let now = place.meta.as_ref();
    let now = now.map_or(0o644, |meta| meta.permissions().mode() & 0o777);
    let had = had.unwrap_or(now);
    let mode = if executable {
        had | ((had & 0o444) >> 2)
    } else {
        had & !0o111
    };
    if mode == now {
        return Ok(());
    }
    place
        .dir
        .set_permissions(place.named()?, Permissions::from_mode(mode))
        .map_err(|error| failed(&error, uri))
}

#[cfg(test)]
mod tests;

/// Whether `uri` is the committed content of a changed file.
pub(super) fn is_blob(uri: &str) -> bool {
    uri.starts_with(BLOB_PREFIX)
}

/// Read the committed content of a changed file. Only what a changeset of the
/// caller lists now is read.
pub(super) fn read_blob(files: &Files, conn: ConnId, uri: &str) -> Result<Vec<u8>, RpcError> {
    let missing = || {
        rpc_error(
            ahp_codes::NOT_FOUND,
            format!("not the content of a changed file: {uri}"),
        )
    };
    let (changeset, id) = uri
        .strip_prefix(BLOB_PREFIX)
        .and_then(|rest| rest.split_once('/'))
        .ok_or_else(missing)?;
    let source = files
        .dispatcher
        .lock()
        .changeset_of_blob(conn, changeset, uri)
        .ok_or_else(missing)?;
    let fence = Fence::new(vec![source.grant.clone()], files.private.as_deref())?;
    let folder = file_uri(&source.grant.folder);
    let real = fence.existing(&folder, Last::Follow)?.path;
    let read = async {
        let repo = open(&fence, &real).await?;
        repo.blob(id, MAX_REVERT).await
    };
    Handle::current()
        .block_on(read)
        .map_err(|failure| match failure {
            Failure::TooLarge => invalid(failure.to_string()),
            _ => rpc_error(rpc_codes::INTERNAL_ERROR, failure.to_string()),
        })
}
