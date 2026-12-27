//! Binary-owned local setup checks and safe filesystem repair.
//!
//! This module deliberately contains no Claude plugin lifecycle or plugin-option
//! synchronization. Client plugins connect to Labby; they do not configure the
//! Labby host. Keep host validation here so setup check/repair remains usable
//! without coupling server health to any client installation.

use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Serialize;

use crate::access::{AccessHealthStatus, inspect_health};
use crate::dispatch::error::ToolError;

use super::client::{env_path, lab_home};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Check,
    Repair,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SetupCheck {
    pub name: &'static str,
    pub ok: bool,
    pub severity: SetupSeverity,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repaired: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupSeverity {
    Blocking,
    Advisory,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SetupReport {
    pub exit_policy: &'static str,
    pub ran_repair: bool,
    pub no_repair: bool,
    pub blocking_failures: Vec<String>,
    pub advisory_failures: Vec<String>,
    pub ok: bool,
    pub changed: bool,
    pub mode: &'static str,
    pub checks: Vec<SetupCheck>,
}

/// Check or repair local Labby filesystem prerequisites.
pub fn run(mode: Mode) -> Result<SetupReport, ToolError> {
    let access_store = crate::config::access_db_path().map_err(|_| ToolError::Sdk {
        sdk_kind: "setup_check_failed".into(),
        message: "unable to resolve the access store path".to_string(),
    })?;
    let config_candidates = crate::config::toml_candidates().map_err(|_| ToolError::Sdk {
        sdk_kind: "setup_check_failed".into(),
        message: "unable to resolve the config.toml location".to_string(),
    })?;
    run_for_paths_with(
        mode,
        lab_home(),
        env_path(),
        access_store,
        Some(&config_candidates),
    )
}

#[cfg(test)]
fn run_for_paths(
    mode: Mode,
    lab_home: PathBuf,
    env: PathBuf,
    access_store: PathBuf,
) -> Result<SetupReport, ToolError> {
    run_for_paths_with(mode, lab_home, env, access_store, None)
}

fn run_for_paths_with(
    mode: Mode,
    lab_home: PathBuf,
    env: PathBuf,
    access_store: PathBuf,
    config_candidates: Option<&[PathBuf]>,
) -> Result<SetupReport, ToolError> {
    let mut checks = Vec::with_capacity(5);
    let mut changed = false;

    let home = check_lab_home(mode, &lab_home, &mut changed)?;
    // Creating a file creates the directories above it, so repair writes nothing
    // below a root that failed.
    let env_mode = if !home.ok && home.severity == SetupSeverity::Blocking {
        Mode::Check
    } else {
        mode
    };
    checks.push(home);
    checks.push(check_env_file(env_mode, &env, &mut changed)?);
    checks.push(check_access_store(&access_store));
    if let Some(candidates) = config_candidates {
        checks.push(check_config(candidates));
        checks.push(check_state_files(&lab_home));
    }

    let blocking_failures = checks
        .iter()
        .filter(|check| !check.ok && check.severity == SetupSeverity::Blocking)
        .map(|check| check.name.to_string())
        .collect::<Vec<_>>();
    let advisory_failures = checks
        .iter()
        .filter(|check| !check.ok && check.severity == SetupSeverity::Advisory)
        .map(|check| check.name.to_string())
        .collect::<Vec<_>>();
    let exit_policy = if !blocking_failures.is_empty() {
        "blocking_failure"
    } else if !advisory_failures.is_empty() {
        "advisory_failure"
    } else {
        "success"
    };

    Ok(SetupReport {
        exit_policy,
        ran_repair: mode == Mode::Repair,
        no_repair: mode == Mode::Check,
        ok: blocking_failures.is_empty(),
        changed,
        mode: match mode {
            Mode::Check => "check",
            Mode::Repair => "repair",
        },
        blocking_failures,
        advisory_failures,
        checks,
    })
}

/// Validate config.toml with the same loader and startup checks used by serve.
fn check_config(candidates: &[PathBuf]) -> SetupCheck {
    let path = candidates
        .iter()
        .find(|path| path.exists())
        .or_else(|| candidates.first())
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let mut problems = crate::composition::config_check::check_config_candidates(candidates);
    problems
        .extend(crate::composition::config_check::check_runtime_guard_candidates(candidates, None));
    problems.extend(crate::composition::config_check::auth_problem(candidates));
    let has_fatal = problems.iter().any(|problem| problem.fatal);
    SetupCheck {
        name: "config",
        ok: problems.is_empty(),
        severity: if has_fatal {
            SetupSeverity::Blocking
        } else {
            SetupSeverity::Advisory
        },
        path,
        repaired: None,
        message: (!problems.is_empty()).then(|| {
            problems
                .iter()
                .map(|problem| {
                    let class = if problem.fatal { "fatal" } else { "degraded" };
                    format!("{class} [{}]: {}", problem.code, problem.message)
                })
                .collect::<Vec<_>>()
                .join("; ")
        }),
    }
}

/// Open the other files that `labby serve` needs at startup.
fn check_state_files(lab_home: &Path) -> SetupCheck {
    use crate::dispatch::doctor::state_files;
    let problems = crate::installation::InstallationPaths::from_root(lab_home)
        .map(|paths| state_files::problems(&paths, state_files::installed_auth().as_ref()))
        .unwrap_or_default();
    SetupCheck {
        name: "state_files",
        ok: problems.is_empty(),
        severity: if problems.iter().any(|problem| problem.blocks_serve) {
            SetupSeverity::Blocking
        } else {
            SetupSeverity::Advisory
        },
        path: lab_home.display().to_string(),
        repaired: None,
        message: (!problems.is_empty()).then(|| {
            problems
                .iter()
                .map(|problem| problem.message.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        }),
    }
}

fn check_access_store(path: &Path) -> SetupCheck {
    let health = inspect_health(path);
    let (ok, severity) = match health.status {
        AccessHealthStatus::Ready => (true, SetupSeverity::Advisory),
        AccessHealthStatus::Missing
        | AccessHealthStatus::Uninitialized
        | AccessHealthStatus::MigrationRequired { .. }
        | AccessHealthStatus::Prepared => (false, SetupSeverity::Advisory),
        AccessHealthStatus::Insecure
        | AccessHealthStatus::Corrupt
        | AccessHealthStatus::NewerSchema
        | AccessHealthStatus::Locked
        | AccessHealthStatus::ReadOnly
        | AccessHealthStatus::Unavailable => (false, SetupSeverity::Blocking),
    };
    SetupCheck {
        name: "access_store",
        ok,
        severity,
        path: path.display().to_string(),
        repaired: None,
        message: match health.status {
            AccessHealthStatus::MigrationRequired { found } => Some(format!(
                "{}: {}",
                health.detail,
                crate::access::migration_guidance(found)
            )),
            _ => (!ok).then(|| health.detail.to_string()),
        },
    }
}

fn check_lab_home(mode: Mode, path: &Path, changed: &mut bool) -> Result<SetupCheck, ToolError> {
    if path.exists() && !path.is_dir() {
        return Ok(failed_check(
            "lab_home",
            path,
            SetupSeverity::Blocking,
            "path exists but is not a directory",
        ));
    }
    // serve does not start on a root that its Artifact store may not live in:
    // report that here with the same reason, and never create such a root.
    if let Err(error) = labby_runtime::path_safety::resolve_store_root(&path.join("artifacts")) {
        return Ok(failed_check(
            "lab_home",
            path,
            SetupSeverity::Blocking,
            error.user_message(),
        ));
    }
    if path.is_dir() {
        return Ok(
            match crate::composition::config_check::installation_root_problem(path) {
                None => ok_check("lab_home", path, None),
                Some(problem) => {
                    let severity = if problem.fatal {
                        SetupSeverity::Blocking
                    } else {
                        SetupSeverity::Advisory
                    };
                    failed_check("lab_home", path, severity, &problem.message)
                }
            },
        );
    }
    if mode == Mode::Repair {
        create_lab_home(path).map_err(|error| io_error("lab_home", path, error))?;
        *changed = true;
        return Ok(ok_check("lab_home", path, Some(true)));
    }
    Ok(failed_check(
        "lab_home",
        path,
        SetupSeverity::Blocking,
        "directory is missing",
    ))
}

#[cfg(unix)]
fn create_lab_home(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_lab_home(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

fn check_env_file(mode: Mode, path: &Path, changed: &mut bool) -> Result<SetupCheck, ToolError> {
    if path.is_file() {
        // Repair creates what is missing; it does not chmod an operator's file.
        return Ok(
            match crate::config::secret_files::shared_secret_file_warning(path) {
                None => ok_check("env_file", path, None),
                Some(warning) => failed_check("env_file", path, SetupSeverity::Advisory, &warning),
            },
        );
    }
    if path.exists() {
        return Ok(failed_check(
            "env_file",
            path,
            SetupSeverity::Blocking,
            "path exists but is not a regular file",
        ));
    }
    if mode == Mode::Repair {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error("env_file", parent, error))?;
        }
        create_env_file(path).map_err(|error| io_error("env_file", path, error))?;
        *changed = true;
        return Ok(ok_check("env_file", path, Some(true)));
    }
    Ok(failed_check(
        "env_file",
        path,
        SetupSeverity::Advisory,
        "file is missing; process env can supply setup values",
    ))
}

/// Create the empty secrets file, readable and writable by its owner only.
fn create_env_file(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}

fn ok_check(name: &'static str, path: &Path, repaired: Option<bool>) -> SetupCheck {
    SetupCheck {
        name,
        ok: true,
        severity: SetupSeverity::Advisory,
        path: path.display().to_string(),
        repaired,
        message: None,
    }
}

fn failed_check(
    name: &'static str,
    path: &Path,
    severity: SetupSeverity,
    message: &str,
) -> SetupCheck {
    SetupCheck {
        name,
        ok: false,
        severity,
        path: path.display().to_string(),
        repaired: None,
        message: Some(message.to_string()),
    }
}

fn io_error(check: &'static str, path: &Path, error: std::io::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "setup_repair_failed".into(),
        message: format!("failed to repair {check} at {}: {error}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn secure(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("secure permissions");
    }

    #[cfg(not(unix))]
    fn secure(_path: &Path, _mode: u32) {}

    #[test]
    fn check_reports_missing_paths_without_creating_them() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        let env = home.join(".env");
        let report = run_for_paths(
            Mode::Check,
            home.clone(),
            env.clone(),
            home.join("access.db"),
        )
        .expect("check report");
        assert!(!report.ok);
        assert!(!report.changed);
        assert_eq!(report.exit_policy, "blocking_failure");
        assert_eq!(report.blocking_failures, ["lab_home"]);
        assert_eq!(report.advisory_failures, ["env_file", "access_store"]);
        assert!(!home.exists());
        assert!(!env.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_serve_refuses_is_reported_and_never_created() {
        let home = PathBuf::from("/dev/labby-setup-check");
        for mode in [Mode::Check, Mode::Repair] {
            let report = run_for_paths(
                mode,
                home.clone(),
                home.join(".env"),
                home.join("access.db"),
            )
            .expect("report");
            let check = &report.checks[0];
            assert!(!check.ok);
            assert_eq!(check.severity, SetupSeverity::Blocking);
            let message = check.message.as_deref().expect("reason");
            assert!(
                message.contains("/dev/labby-setup-check/artifacts")
                    && message.contains("system directory `/dev`"),
                "{message}"
            );
            assert!(!report.changed);
            assert!(!home.exists());
        }
    }

    #[test]
    fn a_file_in_place_of_the_root_keeps_its_own_message() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        fs::write(&home, "").expect("file");
        let check = check_lab_home(Mode::Repair, &home, &mut false).expect("lab_home check");
        assert_eq!(
            check.message.as_deref(),
            Some("path exists but is not a directory")
        );
    }

    #[test]
    fn setup_check_config_passes_for_a_valid_config() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        fs::create_dir_all(&home).unwrap();
        let config = home.join("config.toml");
        fs::write(&config, "[mcp]\nport = 8765\n").unwrap();
        let report = run_for_paths_with(
            Mode::Check,
            home.clone(),
            home.join(".env"),
            home.join("access.db"),
            Some(std::slice::from_ref(&config)),
        )
        .expect("check report");
        let check = report
            .checks
            .iter()
            .find(|check| check.name == "config")
            .unwrap();
        assert!(check.ok, "{check:?}");
    }

    #[test]
    fn setup_check_config_blocks_on_a_startup_fatal_config() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        fs::create_dir_all(&home).unwrap();
        let config = home.join("config.toml");
        fs::write(&config, "[depot.private_hosts]\n\"depot.internal\" = []\n").unwrap();
        let report = run_for_paths_with(
            Mode::Check,
            home.clone(),
            home.join(".env"),
            home.join("access.db"),
            Some(std::slice::from_ref(&config)),
        )
        .expect("check report");
        assert!(!report.ok);
        assert!(report.blocking_failures.contains(&"config".to_string()));
    }

    #[test]
    fn repair_creates_lab_home_and_env_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        let env = home.join(".env");
        let report = run_for_paths(
            Mode::Repair,
            home.clone(),
            env.clone(),
            home.join("access.db"),
        )
        .expect("repair report");
        assert!(report.ok);
        assert!(report.changed);
        assert_eq!(report.exit_policy, "advisory_failure");
        assert!(home.is_dir());
        assert!(env.is_file());
    }

    #[test]
    fn repair_is_idempotent_after_paths_exist() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        let env = home.join(".env");
        fs::create_dir_all(&home).expect("lab home");
        secure(&home, 0o700);
        fs::write(&env, "APPRISE_URL=http://localhost\n").expect("env file");
        let report = run_for_paths(Mode::Repair, home.clone(), env, home.join("access.db"))
            .expect("repair report");
        assert!(report.ok);
        assert!(!report.changed);
    }

    #[test]
    fn repair_never_mutates_an_uninitialized_access_store() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        let env = home.join(".env");
        let access = home.join("access.db");
        fs::create_dir_all(&home).expect("lab home");
        secure(&home, 0o700);
        fs::write(&env, "").expect("env file");
        fs::write(&access, b"").expect("access store");
        secure(&access, 0o600);
        let before = fs::read(&access).expect("access bytes");
        let report = run_for_paths(Mode::Repair, home, env, access.clone()).expect("repair report");
        assert!(report.ok);
        assert!(!report.changed);
        assert_eq!(fs::read(&access).expect("access bytes"), before);
    }

    #[test]
    fn corrupt_access_store_is_blocking_and_remains_unrepaired() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        let env = home.join(".env");
        let access = home.join("access.db");
        fs::create_dir_all(&home).expect("lab home");
        secure(&home, 0o700);
        fs::write(&env, "").expect("env file");
        fs::write(&access, b"not a sqlite database").expect("access store");
        secure(&access, 0o600);
        let before = fs::read(&access).expect("access bytes");
        let report = run_for_paths(Mode::Repair, home, env, access.clone()).expect("repair report");
        assert!(!report.ok);
        assert_eq!(report.blocking_failures, ["access_store"]);
        assert_eq!(fs::read(&access).expect("access bytes"), before);
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn env_check(report: &SetupReport) -> &SetupCheck {
        report
            .checks
            .iter()
            .find(|check| check.name == "env_file")
            .expect("env_file check")
    }

    #[test]
    #[cfg(unix)]
    fn repair_creates_an_owner_only_env_file_in_an_open_home() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        let env = home.join(".env");
        fs::create_dir_all(&home).expect("lab home");
        secure(&home, 0o755);
        let report = run_for_paths(
            Mode::Repair,
            home.clone(),
            env.clone(),
            home.join("access.db"),
        )
        .expect("repair report");
        assert!(report.changed);
        assert!(env_check(&report).ok);
        assert_eq!(mode_of(&env), 0o600);
    }

    #[test]
    #[cfg(unix)]
    fn an_env_file_open_to_other_users_is_an_advisory_failure() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("lab-home");
        let env = home.join(".env");
        fs::create_dir_all(&home).expect("lab home");
        fs::write(&env, "TOKEN=value\n").expect("env file");
        for run_mode in [Mode::Check, Mode::Repair] {
            for mode in [0o640, 0o620, 0o604, 0o602, 0o666] {
                secure(&env, mode);
                let report =
                    run_for_paths(run_mode, home.clone(), env.clone(), home.join("access.db"))
                        .expect("report");
                let check = env_check(&report);
                assert!(!check.ok, "{mode:o}");
                assert_eq!(check.severity, SetupSeverity::Advisory);
                let message = check.message.as_deref().expect("message");
                assert!(message.contains(&format!("{mode:04o}")), "{message}");
                assert!(message.contains("chmod 600"), "{message}");
                assert!(report.ok, "an open file must not block setup");
                assert!(report.advisory_failures.contains(&"env_file".to_string()));
                assert!(!report.changed);
                assert_eq!(mode_of(&env), mode, "the existing file keeps its mode");
            }
            for mode in [0o600, 0o400] {
                secure(&env, mode);
                let report =
                    run_for_paths(run_mode, home.clone(), env.clone(), home.join("access.db"))
                        .expect("report");
                assert!(env_check(&report).ok, "{mode:o}");
            }
        }
    }
}
