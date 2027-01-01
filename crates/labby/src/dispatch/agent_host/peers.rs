//! Whose sessions a linked Labby's agent host opens.
//!
//! A linked Labby files sessions under the sign-in it sees, so the relay has
//! to arrive there as the person asking here. Each person signs in to the
//! linked Labby once (`agent_host.peers.sign_in`), and the relay uses that
//! sign-in and no other: not the operator's shared one, which every
//! administrator here would then act as, and not a link's bearer token.
//! Only this Labby's static token, which names nobody, still relays with it.
//!
//! The sign-in carries `lab:admin` there, so it is filed apart from the ones
//! the gateway calls tools with (`Filed`): an agent working
//! for somebody here has their subject, and must not get it.

use std::sync::Arc;
use std::time::Duration;

use labby_auth::sqlite::SqliteStore;
use labby_auth::upstream::cache::OAuthLifecycleEpoch;
use labby_auth::upstream::manager::UpstreamOauthManager;
use labby_auth::upstream::types::OauthError;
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

/// Marks a stored sign-in as one of these.
const FILED_AS: &str = "agent_host.peers";

/// How often an open relay checks its link and its sign-in.
const OPEN_CHECK: Duration = Duration::from_secs(5);

/// What a linked Labby lets into its agent host. The link's own `scopes` are
/// for its tools, and agents here call those.
const SCOPE: &str = "lab:admin";

/// What a sign-in is filed under, in place of the bare subject tool sign-ins
/// have. A subject is one person only within its issuer. A link that moves
/// needs a new sign-in, so its token never goes to another server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Filed {
    pub(crate) issuer: String,
    pub(crate) subject: String,
    pub(crate) url: Option<String>,
}

impl Filed {
    pub(crate) fn key(&self) -> String {
        json!([FILED_AS, self.issuer, self.subject, self.url]).to_string()
    }

    /// `None` for a sign-in of another kind.
    pub(crate) fn parse(key: &str) -> Option<Self> {
        let (kind, issuer, subject, url): (String, String, String, Option<String>) =
            serde_json::from_str(key).ok()?;
        (kind == FILED_AS).then_some(Self {
            issuer,
            subject,
            url,
        })
    }
}

/// Forget every relay sign-in GONE picks by upstream and owner, whatever
/// became of its link. Relays that use one end. Returns how many went.
pub(crate) async fn forget(
    manager: &GatewayManager,
    gone: impl Fn(&str, &Filed) -> bool,
) -> Result<usize, ToolError> {
    // Without a store there are none.
    let Some(store) = manager.oauth_sqlite() else {
        return Ok(0);
    };
    let failed = |error: labby_auth::error::AuthError| {
        ToolError::internal_message(format!(
            "sign-ins to linked Labbys could not be forgotten: {error}"
        ))
    };
    let mut forgotten = 0;
    for (upstream, key) in store.upstream_oauth_identities().await.map_err(failed)? {
        if Filed::parse(&key).is_some_and(|filed| gone(&upstream, &filed)) {
            if let Some(cache) = manager.oauth_client_cache() {
                cache.advance_subject_epoch(&upstream, &key);
            }
            store
                .clear_upstream_oauth_identity(&upstream, &key)
                .await
                .map_err(failed)?;
            forgotten += 1;
        }
    }
    Ok(forgotten)
}

/// Somebody who signed in here.
#[derive(Clone, Debug)]
struct Person {
    issuer: String,
    subject: String,
}

impl Person {
    fn filed_under(&self, url: Option<&str>) -> String {
        let filed = Filed {
            issuer: self.issuer.clone(),
            subject: self.subject.clone(),
            url: url.map(str::to_owned),
        };
        filed.key()
    }
}

