//! Whose sessions a linked Labby's agent host opens.
//!
//! A linked Labby files sessions under the sign-in it sees, so the relay has
//! to arrive there as the person asking here. Each person signs in to the
//! linked Labby once (`agent_host.peers.sign_in`), and the relay uses that
//! sign-in and no other: not the operator's shared one, which every
//! administrator here would then act as, and not a link's bearer token.
//! Only this Labby's static token, which names nobody, still relays with it.

use std::sync::Arc;

use labby_auth::{Authenticator, PrincipalLink, VerifiedIdentity};
use labby_gateway::upstream::agent_host_peer::{
    PeerRequest, peer_request_with_link_token, peer_request_with_sign_in,
};
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamOauthMode};
use serde_json::{Value, json};

use crate::dispatch::error::ToolError;
use crate::dispatch::gateway::manager::GatewayManager;
use crate::dispatch::gateway::{GatewayEnrichmentScope, SHARED_GATEWAY_OAUTH_SUBJECT};
use crate::dispatch::helpers::to_json;

/// The name a Labby gives itself in its MCP `serverInfo` (`mcp/server.rs`).
const LABBY_SERVER_NAME: &str = "labby";

/// Who is asking for a linked Labby's agent host.
#[derive(Clone, Debug)]
enum LinkCaller {
    /// Somebody who signed in here, by the subject their sign-ins to other
    /// servers are filed under.
    Person(String),
    /// This Labby's static token.
    StaticToken,
}

impl LinkCaller {
    /// A credential that names neither is refused: it could be anybody's.
    fn new(subject: &str, identity: Option<&VerifiedIdentity>) -> Result<Self, ToolError> {
        let refused = || ToolError::Forbidden {
            message: "a linked Labby's sessions belong to a person: sign in to this Labby first"
                .to_string(),
            required_scopes: Vec::new(),
        };
        let identity = identity.ok_or_else(refused)?;
        match identity.principal_link() {
            PrincipalLink::External { .. }
                if !subject.trim().is_empty() && subject != SHARED_GATEWAY_OAUTH_SUBJECT =>
            {
                Ok(Self::Person(subject.to_string()))
            }
            PrincipalLink::LocalCredential { .. }
                if identity.authenticator() == Authenticator::StaticBearer =>
            {
                Ok(Self::StaticToken)
            }
            _ => Err(refused()),
        }
    }
}

/// The linked Labbys one verified caller can reach.
#[derive(Clone)]
pub struct Links {
    manager: Arc<GatewayManager>,
    caller: LinkCaller,
}

impl std::fmt::Debug for Links {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Links").finish_non_exhaustive()
    }
}

