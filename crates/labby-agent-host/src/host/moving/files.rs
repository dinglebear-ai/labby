//! Where the agents keep a session's history, and taking it out and putting
//! it in.
//!
//! Claude Code keeps `projects/<folder>/<id>.jsonl` under its config folder,
//! with a folder `<id>/` beside it for subagents and long tool output. Codex
//! keeps `sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl` under `CODEX_HOME`,
//! or the same file under `archived_sessions/`. A fork's file goes on from its
//! original's, so Codex needs both. Neither format is promised by its maker.
//! What is not found where it is expected is not moved.
//!
//! Everything here blocks.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::AgentHistory;
use crate::accounts::codex;

/// The most one move copies.
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// The most files one move copies.
const MAX_FILES: usize = 10_000;
/// How deep a folder is followed.
const MAX_DEPTH: usize = 32;
/// The longest folder name Claude Code uses as it is. It shortens a longer one
/// in a way of its own.
const MAX_PROJECT_NAME: usize = 200;

pub(super) type Outcome<T> = Result<T, String>;

/// What a file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Place {
    /// The agent's transcript, one a session. The name is the file's.
    Transcript,
    /// The transcript of a Codex session that this one is a fork of.
    Original,
    /// A file in the folder beside it. The name is the path in that folder.
    Beside,
    /// A file in the session's private folder, by its path there.
    Workspace,
}

/// One file of a session that moves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    /// Which of the session's chats it is of.
    #[serde(default)]
    pub(super) chat: usize,
    pub(super) place: Place,
    /// With `/` between its parts, on every system.
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) sha256: String,
    #[serde(default)]
    pub(super) executable: bool,
    /// It is an empty folder.
    #[serde(default)]
    pub(super) folder: bool,
}

/// Where one chat's files are.
#[derive(Default)]
pub(super) struct Source {
    pub(super) transcript: Option<Transcript>,
    /// With how much of each is wanted.
    pub(super) originals: Vec<(PathBuf, u64)>,
    pub(super) workspace: Option<PathBuf>,
}

/// A session's history as its agent keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Transcript {
    pub(super) main: PathBuf,
    pub(super) beside: PathBuf,
}

impl Transcript {
    fn new(main: PathBuf, id: &str) -> Self {
        let beside = main.with_file_name(id);
        Self { main, beside }
    }

    /// Where the transcript goes when the session leaves: next to where it
    /// was, so that it is one rename, under a name neither agent looks for.
    /// Codex finds a session by searching file names for its id, so the id is
    /// not in there as such.
    pub(super) fn kept(&self, id: &str) -> Self {
        let name = format!("labby-moved-{}", id.replace('-', ""));
        Self {
            main: self.main.with_file_name(&name),
            beside: self.main.with_file_name(format!("{name}-files")),
        }
    }
}

impl Transcript {
    /// Whether anything is where this session's files go.
    pub(super) fn is_taken(&self) -> Outcome<bool> {
        Ok(exists(&self.main)? || exists(&self.beside)?)
    }
}

/// Whether this is a session id as both agents make them. Only such an id
/// becomes part of a path.
pub(super) fn is_session_id(id: &str) -> bool {
    id.len() == 36
        && uuid::Uuid::try_parse(id).is_ok()
        && !id.bytes().any(|byte| byte.is_ascii_uppercase())
}

fn said(what: &str, error: &io::Error) -> String {
    format!("{what}: {}", error.kind())
}

fn exists(path: &Path) -> Outcome<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(said("could not look for the session's history", &error)),
    }
}

/// The entries of a folder; none when it is not there.
fn children(folder: &Path) -> Outcome<Vec<PathBuf>> {
    let failed = |error: io::Error| said("could not read the agent's history folder", &error);
    match std::fs::read_dir(folder) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.path()).map_err(failed))
            .collect(),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Vec::new())
        }
        Err(error) => Err(failed(error)),
    }
}

