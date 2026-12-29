//! What `git` says of a folder's uncommitted changes.
//!
//! Labby runs `git` outside the agents' sandbox, in repositories that agents
//! write to, and a repository's configuration can name programs: hooks, file
//! monitors, diff programs, content filters. An agent can also change it
//! between two commands. So only commands that run nothing read it, to find the
//! repository and a few plain settings. The others get a `git` folder of
//! Labby's own, with those settings, the last commit's id and a copy of the
//! index, and take only the objects from the repository. They do not read the
//! person's own configuration either: Git LFS, for one, lets the repository
//! name programs. That folder is in Labby's private one, since sandboxes let
//! agents write to the temporary folder, and what is in it can name programs.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use cap_fs_ext::OpenOptionsSyncExt as _;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;

use super::super::{etag, open_file};

/// The settings that say what a file's content is and whether it changed.
const SETTINGS: &[&str] = &[
    "core.attributesfile",
    "core.autocrlf",
    "core.checkstat",
    "core.eol",
    "core.excludesfile",
    "core.filemode",
    "core.ignorecase",
    "core.precomposeunicode",
    "core.symlinks",
    "core.trustctime",
];

/// Most repositories that borrow objects from one another; `git` has the same
/// limit.
const MAX_BORROWED: usize = 5;

/// Most folders of borrowed objects, and most bytes of one list of them.
const MAX_LENDERS: usize = 100;
const MAX_LENDERS_LIST: u64 = 64 << 10;

/// Most bytes of an index. One with a million files has about 100 MiB.
const MAX_INDEX: u64 = 128 << 20;

/// Where Labby's own `git` folders are, below its private folder.
const OWN_FOLDERS: &str = "agent-host/git";

/// A `git` folder this old is one that Labby did not get to delete.
const LEFT_BEHIND: Duration = Duration::from_hours(1);

/// Most files in one changeset. With more, a folder of build output is most
/// likely not ignored, and no client could show the list.
const MAX_FILES: usize = 3000;

/// Most bytes of `git`'s lists.
const MAX_OUTPUT: u64 = 8 << 20;

/// How long one `git` command may take.
const PATIENCE: Duration = Duration::from_secs(60);

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::host::resources) enum Failure {
    /// The folder is in no repository.
    NotARepository,
    /// The repository's own data is Labby's.
    Private,
    /// The folder holds Labby's own state, or there is none.
    NoFolder,
    TooManyFiles,
    TooLarge,
    /// `git` is missing.
    NoGit,
    /// `git` failed or took too long.
    Git(String),
}

impl Failure {
    /// The AHP `errorType`.
    pub(super) const fn kind(&self) -> &'static str {
        match self {
            Self::NotARepository => "notARepository",
            Self::Private | Self::NoFolder => "permissionDenied",
            Self::TooManyFiles => "tooManyFiles",
            Self::TooLarge => "tooLarge",
            Self::NoGit | Self::Git(_) => "gitFailed",
        }
    }

    /// Whether nothing says which of the folder's files are ignored.
    pub(in crate::host::resources) const fn knows_no_ignored(&self) -> bool {
        matches!(self, Self::NotARepository | Self::NoFolder | Self::NoGit)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotARepository => f.write_str("this folder is not in a git repository"),
            Self::Private => f.write_str("this folder's git repository is Labby's own state"),
            Self::NoFolder => f.write_str(
                "Labby has no folder of its own that this session's agent cannot write to",
            ),
            Self::TooManyFiles => write!(
                f,
                "more than {MAX_FILES} files are changed; add generated files to .gitignore"
            ),
            Self::TooLarge => f.write_str("the file is too large"),
            Self::NoGit => {
                f.write_str("git is not installed on this machine, or the folder is gone")
            }
            Self::Git(message) => f.write_str(message),
        }
    }
}

/// One side of a change that `git` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Blob {
    pub(super) id: String,
    pub(super) mode: u32,
}