/// Who is asking for a linked Labby's agent host.
#[derive(Clone, Debug)]
enum LinkCaller {
    /// Somebody who signed in here.
    Person(Person),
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
            PrincipalLink::External { issuer, .. }
                if !subject.trim().is_empty() && subject != SHARED_GATEWAY_OAUTH_SUBJECT =>
            {
                Ok(Self::Person(Person {
                    issuer: issuer.clone(),
                    subject: subject.to_string(),
                }))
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

/// What a relay was opened with, which it lasts as long as.
pub struct OpenLink {
    manager: Arc<GatewayManager>,
    config: UpstreamConfig,
    sign_in: Option<SignIn>,
}

impl std::fmt::Debug for OpenLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenLink").finish_non_exhaustive()
    }
}

impl OpenLink {
    /// Wait until the link is removed, turned off or changed, or the person's
    /// sign-in ends, and give which it was.
    pub async fn ended(&self) -> &'static str {
        loop {
            tokio::time::sleep(OPEN_CHECK).await;
            match self.manager.upstream_config(&self.config.name).await {
                None => return "the link to that Labby was removed",
                Some(now) if !now.enabled => return "the link to that Labby was turned off",
                Some(now) if !same_way_there(&self.config, &now) => {
                    return "the link to that Labby was changed: open it again";
                }
                Some(_) => {}
            }
            if let Some(sign_in) = &self.sign_in
                && sign_in.is_over().await
            {
                return "your sign-in to that Labby ended: sign in with `agent_host.peers.sign_in`";
            }
        }
    }
}

/// Whether two versions of a link reach the same place with the same
/// credential; its tools and names can change under an open relay.
fn same_way_there(before: &UpstreamConfig, now: &UpstreamConfig) -> bool {
    before.url == now.url
        && before.transport == now.transport
        && before.agent_host_url == now.agent_host_url
        && before.headers == now.headers
        && before.headers_env == now.headers_env
        && before.bearer_token_env == now.bearer_token_env
        && before.oauth == now.oauth
}

/// A person's stored sign-in to a linked Labby.
#[derive(Debug)]
struct SignIn {
    store: SqliteStore,
    upstream: String,
    filed: String,
    epoch: Option<OAuthLifecycleEpoch>,
}

