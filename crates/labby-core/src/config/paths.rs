//! Configuration, workspace, and durable-store path resolution.

use std::path::{Path, PathBuf};

use anyhow::Result;

use super::LabConfig;

pub fn toml_candidates() -> Result<Vec<PathBuf>> {
    Ok(toml_candidates_for(lab_home_override()?, home_dir()))
}

fn toml_candidates_for(lab_home: Option<PathBuf>, home: Option<PathBuf>) -> Vec<PathBuf> {
    if let Some(lab_home) = lab_home {
        return vec![lab_home.join("config.toml")];
    }
    home.map(|home| vec![home.join(".labby/config.toml")])
        .unwrap_or_default()
}

fn lab_home_override() -> Result<Option<PathBuf>> {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(root) = crate::helpers::test_lab_home() {
        return Ok(Some(root));
    }
    std::env::var_os("LABBY_HOME")
        .filter(|root| !root.is_empty())
        .map(crate::installation::InstallationPaths::from_root)
        .transpose()
        .map(|paths| paths.map(|paths| paths.root().to_path_buf()))
        .map_err(Into::into)
}

fn lab_home_dir() -> Result<PathBuf> {
    Ok(crate::installation::InstallationPaths::resolve()?
        .root()
        .to_path_buf())
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

pub fn file_stash_root_path(config: &LabConfig) -> Result<PathBuf> {
    if let Some(root) = config.file_stash.root.as_deref() {
        return configured_root(root, home_dir().as_deref());
    }
    Ok(lab_home_dir()?.join("file-stash"))
}

fn configured_root(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let raw = path.as_os_str().to_string_lossy();
    if raw == "~" || raw.starts_with("~/") {
        return Ok(expand_home_path(
            path,
            home.ok_or_else(|| anyhow::anyhow!("HOME env var not set"))?,
        ));
    }
    Ok(path.to_path_buf())
}

fn expand_home_path(path: &Path, home: &Path) -> PathBuf {
    let raw = path.as_os_str().to_string_lossy();
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    path.to_path_buf()
}

pub fn dotenv_path() -> Result<PathBuf> {
    Ok(lab_home_dir()?.join(".env"))
}

pub(crate) fn dotenv_candidates() -> Result<Vec<PathBuf>> {
    Ok(vec![
        crate::installation::InstallationPaths::resolve()?.dotenv(),
    ])
}

#[cfg(test)]
fn dotenv_candidates_for(
    lab_home: Option<PathBuf>,
    home: Option<PathBuf>,
    _cwd: PathBuf,
) -> Vec<PathBuf> {
    if let Some(lab_home) = lab_home {
        return vec![lab_home.join(".env")];
    }
    home.map(|home| vec![home.join(".labby/.env")])
        .unwrap_or_default()
}

pub fn config_toml_path() -> Result<PathBuf> {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(path) = super::TEST_CONFIG_TOML_PATH
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("test config path lock")
        .clone()
    {
        return Ok(path);
    }
    let candidates = toml_candidates()?;
    Ok(candidates
        .into_iter()
        .find(|path| path.exists())
        .unwrap_or(lab_home_dir()?.join("config.toml")))
}

fn labby_db(name: &str) -> Result<PathBuf> {
    Ok(lab_home_dir()?.join(name))
}

#[cfg(test)]
fn access_db_path_for(lab_home: Option<PathBuf>, home: Option<PathBuf>) -> Result<PathBuf> {
    access_db_path_from_roots(lab_home, home)
}

#[allow(dead_code)]
pub fn access_db_path() -> Result<PathBuf> {
    Ok(crate::installation::InstallationPaths::resolve()?.access_db())
}

#[cfg(test)]
fn access_db_path_from_roots(lab_home: Option<PathBuf>, home: Option<PathBuf>) -> Result<PathBuf> {
    let state_root = lab_home
        .or_else(|| home.map(|home| home.join(".labby")))
        .ok_or_else(|| anyhow::anyhow!("neither LABBY_HOME nor HOME is set"))?;
    if !state_root.is_absolute() {
        anyhow::bail!(
            "Labby state root must be absolute: {}",
            state_root.display()
        );
    }
    Ok(state_root.join("access.db"))
}

pub fn usage_db_path() -> Result<PathBuf> {
    labby_db("usage.db")
}
pub fn task_routes_db_path() -> Result<PathBuf> {
    labby_db("task-routes.db")
}
pub fn codemode_journal_db_path() -> Result<PathBuf> {
    labby_db("codemode_journal.db")
}
pub fn codemode_runs_db_path() -> Result<PathBuf> {
    labby_db("code-mode-runs.db")
}
/// Whether Code Mode may keep what runs did, in its journal and run store.
pub fn codemode_journal_enabled() -> bool {
    std::env::var("LABBY_CODE_MODE_JOURNAL_DISABLED")
        .ok()
        .as_deref()
        != Some("1")
}
pub fn usage_telemetry_enabled() -> bool {
    resolve_usage_telemetry_enabled(
        std::env::var("LABBY_GATEWAY_USAGE_DISABLED")
            .ok()
            .as_deref(),
    )
}
pub(crate) fn resolve_usage_telemetry_enabled(raw: Option<&str>) -> bool {
    raw != Some("1")
}

#[cfg(test)]
mod tests;