impl Blob {
    /// `None` for the absent side of an added or deleted file.
    fn parse(mode: &str, id: &str) -> Option<Self> {
        let mode = u32::from_str_radix(mode, 8).ok()?;
        (mode != 0).then(|| Self {
            id: id.to_owned(),
            mode,
        })
    }

    pub(super) const fn is_file(&self) -> bool {
        self.mode & 0o170_000 == 0o100_000
    }

    pub(super) const fn is_executable(&self) -> bool {
        self.mode & 0o111 != 0
    }
}

/// A file that is not as the last commit has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Change {
    /// Below [`Repo::top`].
    pub(super) path: PathBuf,
    /// The committed file; `None` for a new one.
    pub(super) before: Option<Blob>,
    /// The staged file; `None` when it is staged as deleted or not tracked.
    pub(super) staged: Option<Blob>,
    /// It is in the index, if only by name (`git add -N`).
    pub(super) tracked: bool,
    /// A merge left it with conflicts.
    pub(super) conflicted: bool,
    /// Lines added and removed. `None` for a binary file, and for one `git`
    /// does not track.
    pub(super) lines: Option<(i64, i64)>,
}

/// The repository a folder is in, as it is when opened.
#[derive(Debug)]
pub(super) struct Repo {
    /// Its working tree, free of links.
    pub(super) top: PathBuf,
    /// The folder below `top` whose changes are asked for.
    scope: PathBuf,
    /// Where its objects are.
    objects: PathBuf,
    settings: Vec<(String, OsString)>,
    /// It has a commit.
    born: bool,
    /// Labby's own `git` folder for it.
    own: tempfile::TempDir,
    /// The repository's own folder, and the etag of the index in it that was
    /// copied.
    data: Arc<Dir>,
    index: Option<String>,
}

fn failed(what: &str) -> impl Fn(io::Error) -> Failure {
    move |error| Failure::Git(format!("{what}: {}", error.kind()))
}

/// Run file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    // A disk that hangs never comes back.
    match tokio::time::timeout(PATIENCE, tokio::task::spawn_blocking(work)).await {
        Ok(done) => {
            done.unwrap_or_else(|_| Err(Failure::Git("reading the repository failed".to_owned())))
        }
        Err(_) => Err(Failure::Git(format!(
            "reading the repository took longer than {} seconds",
            PATIENCE.as_secs()
        ))),
    }
}

/// The files below `folder` that its repository tracks or does not ignore, by
/// their paths in it and each ended by NUL. A repository in it is one name that
/// ends in `/`. Not all of them when they take more than `most` bytes. `own` is a
/// folder in `private` that an agent works in, so repositories in it are its own.
pub(in crate::host::resources) async fn list_files(
    folder: &Path,
    private: &Path,
    own: Option<&Path>,
    most: u64,
) -> Result<Vec<u8>, Failure> {
    let repo = Repo::open_in(folder, private, own).await?;
    let args = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
    ];
    let scope = repo.scope.as_os_str();
    let scope = if scope.is_empty() {
        OsStr::new(".")
    } else {
        scope
    };
    let (mut listed, cut) = run_some(repo.command(&args, &[scope]), most).await?;
    if cut {
        let whole = listed.iter().rposition(|byte| *byte == 0);
        listed.truncate(whole.map_or(0, |last| last + 1));
    }
    if repo.scope.as_os_str().is_empty() {
        return Ok(listed);
    }
    let mut above = repo.scope.as_os_str().as_bytes().to_vec();
    above.push(b'/');
    let below = listed.split_inclusive(|byte| *byte == 0);
    let below = below.filter_map(|path| path.strip_prefix(above.as_slice()));
    Ok(below.flatten().copied().collect())
}

impl Repo {
    /// Find the repository `folder` is in. `folder` is free of links. One
    /// whose data lies in `private`, Labby's own folder, is refused, and so is
    /// a folder around that, where agents could change what `git` runs.
    pub(super) async fn open(folder: &Path, private: &Path) -> Result<Self, Failure> {
        Self::open_in(folder, private, None).await
    }

