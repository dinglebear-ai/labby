use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::redact_home;
use crate::installation::InstallationPaths;

#[derive(Debug, Clone)]
pub(super) struct LogFile {
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub modified_unix_ms: Option<u128>,
}

/// Where this server process writes its log files. Unset in a one-shot command.
static SERVER_LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Decide where this process writes its log files: `LABBY_LOG_DIR` (from the
/// environment, else from the installation's `.env`), then `[log].dir`, then
/// the default. Called before `.env` is loaded.
pub(crate) fn log_dir_to_write(configured: Option<&Path>) -> PathBuf {
    log_dir_from_env()
        .or_else(log_dir_from_dotenv)
        .or_else(|| configured.map(Path::to_path_buf))
        .unwrap_or_else(default_log_dir)
}

/// Have this server process read back the logs it writes, whatever other log
/// directories exist or `[log].dir` becomes while it runs.
pub(crate) fn keep_server_log_dir(configured: Option<&Path>) {
    drop(SERVER_LOG_DIR.set(log_dir_to_write(configured)));
}

/// Where the log files to read are. A command run beside the packaged service
/// has no `LABBY_LOG_DIR`, while that service writes to `$LABBY_HOME/logs`, so
/// logs found there come before the default directory.
pub(super) fn log_dir() -> PathBuf {
    if let Some(dir) = SERVER_LOG_DIR.get() {
        return dir.clone();
    }
    log_dir_from_env()
        .or_else(|| {
            crate::config::config_toml_path()
                .ok()
                .and_then(|path| crate::config::load_toml(&[path]).ok())
                .and_then(|config| config.log.dir)
        })
        .or_else(service_log_dir)
        .unwrap_or_else(default_log_dir)
}

fn log_dir_from_env() -> Option<PathBuf> {
    std::env::var("LABBY_LOG_DIR")
        .ok()
        .filter(|dir| !dir.trim().is_empty())
        .map(PathBuf::from)
}

fn log_dir_from_dotenv() -> Option<PathBuf> {
    let dotenv = InstallationPaths::resolve().ok()?.dotenv();
    dotenvy::from_path_iter(dotenv)
        .ok()?
        .map_while(Result::ok)
        .find(|(key, value)| key == "LABBY_LOG_DIR" && !value.trim().is_empty())
        .map(|(_, dir)| PathBuf::from(dir))
}

fn service_log_dir() -> Option<PathBuf> {
    let dir = InstallationPaths::resolve().ok()?.root().join("logs");
    log_files(&dir)
        .is_ok_and(|files| !files.is_empty())
        .then_some(dir)
}

pub(super) fn display_path(path: &Path) -> String {
    redact_home(&path.display().to_string())
}

pub(super) fn log_files(dir: &Path) -> Result<Vec<LogFile>, ToolError> {
    let read_dir = std::fs::read_dir(dir).map_err(|err| ToolError::Sdk {
        sdk_kind: "not_found".to_string(),
        message: format!(
            "server log directory `{}` is not readable: {err}",
            dir.display()
        ),
    })?;

    let mut files = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|err| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to read server log directory entry: {err}"),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!(
                "failed to inspect server log file `{}`: {err}",
                display_path(&path)
            ),
        })?;
        if !file_type.is_file() || !looks_like_lab_log(&path) {
            continue;
        }
        let metadata = entry.metadata().map_err(|err| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!(
                "failed to stat server log file `{}`: {err}",
                display_path(&path)
            ),
        })?;
        let modified_unix_ms = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis());
        files.push(LogFile {
            name: path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string(),
            path,
            bytes: metadata.len(),
            modified_unix_ms,
        });
    }

    files.sort_by(|a, b| {
        a.modified_unix_ms
            .cmp(&b.modified_unix_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(files)
}

fn default_log_dir() -> PathBuf {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    Path::new(&home.unwrap_or_else(|| "/".into())).join(".local/share/labby/logs")
}

fn looks_like_lab_log(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.starts_with("lab") && name.ends_with(".log")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn oversized_log_files_lists_only_lab_logs_over_the_threshold() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("lab.2026-12-05.log", 50),
            ("lab.2026-12-06.log", 300),
            ("lab.2026-12-07.log", 100),
            ("other.log", 500),
        ] {
            std::fs::File::create(dir.path().join(name))
                .unwrap()
                .set_len(bytes)
                .unwrap();
        }
        let files = crate::dispatch::server_logs::oversized_log_files_in(dir.path(), 100).unwrap();
        let names = files
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["lab.2026-12-07.log", "lab.2026-12-06.log"]);
        assert!(
            crate::dispatch::server_logs::oversized_log_files_in(&dir.path().join("missing"), 1)
                .is_err(),
            "an unreadable directory is an error, not an empty list"
        );
    }

    #[test]
    fn a_day_split_over_several_files_counts_as_one_day() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("lab.2026-12-06.log", 90),
            ("lab.2026-12-07.log", 60),
            ("lab.2026-12-07.1.log", 60),
        ] {
            std::fs::File::create(dir.path().join(name))
                .unwrap()
                .set_len(bytes)
                .unwrap();
        }
        let days = crate::dispatch::server_logs::oversized_log_files_in(dir.path(), 100).unwrap();
        assert_eq!(days.len(), 1);
        assert_eq!(
            (days[0].name.as_str(), days[0].bytes),
            ("lab.2026-12-07.log", 120)
        );
    }

    #[test]
    fn log_files_skip_symlinked_lab_logs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("lab.real.log");
        let target = dir.path().join("outside.log");
        let link = dir.path().join("lab.link.log");
        std::fs::write(&real, "real\n").expect("write real");
        std::fs::write(&target, "secret\n").expect("write target");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let files = log_files(dir.path()).expect("log files");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "lab.real.log");
    }
}