/// The history of agent session ID, if the agent has it. An id in two places
/// is refused: only one can be what the agent goes on with.
pub(super) fn find(history: &AgentHistory, id: &str) -> Outcome<Option<Transcript>> {
    if !is_session_id(id) {
        return Err("the agent's session has no id that can be moved".to_owned());
    }
    let mut found = Vec::new();
    match history {
        AgentHistory::Claude(config) => {
            for project in children(&config.join("projects"))? {
                let file = project.join(format!("{id}.jsonl"));
                if file.is_file() {
                    found.push(file);
                }
            }
        }
        AgentHistory::Codex(home) => {
            found = rollouts(home, id)?;
            if found.iter().any(|file| codex::is_compressed(file)) {
                return Err(
                    "Codex has compressed its history of this chat there, so it cannot move".into(),
                );
            }
        }
    }
    if found.len() > 1 {
        return Err("the agent has this session's history in more than one place".to_owned());
    }
    Ok(found.pop().map(|main| Transcript::new(main, id)))
}

/// Codex's files of session ID.
fn rollouts(home: &Path, id: &str) -> Outcome<Vec<PathBuf>> {
    codex::rollouts(home, id).map_err(|error| error.to_string())
}

/// Whether Codex keeps this transcript in its archive.
pub(super) fn is_archived(history: &AgentHistory, transcript: &Transcript) -> bool {
    matches!(history, AgentHistory::Codex(home)
        if transcript.main.starts_with(home.join("archived_sessions")))
}

/// The transcripts that TRANSCRIPT goes on from, and how much of each: a fork's
/// original up to where it branched off, and that one's, up to the first.
pub(super) fn originals(
    history: &AgentHistory,
    transcript: &Transcript,
) -> Outcome<Vec<(PathBuf, u64)>> {
    let AgentHistory::Codex(home) = history else {
        return Ok(Vec::new());
    };
    let mut files: Vec<(PathBuf, u64)> = Vec::new();
    loop {
        let last = files.last().map_or(&transcript.main, |(file, _)| file);
        let base = codex::base(last).map_err(|error| error.to_string())?;
        let Some((id, end)) = base else {
            return Ok(files);
        };
        let file = rollouts(home, &id)?
            .pop()
            .filter(|file| *file != transcript.main && files.iter().all(|(one, _)| one != file))
            .ok_or("this chat is a fork, and Codex does not have the chat it goes on from")?;
        codex::is_plain(&file).map_err(|error| error.to_string())?;
        let size = std::fs::metadata(&file)
            .map_err(|error| said("could not read the agent's history", &error))?
            .len();
        files.push((file, end.unwrap_or(size).min(size)));
    }
}

/// Whether a fork that stays needs a chat. GOING are the agent sessions that
/// are taken from the same place.
pub(super) fn is_needed(history: &AgentHistory, id: &str, going: &[String]) -> Outcome<bool> {
    match history {
        AgentHistory::Codex(home) => {
            codex::has_fork(home, id, going).map_err(|error| error.to_string())
        }
        AgentHistory::Claude(_) => Ok(false),
    }
}

/// The copy of a chat with an account that it ran under before, compressed or
/// not.
pub(super) fn find_copy(history: &AgentHistory, id: &str) -> Outcome<Option<Transcript>> {
    let AgentHistory::Codex(home) = history else {
        return Ok(None);
    };
    let mut files = rollouts(home, id)?;
    if files.len() > 1 {
        return Err("Codex has an old copy of this chat in more than one place".to_owned());
    }
    Ok(files.pop().map(|main| Transcript::new(main, id)))
}

/// What there is of a Codex session that comes.
pub(super) enum There {
    Nothing,
    /// All that came, or more.
    Enough,
    /// The beginning of what came.
    Less(PathBuf),
}