    /// [`Self::open`], which refuses nothing in `own`, a folder in `private`.
    async fn open_in(folder: &Path, private: &Path, own: Option<&Path>) -> Result<Self, Failure> {
        // These only read, and none of them needs an object: a missing one
        // would be fetched the way the repository says.
        let ask = async |args: &[&str]| {
            let mut command = command(folder);
            command.args(args);
            run(command, MAX_OUTPUT).await
        };
        let found = ask(&["rev-parse", "--show-toplevel", "--absolute-git-dir"]).await;
        let found = found.map_err(|failure| match failure {
            Failure::Git(message)
                if message.contains("not a git repository")
                    // The folder is a repository's own data, not its files.
                    || message.contains("must be run in a work tree") =>
            {
                Failure::NotARepository
            }
            other => other,
        })?;
        let common = ask(&["rev-parse", "--git-common-dir"]).await?;
        let head = match ask(&["rev-parse", "--quiet", "--verify", "HEAD"]).await {
            Ok(id) => Some(id),
            // How it says that there is no commit yet.
            Err(Failure::Git(message)) if message.is_empty() => None,
            Err(failure) => return Err(failure),
        };
        let listed = ask(&["config", "--null", "--list"]).await?;
        let mut settings = Vec::new();
        let mut format = None;
        // `<key> LF <value> NUL`; the last one of a key counts.
        for line in listed.split(|byte| *byte == 0) {
            let mut fields = line.splitn(2, |byte| *byte == b'\n');
            let key = fields.next().and_then(|key| std::str::from_utf8(key).ok());
            // A key alone means yes.
            let value = OsString::from_vec(fields.next().unwrap_or(b"true").to_vec());
            match key {
                Some("extensions.objectformat") => format = Some(value),
                Some(key) if SETTINGS.contains(&key) => settings.push((key.to_owned(), value)),
                _ => {}
            }
        }
        let sha256 = format.is_some_and(|format| format == "sha256");
        let (folder, private) = (folder.to_owned(), private.to_owned());
        let own = own.map(Path::to_owned);
        blocking(move || {
            let is_labbys = |dir: &Path| {
                let is_own = own.as_ref().is_some_and(|own| dir.starts_with(own));
                dir.starts_with(&private) && !is_own
            };
            let real = |line: &[u8]| {
                std::fs::canonicalize(folder.join(OsStr::from_bytes(line)))
                    .map_err(failed("git's own folder"))
            };
            let mut lines = found.split(|byte| *byte == b'\n');
            let top = real(lines.next().unwrap_or_default())?;
            let data = real(lines.next().unwrap_or_default())?;
            let common = real(common.strip_suffix(b"\n").unwrap_or(&common))?;
            let objects = common.join("objects");
            let mine = [&top, &data, &common];
            if mine.iter().any(|dir| is_labbys(dir)) {
                return Err(Failure::Private);
            }
            stays_out(&objects, &is_labbys)?;
            if private.starts_with(&folder) {
                return Err(Failure::NoFolder);
            }
            // `core.worktree` can name a tree that the folder is not in.
            let scope = folder.strip_prefix(&top);
            let scope = scope.map_err(|_| Failure::NotARepository)?.to_owned();
            let real_data = data;
            let data = Dir::open_ambient_dir(&real_data, ambient_authority())
                .map_err(failed("git's own folder"))?;
            let own = own_folder(&private, head.as_deref(), sha256, &common)
                .map_err(failed("a folder for git"))?;
            let index = copy_index(&data, &own.path().join("index"))?;
            if index.is_some() {
                shared_indexes(&data, own.path(), &real_data).map_err(failed("git's index"))?;
            }
            Ok(Self {
                top,
                scope,
                objects,
                settings,
                born: head.is_some(),
                own,
                data: Arc::new(data),
                index,
            })
        })
        .await
    }

