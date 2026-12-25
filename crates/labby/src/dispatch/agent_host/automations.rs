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
use labby_auth::state::AuthState;

use crate::access::AccessRuntime;

/// The auth layer's subject for the static token.
const STATIC_BEARER: &str = "static-bearer";

#[derive(Clone)]
pub struct AdministratorGate {
    access: Arc<AccessRuntime>,
    auth: Option<Arc<AuthState>>,
    static_token: bool,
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
        }
    }

    /// `Err` when a lookup failed.
    async fn check(&self, owner: &OwnerId) -> Result<Admission, &'static str> {
        const REFUSED: &str = "automations run only for a configured Labby administrator, or for the static token while Labby accepts it. An administrator whose last sign-in has expired has to sign in again";
        if owner.as_str() == STATIC_BEARER {
            return Ok(if self.static_token {
                Admission::Yes
            } else {
                Admission::No(REFUSED.to_owned())
            });
        }
        let Some(auth) = &self.auth else {
            return Ok(Admission::No(REFUSED.to_owned()));
        };
        let known = auth.store.known_inbound_identities().await;
        let known = known.map_err(|_| "Labby could not look up its sign-ins")?;
        for person in known {
            if !auth.config.is_admin_email(&person.email) {
                continue;
            }
            let Ok(identity) = labby_auth::verified_browser_session_identity(
                &person.issuer,
                &person.subject,
                &auth.config,
            ) else {
                continue;
            };
            // As the socket names an owner: by the first login they had.
            let unread = "Labby could not look up its accounts";
            let first = self.access.first_subject(identity.clone()).await;
            let first = first.map_err(|_| unread)?;
            if first.as_ref().unwrap_or(&person.subject) != owner.as_str() {
                continue;
            }
            // Where a sign-in would turn a suspended person away, so does this.
            if auth.inbound_provider.kind().open_to_anyone() {
                let refusal = self.access.sign_in_refusal(identity, person.email).await;
                if let Some(refusal) = refusal.map_err(|_| unread)? {
                    return Ok(Admission::No(refusal.to_string()));
                }
            }
            return Ok(Admission::Yes);
        }
        Ok(Admission::No(REFUSED.to_owned()))
    }
}

impl OwnerGate for AdministratorGate {
    fn admits<'a>(
        &'a self,
        owner: &'a OwnerId,
    ) -> Pin<Box<dyn Future<Output = Admission> + Send + 'a>> {
        Box::pin(async {
            let answer = self.check(owner).await;
            answer.unwrap_or_else(|why| Admission::Unknown(why.to_owned()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::test_support::{fixture, secure_tempdir};

    async fn auth(directory: &tempfile::TempDir, admins: &[&str]) -> Arc<AuthState> {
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
        }
    }
}
