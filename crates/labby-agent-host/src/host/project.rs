//! Which project a session's folder belongs to, for the list of sessions.
//!
//! It is the `git` repository around the folder. A linked worktree counts as
//! its repository, by the folder of the main worktree: the sessions of one
//! project belong together, and each lists the worktree it works in among its
//! working directories. Only names are read here, and no `git` runs.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use ahp_types::state::ProjectInfo;

use super::dispatchable::file_uri;

/// Most bytes of a file that names one of `git`'s folders.
const LONGEST: u64 = 8 << 10;

/// The project of `folder`: the repository it is in, or else the folder itself.
/// `private` is Labby's own folder, which is nobody's project.
pub(super) fn project_of(folder: &Path, private: Option<&Path>) -> ProjectInfo {
    let real = std::fs::canonicalize(folder).ok();
    let top = real.and_then(|real| top_of(&real));
    let top = top.filter(|top| private.is_none_or(|private| !top.starts_with(private)));
    let project = top.as_deref().unwrap_or(folder);
    let name = project.file_name().unwrap_or(project.as_os_str());
    let name = name.to_string_lossy();
    // A repository without files of its own is often named so.
    let plain = name.strip_suffix(".git").filter(|name| !name.is_empty());
    ProjectInfo {
        uri: file_uri(project),
        display_name: plain.unwrap_or(&name).to_owned(),
    }
}

/// The top of the repository around `folder`, which is free of links.
fn top_of(folder: &Path) -> Option<PathBuf> {
    folder.ancestors().find_map(|top| {
        let data = top.join(".git");
        let found = std::fs::metadata(&data).ok()?;
        if found.is_dir() {
            // Any folder can have that name.
            let whole = std::fs::symlink_metadata(data.join("HEAD")).is_ok();
            return whole.then(|| top.to_owned());
        }
        let linked = found.is_file().then(|| main_of(top, &data));
        linked.map(|main| main.unwrap_or_else(|| top.to_owned()))
    })
}

/// The folder of the repository that `top` is a linked worktree of. `None` for
/// a submodule, whose `.git` is a file too.
fn main_of(top: &Path, link: &Path) -> Option<PathBuf> {
    let named = read(link)?;
    let own = std::fs::canonicalize(top.join(named.strip_prefix("gitdir:")?.trim())).ok()?;
    let common = read(&own.join("commondir"))?;
    let common = std::fs::canonicalize(own.join(common.trim())).ok()?;
    if !own.starts_with(common.join("worktrees")) {
        return None;
    }
    // `.git`, or a hidden one beside the worktrees; else a bare one.
    let hidden = common.file_name()?.to_string_lossy().starts_with('.');
    let main = if hidden { common.parent()? } else { &common };
    Some(main.to_owned())
}

fn read(path: &Path) -> Option<String> {
    // Opening a pipe would wait for its other end.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(LONGEST).read_to_string(&mut text).ok()?;
    Some(text)
}

#[cfg(test)]
mod tests;