    /// The folder whose changes are asked for, free of links.
    pub(super) fn folder(&self) -> PathBuf {
        self.top.join(&self.scope)
    }

    /// The folder's changed files, by path. Other repositories in it have
    /// changes of their own and are left out.
    pub(super) async fn changes(&self) -> Result<Vec<Change>, Failure> {
        let scope = if self.scope.as_os_str().is_empty() {
            OsStr::new(".")
        } else {
            self.scope.as_os_str()
        };
        let listed = self
            .git(
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--no-renames",
                    "--untracked-files=all",
                    "--ignore-submodules=all",
                    "--",
                ],
                &[scope],
                MAX_OUTPUT,
            )
            .await
            .map_err(too_many)?;
        let mut changes = parse_status(&listed)?;
        if changes.len() > MAX_FILES {
            return Err(Failure::TooManyFiles);
        }
        let head = if self.born {
            "HEAD".to_owned()
        } else {
            // An empty tree.
            let args = ["hash-object", "-t", "tree", "--stdin"];
            let id = self.git(&args, &[], MAX_OUTPUT).await?;
            String::from_utf8_lossy(&id).trim().to_owned()
        };
        let counted = self
            .git(
                &[
                    "diff",
                    "--numstat",
                    "-z",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--ignore-submodules=all",
                    &head,
                    "--",
                ],
                &[scope],
                MAX_OUTPUT,
            )
            .await
            .map_err(too_many)?;
        for change in changes.values_mut().filter(|c| c.before.is_some()) {
            // Staged only: the file itself is as committed.
            change.lines = Some((0, 0));
        }
        for line in counted.split(|byte| *byte == 0) {
            let mut fields = line.splitn(3, |byte| *byte == b'\t');
            let count = |field: Option<&[u8]>| std::str::from_utf8(field?).ok()?.parse().ok();
            let lines = count(fields.next()).zip(count(fields.next()));
            if let Some(path) = fields.next()
                && let Some(change) = changes.get_mut(Path::new(OsStr::from_bytes(path)))
            {
                change.lines = lines;
            }
        }
        Ok(changes.into_values().collect())
    }

    /// The content `git` holds under `id`, as it holds it.
    pub(super) async fn blob(&self, id: &str, most: u64) -> Result<Vec<u8>, Failure> {
        self.git(&["cat-file", "blob", id], &[], most).await
    }

    /// The committed content of a file as it is on disk after a checkout, with
    /// the line endings that the repository asks for.
    pub(super) async fn checked_out(
        &self,
        path: &Path,
        blob: &Blob,
        most: u64,
    ) -> Result<Vec<u8>, Failure> {
        let attr = ["check-attr", "-z", "filter", "--"];
        let named = self.git(&attr, &[path.as_os_str()], MAX_OUTPUT).await?;
        // `<path> NUL filter NUL <name> NUL`
        let filter = named.split(|byte| *byte == 0).nth(2).unwrap_or_default();
        if !matches!(filter, b"unspecified" | b"unset") {
            return Err(Failure::Git(format!(
                "this file goes through the content filter {:?}, which Labby does not run",
                String::from_utf8_lossy(filter)
            )));
        }
        let mut of = OsString::from("--path=");
        of.push(path);
        let args = ["cat-file", "--filters"];
        self.git(&args, &[&of, OsStr::new(&blob.id)], most).await
    }

    /// Stage one file as the last commit has it, and nothing else. Fails when
    /// the index has changed since the repository was opened.
    pub(super) async fn unstage(&self, change: &Change) -> Result<(), Failure> {
        let Some(seen) = self.index.clone() else {
            return Ok(());
        };
        // Not `git reset`: a file's name there also means what is below it.
        let path = change.path.as_os_str();
        if let Some(blob) = &change.before {
            let mut entry = OsString::from(format!("{:o},{},", blob.mode, blob.id));
            entry.push(path);
            let args = ["update-index", "--add", "--cacheinfo"];
            self.git(&args, &[&entry], MAX_OUTPUT).await?;
        } else {
            let args = ["update-index", "--force-remove", "--"];
            self.git(&args, &[path], MAX_OUTPUT).await?;
        }
        let (data, own) = (Arc::clone(&self.data), self.own.path().join("index"));
        blocking(move || replace_index(&data, &own, &seen)).await
    }

    /// Run `git` at the top of the repository with Labby's own folder for it.
    async fn git(&self, args: &[&str], rest: &[&OsStr], most: u64) -> Result<Vec<u8>, Failure> {
        run(self.command(args, rest), most).await
    }

    fn command(&self, args: &[&str], rest: &[&OsStr]) -> Command {
        let mut command = command(&self.top);
        command
            .env("GIT_DIR", self.own.path())
            .env("GIT_WORK_TREE", &self.top)
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", (self.settings.len() + 1).to_string());
        // An index that is written goes back whole, not in parts.
        let whole = ("core.splitIndex".to_owned(), OsString::from("false"));
        for (index, (key, value)) in self.settings.iter().chain([&whole]).enumerate() {
            command.env(format!("GIT_CONFIG_KEY_{index}"), key);
            command.env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        command.args(args).args(rest);
        command
    }
}

