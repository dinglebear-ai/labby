//! A sign-in that lapsed while a Code Mode script runs.
//!
//! The run asks its person through the same channel an upstream's own questions
//! use, with the sign-in link, and its budget rests until they are back. Then
//! the same call goes out once more. Calls of one run that want the same
//! sign-in share one question.

use futures::FutureExt as _;
use futures::future::{BoxFuture, WeakShared};
use labby_codemode::{
    CodeModeCallError, CodeModeErrorOrigin, CodeModeInputRequests, CodeModeRecoveryAction,
    CodeModeRecoveryAdvice, CodeModeSameArgumentsRetry, CodeModeSideEffectRisk, ExecCtx, RunInput,
    RunMark,
};
use labby_runtime::error::ToolError;

use crate::gateway::manager::GatewayManager;
use crate::gateway::sign_in::{
    SIGN_IN_WAIT, SignInHelp, SignInLink, SignInState, is_sign_in_kind, link_request,
};

/// Labby's own questions in a run carry keys that start with `labby.`.
pub(crate) const INPUT_KEY: &str = "labby.signin";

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
    run: RunMark,
    link: SignInLink,
    /// The question while a call waits for it, and then what came of it. Held
    /// weakly, so that a cancelled run takes its question along.
    asking: WeakShared<BoxFuture<'static, RunSignIn>>,
    outcome: Option<RunSignIn>,
    /// Holds for whatever link comes next: the person refused, or signed in and
    /// the server still does not accept it.
    settled: bool,
}

impl AskedInRun {
    fn answers(&self, link: &SignInLink, input: &RunInput) -> bool {
        self.run.is_of(input)
            && (self.link.id == link.id
                || self.settled
                    && self.link.upstream == link.upstream
                    && self.link.subject == link.subject)
    }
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

/// ERROR, for a sign-in that lapsed between two rounds of a call. What the call
/// did before is not known, so nothing repeats it by itself.
pub(crate) fn midway(error: CodeModeCallError) -> CodeModeCallError {
    error
        .with_origin(CodeModeErrorOrigin::UpstreamTransport)
        .with_side_effects(CodeModeSideEffectRisk::Possible)
}

pub(crate) fn lapsed_midway(error: &CodeModeCallError) -> bool {
    error.side_effects != CodeModeSideEffectRisk::NoneExpected
}

/// ERROR, with what the agent does about it.
pub(crate) fn explained(
    error: CodeModeCallError,
    help: &SignInHelp,
    upstream: &str,
    outcome: RunSignIn,
) -> CodeModeCallError {
    let midway = lapsed_midway(&error);
    let mut message = help.instructions_when(upstream, midway);
    if outcome == RunSignIn::Declined {
        message = format!("The person declined to sign in to `{upstream}` just now. {message}");
    }
    let mut explained = CodeModeCallError::new(error.kind().to_owned(), message)
        .with_side_effects(error.side_effects)
        .with_recovery(help.recovery(upstream, midway));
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
    let outside = input.outside();
    tokio::select! {
        biased;
        state = link.wait(SIGN_IN_WAIT) => state.into(),
        () = outside.over() => RunSignIn::Open,
    }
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
            asked.retain(|asked| asked.run.is_live());
            let earlier = asked.iter().position(|asked| asked.answers(link, input));
            if let Some(outcome) = earlier.and_then(|at| asked[at].outcome) {
                return outcome;
            }
            match earlier.and_then(|at| asked[at].asking.upgrade()) {
                Some(answer) => answer,
                None => {
                    if let Some(at) = earlier {
                        asked.swap_remove(at);
                    }
                    let key = format!("{INPUT_KEY}{}", ctx.seq);
                    let answer = ask(input.clone(), link.clone(), key).boxed().shared();
                    if let Some(asking) = answer.downgrade() {
                        asked.push(AskedInRun {
                            run: input.mark(),
                            link: link.clone(),
                            asking,
                            outcome: None,
                            settled: false,
                        });
                    }
                    answer
                }
            }
        };
        let outcome = answer.await;
        for asked in self.sign_in_links.asked_in_runs().iter_mut() {
            if asked.link.id == link.id && asked.run.is_of(input) {
                asked.outcome = Some(outcome);
                asked.settled = outcome == RunSignIn::Declined;
            }
        }
        outcome
    }

    /// The run's person signed in to UPSTREAM as SUBJECT, and it still refuses.
    /// The run's other calls do not ask them again.
    pub(crate) fn sign_in_did_not_help(&self, upstream: &str, subject: &str, ctx: &ExecCtx) {
        let Some(input) = ctx.input.as_ref() else {
            return;
        };
        for asked in self.sign_in_links.asked_in_runs().iter_mut() {
            if asked.run.is_of(input)
                && asked.link.upstream == upstream
                && asked.link.subject == subject
                && asked.outcome == Some(RunSignIn::Done)
            {
                asked.outcome = Some(RunSignIn::Open);
                asked.settled = true;
            }
        }
    }
}

impl SignInHelp {
    /// [`SignInHelp::instructions`]. MIDWAY says that the sign-in lapsed between
    /// two rounds of the call, which may have run in part.
    #[must_use]
    pub fn instructions_when(&self, upstream: &str, midway: bool) -> String {
        let instructions = self.instructions(upstream);
        if !midway {
            return instructions;
        }
        format!(
            "The sign-in to `{upstream}` lapsed while the call was under way, so part of it may have run. Check what it did before making it again. {instructions}"
        )
    }

    /// Structured advice beside [`SignInHelp::instructions`]. MIDWAY
    /// says that the call may have run in part.
    #[must_use]
    pub fn recovery(&self, upstream: &str, midway: bool) -> CodeModeRecoveryAdvice {
        let repeat = !matches!(self, Self::Operator);
        CodeModeRecoveryAdvice {
            action: CodeModeRecoveryAction::Reauthenticate,
            same_arguments: if repeat {
                CodeModeSameArgumentsRetry::Conditional
            } else {
                CodeModeSameArgumentsRetry::Never
            },
            guidance: if repeat && midway {
                format!(
                    "Have the person sign in to `{upstream}` as the message says. Part of the call may have run, so check what it did before making it again."
                )
            } else if repeat {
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
