//! Whose automations may still start agents (the agent host's [`OwnerGate`]).
//!
//! The agent host's socket needs `lab:admin`, which the auth layer checks on
//! every connection. An automation runs without one, so this asks the same of
//! its owner each time: a configured administrator still, or the static token
//! while it is accepted. Every other credential gets no automations, because
//! nothing here could tell when it was revoked. That includes an allowed
//! person who is no administrator but holds an OAuth token with `lab:admin`.

use std::pin::Pin;
use std::sync::Arc;

use labby_agent_host::OwnerId;
use labby_agent_host::host::{Admission, OwnerGate};
use labby_auth::VerifiedIdentity;
use labby_auth::state::AuthState;
use labby_gateway::gateway::palette::{PaletteCaller, PaletteExecuteRequest};
use tracing::instrument::WithSubscriber as _;

use super::artifacts::StashKeeper;
use super::memory::MemoryRecaller;
use crate::access::AccessRuntime;
use crate::dispatch::error::ToolError;
use crate::file_stash::FileStashRuntime;

/// The auth layer's subject for the static token.
const STATIC_BEARER: &str = "static-bearer";

#[derive(Clone)]
pub struct AdministratorGate {
    access: Arc<AccessRuntime>,
    auth: Option<Arc<AuthState>>,
    static_token: bool,
    stash: Option<Arc<FileStashRuntime>>,
}

impl AdministratorGate {
    pub(crate) fn new(
        access: Arc<AccessRuntime>,
        auth: Option<Arc<AuthState>>,
        static_token: bool,
    ) -> Self {
        let replaced = auth.as_ref().is_some_and(|auth| {
            auth.config.disable_static_token_with_oauth
                && matches!(auth.config.mode, labby_auth::config::AuthMode::OAuth)
        });
        Self {
            access,
            auth,
            static_token: static_token && !replaced,
            stash: None,
        }
    }

    /// Also save what agents make to their owner's Stash.
    #[must_use]
    pub(crate) fn with_stash(mut self, stash: Arc<FileStashRuntime>) -> Self {
        self.stash = Some(stash);
        self
    }

    /// What saves the artifacts of agents, where there is a Stash.
    pub(super) fn keeper(&self) -> Option<StashKeeper> {
        let stash = self.stash.clone().filter(|stash| stash.is_served())?;
        Some(StashKeeper::new(
            self.clone(),
            Arc::clone(&self.access),
            stash,
        ))
    }

    /// What finds the facts that people keep in Labby.
    pub(super) fn recaller(&self) -> MemoryRecaller {
        MemoryRecaller::new(self.clone(), Arc::clone(&self.access))
    }

    /// The sign-in of an owner as this Labby verified it, administrator or not.
    /// `None` for an owner that nothing here can name, such as one with a
    /// project credential. `Err` when a lookup failed.
    pub(super) async fn identity(
        &self,
        owner: &OwnerId,
    ) -> Result<Option<VerifiedIdentity>, &'static str> {
        if owner.as_str() == STATIC_BEARER {
            return Ok(self.static_token.then(labby_auth::static_bearer_identity));
        }
        let Some(auth) = &self.auth else {
            return Ok(None);
        };
        let known = auth.store.known_inbound_identities().await;
        for person in known.map_err(|_| "Labby could not look up its sign-ins")? {
            if let Some(identity) = self.owned_by(auth, &person, owner).await? {
                return Ok(Some(identity));
            }
        }
        Ok(None)
    }

    /// The identity of `person`, if the agent host files them under `owner`: by
    /// the first login they had, as its socket does.
    async fn owned_by(
        &self,
        auth: &AuthState,
        person: &labby_auth::types::KnownInboundIdentity,
        owner: &OwnerId,
    ) -> Result<Option<VerifiedIdentity>, &'static str> {
        let Ok(identity) = labby_auth::verified_browser_session_identity(
            &person.issuer,
            &person.subject,
            &auth.config,
        ) else {
            return Ok(None);
        };
        let first = self.access.first_subject(identity.clone()).await;
        let first = first.map_err(|_| "Labby could not look up its accounts")?;
        let is_owner = first.as_ref().unwrap_or(&person.subject) == owner.as_str();
        Ok(is_owner.then_some(identity))
    }

    /// Who the owner signs in as now, or why they may not have automations.
    /// `Err` when a lookup failed.
    async fn subject(&self, owner: &OwnerId) -> Result<Result<String, String>, &'static str> {
        const REFUSED: &str = "automations run only for a configured Labby administrator, or for the static token while Labby accepts it. An administrator whose last sign-in has expired has to sign in again";
        if owner.as_str() == STATIC_BEARER {
            return Ok(if self.static_token {
                Ok(STATIC_BEARER.to_owned())
            } else {
                Err(REFUSED.to_owned())
            });
        }
        let Some(auth) = &self.auth else {
            return Ok(Err(REFUSED.to_owned()));
        };
        let known = auth.store.known_inbound_identities().await;
        let known = known.map_err(|_| "Labby could not look up its sign-ins")?;
        for person in known {
            if !auth.config.is_admin_email(&person.email) {
                continue;
            }
            let Some(identity) = self.owned_by(auth, &person, owner).await? else {
                continue;
            };
            // Where a sign-in would turn a suspended person away, so does this.
            if auth.inbound_provider.kind().open_to_anyone() {
                let refusal = self.access.sign_in_refusal(identity, person.email).await;
                if let Some(refusal) =
                    refusal.map_err(|_| "Labby could not look up its accounts")?
                {
                    return Ok(Err(refusal.to_string()));
                }
            }
            return Ok(Ok(person.subject));
        }
        Ok(Err(REFUSED.to_owned()))
    }
}

