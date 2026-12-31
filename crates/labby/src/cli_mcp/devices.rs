//! Runs an approved command on other machines, over the `ssh` that Labby's
//! devices use: this account's own keys and configuration.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::{Limits, Ran};
use crate::dispatch::agent_host::devices::ssh::{
    Ssh, known_hosts, last_errors, last_line, quoted, refusal, valid_destination,
};

const SCRIPT: &str = include_str!("run-on-device.sh");
/// What `ssh` may need on top of the command: it gives up connecting after 10.
const CONNECT: Duration = Duration::from_secs(15);

pub(super) fn check(destination: &str) -> Result<()> {
    ensure!(
        valid_destination(destination),
        "a device's ssh is a host of this account's SSH configuration, a host name or user@host"
    );
    Ok(())
}

pub(super) fn client() -> Ssh {
    // Host keys confirmed on Labby's devices page count here too, unless a
    // gateway with a `LABBY_HOME` of its own runs this: it never passes that on.
    let known_hosts = crate::installation::InstallationPaths::resolve().map_or_else(
        |_| PathBuf::from("/dev/null"),
        |paths| known_hosts(&paths.root().join("agent-host")),
    );
    Ssh {
        program: "ssh".into(),
        known_hosts,
    }
}

/// Run PROGRAM with ARGS on HOST, in DIRECTORY.
pub(super) async fn run(
    ssh: &Ssh,
    host: &str,
    directory: &Path,
    program: &str,
    args: &[String],
    limits: Limits,
) -> Ran {
    let mark = format!("labby-{}", ulid::Ulid::new());
    let seconds = limits.time.as_secs().to_string();
    let directory = directory.to_string_lossy();
    // Only `sh` reads the words: another login shell can quote in its own way.
    let words = [mark.as_str(), &seconds, &directory, program]
        .into_iter()
        .chain(args.iter().map(String::as_str))
        .map(quoted)
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!("set -- {words}\n{SCRIPT}");
    let mut command = ssh.command(&[]);
    command.args(["--", host, "sh", "-s"]);
    let begins = format!("{mark}\n");
    let mut said = Vec::new();
    let work = async {
        let mut child = command.spawn().context("this Labby could not start ssh")?;
        let mut stdin = child.stdin.take().context("ssh has no input")?;
        let stdout = child.stdout.take().context("ssh has no output")?;
        let stderr = child.stderr.take().context("ssh has no errors")?;
        let write = async {
            // A host that refuses the sign-in closes this early.
            drop(stdin.write_all(script.as_bytes()).await);
            drop(stdin);
        };
        let read = async {
            let mut stdout = stdout.take((begins.len() + limits.output) as u64 + 1);
            stdout.read_to_end(&mut said).await?;
            // Closing it stops a command that has more to say.
            drop(stdout);
            Ok::<_, std::io::Error>(())
        };
        let ((), read, errors) = tokio::join!(write, read, last_errors(stderr));
        read?;
        Ok::<_, anyhow::Error>((child.wait().await?, errors))
    };
    let done = tokio::time::timeout(limits.time + CONNECT, work).await;
    let output = after(said, begins.as_bytes());
    let (status, errors) = match done {
        Ok(Ok(done)) => done,
        Ok(Err(error)) => return Ran::Failed(error.to_string()),
        Err(_) if output.is_some() => return lost(host),
        Err(_) => return Ran::Unreachable(format!("`{host}` did not answer in time")),
    };
    let (errors, went) = errors
        .rsplit_once(&format!("{mark} "))
        .map_or((errors.as_str(), None), |(errors, went)| {
            (errors, Some(went.trim()))
        });
    let Some(output) = output else {
        return match went {
            Some("none") => Ran::NoCommand,
            Some("directory") => Ran::Failed(format!("it has no directory `{directory}`")),
            _ if status.code() == Some(255) => {
                Ran::Unreachable(refusal(host, errors).user_message().to_string())
            }
            _ => Ran::Failed(super::brief(last_line(errors))),
        };
    };
    if output.len() > limits.output {
        return Ran::Failed(limits.too_long());
    }
    match went {
        Some("exit 0") => Ran::output(output),
        Some("slow") => Ran::Failed(limits.too_slow()),
        Some(_) => Ran::Failed(super::brief(last_line(errors))),
        None => lost(host),
    }
}

/// The command had started when the connection ended.
fn lost(host: &str) -> Ran {
    Ran::Failed(format!(
        "the connection to `{host}` was lost while the command ran. It may have done all of its work: look before you run it again"
    ))
}

/// What of SAID comes after the line BEGINS, if it is there. A login shell can
/// print something before it.
fn after(mut said: Vec<u8>, begins: &[u8]) -> Option<Vec<u8>> {
    let at = said.windows(begins.len()).position(|part| part == begins)?;
    Some(said.split_off(at + begins.len()))
}
