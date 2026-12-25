//! Free space and a test write for the directories that grow with use.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::types::{Finding, Severity};
use crate::storage_health::{on_own_thread, write_probe};

const TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(unix)]
const WARN_USED_PERCENT: u64 = 90;

/// `root` and the log, stash and artifact directories that are on a volume of
/// their own.
fn directories(root: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut directories = vec![("installation-root", root.to_path_buf())];
    let stash = crate::config::config_toml_path()
        .and_then(|path| crate::config::load_toml(&[path]))
        .and_then(|config| crate::config::file_stash_root_path(&config))
        .ok();
    for (label, directory) in [
        ("logs", Some(crate::dispatch::server_logs::log_dir())),
        ("file-stash", stash),
        (
            "code-mode-artifacts",
            Some(root.join("code-mode-artifacts")),
        ),
    ] {
        if let Some(directory) = directory
            && directory.is_dir()
            && !same_volume(root, &directory)
        {
            directories.push((label, directory));
        }
    }
    directories
}

#[cfg(unix)]
fn same_volume(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let device = |path: &Path| std::fs::metadata(path).ok().map(|metadata| metadata.dev());
    device(left).is_some_and(|left| device(right) == Some(left))
}

#[cfg(not(unix))]
fn same_volume(_: &Path, _: &Path) -> bool {
    false
}

fn check(label: &str, directory: &Path) -> Vec<Finding> {
    let shown = directory.display();
    let finding = |check: String, severity, message| Finding {
        service: "system".to_owned(),
        check,
        severity,
        message,
    };
    let mut findings = Vec::new();
    #[cfg(unix)]
    match crate::storage_health::space(directory) {
        Ok(Some(space)) => findings.push(finding(
            format!("disk:{label}"),
            if space.used_percent < WARN_USED_PERCENT {
                Severity::Ok
            } else {
                Severity::Warn
            },
            format!(
                "the volume with {shown} is {}% full, {} MiB free",
                space.used_percent,
                space.available_bytes / (1024 * 1024)
            ),
        )),
        // The write below still tells whether it works.
        Ok(None) => {}
        Err(error) => findings.push(finding(
            format!("disk:{label}"),
            Severity::Warn,
            format!("free space for {shown} could not be determined: {error}"),
        )),
    }
    findings.push(match write_probe(directory) {
        Ok(()) => finding(
            format!("disk:{label}:write"),
            Severity::Ok,
            format!("a test file was written to {shown}"),
        ),
        Err(error) => finding(
            format!("disk:{label}:write"),
            Severity::Fail,
            format!("a test file could not be written to {shown}: {error}"),
        ),
    });
    findings
}

pub(super) async fn findings(root: PathBuf) -> Vec<Finding> {
    // A missing root is reported with the configuration files.
    if !root.is_dir() {
        return Vec::new();
    }
    let probe = on_own_thread(move || {
        directories(&root)
            .iter()
            .flat_map(|(label, directory)| check(label, directory))
            .collect::<Vec<_>>()
    });
    match tokio::time::timeout(TIMEOUT, probe).await {
        Ok(Ok(findings)) => findings,
        Ok(Err(_)) | Err(_) => vec![Finding {
            service: "system".to_owned(),
            check: "disk:installation-root:write".to_owned(),
            severity: Severity::Fail,
            message: "a volume with Labby state did not answer a test write in time".to_owned(),
        }],
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_installation_volume_is_measured_and_written() {
        let root = tempfile::tempdir().unwrap();
        let findings = findings(root.path().to_path_buf()).await;
        let write = findings
            .iter()
            .find(|finding| finding.check == "disk:installation-root:write")
            .unwrap();
        assert!(matches!(write.severity, Severity::Ok), "{}", write.message);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        let missing = check("logs", &root.path().join("missing"));
        assert!(matches!(missing.last().unwrap().severity, Severity::Fail));
    }
}
