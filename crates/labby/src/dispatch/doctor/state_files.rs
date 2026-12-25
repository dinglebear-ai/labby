//! Read-only check of the files `labby serve` opens at startup. The access
//! store has its own check in `access`.

use std::path::{Path, PathBuf};

use labby_auth::config::{AuthConfig, AuthMode};
use rusqlite::{Connection, ErrorCode, OpenFlags};

use super::types::{Finding, Severity};
use crate::installation::InstallationPaths;

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A startup file `labby serve` cannot use.
pub(crate) struct StateFileProblem {
    /// Name of the finding, `state:<file>`.
    check: String,
    /// `labby serve` exits, or never becomes ready.
    pub(crate) blocks_serve: bool,
    pub(crate) message: String,
}

struct Store {
    path: PathBuf,
    newest_schema: Option<i64>,
    blocks_serve: bool,
    effect: &'static str,
}

/// The user that owns the installation, when another one runs this check. Its
/// private files then cannot be judged. A server never runs like that: it
/// refuses an installation it does not own.
pub(super) fn foreign_owner(root: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let owner = std::fs::metadata(root).ok()?.uid();
        (owner != nix::unistd::Uid::effective().as_raw()).then_some(owner)
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        None
    }
}

/// Findings for the installation and auth configuration of this process.
pub(super) async fn installed_findings() -> Vec<Finding> {
    let check = crate::storage_health::on_own_thread(|| findings(installed_auth().as_ref()));
    match tokio::time::timeout(TIMEOUT, check).await {
        Ok(Ok(findings)) => findings,
        Ok(Err(_)) | Err(_) => vec![Finding {
            service: "lab".to_owned(),
            check: "state:files".to_owned(),
            severity: Severity::Fail,
            message: "the startup files could not be read in time".to_owned(),
        }],
    }
}

/// The auth configuration `labby serve` would use; `None` when it is invalid,
/// which has its own finding.
pub(crate) fn installed_auth() -> Option<AuthConfig> {
    crate::config::toml_candidates()
        .and_then(|candidates| crate::config::load_toml(&candidates))
        .and_then(|config| crate::config::resolve_auth_for_config(&config))
        .ok()
}

fn findings(auth: Option<&AuthConfig>) -> Vec<Finding> {
    let finding = |check: &str, severity, message| Finding {
        service: "lab".to_owned(),
        check: check.to_owned(),
        severity,
        message,
    };
    // An unusable root has its own finding.
    let Ok(paths) = InstallationPaths::resolve() else {
        return Vec::new();
    };
    if let Some(owner) = foreign_owner(paths.root()) {
        return vec![finding(
            "state:owner",
            Severity::Warn,
            format!(
                "{} belongs to user {owner}; run this command as that user to check its state files",
                paths.root().display()
            ),
        )];
    }
    let problems = problems(&paths, auth);
    if problems.is_empty() {
        return vec![finding(
            "state:files",
            Severity::Ok,
            format!("startup files in {} are usable", paths.root().display()),
        )];
    }
    problems
        .into_iter()
        .map(|problem| finding(&problem.check, Severity::Fail, problem.message))
        .collect()
}

/// Startup files in `paths` that exist and cannot be used. A missing one is
/// created by `labby serve`.
pub(crate) fn problems(
    paths: &InstallationPaths,
    auth: Option<&AuthConfig>,
) -> Vec<StateFileProblem> {
    let mut problems = Vec::new();
    let identity = crate::dispatch::setup::access_bootstrap::installation_id_path(paths);
    if let Err(error) = crate::dispatch::setup::access_bootstrap::existing_installation_id(paths)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        problems.push(problem(
            &identity,
            &error.to_string(),
            true,
            "labby serve refuses to start",
        ));
    }
    for store in stores(paths, auth) {
        if let Err(detail) = check_database(&store.path, store.newest_schema) {
            problems.push(problem(
                &store.path,
                &detail,
                store.blocks_serve,
                store.effect,
            ));
        }
    }
    problems
}

