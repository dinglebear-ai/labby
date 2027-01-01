//! AHP's `resource*` requests and `createResourceWatch`: a session's files,
//! read, changed and watched on the machine that runs it.
//!
//! [`place`] decides what a request may reach. Each connection's file
//! requests run one after another on a task of their own, so a slow disk or a
//! large copy does not hold up its other messages.

pub(super) mod changesets;
pub(super) mod mentions;
mod place;
mod watch;

use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ahp_types::commands::{
    ContentEncoding, CreateResourceWatchParams, DirectoryEntry, ResourceCopyParams,
    ResourceDeleteParams, ResourceListParams, ResourceListResult, ResourceMkdirParams,
    ResourceMoveParams, ResourceReadParams, ResourceReadResult, ResourceRequestParams,
    ResourceResolveParams, ResourceResolveResult, ResourceType, ResourceWriteMode,
    ResourceWriteParams,
};
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _, OpenOptionsSyncExt as _};
use cap_std::fs::{
    Dir, DirBuilder, DirBuilderExt as _, File, Metadata, MetadataExt as _, OpenOptions,
    Permissions, PermissionsExt as _,
};
use labby_runtime::work;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use self::place::{Closed, Fence, Last, Place, failed, id_of, step};
use super::dispatchable::{file_uri, text_in};
use super::server::{Dispatcher, answers_taken, params, reply};
use super::state::{ConnId, Grant, RpcError, canvases, rpc_error};

/// Most bytes of a file in one answer. A linked Labby's relay takes frames of
/// 16 MiB, and text can double in size as JSON.
const MAX_READ: u64 = 4 << 20;

/// Most bytes after the place that an `insert`, or an `append` before the end,
/// moves along: they are held in memory meanwhile.
const MAX_SHIFT: u64 = 64 << 20;

/// Largest directory listing, in bytes of its names and types.
const MAX_LISTING: usize = 8 << 20;

/// Deepest directory a copy or delete goes into. Each level takes stack and
/// open files, and running out of stack would end Labby.
const MAX_DEPTH: usize = 128;

/// File requests of one connection that wait their turn before it is read no
/// further.
const QUEUE: usize = 16;

/// Messages waiting for a client before its next file request runs, so that
/// answers it does not read do not pile up in memory.
const WAITING: usize = 8;

/// One file request.
pub(super) struct Call {
    pub(super) id: Value,
    pub(super) method: String,
    pub(super) raw: Value,
}

/// What file requests work with.
#[derive(Clone)]
pub(super) struct Files {
    pub(super) dispatcher: Dispatcher,
    /// Holds the own folder of each session without a working directory.
    pub(super) workspaces: Option<PathBuf>,
    /// Labby's own state.
    pub(super) private: Option<PathBuf>,
    /// Held while a request looks at a file and then changes it. The
    /// connections of one owner share it.
    pub(super) writes: Arc<Mutex<()>>,
    /// The files that a message can name, for the whole host.
    pub(super) lists: Arc<mentions::Lists>,
}

/// Whether `method` is a file request.
pub(super) fn serves(method: &str) -> bool {
    matches!(
        method,
        "resourceRead"
            | "resourceWrite"
            | "resourceList"
            | "resourceCopy"
            | "resourceDelete"
            | "resourceMove"
            | "resourceResolve"
            | "resourceMkdir"
            | "resourceRequest"
            | "createResourceWatch"
            | "invokeChangesetOperation"
    )
}

