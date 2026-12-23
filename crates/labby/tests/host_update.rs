#![cfg(unix)]
//! Exercise the real CLI and embedded release installer, replacing only the
//! external release download and provenance services.
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use serde_json::Value;
use sha2::{Digest, Sha256};

const VERSION: &str = "v99.0.0";
const ASSET: &str = "lab-x86_64-unknown-linux-gnu.tar.gz";
const CANDIDATE: &str = "#!/bin/sh\nprintf 'labby 99.0.0\\n'\n";

struct Fixture {
    root: tempfile::TempDir,
    tools: PathBuf,
    install: PathBuf,
}

fn executable(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let tools = root.path().join("tools");
        let release = root.path().join("release");
        let staging = root.path().join("staging");
        let install = root.path().join("install");
        for directory in [
            &tools,
            &release,
            &staging,
            &root.path().join("home"),
            &root.path().join("tmp"),
        ] {
            fs::create_dir(directory).unwrap();
        }
        // Never inherit the user's PATH. Keep the installer's filesystem, archive and checksum operations real.
        for tool in [
            "sh",
            "awk",
            "cat",
            "chmod",
            "cp",
            "date",
            "find",
            "grep",
            "gzip",
            "head",
            "install",
            "mkdir",
            "mktemp",
            "mv",
            "rm",
            "sed",
            "sort",
            "sync",
            "tar",
            "shasum",
            "sha256sum",
            "perl",
        ] {
            if let Some(source) = ["/usr/bin", "/bin"]
                .into_iter()
                .map(|directory| Path::new(directory).join(tool))
                .find(|path| path.is_file())
            {
                symlink(source, tools.join(tool)).unwrap();
            }
        }
        executable(&staging.join("labby"), CANDIDATE);
        let archive = release.join(ASSET);
        let status = std::process::Command::new(tools.join("tar"))
            .args(["-czf"])
            .arg(&archive)
            .arg("-C")
            .arg(&staging)
            .arg("labby")
            .status()
            .unwrap();
        assert!(status.success(), "fixture archive creation failed");
        let digest = hex::encode(Sha256::digest(fs::read(&archive).unwrap()));
        fs::write(
            release.join(format!("{ASSET}.sha256")),
            format!("{digest}  {ASSET}\n"),
        )
        .unwrap();
        fs::write(
            release.join(format!("{ASSET}.sigstore.jsonl")),
            "fixture-provenance\n",
        )
        .unwrap();
        executable(
            &tools.join("uname"),
            "#!/bin/sh\ncase \"$1\" in -s) echo Linux ;; -m) echo x86_64 ;; *) exit 64 ;; esac\n",
        );
        // Match only this fixture's immutable release URLs; an unexpected
        // request fails locally rather than reaching any real network tool.
        executable(
            &tools.join("curl"),
            r#"#!/bin/sh
out=
status=
url=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) out=$2; shift 2 ;;
    -w) status=1; shift 2 ;;
    --proto|--proto-redir|--tlsv1.2|--max-redirs|--connect-timeout|--max-time|--retry|--max-filesize)
      if [ "$1" = --tlsv1.2 ]; then shift; else shift 2; fi ;;
    -fsSL) shift ;;
    https://github.com/dinglebear-ai/labby/releases/download/v99.0.0/*) url=$1; shift ;;
    *) exit 64 ;;
  esac
done
[ -n "$out" ] && [ -n "$url" ] || exit 64
name=${url##*/}
case "$name" in
  lab-x86_64-unknown-linux-gnu.tar.gz|lab-x86_64-unknown-linux-gnu.tar.gz.sha256|lab-x86_64-unknown-linux-gnu.tar.gz.sigstore.jsonl) ;;
  *) exit 64 ;;
esac
cp "$HOST_UPDATE_FIXTURE_RELEASE/$name" "$out" || exit 1
[ -z "$status" ] || printf 200
exit 0
"#,
        );
        executable(
            &tools.join("gh"),
            r#"#!/bin/sh
case "$*" in
  --version) echo 'gh version 2.102.0'; exit 0 ;;
  'attestation verify --help') exit 0 ;;
  'attestation verify '*)
    case "$*" in
      *'--bundle '*'--hostname github.com --repo dinglebear-ai/labby --signer-workflow dinglebear-ai/labby/.github/workflows/release.yml --source-ref refs/tags/v99.0.0 --deny-self-hosted-runners') exit 0 ;;
    esac ;;
esac
exit 64
"#,
        );
        Self {
            root,
            tools,
            install,
        }
    }

    async fn update(&self) -> Output {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_labby"));
        command
            .args([
                "--json",
                "host",
                "update",
                "--version",
                VERSION,
                "--install-dir",
            ])
            .arg(&self.install)
            .env_clear()
            .env("PATH", &self.tools)
            .env("HOME", self.root.path().join("home"))
            .env("LABBY_HOME", self.root.path().join("home/.labby"))
            .env("TMPDIR", self.root.path().join("tmp"))
            .env(
                "HOST_UPDATE_FIXTURE_RELEASE",
                self.root.path().join("release"),
            )
            .env("NO_COLOR", "1")
            .current_dir(self.root.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        tokio::time::timeout(Duration::from_secs(45), command.output())
            .await
            .expect("hermetic host update exceeded its deadline")
            .unwrap()
    }

    fn assert_installed(&self) {
        assert_eq!(
            fs::read_to_string(self.install.join("labby")).unwrap(),
            CANDIDATE
        );
        let receipt = fs::read_to_string(self.install.join(".labby-install/receipt")).unwrap();
        assert!(receipt.contains("source=release\n"));
        assert!(receipt.contains("resolved_version=v99.0.0\n"));
        assert!(
            !self
                .install
                .join(".labby-install/transaction-lock")
                .exists()
        );
        assert!(
            !self
                .install
                .join(".labby-install/activation-journal")
                .exists()
        );
    }
}

#[tokio::test]
async fn host_update_installs_the_requested_release() {
    let fixture = Fixture::new();
    let output = fixture.update().await;
    fixture.assert_installed();
    assert!(
        output.status.success(),
        "host update failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(outcome["installed"], true);
    assert_eq!(outcome["dry_run"], false);
    assert_eq!(
        Path::new(outcome["binary"].as_str().unwrap()),
        fixture.install.join("labby")
    );
}