impl OwnerGate for AdministratorGate {
    fn admits<'a>(
        &'a self,
        owner: &'a OwnerId,
    ) -> Pin<Box<dyn Future<Output = Admission> + Send + 'a>> {
        Box::pin(async {
            match self.subject(owner).await {
                Ok(Ok(_)) => Admission::Yes,
                Ok(Err(why)) => Admission::No(why),
                Err(why) => Admission::Unknown(why.to_owned()),
            }
        })
    }

    /// As the palette calls a tool for an administrator. The owner confirmed a
    /// destructive one by naming it in the webhook.
    fn call<'a>(
        &'a self,
        owner: &'a OwnerId,
        tool: &'a str,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let subject = self.subject(owner).await.map_err(str::to_owned)??;
            let manager = crate::dispatch::gateway::current_gateway_manager()
                .ok_or("Labby's gateway is not running")?;
            let caller = PaletteCaller::admin(Some(&subject), None);
            let id = format!("mcp:{tool}");
            // An error's own text can hold what was sent.
            let failed = |error: ToolError| {
                format!(
                    "{}; check that Code Mode is on, that the tool is there and that its upstream is connected for you",
                    error.kind()
                )
            };
            let known = manager.palette_descriptor(&caller, &id).await;
            let known = known.map_err(failed)?;
            let request = PaletteExecuteRequest {
                id,
                params: serde_json::Value::Object(arguments),
                expected_contract_hash: known.contract_hash,
                confirm_destructive: known.destructive,
            };
            // The gateway logs what an upstream says of a failure, which can
            // hold what was sent. The agent host logs the kind of it.
            let done = manager
                .palette_execute(&caller, request)
                .with_subscriber(tracing::Dispatch::none());
            done.await.map(drop).map_err(failed)
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::access::test_support::{fixture, secure_tempdir};

    pub(in crate::dispatch::agent_host) async fn auth(
        directory: &tempfile::TempDir,
        admins: &[&str],
    ) -> Arc<AuthState> {
        let root = directory.path().canonicalize().unwrap();
        let config = labby_auth::config::AuthConfig {
            mode: labby_auth::config::AuthMode::OAuth,
            public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
            sqlite_path: root.join("auth.db"),
            key_path: root.join("auth-key.pem"),
            admin_emails: admins.iter().map(|&email| email.to_owned()).collect(),
            google: labby_auth::config::GoogleConfig {
                client_id: "client".into(),
                client_secret: "secret".into(),
                callback_url: None,
                callback_path: "/auth/google/callback".into(),
                scopes: vec!["openid".into()],
            },
            token_encryption_key: Some(
                labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32)).unwrap(),
            ),
            ..Default::default()
        };
        Arc::new(AuthState::new(config).await.unwrap())
    }

    #[tokio::test]
    async fn only_a_current_administrator_or_the_static_token_runs_automations() {
        let (accounts, store, _) = fixture().await;
        drop(store);
        let path = accounts.path().join("access.db");
        let access = Arc::new(AccessRuntime::initialize(path).await);
        let directory = secure_tempdir();
        let state = auth(&directory, &["owner@corp.example"]).await;
        let now = jiff::Timestamp::now().as_second();
        for (subject, email) in [
            ("owner-subject", "owner@corp.example"),
            ("guest", "guest@corp.example"),
        ] {
            state
                .store
                .upsert_verified_inbound_identity(
                    "https://accounts.google.com",
                    subject,
                    email,
                    now,
                )
                .await
                .unwrap();
        }
        let gate = AdministratorGate::new(Arc::clone(&access), Some(state), true);
        let admits = async |owner: &str| gate.admits(&OwnerId::new(owner)).await == Admission::Yes;
        assert!(admits("owner-subject").await);
        assert!(!admits("guest").await);
        assert!(!admits("nobody").await);
        assert!(!admits("owner@corp.example").await);
        assert!(admits(STATIC_BEARER).await);

        // While accounts cannot be read, nobody is let through or turned away.
        let state = auth(&directory, &["owner@corp.example"]).await;
        let locked = AccessRuntime::blocked_for_test(crate::access::AccessBlockedReason::Locked);
        let gate = AdministratorGate::new(Arc::new(locked), Some(state), false);
        let answer = gate.admits(&OwnerId::new("owner-subject")).await;
        assert!(matches!(answer, Admission::Unknown(_)), "{answer:?}");

        // The operator took the address out of the administrators.
        let state = auth(&directory, &["other@corp.example"]).await;
        let gate = AdministratorGate::new(Arc::clone(&access), Some(state), false);
        for owner in ["owner-subject", STATIC_BEARER] {
            let answer = gate.admits(&OwnerId::new(owner)).await;
            assert!(matches!(answer, Admission::No(_)), "{owner}: {answer:?}");
            // Nor does Labby call a tool for them.
            let owner = OwnerId::new(owner);
            let call = gate.call(&owner, "a::b", serde_json::Map::new());
            let refused = call.await.unwrap_err();
            assert!(refused.contains("only for a configured"), "{refused}");
        }
    }
}
