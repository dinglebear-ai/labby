//! Process-boundary contract for mistyped input: a refused option, path or
//! environment variable is an `invalid_param` error without side effects that
//! names what to correct.

use std::path::Path;
use std::process::{Command, Output, Stdio};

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

/// Check the error contract of a `--json` run and return the message.
fn refused(output: &Output, case: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The error contract promises a nonzero status, not a certain one.
    assert!(!output.status.success(), "{case}: {}", output.status);
    assert_eq!(output.stdout, Vec::<u8>::new(), "{case}");
    let value: serde_json::Value = serde_json::from_str(&stderr)
        .map_err(|e| format!("{case}: {stderr}: {e}"))
        .unwrap();
    let error = &value["error"];
    assert_eq!(error["kind"], "invalid_param", "{case}: {value}");
    assert_eq!(error["origin"], "validation", "{case}: {value}");
    assert_eq!(error["side_effects"], "none_expected", "{case}: {value}");
    assert_eq!(
        error["recovery"]["action"], "revise_and_retry",
        "{case}: {value}"
    );
    error["message"].as_str().unwrap().to_owned()
}

/// Command lines with one mistake, and what the message has to name.
const REFUSED: &[(&[&str], &str)] = &[
    (&["setup", "--yes"], "--role"),
    (&["setup", "--role", "server", "--port", "0"], "--port"),
    (
        &["setup", "--role", "server", "--host", "http://127.0.0.1"],
        "--host",
    ),
    (&["setup", "--role", "server", "--skip-deps"], "--skip-deps"),
    (
        &["setup", "--role", "server", "--clients", "codex"],
        "--clients",
    ),
    (
        &["setup", "--role", "client", "--config-only"],
        "--config-only",
    ),
    (
        &[
            "setup", "--role", "server", "--auth", "bearer", "--oauth", "google",
        ],
        "--auth bearer",
    ),
    (
        &["setup", "--role", "server", "--auth", "oauth"],
        "--oauth google|authelia",
    ),
    (
        &["setup", "--role", "server", "--oauth", "google"],
        "--public-url",
    ),
    (
        &[
            "setup",
            "--role",
            "server",
            "--oauth",
            "google",
            "--public-url",
            "http://labby.example",
        ],
        "--public-url",
    ),
    (
        &[
            "setup",
            "--role",
            "server",
            "--oauth",
            "google",
            "--public-url",
            "https://labby.example",
        ],
        "LABBY_GOOGLE_CLIENT_ID",
    ),
    (&["setup", "--role", "client"], "--server-url"),
    (
        &[
            "setup",
            "--role",
            "client",
            "--server-url",
            "https://labby.example",
            "--auth",
            "bearer",
        ],
        "--auth",
    ),
    (
        &[
            "setup",
            "--role",
            "client",
            "--server-url",
            "https://labby.example",
            "--no-browser",
        ],
        "--no-browser",
    ),
    (
        &[
            "setup",
            "--role",
            "client",
            "--server-url",
            "https://labby.example",
            "--oauth",
            "none",
        ],
        "LABBY_MCP_HTTP_TOKEN",
    ),
    (&["config", "proxy", "set", "-y", "--port", "0"], "--port"),
    (
        &["config", "proxy", "set", "-y", "--port", "70000"],
        "--port",
    ),
    (&["config", "proxy", "set", "-y", "--path", "mcp"], "--path"),
    (
        &["config", "proxy", "set", "-y", "--port-range-start", "80"],
        "--port-range-start",
    ),
    (
        &[
            "config",
            "proxy",
            "set",
            "-y",
            "--exposure",
            "funnel",
            "--auth",
            "none",
        ],
        "--exposure",
    ),
    (
        &["config", "proxy", "set", "-y", "--inherit-env", "1BAD"],
        "--inherit-env",
    ),
    (
        &["config", "proxy", "set", "-y", "--bearer-token-stdin"],
        "--bearer-token-stdin",
    ),
    (
        &[
            "auth",
            "login",
            "--server",
            "https://labby.example",
            "--client-metadata-url",
            "http://client.example/id.json",
        ],
        "--client-metadata-url",
    ),
];

#[test]
fn a_refused_option_is_named_and_changes_nothing() {
    for (args, names) in REFUSED {
        let home = tempfile::tempdir().unwrap();
        let case = args.join(" ");
        let output = command(home.path(), &[&["--json"][..], args].concat())
            .output()
            .unwrap();
        let message = refused(&output, &case);
        assert!(message.contains(names), "{case}: {message}");
        assert!(!home.path().join(".labby").exists(), "{case}");
    }
}