/// Refuse objects that lie in Labby's own state, or are borrowed from there.
fn stays_out(objects: &Path, is_labbys: &impl Fn(&Path) -> bool) -> Result<(), Failure> {
    let odd = || {
        Failure::Git(
            "this repository borrows objects in a way that Labby does not follow".to_owned(),
        )
    };
    let fail = failed("git's list of borrowed objects");
    let mut folders = vec![(objects.to_owned(), 0)];
    let mut at = 0;
    while let Some((objects, depth)) = folders.get(at).cloned() {
        at += 1;
        for dir in [objects.clone(), objects.join("pack")] {
            if std::fs::canonicalize(dir).is_ok_and(|real| is_labbys(&real)) {
                return Err(Failure::Private);
            }
        }
        let Ok(info) = Dir::open_ambient_dir(objects.join("info"), ambient_authority()) else {
            continue;
        };
        // `git` follows a link there, which only names more folders to refuse.
        let mut options = OpenOptions::new();
        options.read(true).nonblock(true);
        let list = match info.open_with("alternates", &options) {
            Ok(list) => list,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(odd()),
        };
        if !list.metadata().map_err(&fail)?.is_file() {
            return Err(odd());
        }
        let mut lines = Vec::new();
        let mut list = list.take(MAX_LENDERS_LIST + 1);
        list.read_to_end(&mut lines).map_err(&fail)?;
        if lines.len() as u64 > MAX_LENDERS_LIST {
            return Err(odd());
        }
        for line in lines.split(|byte| *byte == b'\n') {
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            // `git` stops there too, and it can quote names.
            if depth == MAX_BORROWED || folders.len() > MAX_LENDERS || line.starts_with(b"\"") {
                return Err(odd());
            }
            folders.push((objects.join(OsStr::from_bytes(line)), depth + 1));
        }
    }
    Ok(())
}

/// Make a `git` folder that says no more than the last commit's id and how
/// objects are named. The ignore and attribute lists are the repository's.
fn own_folder(
    private: &Path,
    head: Option<&[u8]>,
    sha256: bool,
    common: &Path,
) -> io::Result<tempfile::TempDir> {
    let folders = private.join(OWN_FOLDERS);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(&folders)?;
    let own = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(folders)?;
    let config = if sha256 {
        "[core]\nrepositoryformatversion = 1\n[extensions]\nobjectformat = sha256\n"
    } else {
        "[core]\nrepositoryformatversion = 0\n"
    };
    std::fs::write(own.path().join("config"), config)?;
    std::fs::write(
        own.path().join("HEAD"),
        head.unwrap_or(b"ref: refs/heads/none\n"),
    )?;
    std::fs::create_dir(own.path().join("refs"))?;
    std::os::unix::fs::symlink(common.join("info"), own.path().join("info"))?;
    Ok(own)
}

