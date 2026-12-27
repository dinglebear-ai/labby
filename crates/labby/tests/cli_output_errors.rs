//! Process-boundary contract for a standard output that cannot take the result:
//! a reader that went away ends the command quietly with its own exit status,
//! and any other write failure is reported like every other CLI error.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

/// One command per way the CLI writes a result: shared JSON and human
/// rendering, plain text, line-by-line reports, and Clap's own help.
const COMMANDS: &[&[&str]] = &[
    &["--help"],
    &["--version"],
    &["help"],
    &["help", "--all"],
    &["--json", "help", "--all"],
    &["completions", "bash"],
    &["--json", "completions", "bash"],
    &["context", "list"],
    &["--json", "context", "list"],
    &["setup", "state"],
    &["--json", "setup", "state"],
    &["logs"],
    &["--json", "logs"],
    &["doctor", "system"],
    &["--json", "doctor", "system"],
    &["doctor", "auth"],
    &["--json", "doctor", "auth"],
    #[cfg(feature = "gateway")]
    &["server", "list"],
    #[cfg(feature = "gateway")]
    &["--json", "server", "list"],
    #[cfg(feature = "gateway")]
    &["snippet", "remove", "not-present", "--dry-run"],
];

fn command(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
    command
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("NO_COLOR", "1")
        .env("LABBY_HOME", home.join(".labby"))
        .stdin(Stdio::null())
        .current_dir(home);
    if let Some(profile_file) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile_file);
    }
    command
}

/// The write end of a pipe whose reader is already gone.
fn closed_pipe() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer.into()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_closed_output_pipe_is_quiet_and_keeps_the_commands_exit_status() {
    for args in COMMANDS {
        let home = tempfile::tempdir().unwrap();
        let expected = command(home.path(), args).output().unwrap();
        let output = command(home.path(), args)
            .stdout(closed_pipe())
            .output()
            .unwrap();
        assert_eq!(stderr(&output), stderr(&expected), "{args:?}");
        assert_eq!(output.status.code(), expected.status.code(), "{args:?}");
    }
}

#[test]
fn a_closed_output_pipe_does_not_undo_or_fail_an_applied_change() {
    let home = tempfile::tempdir().unwrap();
    let output = command(
        home.path(),
        &[
            "--json",
            "context",
            "add",
            "piped",
            "--server",
            "http://127.0.0.1:1",
        ],
    )
    .stdout(closed_pipe())
    .output()
    .unwrap();
    assert_eq!(stderr(&output), "");
    assert!(output.status.success(), "{}", output.status);

    let listed = command(home.path(), &["--json", "context", "list"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).contains("piped"));
}

#[test]
fn errors_keep_their_exit_status_when_both_streams_are_closed() {
    let home = tempfile::tempdir().unwrap();
    for (args, code) in [
        (&["help", "not-a-command"][..], 1),
        (&["--json", "help", "not-a-command"], 1),
        (&["not-a-command"], 2),
        (&["--json", "not-a-command"], 2),
    ] {
        let status = command(home.path(), args)
            .stdout(closed_pipe())
            .stderr(closed_pipe())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code), "{args:?}");
    }
}

#[test]
fn a_journal_reader_that_stops_early_is_not_a_failure() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let journalctl = bin.join("journalctl");
    std::fs::write(&journalctl, "#!/bin/sh\nwhile echo entry; do :; done\n").unwrap();
    std::fs::set_permissions(&journalctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output = command(home.path(), &["logs", "journal"])
        .env("PATH", &bin)
        .stdout(closed_pipe())
        .output()
        .unwrap();
    assert!(!stderr(&output).contains("Error ["), "{}", stderr(&output));
    assert!(output.status.success(), "{}", output.status);
}

/// `/dev/full` accepts the open and fails every write with "no space left".
#[cfg(target_os = "linux")]
fn full_device() -> Stdio {
    std::fs::File::options()
        .write(true)
        .open("/dev/full")
        .unwrap()
        .into()
}

#[cfg(target_os = "linux")]
#[test]
fn an_output_write_failure_is_the_normal_error_envelope() {
    for args in COMMANDS {
        let home = tempfile::tempdir().unwrap();
        let output = command(home.path(), args)
            .stdout(full_device())
            .output()
            .unwrap();
        let text = stderr(&output);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {text}");
        if args.contains(&"--json") {
            let value: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| format!("{args:?}: {text}: {e}"))
                .unwrap();
            assert_eq!(value["ok"], false, "{args:?}");
            assert_eq!(value["error"]["kind"], "internal_error", "{args:?}");
            assert_eq!(value["error"]["side_effects"], "unknown", "{args:?}");
            let message = value["error"]["message"].as_str().unwrap();
            assert!(message.contains("standard output"), "{args:?}: {message}");
            assert!(message.contains("No space left"), "{args:?}: {message}");
        } else {
            assert!(text.contains("Error [internal_error]"), "{args:?}: {text}");
            assert!(text.contains("No space left"), "{args:?}: {text}");
            assert!(!text.contains("panicked"), "{args:?}: {text}");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_output_write_failure_says_that_the_change_may_already_be_applied() {
    let home = tempfile::tempdir().unwrap();
    let output = command(
        home.path(),
        &[
            "--json",
            "context",
            "add",
            "unreported",
            "--server",
            "http://127.0.0.1:1",
        ],
    )
    .stdout(full_device())
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(value["command"], "context add");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("may already have completed"),
        "{value}"
    );
    let guidance = value["error"]["recovery"]["guidance"].as_str().unwrap();
    assert!(guidance.contains("before repeating"), "{guidance}");

    let listed = command(home.path(), &["--json", "context", "list"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).contains("unreported"));
}
