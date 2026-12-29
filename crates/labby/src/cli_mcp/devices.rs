//! Runs an approved command on other machines, over the `ssh` that Labby's
//! devices use: this account's own keys and configuration.

use std::path::PathBuf;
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
    // Host keys confirmed on Labby's devices page count here too.
    let known_hosts = crate::installation::InstallationPaths::resolve().map_or_else(
        |_| PathBuf::from("/dev/null"),
        |paths| known_hosts(&paths.root().join("agent-host")),
    );
    Ssh {
        program: "ssh".into(),
        known_hosts,
    }
}

/// Run PROGRAM with ARGS on HOST.
pub(super) async fn run(
    ssh: &Ssh,
    host: &str,
    program: &str,
    args: &[String],
    limits: Limits,
) -> Ran {
    let seconds = limits.time.as_secs().to_string();
    let mut command = ssh.command(&[]);
    // The login shell there reads one line of words, whichever shell it is.
    command.args(["--", host, "sh", "-s", "--"]);
    command.args([program, &seconds].map(quoted));
    command.args(args.iter().map(|arg| quoted(arg)));
    let work = async {
        let mut child = command.spawn().context("this Labby could not start ssh")?;
        let mut stdin = child.stdin.take().context("ssh has no input")?;
        let stdout = child.stdout.take().context("ssh has no output")?;
        let stderr = child.stderr.take().context("ssh has no errors")?;
        let write = async {
            // A host that refuses the sign-in closes this early.
            drop(stdin.write_all(SCRIPT.as_bytes()).await);
            drop(stdin);
        };
        let read = async {
            let mut output = Vec::new();
            let mut stdout = stdout.take(limits.output as u64 + 1);
            stdout.read_to_end(&mut output).await?;
            // Closing it stops a command that has more to say.
            drop(stdout);
            Ok::<_, std::io::Error>(output)
        };
        let ((), output, errors) = tokio::join!(write, read, last_errors(stderr));
        Ok::<_, anyhow::Error>((child.wait().await?, output?, errors))
    };
    let (status, output, errors) = match tokio::time::timeout(limits.time + CONNECT, work).await {
        Ok(Ok(done)) => done,
        Ok(Err(error)) => return Ran::Failed(error.to_string()),
        Err(_) => return Ran::Unreachable(format!("`{host}` did not answer in time")),
    };
    if output.len() > limits.output {
        return Ran::Failed(limits.too_long());
    }
    match status.code() {
        Some(0) => Ran::output(output),
        Some(97) => Ran::NoCommand,
        Some(98) => Ran::Failed(limits.too_slow()),
        Some(255) => Ran::Unreachable(refusal(host, &errors).user_message().to_string()),
        _ => Ran::Failed(super::brief(last_line(&errors))),
    }
}
