//! What Labby gives a shell so that it tells where it is and what it runs.
//!
//! Shells take such things only from their startup files, and those are the
//! person's. So the shell starts with a file of Labby's that has it read the
//! person's own first, as it would have, and then adds a hook before and one
//! after each command. Nothing is written into the person's home folder, and
//! what the shell starts itself has none of it.
//!
//! The file is in Labby's private folder, which the sandboxes of agents cannot
//! write to, in a folder of its own for each terminal. Where anything is not
//! as it should be, and for all but bash and zsh, the shell starts plain.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Where the folders are, below Labby's private one.
const FOLDERS: &str = "agent-host/shells";
/// A folder this old is one that Labby did not get to delete. A terminal's is
/// read as its shell starts, so an older one is no loss either.
const LEFT_BEHIND: Duration = Duration::from_hours(24);

/// Where a system can have the file that every zsh reads first.
const SYSTEM_ZSHENV: [&str; 2] = ["/etc/zshenv", "/etc/zsh/zshenv"];

const BASH: &str = include_str!("integration/bash.sh");
const ZSH: &str = include_str!("integration/zshenv.zsh");

/// How a shell with integration starts.
pub(super) struct Integration {
    pub(super) args: &'static [&'static str],
    pub(super) env: Vec<(&'static str, OsString)>,
    /// What its marks are signed with.
    pub(super) secret: String,
    /// Deleted with this.
    _folder: tempfile::TempDir,
}

impl Integration {
    /// For the shell `program` of somebody whose home folder is `home`.
    /// `private` is Labby's own folder. `None` means a plain shell.
    pub(super) fn of(program: &Path, home: &Path, private: &Path) -> Option<Self> {
        let made = match program.file_name()?.to_str()? {
            // Apple's own bash is one of 2007 that does not read the file.
            "bash" if program != Path::new("/bin/bash") || cfg!(not(target_os = "macos")) => {
                Self::bash(home, private)
            }
            "zsh" if !goes_elsewhere(&SYSTEM_ZSHENV) => Self::zsh(private),
            _ => return None,
        };
        made.inspect_err(|error| {
            tracing::warn!(surface = "agent_host", %error, "a terminal's shell starts without integration");
        })
        .ok()
    }

    /// A bash started with `--posix` reads the file that `$ENV` names and none
    /// of the usual ones, also as a login shell.
    fn bash(home: &Path, private: &Path) -> io::Result<Self> {
        let (folder, file) = put(private, "bash.sh", BASH)?;
        // Bash expands the name, so it must hold nothing to expand.
        let safe = |byte: &u8| byte.is_ascii_alphanumeric() || b"/._-+@ ".contains(byte);
        if !file.as_os_str().as_encoded_bytes().iter().all(safe) {
            return Err(io::Error::other("its folder's name has odd characters"));
        }
        Ok(Self {
            args: &["--posix", "-l"],
            env: vec![
                ("ENV", file.into()),
                // A bash in this mode would take another file.
                ("HISTFILE", home.join(".bash_history").into()),
            ],
            secret: secret(),
            _folder: folder,
        })
    }

    /// Zsh looks for its startup files in `$ZDOTDIR`.
    fn zsh(private: &Path) -> io::Result<Self> {
        let (folder, _) = put(private, ".zshenv", ZSH)?;
        Ok(Self {
            args: &["-l"],
            env: vec![("ZDOTDIR", folder.path().into())],
            secret: secret(),
            _folder: folder,
        })
    }
}

/// Whether one of these files of the system sets the folder that zsh takes its
/// startup files from. That shell would then not read Labby's, keep the secret
/// in its environment, and with Labby's folder it could not find the person's.
fn goes_elsewhere(files: &[&str]) -> bool {
    files.iter().any(|file| {
        let text = std::fs::read(file).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let mut lines = text.lines().map(str::trim_start);
        lines.any(|line| !line.starts_with('#') && line.contains("ZDOTDIR"))
    })
}

/// The variable that hands a shell its secret.
pub(super) const SECRET: &str = "LABBY_SHELL_SECRET";

fn secret() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Write a file into a new folder that only this user can use.
fn put(private: &Path, name: &str, text: &str) -> io::Result<(tempfile::TempDir, PathBuf)> {
    let folders = private.join(FOLDERS);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(&folders)?;
    let found = std::fs::symlink_metadata(&folders)?;
    let own = found.is_dir() && found.uid() == rustix::process::geteuid().as_raw();
    if !own || found.mode() & 0o022 != 0 {
        return Err(io::Error::other(format!(
            "others can change {}",
            folders.display()
        )));
    }
    let folder = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(folders)?;
    let file = folder.path().join(name);
    let mut options = std::fs::OpenOptions::new();
    let mut new = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)?;
    new.write_all(text.as_bytes())?;
    Ok((folder, file))
}

/// Delete the folders in `private` that an earlier Labby left behind.
pub(in crate::host) fn clear_left_behind(private: &Path) {
    let folders = std::fs::read_dir(private.join(FOLDERS));
    for folder in folders.into_iter().flatten().flatten() {
        let time = folder.metadata().and_then(|meta| meta.modified());
        let age = time.map(|time| SystemTime::now().duration_since(time));
        if matches!(age, Ok(Ok(age)) if age > LEFT_BEHIND) {
            drop(std::fs::remove_dir_all(folder.path()));
        }
    }
}

#[cfg(test)]
mod tests;
