//! Why a sign-in to a Labby server, or the use of a saved one, did not work:
//! what failed, why, and what to do about it. Never holds a token, a code or a
//! sign-in link.

use labby_auth::upstream::types::{OAuthEgressKind, OauthError};
use labby_runtime::agent_error::{
    AgentRecoveryAction, AgentRecoveryAdvice, AgentSameArgumentsRetry, AgentSideEffectRisk,
};
use rmcp::transport::auth::AuthError;
use url::Url;

use crate::dispatch::error::ToolError;

/// Longest cause put in a message.
const MAX_CAUSE_CHARS: usize = 400;

/// What holds the lock of a saved sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Doing {
    SigningIn,
    Using,
}

/// Failures that need words of their own.
#[derive(Debug, thiserror::Error)]
pub(super) enum Failure {
    #[error("another labby command is using this saved sign-in")]
    Busy { doing: Doing, pid: Option<u32> },
    #[error("nobody finished the sign-in within five minutes")]
    TimedOut,
    #[error("the server offers no browser sign-in")]
    NoBrowserSignIn,
}

/// What failed and why, with `next` as the step to take. Nothing was changed.
pub(crate) fn with_next(
    kind: &str,
    action: AgentRecoveryAction,
    message: String,
    next: String,
) -> ToolError {
    let same_arguments = match action {
        AgentRecoveryAction::Reauthenticate => AgentSameArgumentsRetry::Never,
        _ => AgentSameArgumentsRetry::Conditional,
    };
    ToolError::contract(
        kind,
        message,
        serde_json::Map::new(),
        None,
        Some(AgentRecoveryAdvice {
            action,
            same_arguments,
            guidance: next,
            retry_after_ms: None,
        }),
        Some(AgentSideEffectRisk::NoneExpected),
    )
}

/// The address as a person types it.
pub(crate) fn shown(server: &Url) -> String {
    server.origin().ascii_serialization()
}

/// `error` in plain words, with the next step when it has one.
pub(crate) fn in_words(error: &anyhow::Error) -> String {
    let Some(error) = error.downcast_ref::<ToolError>() else {
        return format!("{error:#}");
    };
    match error {
        ToolError::Contract { payload, .. } => match &payload.recovery {
            Some(recovery) => format!("{} {}", payload.message, recovery.guidance),
            None => payload.message.clone(),
        },
        _ => error.user_message().to_owned(),
    }
}

/// What the error says, without the kind that machines read.
fn cause(error: &anyhow::Error) -> String {
    let said = match error.downcast_ref::<OauthError>() {
        Some(error) => {
            let said = error.to_string();
            said.strip_prefix(&format!("{}: ", error.kind()))
                .map_or_else(|| said.clone(), str::to_owned)
        }
        None => format!("{error:#}"),
    };
    let said = labby_runtime::agent_error::sanitize_error_text(&said, MAX_CAUSE_CHARS);
    said.trim_end_matches('.').to_owned()
}

/// The server, or the way to it, did not answer as it should. A later try can
/// work with the same sign-in.
fn network_kind(error: &anyhow::Error) -> Option<&'static str> {
    if let Some(OauthError::Egress { kind, .. }) = error.downcast_ref() {
        return (!matches!(
            kind,
            OAuthEgressKind::ValidationFailed | OAuthEgressKind::SsrfBlocked
        ))
        .then(|| kind.as_str());
    }
    matches!(
        error.downcast_ref(),
        Some(AuthError::TokenRefreshFailed(_) | AuthError::HttpError(_))
    )
    .then_some("network_error")
}

