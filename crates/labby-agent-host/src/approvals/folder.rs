//! Which folders can be trusted, and which files in them a trust covers.
//!
//! Every path is judged where it really leads: links are followed, also one to
//! a file that is not there yet. Names are compared without regard to capitals,
//! because on some disks `.GIT` is `.git`.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Folders that hold what runs as the person, or their keys.
const SETTINGS_FOLDERS: &[&str] = &[
    ".git",
    ".claude",
    ".codex",
    ".vscode",
    ".cursor",
    ".idea",
    ".husky",
    ".ssh",
    ".gnupg",
    ".aws",
    ".devcontainer",
    ".config",
    ".kube",
    ".docker",
    ".azure",
    ".password-store",
    ".terraform.d",
];
/// Files that do, wherever they are.
const SETTINGS_FILES: &[&str] = &[
    ".mcp.json",
    ".claude.json",
    ".gitconfig",
    ".gitmodules",
    ".gitattributes",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".bash_aliases",
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".zlogout",
    ".profile",
    ".envrc",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnpmfile.cjs",
    ".ripgreprc",
    ".netrc",
    ".pypirc",
    ".git-credentials",
    ".credentials.json",
    ".pgpass",
    ".my.cnf",
    ".vault-token",
];
/// Folders of the system: too wide, though not the root folder.
const SYSTEM_FOLDERS: &[&str] = &[
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib64",
    "/library",
    "/opt",
    "/private",
    "/private/etc",
    "/private/tmp",
    "/private/var",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/sys",
    "/system",
    "/tmp",
    "/usr",
    "/usr/local",
    "/var",
    "/var/tmp",
    "/volumes",
    "/mnt",
    "/media",
];
/// As many links as Linux follows.
const MAX_LINKS: usize = 40;

/// The folders on this machine that nothing may be trusted to reach.
#[derive(Debug, Clone, Default)]
pub(super) struct Machine {
    /// The person's home folder. Without one, no folder is trusted.
    pub(super) home: Option<PathBuf>,
    /// Labby's own, with its accounts and these rules.
    pub(super) private: Option<PathBuf>,
}

fn name(part: Component<'_>) -> String {
    part.as_os_str().to_string_lossy().to_lowercase()
}