/// What Codex has of the session whose transcript was RECEIVED. It can have a
/// copy that a fork brought along, and only ever adds to a file.
pub(super) fn there(history: &AgentHistory, entry: &Entry, received: &Path) -> Outcome<There> {
    let AgentHistory::Codex(home) = history else {
        return Ok(There::Nothing);
    };
    let is_original = entry.place == Place::Original;
    let files = rollouts(home, &rollout_id(&entry.name)?)?;
    let file = match files.as_slice() {
        [] => return Ok(There::Nothing),
        [file] => file,
        _ => return Err("the agent has this session's history in more than one place".into()),
    };
    let is_packed = codex::is_compressed(file);
    let failed = |error: io::Error| said("could not read the agent's history", &error);
    if is_same(file, entry) {
        Ok(There::Enough)
    } else if !is_packed && begins_with(received, file).map_err(failed)? {
        Ok(There::Less(file.clone()))
    } else if is_original && begins_with(file, received).map_err(failed)? {
        Ok(There::Enough)
    } else if is_packed {
        Err("Codex has compressed its history of this chat there, and it is not all of it".into())
    } else {
        Err("this machine's agent already has the session, with other messages in it".into())
    }
}

/// The session id in the name of a rollout.
pub(super) fn rollout_id(name: &str) -> Outcome<String> {
    codex::id_in(Path::new(name))
        .map(|id| id.to_string())
        .ok_or_else(|| "the session's history has an unexpected file name".to_owned())
}

/// Whether the file ALL begins with everything in PART.
fn begins_with(all: &Path, part: &Path) -> io::Result<bool> {
    let (size, hash) = digest(part)?;
    let beginning = codex::read(all)?.take(size);
    Ok(digest_of(beginning)? == (size, hash))
}

/// Where the transcript called NAME goes on this machine, for a session that
/// runs in CWD.
pub(super) fn place(
    history: &AgentHistory,
    id: &str,
    name: &str,
    cwd: &Path,
) -> Outcome<Transcript> {
    let unexpected = || "the session's history has an unexpected file name".to_owned();
    if !is_session_id(id) {
        return Err(unexpected());
    }
    let main = match history {
        AgentHistory::Claude(config) => {
            if name != format!("{id}.jsonl") {
                return Err(unexpected());
            }
            // As Claude Code names a project's folder.
            let cwd = std::fs::canonicalize(cwd)
                .map_err(|error| said("could not open the working folder", &error))?;
            let cwd = cwd.to_string_lossy();
            // Windows' long form of a path, which Claude Code does not use.
            let project: String = cwd
                .strip_prefix(r"\\?\")
                .unwrap_or(&cwd)
                .encode_utf16()
                .map(|unit| match u8::try_from(unit) {
                    Ok(byte) if byte.is_ascii_alphanumeric() => char::from(byte),
                    _ => '-',
                })
                .collect();
            if project.len() > MAX_PROJECT_NAME {
                return Err("the working folder's path is too long to move a session to".into());
            }
            config.join("projects").join(project).join(name)
        }
        AgentHistory::Codex(home) => {
            // rollout-2026-12-25T07-48-04-<id>.jsonl
            let time = name
                .strip_prefix("rollout-")
                .and_then(|rest| rest.strip_suffix(&format!("-{id}.jsonl")))
                .filter(|time| {
                    time.len() == 19
                        && time.bytes().enumerate().all(|(at, byte)| match at {
                            4 | 7 | 13 | 16 => byte == b'-',
                            10 => byte == b'T',
                            _ => byte.is_ascii_digit(),
                        })
                })
                .ok_or_else(unexpected)?;
            home.join("sessions")
                .join(&time[..4])
                .join(&time[5..7])
                .join(&time[8..10])
                .join(name)
        }
    };
    Ok(Transcript::new(main, id))
}

/// A name another Labby sent, as a path that stays inside the folder it is
/// joined to.
pub(super) fn inside(name: &str) -> Outcome<PathBuf> {
    let plain = !name.is_empty()
        && name.len() <= 4096
        && !name.contains(['\\', '\0'])
        && !(cfg!(windows) && name.contains(':'))
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    let path: PathBuf = name.split('/').collect();
    if plain
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        Ok(path)
    } else {
        Err("the session has a file with a name that cannot be moved".to_owned())
    }
}