#[test]
fn a_relative_labby_home_is_the_same_error_in_every_command() {
    for args in [
        &["config", "check"][..],
        &["config", "show"],
        &["context", "list"],
        &["setup", "state"],
        #[cfg(unix)]
        &["state", "verify", "--bundle", "backup"],
        #[cfg(feature = "gateway")]
        &["server", "list"],
    ] {
        let home = tempfile::tempdir().unwrap();
        let case = args.join(" ");
        let output = command(home.path(), &[&["--json"][..], args].concat())
            .env("LABBY_HOME", "rel/dir")
            .output()
            .unwrap();
        let message = refused(&output, &case);
        assert!(message.contains("LABBY_HOME"), "{case}: {message}");
        assert!(message.contains("rel/dir"), "{case}: {message}");
        assert!(!home.path().join("rel").exists(), "{case}");
    }
}

#[test]
fn a_missing_installation_root_names_the_variables_to_set() {
    let home = tempfile::tempdir().unwrap();
    let output = command(home.path(), &["--json", "config", "check"])
        .env_remove("HOME")
        .env_remove("LABBY_HOME")
        .output()
        .unwrap();
    let message = refused(&output, "config check");
    assert!(message.contains("LABBY_HOME nor HOME"), "{message}");
}

#[test]
fn human_output_does_not_ask_to_escalate_a_mistyped_option() {
    let home = tempfile::tempdir().unwrap();
    let output = command(home.path(), &["setup", "--role", "server", "--port", "0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("Error [invalid_param]"), "{text}");
    assert!(text.contains("--port"), "{text}");
    assert!(
        text.contains("No operation side effects are expected"),
        "{text}"
    );
}

#[cfg(unix)]
mod files {
    use super::{command, refused};
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    fn write(path: &Path, bytes: &[u8], mode: u32) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn an_unusable_bundle_is_named_before_the_installation_is_touched() {
        for operation in ["verify", "restore"] {
            let home = tempfile::tempdir().unwrap();
            let nested = home.path().join("backups/missing");
            let folder = home.path().join("not-a-backup");
            fs::create_dir(&folder).unwrap();
            let file = home.path().join("file");
            write(&file, b"backup", 0o600);
            let missing = Path::new("/labby-test-no-such-bundle");
            for bundle in [missing, &nested, &folder, &file] {
                let bundle = bundle.to_str().unwrap();
                let case = format!("state {operation} --bundle {bundle}");
                let output = command(
                    home.path(),
                    &["--json", "state", operation, "--bundle", bundle],
                )
                .output()
                .unwrap();
                let message = refused(&output, &case);
                assert!(message.contains("--bundle"), "{case}: {message}");
                assert!(message.contains(bundle), "{case}: {message}");
                assert!(!home.path().join(".labby").exists(), "{case}");
            }
        }
    }

    #[test]
    fn an_unusable_export_setting_is_named_before_the_installation_is_locked() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".labby");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let existing = home.path().join("existing");
        fs::create_dir(&existing).unwrap();
        let backup = home.path().join("backup");
        let inside = root.join("backup");
        let key = home.path().join("recovery.key");
        write(&key, &[7; 32], 0o600);
        let short = home.path().join("short.key");
        write(&short, b"short", 0o600);
        let shared = home.path().join("shared.key");
        write(&shared, &[7; 32], 0o644);
        let missing = home.path().join("missing.key");

        let cases: [(&Path, Option<&Path>, &str); 7] = [
            (&existing, Some(&key), "--output"),
            (&inside, Some(&key), "--output"),
            (&backup, None, "LABBY_RECOVERY_KEY_PATH"),
            (
                &backup,
                Some(Path::new("relative.key")),
                "LABBY_RECOVERY_KEY_PATH",
            ),
            (&backup, Some(&missing), "missing.key"),
            (&backup, Some(&short), "short.key"),
            (&backup, Some(&shared), "shared.key"),
        ];
        for (output_folder, key, names) in cases {
            let case = format!("{} with {key:?}", output_folder.display());
            let mut export = command(home.path(), &["--json", "state", "export", "--output"]);
            export.arg(output_folder);
            if let Some(key) = key {
                export.env("LABBY_RECOVERY_KEY_PATH", key);
            }
            let message = refused(&export.output().unwrap(), &case);
            assert!(message.contains(names), "{case}: {message}");
            assert!(!backup.exists(), "{case}");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "{case}");
        }
        assert!(existing.exists());
    }

    #[test]
    fn an_unusable_owner_approval_file_is_named_before_the_installation_is_touched() {
        let home = tempfile::tempdir().unwrap();
        let garbled = home.path().join("garbled.json");
        write(&garbled, b"not json", 0o600);
        let shared = home.path().join("shared.json");
        write(&shared, b"{}", 0o644);
        let link = home.path().join("link.json");
        std::os::unix::fs::symlink(&garbled, &link).unwrap();
        let missing = Path::new("/labby-test-no-such-approval");
        for file in [missing, &garbled, &shared, &link] {
            let file = file.to_str().unwrap();
            let output = command(
                home.path(),
                &["--json", "auth", "owner", "link", "--approval-file", file],
            )
            .output()
            .unwrap();
            let message = refused(&output, file);
            assert!(message.contains("--approval-file"), "{file}: {message}");
            assert!(message.contains(file), "{file}: {message}");
            assert!(!home.path().join(".labby").exists(), "{file}");
        }
    }
}