/// Delete the `git` folders in `private` that an earlier Labby left behind.
pub(in crate::host) fn clear_left_behind(private: &Path) {
    let Ok(folders) = std::fs::read_dir(private.join(OWN_FOLDERS)) else {
        return;
    };
    for folder in folders.flatten() {
        let time = folder.metadata().and_then(|meta| meta.modified());
        let age = time.map(|time| SystemTime::now().duration_since(time));
        if matches!(age, Ok(Ok(age)) if age > LEFT_BEHIND) {
            drop(std::fs::remove_dir_all(folder.path()));
        }
    }
}

fn index_failed(error: &crate::host::state::RpcError) -> Failure {
    Failure::Git(format!("git's index: {}", error.message))
}

/// Copy the index of the repository folder `data`, and return its etag.
fn copy_index(data: &Dir, to: &Path) -> Result<Option<String>, Failure> {
    let fail = failed("git's index");
    let seen = match data.symlink_metadata("index") {
        Ok(seen) => seen,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(error)),
    };
    let mut options = OpenOptions::new();
    options.read(true);
    let (from, meta) = open_file(data, "index".as_ref(), Some(&seen), options, "index")
        .map_err(|error| index_failed(&error))?;
    let mut to = std::fs::File::create(to).map_err(&fail)?;
    let copied = io::copy(&mut from.take(MAX_INDEX + 1), &mut to).map_err(&fail)?;
    if copied > MAX_INDEX {
        return Err(Failure::Git(format!(
            "git's index is larger than {} MiB",
            MAX_INDEX >> 20
        )));
    }
    // `git` looks twice at files as new as its index.
    let time = meta.modified().map_err(&fail)?.into_std();
    to.set_modified(time).map_err(&fail)?;
    Ok(Some(etag(&meta)))
}

/// Link the files that a split index of `data`, which is at `real`, keeps most
/// of its entries in. `git` checks that they are what the index says.
fn shared_indexes(data: &Dir, own: &Path, real: &Path) -> io::Result<()> {
    let entries = data.entries()?.flatten();
    let shared = entries.filter(|entry| entry.file_name().as_bytes().starts_with(b"sharedindex."));
    for entry in shared.take(MAX_LENDERS) {
        let meta = entry.metadata()?;
        if meta.is_file() && meta.len() <= MAX_INDEX {
            let name = entry.file_name();
            std::os::unix::fs::symlink(real.join(&name), own.join(&name))?;
        }
    }
    Ok(())
}

/// Put `own` in the place of the index of `data`, as `git` does it, if that is
/// still as `seen`. A link there is replaced, not followed.
fn replace_index(data: &Dir, own: &Path, seen: &str) -> Result<(), Failure> {
    const LOCK: &str = "index.lock";
    let fail = failed("git's index");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut lock = data.open_with(LOCK, &options).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            Failure::Git("another git command is at work in this repository".to_owned())
        } else {
            fail(error)
        }
    })?;
    let mut write = || {
        let meta = data.symlink_metadata("index").map_err(&fail)?;
        if etag(&meta) != seen {
            return Err(Failure::Git("what is staged has just changed".to_owned()));
        }
        let mut own = std::fs::File::open(own).map_err(&fail)?;
        io::copy(&mut own, &mut lock).map_err(&fail)?;
        lock.set_permissions(meta.permissions()).map_err(&fail)?;
        data.rename(LOCK, data, "index").map_err(&fail)
    };
    write().inspect_err(|_| drop(data.remove_file(LOCK)))
}