/// Everything that moves: for each chat its transcript first and the rest by
/// name, with where each file is now, and how many links and other special
/// files stay behind.
pub(super) fn list(chats: &[Source]) -> Outcome<(Vec<Entry>, Vec<PathBuf>, usize)> {
    let mut files = Vec::new();
    let mut skipped = 0;
    for (chat, source) in chats.iter().enumerate() {
        let mut own = Vec::new();
        let originals = source.originals.iter();
        own.extend(originals.map(|(file, _)| (Place::Original, file.clone(), String::new())));
        if let Some(there) = &source.transcript {
            own.push((Place::Transcript, there.main.clone(), String::new()));
            walk(&there.beside, "", Place::Beside, 0, &mut own, &mut skipped)?;
        }
        if let Some(workspace) = &source.workspace {
            walk(workspace, "", Place::Workspace, 0, &mut own, &mut skipped)?;
        }
        own.sort_by(|a, b| (a.0 as u8, &a.2).cmp(&(b.0 as u8, &b.2)));
        files.extend(own.into_iter().map(|file| (chat, file)));
        within_limits(files.len(), 0)?;
    }
    let mut total = 0;
    let mut entries = Vec::with_capacity(files.len());
    let mut paths = Vec::with_capacity(files.len());
    for (chat, (place, path, mut name)) in files {
        if matches!(place, Place::Transcript | Place::Original) {
            name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned();
        }
        let failed = |error: io::Error| said("could not read the session's files", &error);
        let about = std::fs::metadata(&path).map_err(failed)?;
        let folder = about.is_dir();
        let mut originals = chats[chat].originals.iter();
        let part = originals.find(|(file, _)| place == Place::Original && *file == path);
        let (size, sha256) = if folder {
            digest_of(io::empty())
        } else {
            let wanted = part.map_or(about.len(), |(_, wanted)| *wanted);
            total += wanted;
            within_limits(0, total)?;
            match part {
                Some(_) => File::open(&path).and_then(|file| digest_of(file.take(wanted))),
                None => digest(&path),
            }
        }
        .map_err(failed)?;
        entries.push(Entry {
            chat,
            place,
            name,
            size,
            sha256,
            executable: !folder && is_executable(&about),
            folder,
        });
        paths.push(path);
    }
    Ok((entries, paths, skipped))
}

/// Refuse more than one move copies.
pub(super) fn within_limits(files: usize, bytes: u64) -> Outcome<()> {
    if files > MAX_FILES {
        return Err(format!(
            "the session has over {MAX_FILES} files, the most that can be moved"
        ));
    }
    if bytes > MAX_BYTES {
        return Err("the session's files are over 2 GiB, the most that can be moved".into());
    }
    Ok(())
}

fn walk(
    folder: &Path,
    prefix: &str,
    place: Place,
    depth: usize,
    files: &mut Vec<(Place, PathBuf, String)>,
    skipped: &mut usize,
) -> Outcome<()> {
    // A link in place of the folder itself leads elsewhere too.
    if std::fs::symlink_metadata(folder).is_ok_and(|about| !about.is_dir()) {
        *skipped += 1;
        return Ok(());
    }
    if depth > MAX_DEPTH {
        return Err(format!(
            "the session's folders are over {MAX_DEPTH} deep, too deep to move"
        ));
    }
    for path in children(folder)? {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("the session has a file with a name that cannot be moved")?;
        let name = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        inside(&name)?;
        let about = std::fs::symlink_metadata(&path)
            .map_err(|error| said("could not read the session's files", &error))?;
        if about.is_dir() {
            let before = files.len();
            walk(&path, &name, place, depth + 1, files, skipped)?;
            // An empty one can matter, as `.git/refs` does.
            if files.len() == before {
                files.push((place, path, name));
            }
        } else if about.is_file() {
            files.push((place, path, name));
            within_limits(files.len(), 0)?;
        } else {
            *skipped += 1;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(about: &std::fs::Metadata) -> bool {
    std::os::unix::fs::PermissionsExt::mode(&about.permissions()) & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

/// A file's size and SHA-256, both of the same reading.
pub(super) fn digest(path: &Path) -> io::Result<(u64, String)> {
    digest_of(File::open(path)?)
}

fn digest_of(mut file: impl Read) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    let mut size = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        size += read as u64;
    }
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok((size, hex))
}

pub(super) fn is_same(path: &Path, entry: &Entry) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|about| about.is_file() && about.len() == entry.size)
        && digest(path).is_ok_and(|(size, sha256)| size == entry.size && sha256 == entry.sha256)
}

