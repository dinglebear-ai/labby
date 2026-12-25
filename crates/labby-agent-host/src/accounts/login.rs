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

/// Whether `error`, the text or the JSON an agent failed with, says that the
/// provider does not take the account's login.
pub(crate) fn login_refused(error: &str) -> bool {
    let json = error.find('{').map(|at| &error[at..]);
    if let Some(error) = json.and_then(|json| serde_json::from_str::<Value>(json).ok()) {
        let message = error["message"].as_str().unwrap_or_default();
        let data = &error["data"];
        if error["code"] == AUTH_REQUIRED
            && message
                .to_ascii_lowercase()
                .starts_with("authentication required")
            || data["codex_error_info"] == "unauthorized"
            || data["errorKind"] == "authentication_failed"
        {
            return true;
        }
    }
    SAID.iter().any(|said| error.contains(said))
}

/// The provider as people write it.
pub(super) fn name(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Claude => "Claude",
        ProviderKind::Codex => "Codex",
        ProviderKind::Custom(_) => "agent",
    }
}

/// How to sign `account` in again, to follow "…; ".
pub(super) fn sign_in_again(account: &Account) -> String {
    if account.machine_login {
        let program = match account.provider {
            ProviderKind::Codex => "codex login",
            _ => "claude auth login",
        };
        return format!("run `{program}` on the machine Labby runs on, as the user Labby runs as");
    }
    format!(
        "sign in to it again under Settings, Agent accounts, or with `labby auth account login {} --provider {}`",
        codex::shell_quote(&account.label),
        account.provider.as_str()
    )
}

/// What to tell the owner of a chat whose agent said [`login_refused`].
pub(super) fn refused(account: &Account) -> String {
    let name = name(account.provider);
    format!(
        "{name} did not accept the login of the account `{}`: it has expired or was revoked. To go on, {}. Then send the message again",
        account.label,
        sign_in_again(account)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refused_login_counts() {
        for said in [
            r#"agent provider failed: {"code":-32000,"message":"Authentication required"}"#,
            r#"{"code":-32000,"message":"Authentication required: sign in"}"#,
            r#"{"code":-32603,"message":"Internal error","data":{"codex_error_info":"unauthorized","message":"no"}}"#,
            r#"{"code":-32603,"message":"Internal error","data":{"errorKind":"authentication_failed"}}"#,
            r#"{"code":-32603,"message":"Internal error: Failed to authenticate. API Error: 401 {\"type\":\"error\"}"}"#,
            "Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.",
        ] {
            assert!(login_refused(said), "{said}");
        }
        for said in [
            r#"{"code":-32000,"message":"not now"}"#,
            r#"{"code":-32000,"message":"This integration does not support using claude.ai subscriptions."}"#,
            r#"{"code":-32003,"message":"Out of quota"}"#,
            "the agent did not answer in time",
            "",
        ] {
            assert!(!login_refused(said), "{said}");
        }
    }
}
