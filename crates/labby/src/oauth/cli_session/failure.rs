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
    #[error("another labby sign-in or command is using this saved sign-in")]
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
        AgentRecoveryAction::Reauthenticate | AgentRecoveryAction::DoNotRetry => {
            AgentSameArgumentsRetry::Never
        }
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

/// The server answered, and said no to this sign-in. Its own trouble, such as
/// `server_error`, is not in here.
fn refusal(error: &anyhow::Error) -> Option<&'static str> {
    let said = format!("{error:#}").to_ascii_lowercase();
    [
        "oauth_needs_reauth",
        "invalid_client",
        "invalid_grant",
        "invalid_scope",
        "invalid_target",
        "invalid_request",
        "unauthorized_client",
        "unsupported_grant_type",
        "access_denied",
    ]
    .into_iter()
    .find(|code| said.contains(code))
}

/// The server, or the way to it, did not answer as it should. A later try can
/// work with the same sign-in.
fn network_kind(error: &anyhow::Error) -> Option<&'static str> {
    match error.downcast_ref() {
        Some(OauthError::Egress { kind, .. })
            if !matches!(
                kind,
                OAuthEgressKind::ValidationFailed | OAuthEgressKind::SsrfBlocked
            ) && refusal(error).is_none() =>
        {
            Some(kind.as_str())
        }
        Some(_) => None,
        None => (matches!(error.downcast_ref(), Some(AuthError::TokenRefreshFailed(_)))
            && refusal(error).is_none())
        .then_some("network_error"),
    }
}

/// What the log may say about `error`: its text where Labby wrote all of it, and
/// else the code, since a server can send anything back, such as what it was sent.
pub(super) fn for_log(error: &anyhow::Error) -> String {
    match error.downcast_ref() {
        Some(OauthError::Egress { kind, .. }) if *kind != OAuthEgressKind::UpstreamError => {
            cause(error)
        }
        Some(known) => refusal(error).unwrap_or(known.kind()).to_owned(),
        None if error.is::<Failure>() || error.is::<ToolError>() => in_words(error),
        None => refusal(error)
            .unwrap_or("see what the command printed")
            .to_owned(),
    }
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

/// A Labby answers at `server` but signs people in at `own`, its public address.
pub(super) fn other_address(server: &Url, own: &Url) -> ToolError {
    let (server, own) = (shown(server), shown(own));
    with_next(
        "invalid_param",
        AgentRecoveryAction::ReviseAndRetry,
        format!(
            "The Labby at {server} says that its address is {own}, and it signs people in only there."
        ),
        format!(
            "If {own} is your Labby, run `labby auth login --server {own}`. Its address is LABBY_PUBLIC_URL in its settings."
        ),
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
        // The server refused, or something on this computer is in the way.
        None => with_next(
            if error.is::<OauthError>() {
                "auth_failed"
            } else {
                "internal_error"
            },
            AgentRecoveryAction::ReviseAndRetry,
            format!("The sign-in to {server} did not finish: {cause}."),
            format!(
                "Fix that, then run `labby auth login --server {server}` again. If the server refused it, the log of that Labby says more."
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
        || matches!(error.downcast_ref(), Some(AuthError::AuthorizationRequired))
        || refusal(error) == Some("oauth_needs_reauth");
    if ended {
        return with_next(
            "auth_failed",
            AgentRecoveryAction::Reauthenticate,
            format!("Your saved sign-in to {server} has expired or was revoked."),
            format!("Run `labby auth login --server {server}`, then run this again."),
        );
    }
    let refused = refusal(error).is_some();
    let cause = cause(error);
    if refused {
        return with_next(
            "auth_failed",
            AgentRecoveryAction::Reauthenticate,
            format!("{server} no longer takes your saved sign-in: {cause}."),
            format!("Run `labby auth login --server {server}`, then run this again."),
        );
    }
    match network_kind(error) {
        Some(kind) => with_next(
            kind,
            AgentRecoveryAction::RetryLater,
            format!("Could not renew your saved sign-in to {server}: {cause}."),
            format!(
                "Check that Labby runs there and can be reached from this computer, then run this again. If it keeps failing, run `labby auth login --server {server}`."
            ),
        ),
        None => with_next(
            "auth_failed",
            AgentRecoveryAction::ReviseAndRetry,
            format!("Your saved sign-in to {server} cannot be used: {cause}."),
            format!(
                "Fix that, then run this again. If you cannot, run `labby auth login --server {server}` to replace the sign-in."
            ),
        ),
    }
}

/// No usable sign-in is saved for a server that was asked for by name.
pub(crate) fn not_signed_in(server: &Url) -> ToolError {
    let server = shown(server);
    with_next(
        "auth_required",
        AgentRecoveryAction::Reauthenticate,
        format!("You are not signed in to {server} on this computer."),
        format!("Run `labby auth login --server {server}`, then run this again."),
    )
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
    fn a_saved_sign_in_is_called_dead_only_when_it_is() {
        let server = Url::parse("https://labby.example").unwrap();
        let login = "Run `labby auth login --server https://labby.example`, then";
        // As the manager reports a refresh that the server answered with an error.
        let answered = |said: &str| OauthError::Egress {
            kind: OAuthEgressKind::UpstreamError,
            message: format!("Token refresh failed: Server returned error response: {said}"),
        };
        for (error, says) in [
            (
                OauthError::NeedsReauth("rejected".into()),
                "expired or was revoked",
            ),
            (
                answered("oauth_needs_reauth: google refresh token is revoked"),
                "expired or was revoked",
            ),
            (
                answered("invalid_client: unknown client"),
                "no longer takes",
            ),
        ] {
            let told = of_saved(&server, &error.into());
            assert_eq!(told.kind(), "auth_failed");
            assert!(told.user_message().contains(says), "{told}");
            assert!(next(&told).starts_with(login), "{told}");
        }
        for error in [
            answered("server_error: try later"),
            OauthError::Egress {
                kind: OAuthEgressKind::Timeout,
                message: "no answer".into(),
            },
        ] {
            let told = of_saved(&server, &error.into());
            assert_ne!(told.kind(), "auth_failed");
            assert!(next(&told).starts_with("Check that Labby runs"), "{told}");
        }
    }

    #[test]
    fn a_fault_on_this_computer_is_not_blamed_on_the_server() {
        let server = Url::parse("https://labby.example").unwrap();
        let told = of_login(&server, &std::io::Error::other("disk full").into());
        assert_eq!(told.kind(), "internal_error");
        assert!(told.user_message().contains("disk full"));
        assert!(next(&told).starts_with("Fix that"));
    }

    #[test]
    fn the_log_never_repeats_what_a_server_sent() {
        let sent = "invalid_grant: no such code=opaque-code-1";
        for error in [
            anyhow::Error::from(OauthError::Internal(sent.into())),
            OauthError::Egress {
                kind: OAuthEgressKind::UpstreamError,
                message: sent.into(),
            }
            .into(),
            anyhow::anyhow!("{sent}"),
        ] {
            assert_eq!(for_log(&error), "invalid_grant");
        }
        let away = OauthError::Egress {
            kind: OAuthEgressKind::DnsError,
            message: "no such host".into(),
        };
        assert_eq!(for_log(&away.into()), "no such host");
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