fn problem(path: &Path, detail: &str, blocks_serve: bool, effect: &str) -> StateFileProblem {
    StateFileProblem {
        check: format!(
            "state:{}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ),
        blocks_serve,
        message: format!(
            "{} is not usable: {detail}. Until it is restored from a backup or moved away, {effect}.",
            path.display()
        ),
    }
}

fn stores(paths: &InstallationPaths, auth: Option<&AuthConfig>) -> Vec<Store> {
    let root = paths.root();
    let oauth = auth.is_some_and(|auth| matches!(auth.mode, AuthMode::OAuth));
    let mut stores = vec![
        Store {
            path: auth.map_or_else(|| root.join("auth.db"), |auth| auth.sqlite_path.clone()),
            newest_schema: Some(labby_auth::sqlite::SCHEMA_VERSION),
            blocks_serve: oauth,
            effect: if oauth {
                "labby serve refuses to start"
            } else {
                "project browser sessions are off, and labby serve refuses to start if an upstream uses OAuth"
            },
        },
        Store {
            path: root.join("usage.db"),
            newest_schema: None,
            blocks_serve: false,
            effect: "usage telemetry is off",
        },
        Store {
            path: root.join("task-routes.db"),
            newest_schema: None,
            blocks_serve: false,
            effect: "MCP task creation is refused",
        },
        Store {
            path: root.join("codemode_journal.db"),
            newest_schema: None,
            blocks_serve: false,
            effect: "Code Mode journaling is off",
        },
    ];
    #[cfg(feature = "gateway")]
    stores.push(Store {
        path: crate::dispatch::codemode_notices::inbox_path(root),
        newest_schema: Some(crate::dispatch::codemode_notices::SCHEMA_VERSION),
        blocks_serve: false,
        effect: "agent notifications are off",
    });
    #[cfg(target_os = "linux")]
    stores.push(Store {
        path: crate::config::config_toml_path()
            .and_then(|path| crate::config::load_toml(&[path]))
            .and_then(|config| crate::config::file_stash_root_path(&config))
            .unwrap_or_else(|_| root.join("file-stash"))
            .join("metadata.sqlite3"),
        newest_schema: Some(crate::file_stash::SCHEMA_VERSION),
        blocks_serve: true,
        effect: "labby serve never becomes ready",
    });
    stores
}

/// Whether SQLite can read the database at `path`. Never creates or changes a
/// file, also next to a running server or inside it: only SQLite itself opens
/// the file, because closing any other handle would drop the server's locks.
fn check_database(path: &Path, newest_schema: Option<i64>) -> Result<(), String> {
    match std::fs::metadata(path) {
        // SQLite treats an empty file as a new database.
        Ok(metadata) if metadata.is_file() && metadata.len() == 0 => return Ok(()),
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err("it is not a regular file".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("it cannot be read ({error})")),
    }
    let mut result = read_schema_version(path);
    for _ in 0..2 {
        if result.is_ok() {
            break;
        }
        // A read without locks may have met a write halfway.
        std::thread::sleep(std::time::Duration::from_millis(100));
        result = read_schema_version(path);
    }
    match result {
        Ok(found) => match newest_schema {
            Some(newest) if found > newest => Err(format!(
                "its schema version {found} is newer than {newest}, the newest this Labby knows"
            )),
            _ => Ok(()),
        },
        // In use, so not broken.
        Err(rusqlite::Error::SqliteFailure(error, _))
            if matches!(
                error.code,
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(format!("SQLite cannot read it ({error})")),
    }
}

fn read_schema_version(path: &Path) -> rusqlite::Result<i64> {
    // Reading a write-ahead-log database creates its shared memory file unless
    // that exists or the database is opened as immutable.
    let mut shared_memory = path.as_os_str().to_owned();
    shared_memory.push("-shm");
    let immutable = !Path::new(&shared_memory).exists();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = if immutable {
        let mut uri = url::Url::from_file_path(path)
            .map_err(|()| rusqlite::Error::InvalidPath(path.to_path_buf()))?;
        uri.set_query(Some("immutable=1"));
        Connection::open_with_flags(uri.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)?
    } else {
        Connection::open_with_flags(path, flags)?
    };
    connection.busy_timeout(std::time::Duration::from_millis(250))?;
    // The version alone comes from the header; this also reads the schema.
    connection.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    connection.query_row("PRAGMA user_version", [], |row| row.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(path: &Path, version: i64, write_ahead_log: bool) {
        let connection = Connection::open(path).unwrap();
        if write_ahead_log {
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .unwrap();
        }
        connection
            .execute_batch("CREATE TABLE example (id INTEGER)")
            .unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
    }

    fn entries(directory: &Path) -> Vec<std::ffi::OsString> {
        let mut entries = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries.sort();
        entries
    }

    #[test]
    fn usable_databases_pass_and_nothing_is_created() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing and spaced?#.db");
        assert_eq!(check_database(&path, Some(1)), Ok(()));
        std::fs::write(&path, "").unwrap();
        assert_eq!(check_database(&path, Some(1)), Ok(()));
        for write_ahead_log in [false, true] {
            std::fs::remove_file(&path).unwrap();
            database(&path, 3, write_ahead_log);
            assert_eq!(check_database(&path, Some(3)), Ok(()));
            assert_eq!(check_database(&path, None), Ok(()));
            assert_eq!(entries(directory.path()).len(), 1);
            let newer = check_database(&path, Some(2)).unwrap_err();
            assert!(newer.contains("schema version 3"), "{newer}");
        }
        // Open and mid-transaction in a server.
        let server = Connection::open(&path).unwrap();
        server
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO example VALUES (1)")
            .unwrap();
        assert_eq!(check_database(&path, Some(3)), Ok(()));
    }

    #[test]
    fn unreadable_databases_are_problems() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.db");
        std::fs::write(&path, [0x5a; 20_000]).unwrap();
        assert!(check_database(&path, None).is_err());
        std::fs::write(&path, "SQLite format 3\0").unwrap();
        assert!(check_database(&path, None).is_err());
        // A valid header in front of a destroyed schema.
        std::fs::remove_file(&path).unwrap();
        database(&path, 1, false);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[100..4096].fill(0x5a);
        std::fs::write(&path, bytes).unwrap();
        assert!(check_database(&path, None).is_err());
        assert!(check_database(directory.path(), None).is_err());
    }
}
