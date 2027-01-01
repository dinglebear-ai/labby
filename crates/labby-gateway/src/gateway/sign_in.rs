//! Links that bring a person to sign in to a connected server again.
//!
//! A link opens Labby's own page, `/auth/upstream/sign-in/<id>`, and not the
//! server's authorization page. That page first checks who is there, so a link
//! that reaches somebody else signs in nobody, and it starts the authorization
//! only then: the few minutes an authorization may take begin when the person
//! opens the link, not when the agent was handed it.
//!
//! Links live in memory only and end soon. A restart forgets them, and the next
//! call that needs one makes another.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use labby_runtime::gateway_config::UpstreamOauthMode;
use rmcp::model::{ElicitRequest, ElicitRequestParams, InputRequest};
use tokio::sync::watch;

use super::SHARED_GATEWAY_OAUTH_SUBJECT;
use crate::gateway::code_mode::sign_in::AskedInRun;
use crate::gateway::manager::GatewayManager;

/// The path of the page, before the link's id.
pub const SIGN_IN_PATH: &str = "/auth/upstream/sign-in/";

const LIFETIME: Duration = Duration::from_mins(15);
/// How long a call that someone agreed to sign in for waits for them.
pub const SIGN_IN_WAIT: Duration = Duration::from_mins(4);
/// One link is held per server and credential.
const MAX_HELD: usize = 256;

/// Whether KIND says that a server wants a sign-in. Only for errors Labby wrote
/// itself: a server may use the same word about something else.
#[must_use]
pub fn is_sign_in_kind(kind: &str) -> bool {
    matches!(kind, "oauth_needs_reauth" | "oauth_scope_upgrade_required")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInState {
    Waiting,
    Done,
    /// The person refused access on the server's page.
    Declined,
    /// The link ran out.
    Ended,
}

/// A link, and news of the sign-in behind it.
#[derive(Clone, Debug)]
pub struct SignInLink {
    pub id: String,
    pub url: String,
    pub upstream: String,
    /// Whose credential it renews.
    pub subject: String,
    ends: Instant,
    state: watch::Receiver<SignInState>,
}

impl SignInLink {
    #[must_use]
    pub fn expires_in(&self) -> Duration {
        self.ends.saturating_duration_since(Instant::now())
    }

    /// Wait for the sign-in to end one way or another, for MAX at most.
    pub async fn wait(&self, max: Duration) -> SignInState {
        let mut state = self.state.clone();
        let ended = tokio::time::timeout(
            max.min(self.expires_in()),
            state.wait_for(|state| *state != SignInState::Waiting),
        )
        .await;
        match ended {
            Ok(Ok(state)) => *state,
            Ok(Err(_)) => SignInState::Ended,
            Err(_) if self.expires_in().is_zero() => SignInState::Ended,
            Err(_) => SignInState::Waiting,
        }
    }
}

/// Whose sign-in a link renews, for the page to check against the browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInTarget {
    pub upstream: String,
    pub subject: String,
    pub state: SignInState,
}

struct Held {
    id: String,
    upstream: String,
    subject: String,
    ends: Instant,
    state: watch::Sender<SignInState>,
}

#[derive(Default)]
pub(super) struct SignInLinks {
    /// Where browsers reach this Labby. `None` in a process that serves no
    /// pages, such as a stdio server.
    page: Option<url::Url>,
    held: Mutex<Vec<Held>>,
    asked_in_runs: Mutex<Vec<AskedInRun>>,
    /// When each server and credential was last signed in to.
    finished: Mutex<HashMap<(String, String), Instant>>,
}

