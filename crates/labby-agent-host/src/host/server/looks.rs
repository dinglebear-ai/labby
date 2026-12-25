//! Asks agents what a new session would offer, so that a person sees their real
//! modes, models and options before the first session with one.
//!
//! One at a time, in the background, and in an agent process of its own, so a
//! look never holds up a session. `state/looks.rs` says whose turn it is.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::super::state::looks::Due;
use super::{Host, Inner, Mapper};
use crate::{
    AccountId, AccountResolver, Looked, OwnerId, ProviderKind, ProviderRuntime, Result,
    SessionStore,
};

/// Where looks run, beside the folders of sessions, whose names are all hex. It
/// is empty and Labby's own, never a project's: a project's settings count only
/// once a person starts a session there.
const FOLDER: &str = "new-session-look";

/// How often the accounts are read again. Another process can add one or sign
/// one in, and a look can get old.
const CHECK_EVERY: Duration = Duration::from_secs(30);

impl<S, P, A, M> Host<S, P, A, M>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    /// Ask the agents what they offer, now and whenever that may have changed,
    /// until the host is dropped. Without [`Self::set_session_workspaces`]
    /// there is no folder to do so in, and this does nothing.
    pub fn run_looks(&self) -> JoinHandle<()> {
        let weak = Arc::downgrade(&self.inner);
        let wake = Arc::clone(&self.inner.look_soon);
        tokio::spawn(async move {
            if let Some(inner) = weak.upgrade() {
                restore(&inner).await;
            }
            while let Some(inner) = weak.upgrade() {
                let looked = look_at_next(&inner).await;
                drop(inner);
                if !looked {
                    wait(&wake).await;
                }
            }
        })
    }
}

async fn wait(wake: &Notify) {
    let _either = tokio::time::timeout(CHECK_EVERY, wake.notified()).await;
}

async fn restore<S: SessionStore, P, A, M>(inner: &Inner<S, P, A, M>) {
    match inner.store.looks().await {
        Ok(kept) => inner.dispatcher.lock().restore_looks(kept),
        Err(error) => tracing::warn!(
            surface = "agent_host",
            kind = error.kind(),
            %error,
            "what agents offered before could not be read; they are asked again"
        ),
    }
}

/// Take the look that is due, if any. Returns whether there was one.
async fn look_at_next<S, P, A, M>(inner: &Inner<S, P, A, M>) -> bool
where
    S: SessionStore,
    P: ProviderRuntime,
    A: AccountResolver,
{
    let Some(root) = inner.workspaces.get() else {
        return false;
    };
    let usable = match inner.accounts.usable().await {
        Ok(usable) => usable,
        Err(error) => {
            tracing::warn!(surface = "agent_host", kind = error.kind(), %error, "could not read the accounts to ask their agents what they offer; it is tried again");
            return false;
        }
    };
    let (due, gone) = inner.dispatcher.lock().next_look(usable);
    for of in gone {
        let forgotten = inner
            .store
            .delete_look(&of.owner, of.provider, &of.account)
            .await;
        if let Err(error) = forgotten {
            tracing::warn!(surface = "agent_host", account = %of.account, kind = error.kind(), %error, "could not forget what an account's agent offered");
        }
    }
    let Some(due) = due else {
        return false;
    };
    let began = std::time::Instant::now();
    let outcome = look(inner, &due, &root.join(FOLDER)).await;
    let (provider, account) = (due.of.provider.as_str(), &due.of.account);
    let took_ms = began.elapsed().as_millis();
    match &outcome {
        Ok(looked) => tracing::info!(
            surface = "agent_host",
            action = "look",
            provider,
            %account,
            took_ms,
            says = looked.offers.is_some(),
            "asked an agent what a new session offers"
        ),
        Err(error) => tracing::warn!(
            surface = "agent_host",
            action = "look",
            provider,
            %account,
            took_ms,
            kind = error.kind(),
            // Not its words: an agent can put anything in them.
            "could not ask an agent what a new session offers; it is tried again later"
        ),
    }
    let login = login_now(inner, &due).await;
    let kept = {
        let mut core = inner.dispatcher.lock();
        core.looked(&due, login, outcome.map_err(drop))
    };
    if let Some(kept) = kept
        && let Err(error) = inner.store.put_look(&kept).await
    {
        tracing::warn!(surface = "agent_host", %account, kind = error.kind(), %error, "what an agent offers could not be kept for after a restart");
    }
    true
}

/// The account's sign-in after the look: Codex can renew its own.
async fn login_now<S, P, A: AccountResolver, M>(
    inner: &Inner<S, P, A, M>,
    due: &Due,
) -> Option<String> {
    let usable = inner.accounts.usable().await.ok()?;
    let of = &due.of;
    usable
        .into_iter()
        .find(|one| {
            one.owner == of.owner && one.provider == of.provider && one.account == of.account
        })
        .map(|one| one.login)
}

async fn look<S, P, A, M>(inner: &Inner<S, P, A, M>, due: &Due, folder: &Path) -> Result<Looked>
where
    P: ProviderRuntime,
    A: AccountResolver,
{
    let (owner, provider) = (&due.of.owner, due.of.provider);
    let mut account = inner
        .accounts
        .resolve(owner, provider, Some(&due.of.account))
        .await?;
    let signed_in = inner.dispatcher.lock().signed_in(owner, provider);
    account.env.extend(signed_in);
    super::make_private(folder.to_owned()).await?;
    inner.provider.look(provider, &account, folder).await
}

/// The account a new session that asks for `requested` runs under. If its agent
/// has yet to say what it offers, that is asked next.
pub(super) async fn runs_under<S, P, A: AccountResolver, M>(
    inner: &Inner<S, P, A, M>,
    owner: &OwnerId,
    provider: ProviderKind,
    requested: Option<&AccountId>,
) -> Option<AccountId> {
    let account = inner
        .accounts
        .runs_under(owner, provider, requested)
        .await?;
    if inner
        .dispatcher
        .lock()
        .lacks_look(owner, provider, &account)
    {
        inner.look_soon.notify_one();
    }
    Some(account)
}