/// Up to LENGTH bytes of a file from OFFSET on.
pub(super) fn read_part(path: &Path, offset: u64, length: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut part = Vec::with_capacity(length);
    file.take(length as u64).read_to_end(&mut part)?;
    Ok(part)
}

/// Add PART to a file that has to be OFFSET long so far.
pub(super) fn append_part(path: &Path, offset: u64, part: &[u8]) -> Outcome<()> {
    let failed = |error: io::Error| said("could not write the session's files", &error);
    let mut file = private(OpenOptions::new().create(true).append(true))
        .open(path)
        .map_err(failed)?;
    if file.metadata().map_err(failed)?.len() != offset {
        return Err("a part of the session's files is missing".to_owned());
    }
    file.write_all(part).map_err(failed)
}

/// Make received files last through a power cut.
pub(super) fn keep(paths: &[PathBuf]) -> io::Result<()> {
    for path in paths {
        OpenOptions::new().append(true).open(path)?.sync_all()?;
    }
    paths
        .first()
        .and_then(|path| path.parent())
        .map_or(Ok(()), settle)
}

/// Files that hold a conversation are only for the user Labby runs as.
#[cfg_attr(not(unix), allow(clippy::needless_pass_by_ref_mut))]
fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

pub(in crate::host) fn private_folder(folder: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

/// Make a rename in this folder last through a power cut.
fn settle(folder: &Path) -> io::Result<()> {
    if cfg!(unix) {
        File::open(folder)?.sync_all()?;
    }
    Ok(())
}

/// Write a small file whole or not at all.
pub(super) fn write_whole(path: &Path, content: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    private_folder(folder)?;
    // Only for this user, as all temporary files are.
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    settle(folder)
}

/// Take a session's history away from its agent, to KEPT. The transcript goes
/// first: without it the agent has no such session.
pub(super) fn take_away(from: &Transcript, kept: &Transcript) -> Outcome<()> {
    let failed = |error: io::Error| said("could not take the history away from the agent", &error);
    std::fs::rename(&from.main, &kept.main).map_err(failed)?;
    take_rest(from, kept)
}

/// The part of [`take_away`] after the transcript.
fn take_rest(from: &Transcript, kept: &Transcript) -> Outcome<()> {
    let failed = |error: io::Error| said("could not take the history away from the agent", &error);
    if exists(&from.beside)? && !exists(&kept.beside)? {
        std::fs::rename(&from.beside, &kept.beside).map_err(failed)?;
    }
    settle(from.main.parent().unwrap_or(Path::new("."))).map_err(failed)
}

/// Undo [`take_away`], the transcript last.
pub(super) fn give_back(from: &Transcript, kept: &Transcript) -> Outcome<()> {
    let failed = |error: io::Error| said("could not give the history back to the agent", &error);
    if exists(&kept.beside)? && !exists(&from.beside)? {
        std::fs::rename(&kept.beside, &from.beside).map_err(failed)?;
    }
    if exists(&kept.main)? {
        if exists(&from.main)? {
            return Err("the agent began a new history of the session meanwhile".to_owned());
        }
        std::fs::rename(&kept.main, &from.main).map_err(failed)?;
    }
    settle(from.main.parent().unwrap_or(Path::new("."))).map_err(failed)
}

/// Whether the session that left is still kept. The agent can have the
/// beginning of it again, for a fork that came.
pub(super) fn is_kept(kept: &Transcript) -> Outcome<bool> {
    exists(&kept.main)
}

/// Refuse names that this machine's disk does not keep apart, by making a file
/// for each below FOLDER. Which those are differs: by case, by how an accent is
/// written, or a file and a folder of one name.
pub(super) fn try_names(folder: &Path, entries: &[Entry]) -> Outcome<()> {
    for entry in entries {
        let root = folder.join(format!("{}-{}", entry.chat, entry.place as u8));
        let path = root.join(inside(&entry.name)?);
        let made = private_folder(path.parent().unwrap_or(&root)).and_then(|()| {
            if entry.folder {
                std::fs::create_dir(&path)
            } else {
                private(OpenOptions::new().write(true).create_new(true))
                    .open(&path)
                    .map(drop)
            }
        });
        made.map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory => {
                "the session has two files whose names are the same on this machine".to_owned()
            }
            _ => said("this machine cannot have a file of the session", &error),
        })?;
    }
    std::fs::remove_dir_all(folder)
        .map_err(|error| said("could not remove a file of the session", &error))
}