impl Links {
    /// SUBJECT and IDENTITY come from the auth layer, never from a request.
    pub fn new(
        manager: Option<Arc<GatewayManager>>,
        subject: &str,
        identity: Option<&VerifiedIdentity>,
    ) -> Result<Self, ToolError> {
        let manager = manager.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "gateway_unavailable".to_string(),
            message: "this Labby has no gateway, so it links no other Labby".to_string(),
        })?;
        Ok(Self {
            manager,
            caller: LinkCaller::new(subject, identity)?,
        })
    }

    /// The upgrade request for upstream NAME's agent host as this caller,
    /// after checking that NAME is a linked Labby.
    pub async fn request(&self, name: &str) -> Result<PeerRequest, ToolError> {
        let config = self.config(name).await?;
        match &self.caller {
            LinkCaller::Person(subject) => {
                self.check_personal(&config, subject).await?;
                let token = self.sign_in_token(name, subject).await?;
                peer_request_with_sign_in(&config, &token)
            }
            LinkCaller::StaticToken => {
                // A link that signs people in has no token of its own.
                if config.oauth.is_some() {
                    return Err(signs_people_in(name));
                }
                self.check_labby(name, None, false).await?;
                peer_request_with_link_token(&config)
            }
        }
    }

    /// Start this person's own sign-in to linked Labby NAME.
    pub async fn sign_in(&self, name: &str) -> Result<Value, ToolError> {
        let subject = self.person(name)?;
        let config = self.config(name).await?;
        self.check_personal(&config, subject).await?;
        to_json(
            crate::dispatch::gateway::oauth::begin_authorization(&self.manager, name, subject)
                .await?,
        )
    }

    /// Forget this person's own sign-in to linked Labby NAME.
    pub async fn sign_out(&self, name: &str) -> Result<Value, ToolError> {
        let subject = self.person(name)?;
        let config = self.config(name).await?;
        self.check_personal(&config, subject).await?;
        crate::dispatch::gateway::oauth::clear(&self.manager, name, subject).await?;
        Ok(json!({ "signed_out": true }))
    }

    fn person(&self, name: &str) -> Result<&str, ToolError> {
        match &self.caller {
            LinkCaller::Person(subject) => Ok(subject),
            LinkCaller::StaticToken => Err(signs_people_in(name)),
        }
    }

    async fn config(&self, name: &str) -> Result<UpstreamConfig, ToolError> {
        self.manager
            .upstream_config(name)
            .await
            .ok_or_else(|| ToolError::UnknownInstance {
                message: format!("no upstream named `{name}` on this Labby"),
                valid: Vec::new(),
            })
    }

    /// Refuse a link that would reach the other Labby as anybody but SUBJECT:
    /// one with a bearer token, a machine grant or a central Google login has
    /// one identity for every caller.
    async fn check_personal(
        &self,
        config: &UpstreamConfig,
        subject: &str,
    ) -> Result<(), ToolError> {
        let name = &config.name;
        let personal = config.oauth.as_ref().is_some_and(|oauth| {
            oauth.mode == UpstreamOauthMode::AuthorizationCodePkce
                && !oauth.credential.is_google_provider()
        });
        if !personal {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "upstream `{name}` reaches that Labby with one credential for everybody, so it cannot open your own sessions there: link it with OAuth sign-in instead (`oauth` with mode `authorization_code_pkce`)"
                ),
                param: "upstream".to_string(),
            });
        }
        // Only a sign-in tells an OAuth link's server apart, and this one goes
        // to the server that issued it, so not knowing yet is no reason to stop.
        self.check_labby(name, Some(subject), true).await
    }

    async fn check_labby(
        &self,
        name: &str,
        subject: Option<&str>,
        unknown_is_fine: bool,
    ) -> Result<(), ToolError> {
        let scope = GatewayEnrichmentScope {
            oauth_subject: subject.map(str::to_owned),
            ..GatewayEnrichmentScope::default()
        };
        let status = self.manager.status_scoped(Some(name), &scope).await?;
        let message = match status.first().and_then(|view| view.server_name.as_deref()) {
            Some(LABBY_SERVER_NAME) => return Ok(()),
            None if unknown_is_fine => return Ok(()),
            Some(other) => format!("upstream `{name}` is {other}, not a Labby"),
            None => {
                format!("upstream `{name}` has not said what it is yet: connect it, then try again")
            }
        };
        Err(ToolError::InvalidParam {
            message,
            param: "upstream".to_string(),
        })
    }

    async fn sign_in_token(&self, name: &str, subject: &str) -> Result<String, ToolError> {
        let oauth = self
            .manager
            .upstream_oauth_manager_for_subject(name, subject)
            .await?
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "service_unavailable".to_string(),
                message: format!("sign-in to `{name}` is not set up on this Labby"),
            })?;
        oauth
            .access_token_for_subject(subject)
            .await
            .map_err(|error| match error.kind() {
                "oauth_needs_reauth" => ToolError::Sdk {
                    sdk_kind: error.kind().to_string(),
                    message: format!(
                        "you are not signed in to the linked Labby `{name}`: start with `agent_host.peers.sign_in`"
                    ),
                },
                kind => ToolError::Sdk {
                    sdk_kind: kind.to_string(),
                    message: error.to_string(),
                },
            })
    }
}

