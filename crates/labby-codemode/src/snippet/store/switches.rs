//! Which snippets are turned off.
//!
//! The switch belongs to a name, not to a file: it covers a built-in and the
//! user snippet that replaces it, so an edit or an override never turns a
//! snippet back on. The names are kept beside the user snippets, where a change
//! also changes the directory fingerprint that Code Mode catalogs are keyed by.

use std::collections::BTreeSet;
use std::io::Write as _;

use super::*;

const SWITCHES_FILE: &str = ".switched-off.json";
const MAX_SWITCHES_BYTES: u64 = 1024 * 1024;

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Switches {
    off: BTreeSet<String>,
}

/// The names that are turned off. A file that cannot be read is an error, never
/// an empty set, so damage cannot turn a snippet back on.
pub(super) fn switched_off(lab_home: &Path) -> Result<BTreeSet<String>, ToolError> {
    let path = user_snippet_dir(lab_home).join(SWITCHES_FILE);
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(io_error("open snippet switches", &path, error)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_SWITCHES_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error("read snippet switches", &path, error))?;
    let read = if bytes.len() as u64 > MAX_SWITCHES_BYTES {
        Err("it is too large".to_string())
    } else {
        serde_json::from_slice::<Switches>(&bytes).map_err(|error| error.to_string())
    };
    read.map(|switches| switches.off).map_err(|reason| {
        ToolError::internal_message(format!(
            "snippet switches `{}` are damaged ({reason}); every snippet is off for agents until the file is repaired or deleted",
            path.display()
        ))
    })
}

/// Replace the set. The caller holds the snippet write lock.
fn save(dir: &Path, off: BTreeSet<String>) -> Result<(), ToolError> {
    let path = dir.join(SWITCHES_FILE);
    let body = serde_json::to_vec_pretty(&Switches { off }).map_err(|error| {
        ToolError::internal_message(format!("serialize snippet switches: {error}"))
    })?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|error| io_error("create temp snippet switches", dir, error))?;
    temp.write_all(&body)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|error| io_error("write snippet switches", dir, error))?;
    temp.persist(&path)
        .map_err(|error| io_error("save snippet switches", &path, error.error))?;
    Ok(())
}

/// Turn the snippet `name` on or off for agents. Works for built-ins too.
pub fn set_snippet_access(
    lab_home: &Path,
    builtin_dir: &Path,
    name: &str,
    allowed: bool,
) -> Result<SnippetAccess, ToolError> {
    validate_snippet_name(name)?;
    let dir = user_snippet_dir(lab_home);
    fs::create_dir_all(&dir).map_err(|e| io_error("create snippets directory", &dir, e))?;
    let _lock = publication::lock(&dir)?;
    if find_snippet_file(&dir, name).is_none() && find_snippet_file(builtin_dir, name).is_none() {
        return Err(not_found(name));
    }
    let mut off = switched_off(lab_home)?;
    let changed = if allowed {
        off.remove(name)
    } else {
        off.insert(name.to_string())
    };
    if changed {
        save(&dir, off)?;
    }
    Ok(SnippetAccess {
        name: name.to_string(),
        agent_access: allowed,
    })
}

/// Forget the switch of a snippet that no longer exists, so that a new one of
/// the same name starts on. The caller holds the snippet write lock.
pub(super) fn forget(lab_home: &Path, name: &str) -> Result<(), ToolError> {
    let mut off = switched_off(lab_home)?;
    if off.remove(name) {
        save(&user_snippet_dir(lab_home), off)?;
    }
    Ok(())
}

/// [`resolve_snippet`] for an agent: a snippet that is turned off answers like
/// one that does not exist.
pub fn resolve_snippet_for_agent(
    lab_home: &Path,
    builtin_dir: &Path,
    name: &str,
) -> Result<ResolvedSnippet, ToolError> {
    validate_snippet_name(name)?;
    if switched_off(lab_home)?.contains(name) {
        return Err(not_found(name));
    }
    resolve_snippet(lab_home, builtin_dir, name)
}
