//! A sign-in that lapsed while a Code Mode script runs.
//!
//! The run asks its person through the same channel an upstream's own questions
//! use, with the sign-in link, and its budget rests until they are back. Then
//! the same call goes out once more. Calls of one run that want the same
//! sign-in share one question.

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use labby_codemode::{
    CodeModeCallError, CodeModeErrorOrigin, CodeModeInputRequests, CodeModeRecoveryAction,
    CodeModeRecoveryAdvice, CodeModeSameArgumentsRetry, CodeModeSideEffectRisk, ExecCtx, RunInput,
};
use labby_runtime::error::ToolError;

use crate::gateway::manager::GatewayManager;
use crate::gateway::sign_in::{
    SIGN_IN_WAIT, SignInHelp, SignInLink, SignInState, is_sign_in_kind, link_request,
};

/// Labby's own questions in a run carry keys that start with `labby.`.
const INPUT_KEY: &str = "labby.signin";

/// What became of a run's question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunSignIn {
    Done,
    Declined,
    /// Nobody finished in time, or the app could not ask.
    Open,
}

/// One question of one run, kept so that its other calls do not ask again.
pub(crate) struct AskedInRun {
    run: RunInput,
    link: SignInLink,
    answer: Shared<BoxFuture<'static, RunSignIn>>,
}

/// Mark ERROR, from making a server ready, if its sign-in lapsed. The mark
/// tells it from a server's own error of that name, after which the tool may
/// well have run.
pub(crate) fn readiness_error(error: ToolError) -> CodeModeCallError {
    let sign_in = is_sign_in_kind(error.kind());
    let error = CodeModeCallError::from(error);
    if sign_in { mark(error) } else { error }
}

pub(crate) fn mark(error: CodeModeCallError) -> CodeModeCallError {
    error
        .with_origin(CodeModeErrorOrigin::UpstreamTransport)
        .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
}

pub(crate) fn wants_sign_in(error: &CodeModeCallError) -> bool {
    error.origin == CodeModeErrorOrigin::UpstreamTransport && is_sign_in_kind(error.kind())
}

/// ERROR, with what the agent does about it.
pub(crate) fn explained(
    error: CodeModeCallError,
    help: &SignInHelp,
    upstream: &str,
    outcome: RunSignIn,
) -> CodeModeCallError {
    let mut message = help.instructions(upstream);
    if outcome == RunSignIn::Declined {
        message = format!("The person declined to sign in to `{upstream}` just now. {message}");
    }
    let mut explained = CodeModeCallError::new(error.kind().to_owned(), message)
        .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
        .with_recovery(help.recovery(upstream));
    if let Some(tool) = error.tool {
        explained = explained.with_tool(tool);
    }
    if let Some(link) = help.link() {
        explained = explained
            .with_diagnostic("sign_in_url", link.url.clone())
            .with_diagnostic("expires_in_seconds", link.expires_in().as_secs());
    }
    explained
}

fn shows_links(input: &RunInput) -> bool {
    input
        .client_capabilities()
        .and_then(|capabilities| {
            serde_json::from_value::<rmcp::model::ClientCapabilities>(capabilities).ok()
        })
        .and_then(|capabilities| capabilities.elicitation)
        .is_some_and(|elicitation| elicitation.supports_url())
}

async fn ask(input: RunInput, link: SignInLink, key: String) -> RunSignIn {
    let _pause = input.pause();
    let Ok(request) = serde_json::to_value(link_request(&link)) else {
        return RunSignIn::Open;
    };
    let mut requests = CodeModeInputRequests::new();
    requests.insert(key.clone(), request);
    let agreed = tokio::select! {
        answer = input.request(requests) => match answer {
            Ok(answers) => answers
                .get(&key)
                .and_then(|answer| answer.get("action"))
                .and_then(serde_json::Value::as_str)
                == Some("accept"),
            Err(_) => return RunSignIn::Open,
        },
        // Signed in by another way, with the question still on the screen.
        state = link.wait(link.expires_in()) => return state.into(),
    };
    if !agreed {
        return RunSignIn::Declined;
    }
    link.wait(SIGN_IN_WAIT).await.into()
}

impl From<SignInState> for RunSignIn {
    fn from(state: SignInState) -> Self {
        match state {
            SignInState::Done => Self::Done,
            SignInState::Declined => Self::Declined,
            SignInState::Waiting | SignInState::Ended => Self::Open,
        }
    }
}

impl GatewayManager {
    /// Bring the run's person to sign in again with HELP, where the app can
    /// show the link, and wait for it.
    pub(crate) async fn sign_in_during_run(&self, help: &SignInHelp, ctx: &ExecCtx) -> RunSignIn {
        let (Some(link), Some(input)) = (help.link(), ctx.input.as_ref()) else {
            return RunSignIn::Open;
        };
        if !shows_links(input) {
            return RunSignIn::Open;
        }
        let answer = {
            let mut asked = self.sign_in_links.asked_in_runs();
            asked.retain(|asked| !asked.link.expires_in().is_zero());
            match asked
                .iter()
                .find(|asked| asked.link.id == link.id && asked.run.same_run(input))
            {
                Some(asked) => asked.answer.clone(),
                None => {
                    let key = format!("{INPUT_KEY}{}", ctx.seq);
                    let answer = ask(input.clone(), link.clone(), key).boxed().shared();
                    asked.push(AskedInRun {
                        run: input.clone(),
                        link: link.clone(),
                        answer: answer.clone(),
                    });
                    answer
                }
            }
        };
        answer.await
    }
}

impl SignInHelp {
    /// Structured advice beside [`SignInHelp::instructions`].
    #[must_use]
    pub fn recovery(&self, upstream: &str) -> CodeModeRecoveryAdvice {
        let repeat = !matches!(self, Self::Operator);
        CodeModeRecoveryAdvice {
            action: CodeModeRecoveryAction::Reauthenticate,
            same_arguments: if repeat {
                CodeModeSameArgumentsRetry::Conditional
            } else {
                CodeModeSameArgumentsRetry::Never
            },
            guidance: if repeat {
                format!(
                    "Have the person sign in to `{upstream}` as the message says, then make the same call again. It was not run."
                )
            } else {
                format!("Have the operator repair the credential of `{upstream}` before retrying.")
            },
            retry_after_ms: None,
        }
    }
}

#[cfg(test)]
#[path = "sign_in_tests.rs"]
mod tests;
