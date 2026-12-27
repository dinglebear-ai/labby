//! Where rolling log files go when nothing names a directory, for the writer
//! and the readers.

use std::io;
use std::path::{Path, PathBuf};

use crate::installation::InstallationPaths;

/// An installation chosen by `LABBY_HOME` keeps its own log, so several of them
/// never share one. The user's own installation logs below their data directory.
pub(crate) fn default_log_dir() -> PathBuf {
    default_log_dir_from(
        chosen_installation().as_ref(),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        &std::env::temp_dir(),
    )
}

/// The installation that `LABBY_HOME` names.
fn chosen_installation() -> Option<InstallationPaths> {
    std::env::var_os("LABBY_HOME").filter(|home| !home.is_empty())?;
    InstallationPaths::resolve().ok()
}

fn default_log_dir_from(
    chosen: Option<&InstallationPaths>,
    home: Option<&Path>,
    temp: &Path,
) -> PathBuf {
    // A command never creates an installation just to log, and nothing is
    // written to one that Labby refuses.
    if let Some(chosen) = chosen
        && chosen.root().is_dir()
        && chosen.check_root().is_ok()
    {
        return installation_logs(chosen);
    }
    if let Some(home) = home.filter(|home| !home.as_os_str().is_empty()) {
        return home.join(".local/share/labby/logs");
    }
    temp.join("labby").join("logs")
}

fn installation_logs(paths: &InstallationPaths) -> PathBuf {
    paths.root().join("logs")
}

/// Create the installation that `labby serve` is about to use, so that its
/// first start already logs there. The lifecycle lock reports a refused root.
pub(crate) fn prepare_installation() {
    if let Some(paths) = chosen_installation() {
        drop(paths.prepare_root());
    }
}

/// Create the directory the writer uses. One inside the installation is private
/// like the rest of it.
pub(crate) fn create(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    if InstallationPaths::resolve().is_ok_and(|paths| dir == installation_logs(&paths)) {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)
}

#[cfg(test)]
mod tests;