fn signs_people_in(name: &str) -> ToolError {
    ToolError::Forbidden {
        message: format!(
            "the linked Labby `{name}` opens each person's own sessions, and this Labby's static token names nobody: sign in to this Labby first"
        ),
        required_scopes: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use labby_auth::upstream::encryption::{EncryptionKey, load_key};
    use labby_auth::upstream::manager::UpstreamOauthManager;
    use labby_auth::upstream::store::SqliteCredentialStore;
    use labby_gateway::gateway::manager::GatewayRuntimeHandle;
    use rmcp::transport::auth::{CredentialStore, StoredCredentials};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    use super::*;
    use crate::access::test_support::browser;
    use crate::dispatch::gateway::config_store::test_gateway_manager;

    /// This Labby with one OAuth link, `den`, and the sign-ins to it.
    struct Fixture {
        _directory: tempfile::TempDir,
        _peer: MockServer,
        store: labby_auth::sqlite::SqliteStore,
        key: EncryptionKey,
        issuer: String,
        config: UpstreamConfig,
        manager: Arc<GatewayManager>,
    }

    fn key() -> EncryptionKey {
        load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap()
    }

    impl Fixture {
        async fn new() -> Self {
            drop(rustls::crypto::ring::default_provider().install_default());
            let peer = MockServer::start().await;
            let issuer = format!("{}/mcp", peer.uri());
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "issuer": issuer,
                    "authorization_endpoint": format!("{}/authorize", peer.uri()),
                    "token_endpoint": format!("{}/token", peer.uri()),
                    "code_challenge_methods_supported": ["S256"]
                })))
                .mount(&peer)
                .await;
            let directory = tempfile::tempdir().unwrap();
            let store = labby_auth::sqlite::SqliteStore::open(directory.path().join("auth.db"))
                .await
                .unwrap();
            let config: UpstreamConfig = serde_json::from_value(json!({
                "name": "den", "enabled": true, "url": issuer,
                "oauth": {"mode": "authorization_code_pkce",
                    "registration": {"strategy": "preregistered", "client_id": "here"}}
            }))
            .unwrap();
            let callback = "https://here.example/auth/upstream/callback";
            let managers = Arc::new(dashmap::DashMap::new());
            managers.insert(
                "den".to_string(),
                UpstreamOauthManager::new(store.clone(), key(), config.clone(), callback.into()),
            );
            let manager = Arc::new(
                test_gateway_manager(
                    directory.path().join("gateway.toml"),
                    GatewayRuntimeHandle::default(),
                )
                .with_oauth_resources(store.clone(), key(), callback.into())
                .with_upstream_oauth_managers(managers),
            );
            manager.replace_config_for_tests(vec![config.clone()]).await;
            Self {
                _directory: directory,
                _peer: peer,
                store,
                key: key(),
                issuer,
                config,
                manager,
            }
        }

        async fn signed_in(&self, subject: &str, token: &str) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let response = serde_json::from_value(json!({
                "access_token": token, "token_type": "bearer", "expires_in": 3600
            }))
            .unwrap();
            let credentials =
                StoredCredentials::new("here".into(), Some(response), Vec::new(), Some(now))
                    .with_issuer(Some(self.issuer.clone()));
            SqliteCredentialStore::new(self.store.clone(), self.key.clone(), "den", subject)
                .save(credentials)
                .await
                .unwrap();
        }

        async fn relink(&self, change: impl FnOnce(&mut UpstreamConfig)) {
            let mut config = self.config.clone();
            change(&mut config);
            self.manager.replace_config_for_tests(vec![config]).await;
        }

        fn person(&self, subject: &str) -> Links {
            Links::new(
                Some(Arc::clone(&self.manager)),
                subject,
                Some(&browser(subject)),
            )
            .unwrap()
        }

        fn static_token(&self) -> Links {
            Links::new(
                Some(Arc::clone(&self.manager)),
                "static-bearer",
                Some(&local(Authenticator::StaticBearer)),
            )
            .unwrap()
        }
    }

    fn local(authenticator: Authenticator) -> VerifiedIdentity {
        VerifiedIdentity::local_credential(authenticator, "credential").unwrap()
    }

    fn token(request: &PeerRequest) -> &str {
        request.headers()["authorization"].to_str().unwrap()
    }

    #[tokio::test]
    async fn each_person_arrives_with_their_own_sign_in() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        fixture.signed_in("ben", "bens-token").await;
        let ana = fixture.person("ana").request("den").await.unwrap();
        let ben = fixture.person("ben").request("den").await.unwrap();
        assert_eq!(token(&ana), "Bearer anas-token");
        assert_eq!(token(&ben), "Bearer bens-token");
    }

    /// The operator's shared sign-in is somebody's too.
    #[tokio::test]
    async fn without_a_sign_in_nobody_elses_is_used() {
        let fixture = Fixture::new().await;
        fixture
            .signed_in(SHARED_GATEWAY_OAUTH_SUBJECT, "operators-token")
            .await;
        fixture.signed_in("ben", "bens-token").await;
        let error = fixture.person("ana").request("den").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
        assert!(
            error.user_message().contains("agent_host.peers.sign_in"),
            "{error}"
        );
        let error = fixture.static_token().request("den").await.unwrap_err();
        assert_eq!(error.kind(), "forbidden");
    }

    #[tokio::test]
    async fn a_link_with_one_credential_for_everybody_opens_nobodys_sessions() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        let shared = [
            json!({"mode": {"client_credentials": {"authentication": "client_secret"}},
                "registration": {"strategy": "preregistered", "client_id": "here"}}),
            json!({"mode": "authorization_code_pkce", "credential": {"source": "google_provider"},
                "registration": {"strategy": "preregistered", "client_id": "here"}}),
        ];
        for oauth in shared {
            let oauth = serde_json::from_value(oauth).unwrap();
            fixture.relink(|config| config.oauth = Some(oauth)).await;
            let ana = fixture.person("ana");
            for error in [
                ana.request("den").await.unwrap_err(),
                ana.sign_in("den").await.unwrap_err(),
                ana.sign_out("den").await.unwrap_err(),
            ] {
                assert_eq!(error.kind(), "invalid_param", "{error}");
            }
        }
        fixture
            .relink(|config| {
                config.oauth = None;
                config.bearer_token_env = Some("DEN_LINK_TOKEN".into());
            })
            .await;
        let error = fixture.person("ana").request("den").await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{error}");
        assert!(error.user_message().contains("OAuth sign-in"), "{error}");
    }

    /// A pending sign-in is filed under the person who started it, which is
    /// what the callback compares its browser with.
    #[tokio::test]
    async fn a_sign_in_belongs_to_the_person_who_started_it() {
        let fixture = Fixture::new().await;
        let begun = fixture.person("ana").sign_in("den").await.unwrap();
        let link = url::Url::parse(begun["authorization_url"].as_str().unwrap()).unwrap();
        let query: HashMap<_, _> = link.query_pairs().into_owned().collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(
            fixture
                .store
                .find_upstream_oauth_state_owner(&query["state"], now)
                .await
                .unwrap(),
            Some(("den".to_string(), "ana".to_string()))
        );
    }

    #[tokio::test]
    async fn signing_out_ends_only_your_own_sign_in() {
        let fixture = Fixture::new().await;
        for (subject, token) in [
            ("ana", "anas-token"),
            ("ben", "bens-token"),
            (SHARED_GATEWAY_OAUTH_SUBJECT, "operators-token"),
        ] {
            fixture.signed_in(subject, token).await;
        }
        fixture.person("ana").sign_out("den").await.unwrap();
        let error = fixture.person("ana").request("den").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
        let ben = fixture.person("ben").request("den").await.unwrap();
        assert_eq!(token(&ben), "Bearer bens-token");
        assert!(
            fixture
                .store
                .find_upstream_oauth_credentials("den", SHARED_GATEWAY_OAUTH_SUBJECT)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_credential_that_names_nobody_is_refused() {
        let fixture = Fixture::new().await;
        let shared = browser(SHARED_GATEWAY_OAUTH_SUBJECT);
        let blank = browser("ana");
        for (subject, identity) in [
            ("ana", None),
            (SHARED_GATEWAY_OAUTH_SUBJECT, Some(&shared)),
            (" ", Some(&blank)),
            ("p-1", Some(&local(Authenticator::ProductCredential))),
            ("root", Some(&local(Authenticator::UnixPeer))),
        ] {
            let error = Links::new(Some(Arc::clone(&fixture.manager)), subject, identity)
                .err()
                .unwrap();
            assert_eq!(error.kind(), "forbidden", "{subject}");
        }
    }

    #[tokio::test]
    async fn an_unknown_link_is_named_as_such() {
        let fixture = Fixture::new().await;
        let error = fixture.person("ana").request("attic").await.unwrap_err();
        assert_eq!(error.kind(), "unknown_instance");
    }
}
