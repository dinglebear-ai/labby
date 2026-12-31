//! The system `ssh`, as this Labby's OS user with that user's own keys and
//! configuration.
//!
//! A host key is never accepted by itself: [`Ssh::offered_key`] reads one
//! without signing in, and [`Ssh::trust`] keeps it once a person confirmed it.
//! Kept keys go in a file of Labby's own, read beside the user's.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use sha2::Digest as _;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::dispatch::error::ToolError;

pub(super) const HOST_KEY_UNKNOWN: &str = "device_host_key_unknown";
pub(super) const SIGN_IN_REFUSED: &str = "device_sign_in_refused";
const HOST_KEY_CHANGED: &str = "device_host_key_changed";
const UNREACHABLE: &str = "device_unreachable";

/// The most a device's answer is read for, and the most of its errors kept.
const MAX_OUTPUT: u64 = 64 * 1024;
const MAX_ERRORS: usize = 4096;

/// A connection to one loopback port of a device. It lasts as long as `ssh`,
/// which stops when this is dropped.
pub(super) struct Tunnel {
    pub(super) stream: tokio::io::Join<ChildStdout, ChildStdin>,
    pub(super) ssh: Child,
}

/// A host key a machine offered.
#[derive(Debug)]
pub(super) struct OfferedKey {
    line: String,
    pub(super) kind: String,
    pub(super) fingerprint: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Ssh {
    pub(crate) program: PathBuf,
    /// Keys confirmed through Labby.
    pub(crate) known_hosts: PathBuf,
}

pub(super) fn failed(kind: &str, message: impl Into<String>) -> ToolError {
    ToolError::Sdk {
        sdk_kind: kind.to_string(),
        message: message.into(),
    }
}

/// An SSH destination: a configured alias, a host name or `user@host`. It can
/// be neither an option nor anything a shell reads.
pub(crate) fn valid_destination(value: &str) -> bool {
    value.len() <= 255
        && value.starts_with(|first: char| first.is_ascii_alphanumeric() || first == '_')
        && value.matches('@').count() <= 1
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-@".contains(c))
}

/// VALUE as one word for a POSIX shell.
pub(crate) fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

impl Ssh {
    /// `ssh` with FIRST before the options every use has: it takes the first
    /// value it is given for an option.
    pub(crate) fn command(&self, first: &[String]) -> Command {
        let mut command = Command::new(&self.program);
        // A configuration can send it.
        only_these(
            &mut command,
            &[
                "HOME",
                "PATH",
                "USER",
                "LOGNAME",
                "SSH_AUTH_SOCK",
                "SYSTEMROOT",
            ],
        );
        for option in first {
            command.args(["-o", option]);
        }
        let known_hosts = format!(
            "GlobalKnownHostsFile=\"{}\" /etc/ssh/ssh_known_hosts",
            self.known_hosts.display()
        );
        for option in [
            known_hosts.as_str(),
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "UpdateHostKeys=no",
            "ConnectTimeout=10",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
            // One `ssh` for each use, so closing it closes the connection.
            "ControlMaster=no",
            "ControlPath=none",
            "ClearAllForwardings=yes",
            "ForwardAgent=no",
            "ForwardX11=no",
            "PermitLocalCommand=no",
            "RemoteCommand=none",
            "RequestTTY=no",
            // A quieter one hides what `refusal` reads.
            "LogLevel=ERROR",
        ] {
            command.args(["-o", option]);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    /// Run SCRIPT there with a POSIX shell and ARGS, handing each line it
    /// prints to LINE. The error says why it could not run or did not succeed.
    pub(super) async fn run(
        &self,
        host: &str,
        script: &str,
        args: &[&str],
        limit: Duration,
        line: impl FnMut(&str),
    ) -> Result<(), ToolError> {
        let mut command = self.command(&[]);
        command.args(["--", host, "sh", "-s", "--"]).args(args);
        exchange(spawn(&mut command)?, host, script.as_bytes(), limit, line).await
    }

    /// Run the one-line SCRIPT there with INPUT on its standard input.
    pub(super) async fn send(
        &self,
        host: &str,
        script: &str,
        input: impl AsyncBufRead + Unpin,
        compress: bool,
        limit: Duration,
    ) -> Result<(), ToolError> {
        let compression = if compress { "yes" } else { "no" };
        let mut command = self.command(&[format!("Compression={compression}")]);
        command.args(["--", host, "sh", "-c", &quoted(script)]);
        exchange(spawn(&mut command)?, host, input, limit, |_| {}).await
    }

    /// The settings `ssh` has for HOST, as `ssh -G` prints them. It connects
    /// to nothing.
    pub(super) async fn settings(&self, host: &str) -> Vec<String> {
        let mut command = self.command(&[]);
        command.args(["-G", "--", host]).stdin(Stdio::null());
        let said = tokio::time::timeout(Duration::from_secs(10), command.output()).await;
        let Ok(Ok(said)) = said else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&said.stdout);
        text.lines().map(ToString::to_string).collect()
    }

    /// Open loopback PORT of HOST.
    pub(super) fn tunnel(&self, host: &str, port: u16) -> Result<Tunnel, ToolError> {
        let mut command = self.command(&[]);
        command.args(["-W", &format!("127.0.0.1:{port}"), "--", host]);
        let mut ssh = spawn(&mut command)?;
        let missing = || failed(UNREACHABLE, "ssh has no input or output");
        let stdout = ssh.stdout.take().ok_or_else(missing)?;
        let stdin = ssh.stdin.take().ok_or_else(missing)?;
        Ok(Tunnel {
            stream: tokio::io::join(stdout, stdin),
            ssh,
        })
    }

    /// The host key HOST offers, read without signing in and not trusted yet.
    pub(super) async fn offered_key(&self, host: &str) -> Result<OfferedKey, ToolError> {
        let io = |error: std::io::Error| ToolError::internal_message(error.to_string());
        let directory = tempfile::tempdir().map_err(io)?;
        let file = directory.path().join("offered");
        let mut command = self.command(&[
            format!("UserKnownHostsFile=\"{}\"", file.display()),
            "GlobalKnownHostsFile=/dev/null".to_string(),
            "StrictHostKeyChecking=accept-new".to_string(),
            "HashKnownHosts=no".to_string(),
            "PreferredAuthentications=none".to_string(),
        ]);
        command
            .args(["--", host, "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        let mut child = spawn(&mut command)?;
        // Nobody trusts this machine yet, so only the end of it is kept.
        let errors = match child.stderr.take() {
            Some(stderr) => tokio::time::timeout(Duration::from_secs(30), last_errors(stderr))
                .await
                .map_err(|_| failed(UNREACHABLE, format!("`{host}` did not answer")))?,
            None => String::new(),
        };
        let lines = tokio::fs::read_to_string(&file).await.unwrap_or_default();
        lines
            .lines()
            .find_map(OfferedKey::parse)
            .ok_or_else(|| refusal(host, &errors))
    }

    /// Keep KEY, which a person confirmed.
    pub(super) fn trust(&self, key: &OfferedKey) -> std::io::Result<()> {
        use crate::installation::secure_file::{read_private, replace_journal};
        let mut kept = match read_private(&self.known_hosts) {
            Ok(kept) => kept,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        kept.extend_from_slice(key.line.as_bytes());
        kept.push(b'\n');
        replace_journal(&self.known_hosts, &kept)
    }
}

impl OfferedKey {
    /// A `known_hosts` line: names, key type and the key.
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let (_names, kind, key) = (words.next()?, words.next()?, words.next()?);
        let key = base64::engine::general_purpose::STANDARD.decode(key).ok()?;
        let digest =
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(sha2::Sha256::digest(key));
        Some(Self {
            line: line.to_string(),
            kind: kind.to_string(),
            fingerprint: format!("SHA256:{digest}"),
        })
    }
}

/// Labby's environment holds secrets: COMMAND gets only NAMES of it.
fn only_these(command: &mut Command, names: &[&str]) {
    command.env_clear();
    for name in names {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}

/// Run SCRIPT on this machine with SHELL and ARGS, as [`Ssh::run`] does there.
pub(super) async fn run_here(
    shell: &Path,
    script: &str,
    args: &[&str],
    limit: Duration,
    line: impl FnMut(&str),
) -> Result<(), ToolError> {
    let mut command = Command::new(shell);
    only_these(
        &mut command,
        &[
            "HOME",
            "PATH",
            "TMPDIR",
            // It downloads, the way this machine does.
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "CURL_CA_BUNDLE",
            "NODE_EXTRA_CA_CERTS",
        ],
    );
    command
        .args(["-s", "--"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let child = spawn(&mut command)?;
    #[cfg(unix)]
    let _group = Group(child.id());
    exchange(child, "this Labby", script.as_bytes(), limit, line).await
}

/// Ends all that a shell started here, such as `npm`, and not the shell alone.
#[cfg(unix)]
struct Group(Option<u32>);

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        use nix::{sys::signal, unistd::Pid};
        if let Some(leader) = self.0.and_then(|id| i32::try_from(id).ok()) {
            let _ = signal::killpg(Pid::from_raw(leader), signal::Signal::SIGKILL);
        }
    }
}

/// With CHILD, an `ssh` to HOST: hand it INPUT and give LINE each line it
/// prints. The error says why it could not run or did not succeed.
async fn exchange(
    mut child: Child,
    host: &str,
    mut input: impl AsyncBufRead + Unpin,
    limit: Duration,
    mut line: impl FnMut(&str),
) -> Result<(), ToolError> {
    let (mut stdin, stdout, stderr) = pipes(&mut child)?;
    let work = async {
        let write = async {
            // A host that refuses the sign-in closes this early.
            drop(tokio::io::copy_buf(&mut input, &mut stdin).await);
            drop(stdin);
        };
        let read = async {
            let mut lines = BufReader::new(stdout.take(MAX_OUTPUT)).lines();
            while let Ok(Some(text)) = lines.next_line().await {
                line(&text);
            }
        };
        let ((), (), errors) = tokio::join!(write, read, last_errors(stderr));
        (child.wait().await, errors)
    };
    match tokio::time::timeout(limit, work).await {
        Ok((Ok(status), _)) if status.success() => Ok(()),
        // `ssh` itself exits with 255; anything else is the script's.
        Ok((Ok(status), errors)) if status.code() != Some(255) => {
            // As a value: what a device prints must not look like a log line.
            tracing::warn!(host, status = ?status.code(), ?errors, "the script on a device failed");
            Err(failed(
                "device_command_failed",
                format!("`{host}` could not finish it: {}", last_line(&errors)),
            ))
        }
        Ok((_, errors)) => Err(refusal(host, &errors)),
        Err(_) => Err(failed(
            UNREACHABLE,
            format!(
                "`{host}` did not finish within {} seconds. It can still be at work there: try again in a few minutes",
                limit.as_secs()
            ),
        )),
    }
}

fn no_ssh(error: std::io::Error) -> ToolError {
    failed(
        "device_ssh_missing",
        format!("this Labby could not start `ssh`: {error}"),
    )
}

fn spawn(command: &mut Command) -> Result<Child, ToolError> {
    command.spawn().map_err(no_ssh)
}

fn pipes(child: &mut Child) -> Result<(ChildStdin, ChildStdout, ChildStderr), ToolError> {
    match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
        (Some(stdin), Some(stdout), Some(stderr)) => Ok((stdin, stdout, stderr)),
        _ => Err(failed(UNREACHABLE, "ssh has no input or output")),
    }
}

/// Read all of STDERR and keep its end.
pub(crate) async fn last_errors(mut stderr: ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut buffer = [0_u8; 1024];
    while let Ok(read @ 1..) = stderr.read(&mut buffer).await {
        kept.extend_from_slice(&buffer[..read]);
        kept.drain(..kept.len().saturating_sub(MAX_ERRORS));
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Why the `ssh` of a tunnel ended, once it has.
pub(super) async fn tunnel_refusal(host: &str, mut ssh: Child) -> ToolError {
    let stderr = ssh.stderr.take();
    drop(ssh.start_kill());
    let errors = match stderr {
        // A jump host's `ssh` can hold this open after the one that started it.
        Some(stderr) => tokio::time::timeout(Duration::from_secs(2), last_errors(stderr))
            .await
            .unwrap_or_default(),
        None => String::new(),
    };
    refusal(host, &errors)
}

pub(crate) fn last_line(errors: &str) -> &str {
    errors
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or("it gave no reason")
}

/// What `ssh` said when it could not connect. OpenSSH does not translate it.
pub(crate) fn refusal(host: &str, errors: &str) -> ToolError {
    if errors.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        failed(
            HOST_KEY_CHANGED,
            format!(
                "`{host}` has another host key than before: it was reinstalled, or something else answers in its place. If you know why, delete its old key where this Labby runs ({}), then try again",
                // `Offending ED25519 key in FILE:LINE`
                errors
                    .lines()
                    .find_map(|line| line.split_once("Offending ")?.1.split_once(" in "))
                    .map_or("`~/.ssh/known_hosts`", |(_, place)| place.trim())
            ),
        )
    } else if errors.contains("Host key verification failed") {
        failed(
            HOST_KEY_UNKNOWN,
            format!("this Labby does not know `{host}`'s host key yet: confirm its fingerprint"),
        )
    } else if errors.contains("Permission denied") || errors.contains("Too many authentication") {
        failed(
            SIGN_IN_REFUSED,
            format!(
                "`{host}` does not accept this Labby's SSH key. On the machine this Labby runs on, as its user, run `ssh-copy-id {host}`, then try again"
            ),
        )
    } else if last_line(errors) == "stdio forwarding failed" {
        failed(
            "device_not_ready",
            format!(
                "SSH to `{host}` works, but its Labby does not answer. It can be restarting. If this stays, check that its SSH server allows TCP forwarding, or remove the device and add it again"
            ),
        )
    } else {
        failed(
            UNREACHABLE,
            format!(
                "`{host}` cannot be reached over SSH. Check that it is on, and that `ssh {host}` works where this Labby runs: {}",
                last_line(errors)
            ),
        )
    }
}

/// Whether ERROR says that no sign-in to the machine was possible.
pub(super) fn not_reached(error: &ToolError) -> bool {
    [
        UNREACHABLE,
        SIGN_IN_REFUSED,
        HOST_KEY_UNKNOWN,
        HOST_KEY_CHANGED,
    ]
    .contains(&error.kind())
}

/// Where Labby keeps the host keys confirmed through it.
pub(crate) fn known_hosts(directory: &Path) -> PathBuf {
    directory.join("device_known_hosts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_destination_is_never_an_option_or_shell_text() {
        for good in ["dev", "me@dev", "10.0.0.5", "a_b-c.example"] {
            assert!(valid_destination(good), "{good}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "a b",
            "a;b",
            "$(x)",
            "a@b@c",
            "@dev",
            "dev\n",
            "a/b",
        ] {
            assert!(!valid_destination(bad), "{bad}");
        }
    }

    #[test]
    fn quoting_survives_a_quote() {
        assert_eq!(quoted("/home/o'neil"), r"'/home/o'\''neil'");
    }

    /// The fingerprint `ssh-keygen -l` prints for the same key.
    #[test]
    fn a_fingerprint_is_the_one_ssh_shows() {
        let key = OfferedKey::parse(
            "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
        )
        .unwrap();
        assert_eq!(
            key.fingerprint,
            "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU"
        );
        assert_eq!(key.kind, "ssh-ed25519");
        assert!(OfferedKey::parse("# comment").is_none());
    }

    #[test]
    fn what_ssh_says_becomes_an_error_kind() {
        for (said, kind) in [
            (
                "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.",
                HOST_KEY_CHANGED,
            ),
            (
                "No ED25519 host key is known for dev and you have requested strict checking.\r\nHost key verification failed.",
                HOST_KEY_UNKNOWN,
            ),
            ("me@dev: Permission denied (publickey).", SIGN_IN_REFUSED),
            (
                "ssh: connect to host dev port 22: Connection refused",
                UNREACHABLE,
            ),
            (
                "channel 0: open failed: connect failed: Connection refused\r\nstdio forwarding failed\r\n",
                "device_not_ready",
            ),
            (
                "stdio forwarding failed\r\nConnection closed by UNKNOWN port 65535\r\n",
                UNREACHABLE,
            ),
            ("", UNREACHABLE),
        ] {
            assert_eq!(refusal("dev", said).kind(), kind, "{said}");
        }
        let changed = refusal(
            "dev",
            "REMOTE HOST IDENTIFICATION HAS CHANGED!\nOffending ED25519 key in /home/me/.ssh/known_hosts:3\r\n",
        );
        assert!(
            changed
                .user_message()
                .contains("(/home/me/.ssh/known_hosts:3)"),
            "{changed}"
        );
    }
}