/// A `git` command that asks nobody, fetches nothing and takes no lock it can
/// do without.
fn command(folder: &Path) -> Command {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("LC_ALL", "C")
        // A file named like a pattern is only itself.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// Run a command and return what it prints, at most `most` bytes. One that
/// fails without a word gives an empty [`Failure::Git`].
async fn run(command: Command, most: u64) -> Result<Vec<u8>, Failure> {
    let (out, cut) = run_some(command, most).await?;
    if cut { Err(Failure::TooLarge) } else { Ok(out) }
}

/// [`run`], with the first `most` bytes of what it prints, and whether that is
/// not all.
async fn run_some(mut command: Command, most: u64) -> Result<(Vec<u8>, bool), Failure> {
    let run = async {
        let mut child = command.spawn()?;
        let missing = || io::Error::from(io::ErrorKind::BrokenPipe);
        let stdout = child.stdout.take().ok_or_else(missing)?;
        let mut stderr = child.stderr.take().ok_or_else(missing)?;
        let read = async {
            let mut out = Vec::new();
            stdout.take(most + 1).read_to_end(&mut out).await?;
            io::Result::Ok(out)
        };
        let complain = async {
            let mut said = Vec::new();
            (&mut stderr).take(4096).read_to_end(&mut said).await?;
            // It waits for a reader of the rest.
            tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await?;
            io::Result::Ok(said)
        };
        let (mut out, said) = tokio::try_join!(read, complain)?;
        if out.len() as u64 > most {
            out.pop();
            return Ok(Ok((out, true)));
        }
        let status = child.wait().await?;
        io::Result::Ok(if status.success() {
            Ok((out, false))
        } else {
            let said = String::from_utf8_lossy(&said);
            Err(Failure::Git(said.trim().to_owned()))
        })
    };
    match tokio::time::timeout(PATIENCE, run).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => Err(Failure::NoGit),
        Ok(Err(error)) => Err(Failure::Git(format!("could not run git: {error}"))),
        Err(_) => Err(Failure::Git(format!(
            "git took longer than {} seconds",
            PATIENCE.as_secs()
        ))),
    }
}

/// A list too long to read has too many files in it.
fn too_many(failure: Failure) -> Failure {
    match failure {
        Failure::TooLarge => Failure::TooManyFiles,
        other => other,
    }
}

/// Read `git status --porcelain=v2 -z --no-renames`.
fn parse_status(listed: &[u8]) -> Result<BTreeMap<PathBuf, Change>, Failure> {
    let odd = || Failure::Git("git status answered in a form Labby does not know".to_owned());
    let mut changes: BTreeMap<PathBuf, Change> = BTreeMap::new();
    for line in listed.split(|byte| *byte == 0).filter(|l| !l.is_empty()) {
        let fields = match line[0] {
            b'1' => 9,
            b'u' => 11,
            b'?' => 2,
            // Headers and ignored files.
            b'#' | b'!' => continue,
            _ => return Err(odd()),
        };
        let parts: Vec<&[u8]> = line.splitn(fields, |byte| *byte == b' ').collect();
        let [ref before @ .., path] = parts[..] else {
            return Err(odd());
        };
        if parts.len() != fields {
            return Err(odd());
        }
        let text = |at: usize| std::str::from_utf8(before[at]).unwrap_or_default();
        let path = PathBuf::from(OsStr::from_bytes(path));
        let change = match line[0] {
            // mH mI mW hH hI
            b'1' => Change {
                path,
                before: Blob::parse(text(3), text(6)),
                staged: Blob::parse(text(4), text(7)),
                tracked: true,
                conflicted: false,
                lines: None,
            },
            // m1 m2 m3 mW h1 h2 h3; the second is this branch's.
            b'u' => Change {
                path,
                before: Blob::parse(text(4), text(8)),
                staged: None,
                tracked: true,
                conflicted: true,
                lines: None,
            },
            // Another repository, which `git` lists as a folder.
            _ if line.ends_with(b"/") => continue,
            // Also listed when it was only removed from the index.
            _ if changes.contains_key(&path) => continue,
            _ => Change {
                path,
                before: None,
                staged: None,
                tracked: false,
                conflicted: false,
                lines: None,
            },
        };
        changes.insert(change.path.clone(), change);
    }
    Ok(changes)
}

#[cfg(test)]
#[path = "git_tests.rs"]
pub(in crate::host) mod tests;