impl SignInLinks {
    pub(super) fn asked_in_runs(&self) -> MutexGuard<'_, Vec<AskedInRun>> {
        self.asked_in_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn finished(&self) -> MutexGuard<'_, HashMap<(String, String), Instant>> {
        let mut finished = self.finished.lock().unwrap_or_else(PoisonError::into_inner);
        finished.retain(|_, at| at.elapsed() < LIFETIME);
        finished
    }

    fn live(&self) -> MutexGuard<'_, Vec<Held>> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        held.retain(|link| link.ends > now);
        held
    }

    /// The link that waits for this sign-in, or a new one.
    fn link(&self, upstream: &str, subject: &str) -> Option<SignInLink> {
        let page = self.page.as_ref()?;
        let mut held = self.live();
        held.retain(|link| {
            link.upstream != upstream
                || link.subject != subject
                || *link.state.borrow() == SignInState::Waiting
        });
        let at = held
            .iter()
            .position(|link| link.upstream == upstream && link.subject == subject);
        let at = match at {
            Some(at) => at,
            None if held.len() >= MAX_HELD => return None,
            None => {
                held.push(Held {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    upstream: upstream.to_owned(),
                    subject: subject.to_owned(),
                    ends: Instant::now() + LIFETIME,
                    state: watch::Sender::new(SignInState::Waiting),
                });
                held.len() - 1
            }
        };
        let link = &held[at];
        let mut url = page.clone();
        url.set_path(&format!("{}{}", page.path(), link.id));
        Some(SignInLink {
            id: link.id.clone(),
            url: url.into(),
            upstream: link.upstream.clone(),
            subject: link.subject.clone(),
            ends: link.ends,
            state: link.state.subscribe(),
        })
    }

    fn target(&self, id: &str) -> Option<SignInTarget> {
        let held = self.live();
        let link = held.iter().find(|link| link.id == id)?;
        let state = *link.state.borrow();
        Some(SignInTarget {
            upstream: link.upstream.clone(),
            subject: link.subject.clone(),
            state,
        })
    }

    fn settle(&self, state: SignInState, is_it: impl Fn(&str, &str) -> bool) {
        for link in self.live().iter() {
            if is_it(&link.upstream, &link.subject) {
                link.state.send_if_modified(|current| {
                    let waiting = *current == SignInState::Waiting;
                    if waiting {
                        *current = state;
                    }
                    waiting
                });
            }
        }
    }
}

/// The question that shows LINK in an app that can open links. To accept it
/// only agrees to open the link; [`SignInLink::wait`] tells how that ended.
#[must_use]
pub fn link_request(link: &SignInLink) -> InputRequest {
    InputRequest::Elicitation(ElicitRequest::new(
        ElicitRequestParams::UrlElicitationParams {
            meta: None,
            message: format!(
                "`{}` needs you to sign in again. Open the link and sign in; Labby then carries on with the same call.",
                link.upstream
            ),
            url: link.url.clone(),
            elicitation_id: link.id.clone(),
        },
    ))
}

/// How a caller gets a server's sign-in renewed.
#[derive(Clone, Debug)]
pub enum SignInHelp {
    /// A person opens this link.
    Link {
        link: SignInLink,
        /// The credential is this Labby's own, so an administrator signs in.
        administrator: bool,
    },
    /// This process serves no pages: the caller starts the sign-in with the
    /// `gateway` tool's ACTION, which answers with the address to open.
    Action { action: &'static str },
    /// As `Action`, but this caller may only read.
    ReadOnly,
    /// Only an administrator of this Labby can sign in, and not from here.
    Administrator,
    /// A Team's credential is bound by its administrators, not signed in to.
    Team,
    /// Nobody signs in to this server: its credential is configured.
    Operator,
}

impl SignInHelp {
    #[must_use]
    pub fn link(&self) -> Option<&SignInLink> {
        match self {
            Self::Link { link, .. } => Some(link),
            _ => None,
        }
    }

    /// What an agent does about it, in words that need nothing else from the
    /// app it runs in.
    #[must_use]
    pub fn instructions(&self, upstream: &str) -> String {
        let what = match self {
            Self::Link {
                link,
                administrator,
            } => {
                let who = if *administrator {
                    "signed in to this Labby as an administrator"
                } else {
                    "signed in to this Labby with the same account as this connection"
                };
                format!(
                    "Give the person this link, whole and unchanged:\n{}\nIt works for {} minutes in a browser that is {who}. When they say they have signed in, make the same call again with the same arguments.",
                    link.url,
                    link.expires_in().as_secs().div_ceil(60)
                )
            }
            Self::Action { action } => format!(
                "Call the `gateway` tool with action `{action}` and params `{{\"upstream\": \"{upstream}\"}}`, and give the person the `authorization_url` it returns. When they say they have signed in, make the same call again with the same arguments."
            ),
            Self::ReadOnly => format!(
                "This connection may only read, so it cannot start the sign-in. Ask the person to sign in to `{upstream}` on Labby's Gateway page with the same account, or to call the `gateway` action `gateway.oauth.authorize` from a connection of that account with the `lab` scope. Then make the same call again with the same arguments."
            ),
            Self::Administrator => format!(
                "Only an administrator of this Labby can do that. Ask the person to have one sign in to `{upstream}` on Labby's Gateway page, then make the same call again with the same arguments."
            ),
            Self::Team => format!(
                "This connection uses a Team's credential. Ask the person to have a Team administrator renew the one for `{upstream}` and bind it again (`access.gateway_credential.bind`), then make the same call again with the same arguments."
            ),
            Self::Operator => format!(
                "Nobody can do that in a browser: the operator configured this server's credential. Ask the person to have the operator check the credential of `{upstream}`. Repeating the call before that fails the same way."
            ),
        };
        format!("`{upstream}` needs a new sign-in, so the call was not run. {what}")
    }
}

/// What a caller may do about a sign-in with the `gateway` tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInRights {
    Read,
    Write,
    Admin,
}

