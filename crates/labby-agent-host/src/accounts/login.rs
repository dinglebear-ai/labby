//! What people are told when a login no longer works: which account it is and
//! how to sign in to it again.

use serde_json::Value;

use super::{Account, codex};
use crate::ProviderKind;

/// ACP's `auth_required`. Adapters use the same number for other errors, so its
/// text counts too.
const AUTH_REQUIRED: i64 = -32000;
/// What Claude Code and Codex say of a login that has expired or was revoked,
/// where the adapter passes only their text on.
const SAID: &[&str] = &[
    "Failed to authenticate. API Error: 401",
    "Please run /login",
    "Your access token could not be refreshed",
];

const AUTH_REQUIRED_TEXT: &str = "authentication required";

/// `Some` when `error`, the JSON or text an agent failed with, says that the
/// provider does not take the account's login: the agent's own reason, which
/// can be empty.
pub(crate) fn login_refused(error: &str) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(error).unwrap_or_default();
    let message = parsed["message"].as_str().unwrap_or_default();
    let start = message.get(..AUTH_REQUIRED_TEXT.len());
    if parsed["code"] == AUTH_REQUIRED
        && start.is_some_and(|start| start.eq_ignore_ascii_case(AUTH_REQUIRED_TEXT))
    {
        let more = message[AUTH_REQUIRED_TEXT.len()..].trim_start_matches([':', ' ']);
        return Some(more.chars().take(300).collect());
    }
    // From the codex-acp of before 1.0, which has no number of its own for it.
    let old_codex = parsed["data"]["codex_error_info"] == "unauthorized";
    (old_codex || SAID.iter().any(|said| error.contains(said))).then(String::new)
}

/// The provider as people write it.
pub(super) fn name(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Claude => "Claude",
        ProviderKind::Codex => "Codex",
        ProviderKind::Custom(_) => "agent",
    }
}

/// The command that signs the machine's own login in, run on the machine.
pub(super) fn on_the_machine(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Codex => "codex login",
        _ => "claude auth login",
    }
}

/// How to sign `account` in again, to follow "…; ".
pub(super) fn sign_in_again(account: &Account) -> String {
    if account.machine_login {
        return format!(
            "run `{}` on the machine Labby runs on, as the user Labby runs as",
            on_the_machine(account.provider)
        );
    }
    if let Some(from) = &account.borrowed
        && (account.provider == ProviderKind::Claude || account.chatgpt)
    {
        return format!(
            "sign in to it again on {}, which holds it and sends its login here",
            from.name
        );
    }
    // A name that starts with a dash would be read as an option.
    let dashes = if account.label.starts_with('-') {
        "-- "
    } else {
        ""
    };
    format!(
        "sign in to it again under Settings, Agent accounts, or with `labby auth account login --provider {} {dashes}{}`",
        account.provider.as_str(),
        codex::shell_quote(&account.label)
    )
}

/// What to tell the owner of a chat whose agent said [`login_refused`], and why.
pub(super) fn refused(account: &Account, why: &str) -> String {
    let why = match why.trim_end_matches('.') {
        "" => ", as when it has expired or was revoked".to_owned(),
        why => format!(": {why}"),
    };
    format!(
        "{} did not accept the login of the account `{}`{why}. To go on, {}. Then send the message again",
        name(account.provider),
        account.label,
        sign_in_again(account)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refused_login_counts_and_keeps_its_reason() {
        for (said, why) in [
            (r#"{"code":-32000,"message":"Authentication required"}"#, ""),
            (
                r#"{"code":-32000,"message":"Authentication required: Your workspace has changed."}"#,
                "Your workspace has changed.",
            ),
            (
                r#"{"code":-32603,"message":"Internal error","data":{"codex_error_info":"unauthorized","message":"no"}}"#,
                "",
            ),
            (
                r#"{"code":-32603,"message":"Internal error: Failed to authenticate. API Error: 401 {\"type\":\"error\"}"}"#,
                "",
            ),
            (
                "Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.",
                "",
            ),
        ] {
            assert_eq!(login_refused(said).as_deref(), Some(why), "{said}");
        }
        for said in [
            r#"{"code":-32000,"message":"not now"}"#,
            r#"{"code":-32003,"message":"Out of quota"}"#,
            // The adapter says this of a 403 that a new sign-in does not end.
            r#"{"code":-32603,"message":"Request not allowed","data":{"errorKind":"authentication_failed"}}"#,
            "the agent did not answer in time",
            "",
        ] {
            assert_eq!(login_refused(said), None, "{said}");
        }
    }
}
