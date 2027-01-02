//! Agent Host Protocol (AHP) host for Labby.
//!
//! The host speaks AHP 1.1 to any number of clients over one WebSocket and
//! drives coding agents over ACP v1 through their official adapters
//! (`claude-agent-acp`, `codex-acp`), each under a chosen account. Every
//! client subscribed to a session sees the same ordered action stream, and
//! every agent session gets a Labby MCP endpoint scoped to its owner.
//!
//! This crate is surface-neutral: the HTTP upgrade route, admin actions and
//! access-store bindings live in the `labby` product crate. See
//! `docs/services/AGENT_HOST.md` for the contract and module ownership.
//!
//! The modules below are filled by separate pull requests. The seams between
//! them are the types and traits in this root ([`ProviderRuntime`],
//! [`SessionStore`], [`AccountResolver`], [`ProviderEvent`]), so each part can
//! be built and tested against stand-ins for the others.

pub mod accounts;
pub mod approvals;
pub mod host;
pub mod library;
pub mod map;
pub mod mcp_token;
pub mod provider;
pub mod store;
pub mod topic_model;
pub mod usage;

mod client_tools;
mod error;
mod remembered;
mod side_chat;
mod summary;
#[cfg(test)]
mod test_log;
mod types;

pub use error::{AgentHostError, Result};
pub use map::OwnNames;
pub use remembered::Recaller;
pub use types::{
    AccountId, AccountLaunch, AccountResolver, AgentHistory, AttachedChat, ForkPoint, KeptLook,
    KeptReply, LimitReached, Looked, McpEndpoint, OwnerId, ProviderEvent, ProviderEventSink,
    ProviderKind, ProviderRuntime, SecretValue, SessionExtras, SessionId, SessionRecord,
    SessionStore, SignInSpec, StartSession, StartedSession, StoredSession, Turnstile,
    UsableAccount, WaitingInput,
};

/// How long to wait before the try after `failures` failed ones: longer each
/// time, up to a minute, and not the same for all that wait.
pub(crate) fn retry_delay(failures: u32) -> std::time::Duration {
    let (_, seed) = uuid::Uuid::new_v4().as_u64_pair();
    let delay = labby_runtime::backoff::reprobe_backoff(failures.saturating_sub(1));
    labby_runtime::backoff::jitter_delay(delay, seed)
}

/// Have the kernel stop a program, and what it starts from now on, before Labby
/// when memory runs out: then only the sessions it runs end. Labby itself can
/// run with a score already, as in some containers.
pub(crate) fn stop_before_labby(pid: Option<u32>) {
    let Some(pid) = pid.filter(|_| cfg!(target_os = "linux")) else {
        return;
    };
    let score = |of: &str| format!("/proc/{of}/oom_score_adj");
    let own = std::fs::read_to_string(score("self")).unwrap_or_default();
    let own: i32 = own.trim().parse().unwrap_or_default();
    let more = (own + 500).min(1000).to_string();
    if let Err(error) = std::fs::write(score(&pid.to_string()), more) {
        tracing::debug!(%error, "could not have a program stopped before Labby");
    }
}

/// Delete the folder `path` and all in it, if it is there. An agent can write
/// in such a folder and nest it as deep as it likes. The standard library
/// recurses into it, and Labby would die of a full stack; `rm` does not.
pub(crate) async fn remove_tree(path: &std::path::Path) -> std::io::Result<()> {
    if cfg!(windows) {
        return match tokio::fs::remove_dir_all(path).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    removed(&tokio::process::Command::from(rm(path)).output().await?)
}

/// [`remove_tree`] for a thread that may wait.
pub(crate) fn remove_tree_now(path: &std::path::Path) -> std::io::Result<()> {
    if cfg!(windows) {
        return match std::fs::remove_dir_all(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    removed(&rm(path).output()?)
}

fn rm(path: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new("rm");
    command.args(["-rf", "--"]).arg(path);
    command
}

fn removed(removed: &std::process::Output) -> std::io::Result<()> {
    if removed.status.success() {
        return Ok(());
    }
    // A line for each file it could not delete; the first says enough.
    let said = String::from_utf8_lossy(&removed.stderr);
    Err(std::io::Error::other(
        said.lines().next().unwrap_or("rm failed").to_owned(),
    ))
}