impl SignIn {
    /// Whether it is gone or replaced, or cannot be read.
    async fn is_over(&self) -> bool {
        if self.epoch.as_ref().is_some_and(|epoch| !epoch.is_current()) {
            return true;
        }
        let row = self
            .store
            .find_upstream_oauth_credentials(&self.upstream, &self.filed)
            .await;
        !matches!(row, Ok(Some(_)))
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

    /// Whether an upstream is called NAME.
    pub async fn has(&self, name: &str) -> bool {
        self.manager.upstream_config(name).await.is_some()
    }

    /// The address of upstream NAME.
    pub async fn url(&self, name: &str) -> Option<String> {
        self.manager.upstream_config(name).await?.url
    }

    /// The linked Labbys that this person is signed in to.
    pub async fn signed_in_to(&self) -> Result<Vec<String>, ToolError> {
        let LinkCaller::Person(person) = &self.caller else {
            return Ok(Vec::new());
        };
        let Some(store) = self.manager.oauth_sqlite() else {
            return Ok(Vec::new());
        };
        let known = store.upstream_oauth_identities().await.map_err(|error| {
            ToolError::internal_message(format!(
                "your sign-ins to linked Labbys could not be read: {error}"
            ))
        })?;
        let mut names = Vec::new();
        for (upstream, key) in known {
            let theirs = Filed::parse(&key)
                .filter(|filed| filed.issuer == person.issuer && filed.subject == person.subject);
            let Some(filed) = theirs else {
                continue;
            };
            // Not one for an address the link no longer has.
            let config = self.manager.upstream_config(&upstream).await;
            if config.is_some_and(|config| config.enabled && config.url == filed.url) {
                names.push(upstream);
            }
        }
        names.sort_unstable();
        names.dedup();
        Ok(names)
    }

    /// The upgrade request for upstream NAME's agent host as this caller,
    /// after checking that NAME is a linked Labby, and what it is open with.
    pub async fn request(&self, name: &str) -> Result<(PeerRequest, OpenLink), ToolError> {
        let config = self.turned_on(name).await?;
        let (request, sign_in) = match &self.caller {
            LinkCaller::Person(person) => {
                self.check_personal(&config).await?;
                let filed = person.filed_under(config.url.as_deref());
                let sign_in = SignIn {
                    store: self.store()?,
                    upstream: name.to_string(),
                    epoch: self
                        .manager
                        .oauth_client_cache()
                        .map(|cache| cache.lifecycle_epoch_for(name, &filed)),
                    filed,
                };
                let token = self.sign_in_token(name, &sign_in.filed).await?;
                (peer_request_with_sign_in(&config, &token)?, Some(sign_in))
            }
            LinkCaller::StaticToken => {
                // A link that signs people in has no token of its own.
                if config.oauth.is_some() {
                    return Err(signs_people_in(name));
                }
                let request = peer_request_with_link_token(&config)?;
                self.check_labby(name, false).await?;
                (request, None)
            }
        };
        let open = OpenLink {
            manager: Arc::clone(&self.manager),
            config,
            sign_in,
        };
        Ok((request, open))
    }

    /// The link NAME, unless an administrator turned it off.
    async fn turned_on(&self, name: &str) -> Result<UpstreamConfig, ToolError> {
        let config = self
            .manager
            .upstream_config(name)
            .await
            .ok_or_else(|| unknown(name))?;
        if !config.enabled {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "the link to `{name}` is turned off: an administrator can turn it on again with `gateway.update` and `enabled` true"
                ),
                param: "upstream".to_string(),
            });
        }
        Ok(config)
    }

    /// Start this person's own sign-in to linked Labby NAME.
    pub async fn sign_in(&self, name: &str) -> Result<Value, ToolError> {
        let person = self.person(name)?;
        let config = self.turned_on(name).await?;
        self.check_personal(&config).await?;
        let filed = person.filed_under(config.url.as_deref());
        let oauth = self.oauth(name, &filed).await?;
        to_json(
            oauth
                .begin_authorization(&filed)
                .await
                .map_err(|error| oauth_error(name, &error))?,
        )
    }

    /// Forget this person's own sign-ins to linked Labby NAME, whatever the
    /// link looks like by now. An open relay ends with its sign-in.
    pub async fn sign_out(&self, name: &str) -> Result<Value, ToolError> {
        let person = self.person(name)?;
        let config = self.manager.upstream_config(name).await;
        if let Some(config) = config.as_ref().filter(|config| signs_in_people(config)) {
            // Also stops a refresh in flight from storing the sign-in again.
            let filed = person.filed_under(config.url.as_deref());
            crate::dispatch::gateway::oauth::clear(&self.manager, name, &filed).await?;
        }
        let forgotten = forget(&self.manager, |upstream, filed| {
            upstream == name && filed.issuer == person.issuer && filed.subject == person.subject
        })
        .await?;
        if config.is_none() && forgotten == 0 {
            return Err(unknown(name));
        }
        Ok(json!({ "signed_out": true }))
    }

    fn person(&self, name: &str) -> Result<&Person, ToolError> {
        match &self.caller {
            LinkCaller::Person(person) => Ok(person),
            LinkCaller::StaticToken => Err(signs_people_in(name)),
        }
    }

    fn store(&self) -> Result<SqliteStore, ToolError> {
        self.manager.oauth_sqlite().ok_or_else(|| ToolError::Sdk {
            sdk_kind: "service_unavailable".to_string(),
            message: "sign-in to other servers is not set up on this Labby".to_string(),
        })
    }

    /// Refuse a link that would reach the other Labby as anybody but the
    /// person asking, or whose sign-in is not one to its agent host.
    async fn check_personal(&self, config: &UpstreamConfig) -> Result<(), ToolError> {
        let name = &config.name;
        let refused = |message: String| ToolError::InvalidParam {
            message,
            param: "upstream".to_string(),
        };
        if !signs_in_people(config) {
            return Err(refused(format!(
                "upstream `{name}` reaches that Labby with one credential for everybody, so it cannot open your own sessions there: link it with OAuth sign-in instead (`oauth` with mode `authorization_code_pkce`)"
            )));
        }
        // A sign-in is for the link's own address, and the agent host takes
        // only one for `/mcp`.
        let at_mcp = config
            .url
            .as_deref()
            .and_then(|url| url::Url::parse(url).ok())
            .is_some_and(|url| url.path().trim_end_matches('/').ends_with("/mcp"));
        if !at_mcp {
            return Err(refused(format!(
                "upstream `{name}` is not linked at that Labby's `/mcp` address, and a sign-in to any other does not open its agent host: change the link's `url`"
            )));
        }
        // Only a sign-in tells an OAuth link's server apart, and this one goes
        // to the server that issued it, so not knowing yet is no reason to stop.
        self.check_labby(name, true).await
    }

    async fn check_labby(&self, name: &str, unknown_is_fine: bool) -> Result<(), ToolError> {
        // An OAuth link's server is known from the operator's connection.
        let scope = GatewayEnrichmentScope {
            oauth_subject: Some(SHARED_GATEWAY_OAUTH_SUBJECT.to_string()),
            ..GatewayEnrichmentScope::default()
        };
        let mut status = self.manager.status_scoped(Some(name), &scope).await?;
        let unknown = status.first().is_none_or(|view| view.server_name.is_none());
        if unknown && !unknown_is_fine {
            // The gateway connects a link on first use, which this may be.
            self.manager
                .ensure_upstream_call_ready(name, None, None)
                .await?;
            status = self.manager.status_scoped(Some(name), &scope).await?;
        }
        let message = match status.first().and_then(|view| view.server_name.as_deref()) {
            Some(LABBY_SERVER_NAME) => return Ok(()),
            None if unknown_is_fine => return Ok(()),
            Some(other) => format!("upstream `{name}` is {other}, not a Labby"),
            None => format!(
                "upstream `{name}` does not say what it is, so it may not be a Labby: check the link's `url`"
            ),
        };
        Err(ToolError::InvalidParam {
            message,
            param: "upstream".to_string(),
        })
    }

    async fn oauth(&self, name: &str, filed: &str) -> Result<UpstreamOauthManager, ToolError> {
        let oauth = self
            .manager
            .upstream_oauth_manager_for_subject(name, filed)
            .await?
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "service_unavailable".to_string(),
                message: format!("sign-in to `{name}` is not set up on this Labby"),
            })?;
        Ok(oauth.with_scopes(vec![SCOPE.to_string()]))
    }

    async fn sign_in_token(&self, name: &str, filed: &str) -> Result<String, ToolError> {
        let oauth = self.oauth(name, filed).await?;
        let token = async {
            // Refreshes on a task of its own, so a client that hangs up here
            // cannot lose the token the other Labby just rotated.
            oauth.refresh_auth_client_if_due(filed).await?;
            oauth.access_token_for_subject(filed).await
        };
        token.await.map_err(|error| oauth_error(name, &error))
    }
}

