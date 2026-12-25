//! `.env` holds secrets: setup creates it for its owner only, and setup check
//! and doctor warn when group or other users can access it.
#![cfg(unix)]
#![allow(clippy::panic)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const DOCTOR_CHECK: &str = "config:installation-root/.env:permissions";

/// Run `labby <args> --json` under umask 022 and return its exit code and output.
fn labby(home: &Path, args: &str) -> (Option<i32>, Value) {
    let output = Command::new("sh")
        .arg("-c")
        .arg(format!("umask 022 && exec \"$0\" {args} --json"))
        .arg(env!("CARGO_BIN_EXE_labby"))
        .env("HOME", home)
        .env("LABBY_HOME", home.join(".labby"))
        .output()
        .expect("run labby");
    let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "labby {args}: {error}: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code(), report)
}

fn entry<'a>(list: &'a Value, key: &str, name: &str) -> &'a Value {
    list.as_array()
        .expect("list")
        .iter()
        .find(|entry| entry[key] == name)
        .unwrap_or_else(|| panic!("no {name} in {list}"))
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn setup_and_doctor_keep_the_env_file_owner_only() {
    let home = tempfile::tempdir().expect("home");
    let root = home.path().join(".labby");
    let env = root.join(".env");
    std::fs::create_dir(&root).expect("installation root");
    set_mode(&root, 0o755);

    labby(home.path(), "setup repair");
    let mode = std::fs::metadata(&env).expect(".env").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let (private_exit, report) = labby(home.path(), "setup check");
    assert_eq!(entry(&report["checks"], "name", "env_file")["ok"], true);
    let (_, report) = labby(home.path(), "doctor system");
    let finding = entry(&report["findings"], "check", DOCTOR_CHECK);
    assert_eq!(finding["severity"], "ok", "{finding}");

    set_mode(&env, 0o666);
    let (open_exit, report) = labby(home.path(), "setup check");
    let check = entry(&report["checks"], "name", "env_file");
    assert_eq!(check["ok"], false, "{check}");
    assert_eq!(check["severity"], "advisory", "{check}");
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(open_exit, private_exit);
    let (_, report) = labby(home.path(), "doctor system");
    let finding = entry(&report["findings"], "check", DOCTOR_CHECK);
    assert_eq!(finding["severity"], "warn", "{finding}");
    let message = finding["message"].as_str().expect("message");
    assert!(message.contains("0666"), "{message}");
}