/// Run one connection's file requests in order until it ends.
pub(super) fn serve(files: Files, conn: ConnId) -> mpsc::Sender<Call> {
    let (sender, mut calls) = mpsc::channel::<Call>(QUEUE);
    tokio::spawn(async move {
        while let Some(call) = calls.recv().await {
            if !answers_taken(&files.dispatcher, conn).await {
                return;
            }
            loop {
                let waiting = files.dispatcher.lock().waiting(conn);
                match waiting {
                    None => return,
                    Some(waiting) if waiting <= WAITING => break,
                    Some(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
            let _work = work::admit(work::Kind::Request).await;
            let Call { id, method, raw } = call;
            let started = Instant::now();
            let name = method.clone();
            let run = files.clone();
            let outcome = tokio::task::spawn_blocking(move || run.answer(conn, &method, &raw))
                .await
                .unwrap_or_else(|error| {
                    tracing::error!(
                        surface = "agent_host",
                        action = name,
                        panicked = error.is_panic(),
                        "a file request ended in a bug"
                    );
                    Err(rpc_error(
                        rpc_codes::INTERNAL_ERROR,
                        format!("{name} failed because of a bug in Labby; Labby's log says where"),
                    ))
                });
            let mut outcome = outcome;
            if let Err(error) = &mut outcome
                && error.code == ahp_codes::PERMISSION_DENIED
                && files.dispatcher.lock().index_is_unread(conn)
            {
                error.message += "; Labby could not read its list of sessions, so it may miss some of your folders: list the sessions to try again";
            }
            tracing::info!(
                surface = "agent_host",
                action = name,
                elapsed_ms = started.elapsed().as_millis(),
                error_code = outcome.as_ref().err().map(|error| error.code),
                "file request"
            );
            let message = reply(&id, outcome);
            files.dispatcher.lock().send(conn, message);
        }
    });
    sender
}

fn invalid(message: impl Into<String>) -> RpcError {
    rpc_error(rpc_codes::INVALID_PARAMS, message)
}

fn result<T: serde::Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value)
        .map_err(|error| rpc_error(rpc_codes::INTERNAL_ERROR, error.to_string()))
}

/// A byte count or offset, which JSON lets a client make negative.
fn bytes(value: Option<i64>, what: &str) -> Result<Option<u64>, RpcError> {
    value
        .map(|value| u64::try_from(value).map_err(|_| invalid(format!("{what} is negative"))))
        .transpose()
}

impl Files {
    fn answer(&self, conn: ConnId, method: &str, raw: &Value) -> Result<Value, RpcError> {
        // Read at each request, so a session that ends takes its folder along.
        let grants = {
            let core = self.dispatcher.lock();
            core.grants(conn, self.workspaces.as_deref())
        };
        let fence = Fence::new(grants, self.private.as_deref())?;
        match method {
            "resourceRead" => {
                let p: ResourceReadParams = params(raw)?;
                if changesets::is_blob(&p.uri) {
                    let data = changesets::read_blob(self, conn, &p.uri)?;
                    let size = data.len() as u64;
                    return read_out(io::Cursor::new(data), size, &p);
                }
                if let Some(data) = text_in(&p.uri) {
                    let size = data.len() as u64;
                    return read_out(io::Cursor::new(data), size, &p);
                }
                if canvases::is_address(&p.uri) {
                    return self.read_artifact(conn, &fence, p);
                }
                read(&fence, &p)
            }
            "invokeChangesetOperation" => changesets::invoke(self, conn, &params(raw)?),
            "resourceWrite" => self.write(&fence, &params(raw)?),
            "resourceList" => list(&fence, &params(raw)?),
            "resourceCopy" => self.copy(&fence, &params(raw)?),
            "resourceDelete" => delete(&fence, &params(raw)?),
            "resourceMove" => self.rename(&fence, &params(raw)?),
            "resourceResolve" => resolve(&fence, &params(raw)?),
            "resourceMkdir" => mkdir(&fence, &params(raw)?),
            "resourceRequest" => {
                // A session's folders are already open to its owner, and
                // nothing else ever is, so there is nothing to grant.
                let p: ResourceRequestParams = params(raw)?;
                match fence.nearest(&p.uri) {
                    Ok(_) => Ok(json!({})),
                    // Not one of this host's files: the spec knows only one
                    // way to say no here.
                    Err(error) if error.code == ahp_codes::NOT_FOUND => {
                        Err(rpc_error(ahp_codes::PERMISSION_DENIED, error.message))
                    }
                    Err(error) => Err(error),
                }
            }
            "createResourceWatch" => {
                let p: CreateResourceWatchParams = params(raw)?;
                watch::create(&self.dispatcher, conn, &fence, &p)
            }
            _ => Err(rpc_error(
                rpc_codes::METHOD_NOT_FOUND,
                format!("method not supported: {method}"),
            )),
        }
    }

    /// Read the file of an artifact that an agent shows, by its address.
    fn read_artifact(
        &self,
        conn: ConnId,
        fence: &Fence,
        mut p: ResourceReadParams,
    ) -> Result<Value, RpcError> {
        let gone = || {
            rpc_error(
                ahp_codes::NOT_FOUND,
                "no artifact is shown at this address now",
            )
        };
        let file = self.dispatcher.lock().artifact_at(conn, &p.uri);
        let file = file.ok_or_else(gone)?;
        let address = std::mem::replace(&mut p.uri, file.uri);
        // One that Code Mode saved is in Labby's own folder: only the folder of
        // its run opens, and only for this file.
        let run = file
            .saved
            .as_ref()
            .map(|saved| Fence::new(vec![Grant::of_run(saved.folder.clone())], None));
        let run = run.transpose()?;
        let named = canvases::content_type(&p.uri);
        let kind = file.saved.map_or(named, |saved| Some(saved.content_type));
        match read(run.as_ref().unwrap_or(fence), &p) {
            Ok(mut answer) => {
                if let Some(kind) = kind {
                    answer["contentType"] = json!(kind);
                }
                Ok(answer)
            }
            Err(error)
                if matches!(
                    error.code,
                    ahp_codes::NOT_FOUND | ahp_codes::PERMISSION_DENIED
                ) =>
            {
                self.dispatcher.lock().artifact_gone(&address);
                Err(gone())
            }
            Err(error) => Err(error),
        }
    }

    fn write(&self, fence: &Fence, p: &ResourceWriteParams) -> Result<Value, RpcError> {
        let fail = |error: io::Error| failed(&error, &p.uri);
        let decoded;
        let data = match p.encoding {
            ContentEncoding::Utf8 => p.data.as_bytes(),
            ContentEncoding::Base64 => {
                decoded = STANDARD
                    .decode(&p.data)
                    .map_err(|_| invalid("data is not valid base64"))?;
                &decoded
            }
        };
        let position = bytes(p.position, "position")?.unwrap_or(0);
        let mode = p.mode.unwrap_or(ResourceWriteMode::Truncate);
        // Appending to the end is left to the OS, so that it also holds
        // against programs that append at the same time.
        let at_end = mode == ResourceWriteMode::Append && position == 0;

        let mut place = fence.find(&Fence::path(&p.uri)?, Last::Follow, &p.uri)?;
        let _writing = self.writing();
        place.refresh().map_err(fail)?;
        let name = place.named()?;
        if p.create_only == Some(true) && place.meta.is_some() {
            return Err(fail(io::ErrorKind::AlreadyExists.into()));
        }
        if place.meta.is_none() {
            if p.if_match.is_some() {
                return Err(changed(&p.uri));
            }
            if position > 0 {
                return Err(invalid("position is past the end of the file"));
            }
        }
        let mut options = OpenOptions::new();
        options.read(true).append(at_end).write(!at_end);
        // Whatever appears here meanwhile is not the file this request saw.
        options.create_new(place.meta.is_none());
        let (mut file, meta) = open_file(&place.dir, name, place.meta.as_ref(), options, &p.uri)?;
        if p.if_match
            .as_ref()
            .is_some_and(|wanted| *wanted != etag(&meta))
        {
            return Err(changed(&p.uri));
        }
        if at_end {
            return file.write_all(data).map(|()| json!({})).map_err(fail);
        }
        let size = meta.len();
        let offset = match mode {
            ResourceWriteMode::Truncate | ResourceWriteMode::Insert => {
                Some(position).filter(|at| *at <= size)
            }
            ResourceWriteMode::Append => size.checked_sub(position),
        }
        .ok_or_else(|| invalid("position is past the end of the file"))?;
        // What follows `offset` afterwards.
        let mut rest = data.to_vec();
        if mode != ResourceWriteMode::Truncate {
            if size - offset > MAX_SHIFT {
                return Err(invalid(format!(
                    "more than {MAX_SHIFT} bytes follow that place in the file"
                )));
            }
            file.seek(SeekFrom::Start(offset)).map_err(fail)?;
            file.read_to_end(&mut rest).map_err(fail)?;
        }
        // Past the old end first: a full disk then costs none of what is there.
        let split = usize::try_from(size - offset)
            .unwrap_or(usize::MAX)
            .min(rest.len());
        let (over, past) = rest.split_at(split);
        if !past.is_empty() {
            let grown = file
                .seek(SeekFrom::Start(size))
                .and_then(|_| file.write_all(past));
            if let Err(error) = grown {
                file.set_len(size).map_err(fail)?;
                return Err(fail(error));
            }
        }
        file.seek(SeekFrom::Start(offset)).map_err(fail)?;
        file.write_all(over).map_err(fail)?;
        if mode == ResourceWriteMode::Truncate {
            file.set_len(offset + rest.len() as u64).map_err(fail)?;
        }
        Ok(json!({}))
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn rename(&self, fence: &Fence, p: &ResourceMoveParams) -> Result<Value, RpcError> {
        let source = fence.existing(&p.source, Last::Link)?;
        let from = source.named()?;
        keeps_private(fence, &source, &p.source)?;
        keeps_sessions(fence, &source, &p.source)?;
        let path = Fence::path(&p.destination)?;
        let mut destination = fence.find(&path, Last::Link, &p.destination)?;
        let _writing = self.writing();
        destination
            .refresh()
            .map_err(|error| failed(&error, &p.destination))?;
        let to = destination.named()?;
        keeps_sessions(fence, &destination, &p.destination)?;
        if p.fail_if_exists == Some(true) && destination.meta.is_some() {
            let error = io::ErrorKind::AlreadyExists.into();
            return Err(failed(&error, &p.destination));
        }
        source
            .dir
            .rename(from, &destination.dir, to)
            .map(|()| json!({}))
            .map_err(|error| failed(&error, &p.destination))
    }

    fn copy(&self, fence: &Fence, p: &ResourceCopyParams) -> Result<Value, RpcError> {
        let source = fence.existing(&p.source, Last::Follow)?;
        let path = Fence::path(&p.destination)?;
        let mut destination = fence.find(&path, Last::Follow, &p.destination)?;
        let _writing = self.writing();
        destination
            .refresh()
            .map_err(|error| failed(&error, &p.destination))?;
        let to = destination.named()?;
        if p.fail_if_exists == Some(true) && destination.meta.is_some() {
            let error = io::ErrorKind::AlreadyExists.into();
            return Err(failed(&error, &p.destination));
        }
        if !source.is_dir() {
            let from = source.named()?;
            let overwrite = destination.meta.as_ref();
            copy_file(&source.dir, from, &destination.dir, to, overwrite, p)?;
            return Ok(json!({}));
        }
        keeps_private(fence, &source, &p.source)?;
        if source
            .meta
            .as_ref()
            .is_some_and(|meta| destination.trail.contains(&id_of(meta)))
        {
            return Err(invalid("a directory cannot be copied into itself"));
        }
        if destination.meta.is_some() {
            // Replacing one would delete what only it holds.
            let error = io::ErrorKind::AlreadyExists.into();
            return Err(failed(&error, &p.destination));
        }
        let from = source.open_dir().map_err(|e| failed(&e, &p.source))?;
        copy_directory(&from, &destination.dir, to, p, fence.closed(), MAX_DEPTH)?;
        Ok(json!({}))
    }
}

fn changed(uri: &str) -> RpcError {
    rpc_error(
        ahp_codes::CONFLICT,
        format!("the file changed since that etag: {uri}"),
    )
}

/// Refuse to move, copy or delete a directory with Labby's own state in it.
fn keeps_private(fence: &Fence, place: &Place, uri: &str) -> Result<(), RpcError> {
    if place.is_dir()
        && place
            .meta
            .as_ref()
            .is_some_and(|m| fence.holds_private(id_of(m)))
    {
        return Err(rpc_error(
            ahp_codes::PERMISSION_DENIED,
            format!("Labby's own state is in this directory: {uri}"),
        ));
    }
    Ok(())
}

/// Refuse to move, replace or delete a directory with a session's folder in it.
fn keeps_sessions(fence: &Fence, place: &Place, uri: &str) -> Result<(), RpcError> {
    let holds = |meta: &Metadata| meta.is_dir() && fence.holds_session(id_of(meta));
    if place.meta.as_ref().is_some_and(holds) {
        return Err(rpc_error(
            ahp_codes::PERMISSION_DENIED,
            format!("this directory is, or holds, the folder of one of your sessions: {uri}"),
        ));
    }
    Ok(())
}

/// Open a regular file without following a link or waiting on a pipe. `seen`
/// is what was there before, if anything.
fn open_file(
    dir: &Dir,
    name: &Path,
    seen: Option<&Metadata>,
    mut options: OpenOptions,
    uri: &str,
) -> Result<(File, Metadata), RpcError> {
    let regular = |meta: &Metadata| {
        if meta.is_dir() {
            Err(failed(&io::ErrorKind::IsADirectory.into(), uri))
        } else if meta.is_file() {
            Ok(())
        } else {
            Err(invalid(format!("not a regular file: {uri}")))
        }
    };
    // Checked first as well: only opening some devices already does something.
    seen.map_or(Ok(()), regular)?;
    options.follow(FollowSymlinks::No).nonblock(true);
    let fail = |error: io::Error| failed(&error, uri);
    let file = dir.open_with(name, &options).map_err(fail)?;
    let meta = file.metadata().map_err(fail)?;
    regular(&meta)?;
    Ok((file, meta))
}

/// Changes whenever the file does, as far as its times and size tell.
fn etag(meta: &Metadata) -> String {
    format!(
        "W/\"{:x}-{:x}-{:x}.{:x}-{:x}.{:x}\"",
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    )
}

fn read(fence: &Fence, p: &ResourceReadParams) -> Result<Value, RpcError> {
    let place = fence.existing(&p.uri, Last::Follow)?;
    let name = place.name.as_deref().unwrap_or(".".as_ref());
    let mut options = OpenOptions::new();
    options.read(true);
    let (file, meta) = open_file(
        &place.dir,
        name.as_ref(),
        place.meta.as_ref(),
        options,
        &p.uri,
    )?;
    read_out(file, meta.len(), p)
}

/// Open the file of a Code Mode run that an agent saved.
pub(super) fn open_saved(
    file: &canvases::ShownFile,
    max_bytes: u64,
) -> Result<(std::fs::File, u64), String> {
    let saved = file.saved.as_ref().ok_or("no run saved it")?;
    let (file, size) = open_in(vec![Grant::of_run(saved.folder.clone())], &file.uri)?;
    if size > max_bytes {
        return Err(super::keeping::too_large(max_bytes));
    }
    Ok((file, size))
}

/// Open a file that an agent shows from one of its session's `folders`.
pub(super) fn open_shown(
    folders: Vec<PathBuf>,
    file: &canvases::ShownFile,
) -> Result<std::fs::File, String> {
    let grants = folders.into_iter().map(Grant::of_run).collect();
    open_in(grants, &file.uri).map(|(file, _)| file)
}

fn open_in(grants: Vec<Grant>, uri: &str) -> Result<(std::fs::File, u64), String> {
    let opened = || {
        let place = Fence::new(grants, None)?.existing(uri, Last::Follow)?;
        let name = place.named()?;
        let mut options = OpenOptions::new();
        options.read(true);
        open_file(&place.dir, name, place.meta.as_ref(), options, uri)
    };
    let (file, meta) = opened().map_err(|error| error.message)?;
    Ok((file.into_std(), meta.len()))
}

/// The part of `file` that a request asks for. The file has `size` bytes.
fn read_out(
    mut file: impl io::Read + io::Seek,
    size: u64,
    p: &ResourceReadParams,
) -> Result<Value, RpcError> {
    let fail = |error: io::Error| failed(&error, &p.uri);
    let position = bytes(p.position, "position")?;
    let length = bytes(p.length, "length")?;
    let ranged = position.is_some() || length.is_some();
    let start = position.unwrap_or(0).min(size);
    // One byte more than a whole file may have shows that it is too large.
    let most = if ranged {
        length.unwrap_or(MAX_READ).min(MAX_READ)
    } else {
        MAX_READ + 1
    };
    let mut data = Vec::new();
    file.seek(SeekFrom::Start(start)).map_err(fail)?;
    file.take(most).read_to_end(&mut data).map_err(fail)?;
    if !ranged && data.len() as u64 > MAX_READ {
        return Err(invalid(format!(
            "the file has {size} bytes; read it in parts of at most {MAX_READ} with position and length"
        )));
    }
    let at_end = start + data.len() as u64 >= size;
    let text = if p.encoding == Some(ContentEncoding::Base64) {
        None
    } else {
        text_of(&data, ranged && !at_end)
    };
    let (data, encoding) = match text {
        Some(text) => (text.to_owned(), ContentEncoding::Utf8),
        None => (STANDARD.encode(&data), ContentEncoding::Base64),
    };
    result(&ResourceReadResult {
        data,
        encoding,
        content_type: None,
        size: ranged.then(|| i64::try_from(size).unwrap_or(i64::MAX)),
    })
}

/// `data` as text, if it is. With `cut`, a character that goes on after the
/// end is left out. Control characters grow sixfold as JSON, so data with many
/// of them is not text.
fn text_of(data: &[u8], cut: bool) -> Option<&str> {
    let text = match std::str::from_utf8(data) {
        Ok(text) => text,
        Err(error) if cut && error.error_len().is_none() && error.valid_up_to() > 0 => {
            std::str::from_utf8(&data[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    let control = |byte: &&u8| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t');
    let controls = text.as_bytes().iter().filter(control).count();
    (!text.contains('\0') && controls <= text.len() / 16).then_some(text)
}

fn list(fence: &Fence, p: &ResourceListParams) -> Result<Value, RpcError> {
    let fail = |error: io::Error| failed(&error, &p.uri);
    let place = fence.existing(&p.uri, Last::Follow)?;
    if !place.is_dir() {
        return Err(fail(io::ErrorKind::NotADirectory.into()));
    }
    let mut entries = Vec::new();
    let mut size = 0;
    for entry in place.open_dir().map_err(fail)?.entries().map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let kind = entry.file_type().map_err(fail)?;
        let name = entry.file_name();
        // A link counts as a directory when it leads to one in the folder.
        let directory =
            kind.is_dir() || (kind.is_symlink() && place.root.is_dir(place.inside.join(&name)));
        let entry = DirectoryEntry {
            name: name.to_string_lossy().into_owned(),
            r#type: if directory { "directory" } else { "file" }.to_owned(),
        };
        // As JSON, where a control character takes six bytes.
        let controls = entry.name.bytes().filter(u8::is_ascii_control).count();
        size += entry.name.len() + 5 * controls + 32;
        if size > MAX_LISTING {
            return Err(invalid(format!("too many files to list: {}", p.uri)));
        }
        entries.push(entry);
    }
    entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    result(&ResourceListResult { entries })
}

fn resolve(fence: &Fence, p: &ResourceResolveParams) -> Result<Value, RpcError> {
    let follow = p.follow_symlinks != Some(false);
    let last = if follow { Last::Follow } else { Last::Link };
    let place = fence.existing(&p.uri, last)?;
    let Some(meta) = &place.meta else {
        return Err(failed(&io::ErrorKind::NotFound.into(), &p.uri));
    };
    let time = |time: io::Result<cap_std::time::SystemTime>| {
        let time = jiff::Timestamp::try_from(time.ok()?.into_std()).ok()?;
        Some(time.to_string())
    };
    result(&ResourceResolveResult {
        uri: if follow {
            file_uri(&place.path)
        } else {
            p.uri.clone()
        },
        r#type: if meta.is_dir() {
            ResourceType::Directory
        } else if meta.is_symlink() {
            ResourceType::Symlink
        } else {
            ResourceType::File
        },
        size: (!meta.is_dir()).then(|| i64::try_from(meta.len()).unwrap_or(i64::MAX)),
        mtime: time(meta.modified()),
        ctime: time(meta.created()),
        content_type: None,
        etag: meta.is_file().then(|| etag(meta)),
    })
}

fn mkdir(fence: &Fence, p: &ResourceMkdirParams) -> Result<Value, RpcError> {
    let fail = |error: io::Error| failed(&error, &p.uri);
    let (place, missing) = fence.nearest(&p.uri)?;
    if !place.is_dir() {
        return Err(fail(io::ErrorKind::AlreadyExists.into()));
    }
    let mut dir = place.open_dir().map_err(fail)?;
    for name in missing {
        match dir.create_dir(&name) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(fail(error)),
            _ => {}
        }
        dir = step(&dir, name.as_ref(), fence.closed()).map_err(fail)?.0;
    }
    Ok(json!({}))
}

fn delete(fence: &Fence, p: &ResourceDeleteParams) -> Result<Value, RpcError> {
    let place = fence.existing(&p.uri, Last::Link)?;
    let name = place.named()?;
    keeps_private(fence, &place, &p.uri)?;
    keeps_sessions(fence, &place, &p.uri)?;
    if place.is_dir() && p.recursive == Some(true) {
        empty(&place.dir, name, &p.uri, fence.closed(), MAX_DEPTH)?;
    }
    let done = if place.is_dir() {
        place.dir.remove_dir(name)
    } else {
        place.dir.remove_file_or_symlink(name)
    };
    done.map(|()| json!({}))
        .map_err(|error| failed(&error, &p.uri))
}

/// Delete what is in the directory `name`. Links go, not what they lead to.
fn empty(
    parent: &Dir,
    name: &Path,
    uri: &str,
    closed: Closed,
    depth: usize,
) -> Result<(), RpcError> {
    let fail = |error: io::Error| failed(&error, uri);
    if depth == 0 {
        return Err(invalid(format!("too many nested directories: {uri}")));
    }
    let (dir, _) = step(parent, name, closed).map_err(fail)?;
    for entry in dir.entries().map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let name = entry.file_name();
        if entry.file_type().map_err(fail)?.is_dir() {
            empty(&dir, name.as_ref(), uri, closed, depth - 1)?;
            dir.remove_dir(&name).map_err(fail)?;
        } else {
            dir.remove_file_or_symlink(&name).map_err(fail)?;
        }
    }
    Ok(())
}

/// Copy one file. `overwrite` is the file already there, if any.
fn copy_file(
    from_dir: &Dir,
    from: &Path,
    to_dir: &Dir,
    to: &Path,
    overwrite: Option<&Metadata>,
    p: &ResourceCopyParams,
) -> Result<(), RpcError> {
    let mut options = OpenOptions::new();
    options.read(true);
    let seen = from_dir
        .symlink_metadata(from)
        .map_err(|error| failed(&error, &p.source))?;
    let (mut source, meta) = open_file(from_dir, from, Some(&seen), options, &p.source)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(overwrite.is_none());
    let (mut target, there) = open_file(to_dir, to, overwrite, options, &p.destination)?;
    if id_of(&meta) == id_of(&there) {
        // Emptying it first would lose it.
        return Ok(());
    }
    let fail = |error: io::Error| failed(&error, &p.destination);
    if overwrite.is_none() {
        // First, so that a private file's content is never open to others.
        target.set_permissions(mode_of(&meta)).map_err(fail)?;
    }
    target.set_len(0).map_err(fail)?;
    io::copy(&mut source, &mut target).map_err(fail)?;
    Ok(())
}

/// A file's permissions, without set-user-id and the like.
fn mode_of(meta: &Metadata) -> Permissions {
    Permissions::from_mode(meta.permissions().mode() & 0o777)
}

/// Copy a directory to a new one named `to`. Links are copied as links.
fn copy_directory(
    from: &Dir,
    parent: &Dir,
    to: &Path,
    p: &ResourceCopyParams,
    closed: Closed,
    depth: usize,
) -> Result<(), RpcError> {
    let fail_from = |error: io::Error| failed(&error, &p.source);
    let fail_to = |error: io::Error| failed(&error, &p.destination);
    if depth == 0 {
        return Err(invalid(format!(
            "too many nested directories: {}",
            p.source
        )));
    }
    let mode = mode_of(&from.dir_metadata().map_err(fail_from)?);
    // Open to others only once it is complete.
    let mut private = DirBuilder::new();
    private.mode(0o700);
    parent.create_dir_with(to, &private).map_err(fail_to)?;
    let (target, _) = step(parent, to, closed).map_err(fail_to)?;
    for entry in from.entries().map_err(fail_from)? {
        let entry = entry.map_err(fail_from)?;
        let kind = entry.file_type().map_err(fail_from)?;
        let name = entry.file_name();
        let name = Path::new(&name);
        if kind.is_dir() {
            let (inner, _) = step(from, name, closed).map_err(fail_from)?;
            copy_directory(&inner, &target, name, p, closed, depth - 1)?;
        } else if kind.is_symlink() {
            let leads = from.read_link_contents(name).map_err(fail_from)?;
            target.symlink_contents(leads, name).map_err(fail_to)?;
        } else if kind.is_file() {
            copy_file(from, name, &target, name, None, p)?;
        }
        // Pipes, sockets and devices have no content to copy.
    }
    target.set_permissions(".", mode).map_err(fail_to)
}