fn busy(server: &str, doing: Doing, pid: Option<u32>) -> ToolError {
    let process = pid.map_or_else(String::new, |pid| format!(" (process {pid})"));
    let (message, next) = match doing {
        Doing::SigningIn => (
            format!(
                "Another `labby auth login` for {server} is still waiting on this computer{process}."
            ),
            "Finish that sign-in in its browser page, or press Ctrl-C where it runs, then run this again. It ends by itself after five minutes.",
        ),
        Doing::Using => (
            format!(
                "Another labby command on this computer is using the saved sign-in to {server}{process}."
            ),
            "Run this again in a moment. If it stays busy, stop that command first.",
        ),
    };
    with_next(
        "conflict",
        AgentRecoveryAction::RetryLater,
        message,
        next.into(),
    )
}

/// Why `labby auth login` failed. A sign-in saved earlier is still there.
pub(super) fn of_login(server: &Url, error: &anyhow::Error) -> ToolError {
    if let Some(known) = error.downcast_ref::<ToolError>() {
        return known.clone();
    }
    let server = shown(server);
    match error.downcast_ref() {
        Some(Failure::Busy { doing, pid }) => return busy(&server, *doing, *pid),
        Some(Failure::TimedOut) => {
            return with_next(
                "timeout",
                AgentRecoveryAction::RetryLater,
                format!("Nobody finished the sign-in to {server} within five minutes."),
                format!(
                    "Run `labby auth login --server {server}` again and approve it in the browser. If the page there showed an error, fix that first."
                ),
            );
        }
        Some(Failure::NoBrowserSignIn) => {
            return with_next(
                "invalid_param",
                AgentRecoveryAction::ReviseAndRetry,
                format!(
                    "{server} offers no browser sign-in. It is not a Labby server, or one that only takes a token."
                ),
                "Check the address. For a Labby that takes a token, set LABBY_SERVER_URL and LABBY_MCP_HTTP_TOKEN instead of signing in.".into(),
            );
        }
        None => {}
    }
    let cause = cause(error);
    match network_kind(error) {
        Some(kind) => with_next(
            kind,
            AgentRecoveryAction::RetryLater,
            format!("Could not sign in to {server}: {cause}."),
            format!(
                "Check the address, and that Labby runs there and can be reached from this computer. Then run `labby auth login --server {server}` again."
            ),
        ),
        None => with_next(
            "auth_failed",
            AgentRecoveryAction::Reauthenticate,
            format!("The sign-in to {server} did not finish: {cause}."),
            format!(
                "Run `labby auth login --server {server}` again. If it fails the same way, look in the log of that Labby."
            ),
        ),
    }
}

/// Why the sign-in saved for `server` cannot be used.
pub(super) fn of_saved(server: &Url, error: &anyhow::Error) -> ToolError {
    if let Some(known) = error.downcast_ref::<ToolError>() {
        return known.clone();
    }
    let server = shown(server);
    if let Some(Failure::Busy { doing, pid }) = error.downcast_ref() {
        return busy(&server, *doing, *pid);
    }
    let ended = matches!(error.downcast_ref(), Some(OauthError::NeedsReauth(_)))
        || matches!(
            error.downcast_ref(),
            Some(
                AuthError::AuthorizationRequired
                    | AuthError::TokenRefreshRejected(_)
                    | AuthError::TokenExpired
            )
        );
    if ended {
        return with_next(
            "auth_failed",
            AgentRecoveryAction::Reauthenticate,
            format!("Your saved sign-in to {server} has expired or was revoked."),
            format!("Run `labby auth login --server {server}`, then run this again."),
        );
    }
    let cause = cause(error);
    match network_kind(error) {
        Some(kind) => with_next(
            kind,
            AgentRecoveryAction::RetryLater,
            format!("Could not renew your saved sign-in to {server}: {cause}."),
            "Check that Labby runs there and can be reached from this computer, then run this again. You are still signed in.".into(),
        ),
        None => with_next(
            "auth_failed",
            AgentRecoveryAction::Reauthenticate,
            format!("Your saved sign-in to {server} cannot be used: {cause}."),
            format!("Run `labby auth login --server {server}` to replace it, then run this again."),
        ),
    }
}