impl GatewayManager {
    /// Offer sign-in links that open at PAGE, the address of [`SIGN_IN_PATH`]
    /// where this process serves it.
    #[must_use]
    pub fn with_sign_in_page(mut self, page: url::Url) -> Self {
        self.sign_in_links = std::sync::Arc::new(SignInLinks {
            page: Some(page),
            ..SignInLinks::default()
        });
        self
    }

    /// How a caller whose calls use SUBJECT's credential gets UPSTREAM's
    /// sign-in renewed.
    pub async fn sign_in_help(
        &self,
        upstream: &str,
        subject: &str,
        rights: SignInRights,
    ) -> SignInHelp {
        let Some(oauth) = self
            .oauth_upstream_config(upstream)
            .await
            .and_then(|config| config.oauth)
            .filter(|oauth| matches!(oauth.mode, UpstreamOauthMode::AuthorizationCodePkce))
        else {
            return SignInHelp::Operator;
        };
        let shared = subject == SHARED_GATEWAY_OAUTH_SUBJECT;
        if subject.starts_with("team:") {
            return SignInHelp::Team;
        }
        // The one Google credential is the installation's, whoever calls.
        if oauth.credential.is_google_provider() && !shared {
            return SignInHelp::Administrator;
        }
        if self.upstream_oauth_manager(upstream).is_none() {
            return SignInHelp::Operator;
        }
        match self.sign_in_links.link(upstream, subject) {
            Some(link) => SignInHelp::Link {
                link,
                administrator: shared,
            },
            None if !shared && rights == SignInRights::Read => SignInHelp::ReadOnly,
            None if !shared => SignInHelp::Action {
                action: "gateway.oauth.authorize",
            },
            None if rights == SignInRights::Admin => SignInHelp::Action {
                action: "gateway.oauth.start",
            },
            None => SignInHelp::Administrator,
        }
    }

    /// Whose sign-in the link ID renews, while it lives.
    #[must_use]
    pub fn sign_in_target(&self, id: &str) -> Option<SignInTarget> {
        self.sign_in_links.target(id)
    }

    /// Tell those who wait that SUBJECT has signed in to UPSTREAM.
    pub(super) async fn sign_in_finished(&self, upstream: &str, subject: &str) {
        let config = self.config.read().await;
        let google = Self::google_provider_upstream_names(&config);
        drop(config);
        // One Google sign-in serves every server that uses it.
        let together = google.iter().any(|name| name == upstream);
        let now = Instant::now();
        let others = google.iter().filter(|_| together).map(String::as_str);
        self.sign_in_links.finished().extend(
            others
                .chain([upstream])
                .map(|name| ((name.to_owned(), subject.to_owned()), now)),
        );
        self.sign_in_links
            .settle(SignInState::Done, |waiting, whose| {
                whose == subject
                    && (waiting == upstream
                        || together && google.iter().any(|name| name == waiting))
            });
    }

    /// Whether SUBJECT signed in to UPSTREAM after SINCE. A call refused with
    /// the credential from before only has to be repeated.
    #[must_use]
    pub fn signed_in_since(&self, upstream: &str, subject: &str, since: Instant) -> bool {
        self.sign_in_links
            .finished()
            .get(&(upstream.to_owned(), subject.to_owned()))
            .is_some_and(|at| *at > since)
    }

    /// Tell those who wait that SUBJECT refused UPSTREAM's sign-in.
    pub fn sign_in_declined(&self, upstream: &str, subject: &str) {
        self.sign_in_links
            .settle(SignInState::Declined, |waiting, whose| {
                waiting == upstream && whose == subject
            });
    }

    /// The OAuth upstream that offered a bare tool name to SUBJECT until its
    /// sign-in lapsed, of those a route allows. The first by name, as listed.
    pub async fn lapsed_upstream_for_tool(
        &self,
        tool: &str,
        allowed: Option<&std::collections::BTreeSet<String>>,
        subject: &str,
    ) -> Option<String> {
        let (config, pool) = self.published_config_and_pool().await;
        let pool = pool?;
        config
            .upstream
            .iter()
            .filter(|upstream| {
                upstream.enabled
                    && upstream.priority > 0.0
                    && upstream.oauth.is_some()
                    && allowed.is_none_or(|allowed| allowed.contains(&upstream.name))
                    && pool.subject_last_saw_tool(&upstream.name, subject, tool)
            })
            .map(|upstream| upstream.name.clone())
            .min()
    }
}

#[cfg(test)]
#[path = "sign_in_tests.rs"]
mod tests;