/// Copy a received file to where it belongs. One that is there already must be
/// the same: nothing is ever replaced.
pub(super) fn put(received: &Path, entry: &Entry, target: &Path) -> Outcome<()> {
    if entry.folder {
        return private_folder(target)
            .map_err(|error| said("could not put the session's files in place", &error));
    }
    if exists(target)? {
        return if is_same(target, entry) {
            Ok(())
        } else {
            Err("another file is in the place of one of the session's files".to_owned())
        };
    }
    write_copy(received, entry, target, false)
}

/// [`put`] over a file of which [`there`] said that it has [`There::Less`].
pub(super) fn put_over(received: &Path, entry: &Entry, target: &Path) -> Outcome<()> {
    write_copy(received, entry, target, true)
}

fn write_copy(received: &Path, entry: &Entry, target: &Path, over: bool) -> Outcome<()> {
    let failed = |error: io::Error| said("could not put the session's files in place", &error);
    if !is_same(received, entry) {
        return Err("a file of the session was damaged after it arrived".to_owned());
    }
    let folder = target.parent().unwrap_or(Path::new("."));
    private_folder(folder).map_err(failed)?;
    let copy = || {
        let mut new = tempfile::NamedTempFile::new_in(folder)?;
        io::copy(&mut File::open(received)?, &mut new)?;
        #[cfg(unix)]
        if entry.executable {
            use std::os::unix::fs::PermissionsExt as _;
            new.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
        new.as_file().sync_all()?;
        if over {
            new.persist(target)?;
        } else {
            new.persist_noclobber(target)?;
        }
        settle(folder)
    };
    copy().map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_history_the_agent_began_anew_does_not_pass_for_the_kept_one() {
        let folder = tempfile::tempdir().unwrap();
        let id = "40daa2cf-304c-4639-9dc3-37de02c7e6b4";
        let from = Transcript::new(folder.path().join(format!("{id}.jsonl")), id);
        std::fs::write(&from.main, "all").unwrap();
        let kept = from.kept(id);
        take_away(&from, &kept).unwrap();
        std::fs::write(&from.main, "new").unwrap();
        give_back(&from, &kept).unwrap_err();
        assert_eq!(std::fs::read(&kept.main).unwrap(), b"all");
        std::fs::remove_file(&from.main).unwrap();
        give_back(&from, &kept).unwrap();
        assert_eq!(std::fs::read(&from.main).unwrap(), b"all");
    }
}