/// No usable sign-in is saved for a server that was asked for by name.
pub(crate) fn not_signed_in(server: &Url) -> ToolError {
    with_next(
        "auth_required",
        AgentRecoveryAction::Reauthenticate,
        format!(
            "You are not signed in to {} on this computer.",
            shown(server)
        ),
        how_to_get_in(server),
    )
}

/// `labby auth login` takes only an HTTPS origin; the rest take a token.
pub(crate) fn how_to_get_in(server: &Url) -> String {
    if super::server_url(server.as_str()).is_ok() {
        format!(
            "Run `labby auth login --server {}`, then run this again. If you use a token instead, check the one in LABBY_MCP_HTTP_TOKEN.",
            shown(server)
        )
    } else {
        "Set LABBY_MCP_HTTP_TOKEN to the token of that Labby, then run this again. Browser sign-in needs an https address without a path.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(error: &ToolError) -> String {
        error.to_agent_value()["recovery"]["guidance"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_failed_sign_in_says_what_why_and_what_next() {
        let server = Url::parse("https://labby.example").unwrap();
        let egress = |kind, message: &str| {
            anyhow::Error::from(OauthError::Egress {
                kind,
                message: message.into(),
            })
        };
        for (error, kind, says) in [
            (
                Failure::Busy {
                    doing: Doing::SigningIn,
                    pid: Some(42),
                }
                .into(),
                "conflict",
                "process 42",
            ),
            (Failure::TimedOut.into(), "timeout", "five minutes"),
            (
                Failure::NoBrowserSignIn.into(),
                "invalid_param",
                "no browser sign-in",
            ),
            (
                egress(OAuthEgressKind::DnsError, "no such host"),
                "dns_error",
                "no such host",
            ),
            (
                OauthError::NeedsReauth("access was denied".into()).into(),
                "auth_failed",
                ": access was denied.",
            ),
        ] {
            let told = of_login(&server, &error);
            assert_eq!(told.kind(), kind);
            assert!(told.user_message().contains(says), "{told}");
            assert!(told.user_message().contains("https://labby.example"));
            assert_ne!(next(&told), "");
        }
    }

    #[test]
    fn only_an_ended_sign_in_asks_for_a_new_one() {
        let server = Url::parse("https://labby.example").unwrap();
        for ended in [
            AuthError::AuthorizationRequired,
            AuthError::TokenRefreshRejected("invalid_grant".into()),
        ] {
            let told = of_saved(&server, &ended.into());
            assert_eq!(told.kind(), "auth_failed");
            assert!(told.user_message().contains("expired or was revoked"));
            assert!(next(&told).contains("labby auth login --server https://labby.example"));
        }
        let away = AuthError::TokenRefreshFailed("connection refused".into());
        let told = of_saved(&server, &away.into());
        assert_eq!(told.kind(), "network_error");
        assert!(told.user_message().contains("connection refused"));
        assert!(!next(&told).contains("auth login"));
        assert!(in_words(&told.into()).contains("still signed in"));
    }

    #[test]
    fn a_server_without_browser_sign_in_is_not_sent_to_it() {
        for (server, login) in [
            ("https://labby.example", true),
            ("http://127.0.0.1:8765", false),
            ("https://labby.example/base", false),
        ] {
            let told = next(&not_signed_in(&Url::parse(server).unwrap()));
            assert_eq!(told.contains("labby auth login"), login, "{server}: {told}");
            assert!(told.contains("LABBY_MCP_HTTP_TOKEN"));
        }
    }

    #[test]
    fn a_cause_shows_no_token() {
        let server = Url::parse("https://labby.example").unwrap();
        let error = anyhow::anyhow!("rejected Bearer abcdefghijklmnopqrstuvwxyz012345");
        for told in [of_login(&server, &error), of_saved(&server, &error)] {
            assert!(!told.to_string().contains("abcdefghijklmnop"), "{told}");
        }
    }
}