fn oauth_error(name: &str, error: &OauthError) -> ToolError {
    ToolError::Sdk {
        sdk_kind: error.kind().to_string(),
        message: match error.kind() {
            "oauth_needs_reauth" => format!(
                "you are not signed in to the linked Labby `{name}`: start with `agent_host.peers.sign_in`"
            ),
            _ => error.to_string(),
        },
    }
}

/// Whether each person signs in to this link: one with a bearer token, a
/// machine grant or a central Google login has one identity for every caller.
fn signs_in_people(config: &UpstreamConfig) -> bool {
    config.oauth.as_ref().is_some_and(|oauth| {
        oauth.mode == UpstreamOauthMode::AuthorizationCodePkce
            && !oauth.credential.is_google_provider()
    })
}

fn unknown(name: &str) -> ToolError {
    ToolError::UnknownInstance {
        message: format!("no upstream named `{name}` on this Labby"),
        valid: Vec::new(),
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
pub(super) mod tests {
    use std::collections::HashMap;

    use labby_auth::upstream::encryption::{EncryptionKey, load_key};
    use labby_auth::upstream::store::SqliteCredentialStore;
    use labby_gateway::gateway::manager::GatewayRuntimeHandle;
    use rmcp::transport::auth::{CredentialStore, StoredCredentials};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    use super::*;
    use crate::access::test_support::{browser, signed_in_at};
    use crate::dispatch::gateway::config_store::test_gateway_manager;

    /// This Labby with one OAuth link, `den`, and the sign-ins to it.
    pub(in crate::dispatch::agent_host) struct Fixture {
        _directory: tempfile::TempDir,
        pub(in crate::dispatch::agent_host) peer: MockServer,
        store: SqliteStore,
        key: EncryptionKey,
        issuer: String,
        config: UpstreamConfig,
        pub(in crate::dispatch::agent_host) manager: Arc<GatewayManager>,
    }

    fn key() -> EncryptionKey {
        load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap()
    }

    impl Fixture {
        pub(in crate::dispatch::agent_host) async fn new() -> Self {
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
            let store = SqliteStore::open(directory.path().join("auth.db"))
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
            let cache = labby_auth::upstream::cache::OauthClientCache::new(Arc::clone(&managers));
            let manager = Arc::new(
                test_gateway_manager(
                    directory.path().join("gateway.toml"),
                    GatewayRuntimeHandle::default(),
                )
                .with_oauth_resources(store.clone(), key(), callback.into())
                .with_upstream_oauth_managers(managers)
                .with_oauth_client_cache(cache),
            );
            manager.replace_config_for_tests(vec![config.clone()]).await;
            Self {
                _directory: directory,
                peer,
                store,
                key: key(),
                issuer,
                config,
                manager,
            }
        }

        /// SUBJECT signed in for the relay.
        pub(in crate::dispatch::agent_host) async fn signed_in(&self, subject: &str, token: &str) {
            let filed = filed(subject, self.config.url.as_deref());
            self.stored(&filed, token).await;
        }

        pub(in crate::dispatch::agent_host) async fn stored(&self, filed: &str, token: &str) {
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
            SqliteCredentialStore::new(self.store.clone(), self.key.clone(), "den", filed)
                .save(credentials)
                .await
                .unwrap();
        }

        async fn has(&self, upstream: &str, filed: &str) -> bool {
            self.store
                .find_upstream_oauth_credentials(upstream, filed)
                .await
                .unwrap()
                .is_some()
        }

        async fn relink(&self, change: impl FnOnce(&mut UpstreamConfig)) {
            let mut config = self.config.clone();
            change(&mut config);
            self.manager.replace_config_for_tests(vec![config]).await;
        }

        pub(in crate::dispatch::agent_host) fn person(&self, subject: &str) -> Links {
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

    fn filed(subject: &str, url: Option<&str>) -> String {
        let person = Person {
            issuer: "https://accounts.google.com".into(),
            subject: subject.into(),
        };
        person.filed_under(url)
    }

    fn token(request: &(PeerRequest, OpenLink)) -> &str {
        request.0.headers()["authorization"].to_str().unwrap()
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

    /// After a restart nothing has used the link yet, so nothing has
    /// connected it: opening the relay does.
    #[tokio::test]
    async fn a_shared_token_link_connects_when_the_relay_is_the_first_to_use_it() {
        for (server, refusal) in [("labby", None), ("other", Some("is other, not a Labby"))] {
            let fixture = Fixture::new().await;
            Mock::given(method("POST"))
                .respond_with(move |request: &wiremock::Request| {
                    let call: Value = request.body_json().unwrap();
                    let info = json!({"name": server, "version": "1"});
                    let result = match call["method"].as_str().unwrap() {
                        "server/discover" => json!({
                            "resultType": "complete", "supportedVersions": ["2026-07-28"],
                            "capabilities": {"tools": {}},
                            "_meta": {"io.modelcontextprotocol/serverInfo": info},
                            "ttlMs": 0, "cacheScope": "private"
                        }),
                        "tools/list" => json!({
                            "resultType": "complete", "tools": [],
                            "ttlMs": 0, "cacheScope": "private"
                        }),
                        _ => return ResponseTemplate::new(202),
                    };
                    ResponseTemplate::new(200).set_body_json(json!({
                        "jsonrpc": "2.0", "id": call["id"], "result": result
                    }))
                })
                .mount(&fixture.peer)
                .await;
            fixture
                .relink(|link| {
                    link.oauth = None;
                    // Any variable that is set will do.
                    link.bearer_token_env = Some("CARGO_PKG_NAME".into());
                })
                .await;
            let refused = fixture.static_token().request("den").await.err();
            match refusal {
                None => assert!(refused.is_none(), "{refused:?}"),
                Some(why) => assert!(refused.unwrap().user_message().contains(why)),
            }
        }
    }

    /// The operator's shared sign-in is somebody's too.
    #[tokio::test]
    async fn without_a_sign_in_nobody_elses_is_used() {
        let fixture = Fixture::new().await;
        fixture
            .stored(SHARED_GATEWAY_OAUTH_SUBJECT, "operators-token")
            .await;
        // What the gateway calls tools with for a person's other clients.
        fixture.stored("ana", "anas-tools-token").await;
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
        // Whatever the link asks for its tools, which agents call.
        assert_eq!(query["scope"], "lab:admin");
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
            Some((
                "den".to_string(),
                filed("ana", fixture.config.url.as_deref())
            ))
        );
    }

    #[tokio::test]
    async fn signing_out_ends_only_your_own_sign_in() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        fixture.signed_in("ben", "bens-token").await;
        fixture
            .stored(SHARED_GATEWAY_OAUTH_SUBJECT, "operators-token")
            .await;
        fixture.stored("ana", "anas-tools-token").await;
        fixture.person("ana").sign_out("den").await.unwrap();
        let error = fixture.person("ana").request("den").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
        let ben = fixture.person("ben").request("den").await.unwrap();
        assert_eq!(token(&ben), "Bearer bens-token");
        for other in [SHARED_GATEWAY_OAUTH_SUBJECT, "ana"] {
            assert!(fixture.has("den", other).await, "{other}");
        }
    }

    /// Agents working for somebody here call tools under the bare subject.
    #[tokio::test]
    async fn a_sign_in_for_sessions_is_not_one_for_tools() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        let tools = fixture
            .manager
            .upstream_oauth_manager_for_subject("den", "ana")
            .await
            .unwrap()
            .unwrap();
        let error = tools.access_token_for_subject("ana").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
    }

    #[tokio::test]
    async fn the_same_subject_at_another_login_is_somebody_else() {
        let fixture = Fixture::new().await;
        fixture.signed_in("5", "anas-token").await;
        let ben = Links::new(
            Some(Arc::clone(&fixture.manager)),
            "5",
            Some(&signed_in_at("https://login.example", "5")),
        )
        .unwrap();
        let error = ben.request("den").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
        ben.sign_out("den").await.unwrap();
        fixture.person("5").request("den").await.unwrap();
    }

    #[tokio::test]
    async fn a_link_that_moves_does_not_take_the_sign_in_along() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        let elsewhere = Some("https://elsewhere.example/mcp".to_string());
        fixture.relink(|config| config.url = elsewhere).await;
        let error = fixture.person("ana").request("den").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
    }

    #[tokio::test]
    async fn a_sign_in_can_be_forgotten_whatever_became_of_the_link() {
        let fixture = Fixture::new().await;
        let anas = filed("ana", fixture.config.url.as_deref());
        let bens = filed("ben", fixture.config.url.as_deref());
        fixture.signed_in("ana", "anas-token").await;
        fixture.signed_in("ben", "bens-token").await;
        fixture
            .relink(|config| {
                config.oauth = None;
                config.bearer_token_env = Some("DEN_LINK_TOKEN".into());
            })
            .await;
        fixture.person("ana").sign_out("den").await.unwrap();
        assert!(!fixture.has("den", &anas).await);

        fixture.signed_in("ana", "anas-token").await;
        fixture.manager.replace_config_for_tests(Vec::new()).await;
        fixture.person("ana").sign_out("den").await.unwrap();
        assert!(!fixture.has("den", &anas).await);
        let error = fixture.person("ana").sign_out("den").await.unwrap_err();
        assert_eq!(error.kind(), "unknown_instance");
        assert!(fixture.has("den", &bens).await);
    }

    /// The agent host takes no sign-in to another address.
    #[tokio::test]
    async fn a_link_that_is_not_at_mcp_is_refused_before_a_sign_in() {
        let fixture = Fixture::new().await;
        for url in [
            "https://den.example/mcp/team-skills",
            "https://den.example",
            "https://den.example/svc",
        ] {
            fixture.relink(|config| config.url = Some(url.into())).await;
            let error = fixture.person("ana").sign_in("den").await.unwrap_err();
            assert!(error.user_message().contains("`/mcp`"), "{url}: {error}");
        }
        let behind_a_proxy = Some("https://proxy.example/mcp/labby-a/mcp".to_string());
        fixture.relink(|config| config.url = behind_a_proxy).await;
        let error = fixture.person("ana").request("den").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
    }

    #[tokio::test]
    async fn signing_in_again_ends_the_relay_of_the_sign_in_before() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        let (_, before) = fixture.person("ana").request("den").await.unwrap();
        // What the callback does when it replaces a sign-in.
        let anas = filed("ana", fixture.config.url.as_deref());
        let cache = fixture.manager.oauth_client_cache().unwrap();
        cache.advance_subject_epoch("den", &anas);
        fixture.signed_in("ana", "anas-new-token").await;
        tokio::time::timeout(OPEN_CHECK * 2, before.ended())
            .await
            .expect("the relay ends");
    }

    #[tokio::test]
    async fn signing_out_holds_while_a_sign_in_is_completing() {
        let fixture = Fixture::new().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(1500))
                    .set_body_json(json!({
                        "access_token": "anas-token", "token_type": "Bearer", "expires_in": 3600
                    })),
            )
            .mount(&fixture.peer)
            .await;
        let anas = filed("ana", fixture.config.url.as_deref());
        for signs_out in [false, true] {
            let begun = fixture.person("ana").sign_in("den").await.unwrap();
            let link = url::Url::parse(begun["authorization_url"].as_str().unwrap()).unwrap();
            let query: HashMap<_, _> = link.query_pairs().into_owned().collect();
            let (manager, owner) = (Arc::clone(&fixture.manager), anas.clone());
            let completing = tokio::spawn(async move {
                crate::dispatch::gateway::oauth::complete_authorization_callback(
                    &manager,
                    "den",
                    &owner,
                    "code",
                    &query["state"],
                )
                .await
            });
            if signs_out {
                tokio::time::sleep(Duration::from_millis(500)).await;
                fixture.person("ana").sign_out("den").await.unwrap();
            }
            let completed = completing.await.unwrap();
            assert_eq!(completed.is_err(), signs_out, "{completed:?}");
            assert_eq!(fixture.has("den", &anas).await, !signs_out);
        }
    }

    #[tokio::test]
    async fn a_removed_person_leaves_no_sign_in_behind() {
        let fixture = Fixture::new().await;
        for subject in ["ana", "ben"] {
            fixture.signed_in(subject, "token").await;
        }
        let gone = forget(&fixture.manager, |_, filed| filed.subject == "ben").await;
        assert_eq!(gone.unwrap(), 1);
        let error = fixture.person("ben").request("den").await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
        fixture.person("ana").request("den").await.unwrap();
    }

    #[tokio::test]
    async fn an_open_relay_ends_with_its_own_sign_in() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        fixture.signed_in("ben", "bens-token").await;
        let (_, ana) = fixture.person("ana").request("den").await.unwrap();
        let (_, ben) = fixture.person("ben").request("den").await.unwrap();
        fixture.person("ana").sign_out("den").await.unwrap();
        let wait = OPEN_CHECK * 2;
        tokio::time::timeout(wait, ana.ended())
            .await
            .expect("ana's relay ends");
        tokio::time::timeout(wait, ben.ended())
            .await
            .expect_err("ben's relay stays");
    }

    #[test]
    fn only_a_relay_sign_in_names_another_subject() {
        let url = Some("https://den.example/mcp");
        let anas = Filed::parse(&filed("ana", url)).unwrap();
        assert_eq!((anas.subject.as_str(), anas.url.as_deref()), ("ana", url));
        for other in ["ana", "5", "gateway", r#"["ana","b","c","d"]"#] {
            assert_eq!(Filed::parse(other), None, "{other}");
        }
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

    #[tokio::test]
    async fn a_link_that_is_turned_off_opens_for_nobody() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        fixture.relink(|config| config.enabled = false).await;
        let ana = fixture.person("ana");
        for error in [
            ana.request("den").await.unwrap_err(),
            ana.sign_in("den").await.unwrap_err(),
            fixture.static_token().request("den").await.unwrap_err(),
        ] {
            assert!(error.user_message().contains("is turned off"), "{error}");
        }
        // Leaving stays possible.
        ana.sign_out("den").await.unwrap();
    }

    #[tokio::test]
    async fn an_open_relay_ends_with_its_link() {
        let fixture = Fixture::new().await;
        fixture.signed_in("ana", "anas-token").await;
        let wait = OPEN_CHECK * 2;
        // Not what the relay goes through.
        fixture.relink(|config| config.priority = 0.5).await;
        let (_, open) = fixture.person("ana").request("den").await.unwrap();
        fixture.relink(|config| config.priority = 0.7).await;
        tokio::time::timeout(wait, open.ended())
            .await
            .expect_err("the relay stays");
        fixture.relink(|config| config.enabled = false).await;
        let why = tokio::time::timeout(wait, open.ended()).await.unwrap();
        assert!(why.contains("turned off"), "{why}");
        let elsewhere = Some("https://elsewhere.example/mcp".to_string());
        fixture.relink(|config| config.url = elsewhere).await;
        let why = tokio::time::timeout(wait, open.ended()).await.unwrap();
        assert!(why.contains("changed"), "{why}");
        fixture.manager.replace_config_for_tests(Vec::new()).await;
        let why = tokio::time::timeout(wait, open.ended()).await.unwrap();
        assert!(why.contains("removed"), "{why}");
    }

    /// Such a relay has no sign-in that could end.
    #[tokio::test]
    async fn a_shared_token_relay_ends_with_its_link() {
        let fixture = Fixture::new().await;
        let open = OpenLink {
            manager: Arc::clone(&fixture.manager),
            config: fixture.config.clone(),
            sign_in: None,
        };
        fixture.manager.replace_config_for_tests(Vec::new()).await;
        tokio::time::timeout(OPEN_CHECK * 2, open.ended())
            .await
            .expect("the relay ends");
    }
}