fn is_settings(name: &str) -> bool {
    let keys = [".env", "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
    let key_files = [".pem", ".key", ".p12", ".pfx", ".keystore", ".jks"];
    SETTINGS_FOLDERS.contains(&name)
        || SETTINGS_FILES.contains(&name)
        || keys.iter().any(|start| name.starts_with(start))
        || key_files.iter().any(|end| name.ends_with(end))
        // `prod.env`, and `prod.env.local`.
        || name.ends_with(".env")
        || name.contains(".env.")
        // Some disks take a letter of another alphabet for a plain one.
        || (name.starts_with('.') && !name.is_ascii())
}

fn lower(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// Which file or folder is at `path`, also where another path leads to it: a
/// bind mount, or `/System/Volumes/Data/Users` on a Mac.
#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity(_path: &Path) -> Option<(u64, u64)> {
    None
}

/// Whether `outer` is `inner` or holds it, by what is on the disk and not by
/// what it is called.
fn holds(outer: &Path, inner: &Path) -> bool {
    identity(outer).is_some_and(|outer| inner.ancestors().any(|at| identity(at) == Some(outer)))
}

fn is_inside(path: &Path, folder: &Path) -> bool {
    lower(path).starts_with(lower(folder))
}

/// Where the absolute `path` really leads, also for what is not there yet.
/// `None` when that cannot be told.
pub(super) fn real(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let parts = |path: &Path| -> Vec<OsString> {
        path.components()
            .map(|part| part.as_os_str().to_owned())
            .collect()
    };
    let mut left: VecDeque<OsString> = parts(path).into();
    let mut at = PathBuf::new();
    let mut links = 0;
    while let Some(part) = left.pop_front() {
        if part == ".." {
            at.pop();
            continue;
        }
        at.push(&part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_symlink() => {
                links += 1;
                if links > MAX_LINKS {
                    return None;
                }
                let target = std::fs::read_link(&at).ok()?;
                at.pop();
                for part in parts(&target).into_iter().rev() {
                    left.push_front(part);
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(at)
}

impl Machine {
    /// Why the folder `path` can never be trusted, or where it really is.
    pub(super) fn trustable(&self, path: &Path) -> Result<PathBuf, String> {
        let shown = path.display();
        if !path.is_absolute() {
            return Err("a trusted folder needs its whole path, from the root folder on".into());
        }
        let Some(at) = real(path) else {
            return Err(format!("{shown} could not be read, so it can't be trusted"));
        };
        let Some(home) = self.home.as_deref().and_then(real) else {
            return Err(format!(
                "Labby can't tell where your home folder is, so {shown} can't be trusted"
            ));
        };
        let system = SYSTEM_FOLDERS
            .iter()
            .any(|one| lower(&at) == Path::new(one))
            || is_inside(&at, Path::new("/system/volumes"));
        if at.parent().is_none() || is_inside(&home, &at) || holds(&at, &home) || system {
            return Err(format!(
                "{shown} is too wide to trust: pick a project folder inside it"
            ));
        }
        // A project in an agent's own folder for worktrees is a project.
        // `.git/worktrees` is not one.
        let names: Vec<String> = at.components().map(name).collect();
        let settings = names.iter().enumerate().any(|(i, name)| {
            let project = name != ".git"
                && names.get(i + 1).is_some_and(|next| next == "worktrees")
                && names.len() > i + 2;
            is_settings(name) && !project
        });
        if settings {
            return Err(format!(
                "{shown} holds settings or keys that run or sign in as you, so it can't be trusted"
            ));
        }
        if self.is_private(&at) {
            return Err(format!(
                "{shown} holds Labby's own data, so it can't be trusted"
            ));
        }
        Ok(at)
    }

    /// Whether `at` is in Labby's own folder, or around it.
    fn is_private(&self, at: &Path) -> bool {
        self.private.as_deref().is_some_and(|private| {
            real(private).is_none_or(|own| {
                let by_name = is_inside(at, &own) || is_inside(&own, at);
                by_name || holds(&own, at) || holds(at, &own)
            })
        })
    }

    /// Whether trusting `folder` covers the file `path`. The folder is judged
    /// again: it can be a link now.
    pub(super) fn covers(&self, folder: &Path, path: &Path) -> bool {
        // `a/link/..` is not where `a` is to everyone who reads it.
        if path.components().any(|part| part == Component::ParentDir) {
            return false;
        }
        let (Ok(_), Some(at)) = (self.trustable(folder), real(path)) else {
            return false;
        };
        // By the path it was trusted under, which was no link then. Where it is
        // one now, nothing really is below it.
        let Ok(below) = at.strip_prefix(folder).map(Path::to_owned) else {
            return false;
        };
        !below.components().any(|part| is_settings(&name(part)))
    }

    /// Whether `word` of a command run in `cwd` names settings, keys or
    /// something of Labby's.
    pub(super) fn is_sensitive(&self, cwd: &Path, word: &str) -> bool {
        let path = match (word.strip_prefix('~'), &self.home) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
                home.join(rest.trim_start_matches('/'))
            }
            // Somebody else's home folder, or one of the shell's own names.
            (Some(_), _) => return true,
            _ => cwd.join(word),
        };
        let named = |path: &Path| path.components().any(|part| is_settings(&name(part)));
        if named(Path::new(word)) {
            return true;
        }
        let Some(at) = real(&path) else {
            return path.is_absolute();
        };
        // What the chat's own folder is called says nothing about the word.
        let own = real(cwd).unwrap_or_default();
        let below = at.strip_prefix(&own).unwrap_or(&at);
        // What holds the home folder or Labby's holds the keys in them.
        let holds = |inner: &Option<PathBuf>| {
            let inner = inner.as_deref().and_then(real);
            inner.is_some_and(|inner| is_inside(&inner, &at))
        };
        if holds(&self.home) || holds(&self.private) {
            return true;
        }
        let labbys = self
            .private
            .as_deref()
            .is_some_and(|private| real(private).is_none_or(|own| is_inside(&at, &own)));
        // Labby keeps the folders of chats without one in its own.
        named(below) || (labbys && !(own.parent().is_some() && is_inside(&at, &own)))
    }
}

/// Whether `git` run in `cwd` takes its settings from files that are not in a
/// `.git`: a folder with `HEAD`, `objects` and `refs` in it is a repository
/// itself, and its `config` can name a program to run.
pub(super) fn is_bare_repository(cwd: &Path) -> bool {
    let Some(own) = real(cwd) else {
        return true;
    };
    for folder in own.ancestors() {
        let git = folder.join(".git");
        if git.is_file() || git.join("HEAD").exists() {
            return false;
        }
        // Also a link to a branch that has no commit yet.
        if folder.join("HEAD").symlink_metadata().is_ok() {
            return true;
        }
    }
    false
}

impl Machine {
    /// Whether `word` of a command run in `cwd` is somewhere else, or the chat
    /// has no folder of its own.
    pub(super) fn leaves(&self, cwd: &Path, word: &str) -> bool {
        let Some(own) = real(cwd) else {
            return true;
        };
        let home = self.home.as_deref().and_then(real);
        if home.is_none_or(|home| is_inside(&home, &own)) {
            return true;
        }
        // `~` leads out of any project.
        word.starts_with('~') || real(&own.join(word)).is_none_or(|at| !at.starts_with(&own))
    }
}

/// The patterns that the `{a,b}` in one stand for, with each `[..]` as `?`.
/// None when they are too many or not closed.
fn spelled(pattern: &str) -> Option<Vec<String>> {
    let mut done = Vec::new();
    let mut open = vec![pattern.to_owned()];
    while let Some(one) = open.pop() {
        if done.len() + open.len() > 64 {
            return None;
        }
        // The innermost braces first.
        let Some(end) = one.find('}') else {
            if one.contains('{') {
                return None;
            }
            done.push(without_sets(&one)?);
            continue;
        };
        let start = one[..end].rfind('{')?;
        for word in one[start + 1..end].split(',') {
            open.push(format!("{}{word}{}", &one[..start], &one[end + 1..]));
        }
    }
    Some(done)
}

fn without_sets(pattern: &str) -> Option<String> {
    let mut plain = String::new();
    let mut rest = pattern;
    while let Some((before, set)) = rest.split_once('[') {
        plain.push_str(before);
        plain.push('?');
        // A `]` right at the start is in the set and does not close it.
        if set.trim_start_matches(['!', '^']).starts_with(']') {
            return None;
        }
        rest = set.split_once(']')?.1;
    }
    Some(plain + rest)
}

/// Whether a pattern of `*`, `?` and letters fits all of `name`.
fn fits(pattern: &[u8], name: &[u8]) -> bool {
    // For each part of the name from its start, whether the pattern so far fits.
    let mut fit = vec![false; name.len() + 1];
    fit[0] = true;
    for &one in pattern {
        if one == b'*' {
            for at in 1..fit.len() {
                fit[at] |= fit[at - 1];
            }
        } else {
            for at in (1..fit.len()).rev() {
                fit[at] = fit[at - 1] && (one == b'?' || one == name[at - 1]);
            }
            fit[0] = false;
        }
    }
    fit[name.len()]
}

/// The longest pattern that is looked at.
const MAX_PATTERN: usize = 1000;

/// Whether a pattern of file names stays in the folder it is used in, and away
/// from settings.
pub(super) fn is_tame(pattern: &str) -> bool {
    if pattern.len() > MAX_PATTERN {
        return false;
    }
    let lower = pattern.to_lowercase();
    let starts = |c: char| matches!(c, '{' | ',' | '!' | '(' | '|');
    let climbs = lower.contains("..") || lower.contains('\\') || lower.contains('~');
    let absolute = lower.split(starts).any(|part| part.starts_with('/'));
    let named = lower
        .split(['/', '{', '}', ',', '(', ')', '|', '!'])
        .any(is_settings);
    // A `.` with a pattern right after it can be any of them.
    let hidden = [".*", ".?", ".[", ".{", "[.", "}."]
        .iter()
        .any(|odd| lower.contains(odd) && lower.split('/').any(|part| part.starts_with(odd)))
        || lower.contains("[.");
    // `?git`, `.g*` and `[!a]git` can be `.git`. `*` alone is anything.
    let could_be = spelled(&lower).is_none_or(|all| {
        let mut parts = all.iter().flat_map(|one| one.split('/'));
        parts.any(|part| {
            part.contains(['*', '?'])
                && !part.chars().all(|c| c == '*')
                && SETTINGS_FOLDERS
                    .iter()
                    .any(|one| fits(part.as_bytes(), one.as_bytes()))
        })
    });
    !(climbs || absolute || named || hidden || could_be)
}

#[cfg(test)]
mod tests;
