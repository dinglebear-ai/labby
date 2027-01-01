//! Linear sign-in through the operator's Linear MCP upstream (the Notification
//! Worker). One consent proves the user's identity and leaves an upstream grant
//! that the gateway uses for that user's MCP calls.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp_client as rmcp;
use serde::Deserialize;
use url::Url;
use uuid::Uuid;

use crate::config_providers::LinearMcpLogin;
use crate::error::AuthError;
use crate::google::AuthorizeUrlRequest;
use crate::oauth_provider::{ProviderExchange, UpstreamGrant};
use crate::provider_http::bounded_json;
use crate::sqlite::SqliteStore;
use crate::state::UpstreamOauthManagerLookup;
use crate::upstream::encryption::EncryptionKey;
use crate::upstream::types::OauthError;

/// A recheck runs inside a token refresh, so it must end well before the
/// client gives up on that request.
const RECHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Refreshes that come this soon after a recheck use its result.
const RECHECK_REUSE: Duration = Duration::from_secs(15);

/// Some failures never end, such as a grant the upstream cannot renew or a
/// credential that no longer decrypts. A user who keeps trying this long after
/// their sign-in ran out is asked to sign in, which is what repairs those.
const RECHECK_OUTAGE_LIMIT: Duration = Duration::from_hours(1);

/// A pause this long between tries is no outage: a laptop can sleep between
/// two. Longer than the hour after which an idle client renews next.
const RECHECK_PAUSE: Duration = Duration::from_hours(4);

/// The shared credential that admin sessions use.
const GATEWAY_SUBJECT: &str = "gateway";

#[derive(Clone, Debug)]
pub struct McpLogin {
    mcp_team: Option<crate::config::McpTeamConfig>,
    pub(crate) upstream: String,
    url: Url,
    redirect_uri: Url,
    key: EncryptionKey,
    http: reqwest::Client,
    client: Arc<tokio::sync::OnceCell<Registration>>,
    /// The latest recheck of each signed-in subject. Its lock is held while
    /// asking, so a user's clients share one question.
    rechecks: Arc<dashmap::DashMap<String, Arc<tokio::sync::Mutex<LastRecheck>>>>,
}

#[derive(Debug, Default)]
struct LastRecheck {
    result: Option<(Instant, Recheck)>,
    /// When the current run of unanswered rechecks began, counting only those
    /// that kept the user out.
    unanswered_since: Option<Instant>,
}

#[derive(Clone, Debug)]
struct Registration {
    client_id: String,
    issuer: Option<String>,
    authorization_endpoint: Url,
    token_endpoint: Url,
}

#[derive(Deserialize)]
struct LinearUser {
    id: Uuid,
    email: String,
}

impl LinearUser {
    fn subject(&self, workspace_id: Uuid) -> String {
        format!("{workspace_id}:{}", self.id)
    }

    fn verified_email(&self) -> Result<String, AuthError> {
        if self.id.is_nil() {
            return Err(identity_lookup_failed(false));
        }
        let email = crate::util::normalize_email(&self.email);
        if !email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        }) || email
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(AuthError::AuthFailed(
                "Linear MCP did not return an account email".into(),
            ));
        }
        Ok(email)
    }
}

#[derive(Deserialize)]
struct TeamProfile {
    ok: bool,
    status: u16,
    data: TeamProfileData,
}

#[derive(Deserialize)]
struct TeamProfileData {
    authenticated: bool,
    user: McpTeamUser,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpTeamUser {
    id: String,
    email: String,
    email_verified: bool,
    active: bool,
    is_agent: bool,
}

enum McpUser {
    Linear(LinearUser),
    McpTeam(McpTeamUser),
}

impl McpUser {
    fn verified(
        self,
        staff: Option<&crate::config::McpTeamConfig>,
        workspace: Option<Uuid>,
    ) -> Result<(String, String), AuthError> {
        let failed = || AuthError::AuthFailed("MCP login did not verify the identity".into());
        match (self, staff, workspace) {
            (Self::Linear(user), None, Some(workspace)) => {
                Ok((user.subject(workspace), user.verified_email()?))
            }
            (Self::McpTeam(user), Some(config), None)
                if user.email_verified && user.active && !user.is_agent =>
            {
                let subject = config.subject(&user.id).ok_or_else(failed)?;
                if !user.email.trim().is_ascii() {
                    return Err(failed());
                }
                let email = crate::util::normalize_email(&user.email);
                if crate::config::plain_email_domain(&email).is_none() {
                    return Err(failed());
                }
                Ok((subject, email))
            }
            _ => Err(failed()),
        }
    }
}

fn team_profile(value: Option<serde_json::Value>) -> Result<McpUser, AuthError> {
    value
        .and_then(|value| serde_json::from_value::<TeamProfile>(value).ok())
        .filter(|profile| profile.ok && profile.status == 200 && profile.data.authenticated)
        .map(|profile| McpUser::McpTeam(profile.data.user))
        .ok_or_else(|| {
            AuthError::AuthFailed("Verified team MCP did not verify the identity".into())
        })
}

#[cfg(test)]
#[path = "mcp_team_tests.rs"]
mod mcp_team_tests;

/// What the stored upstream grants say about a user who signed in with one.
#[derive(Clone, Debug)]
pub(crate) enum Recheck {
    /// Asked at this time, Linear still named this user, with this email.
    SameUser { email: String, asked_at: i64 },
    /// There is no usable grant for this user: only they can sign in again.
    NoGrant,
    /// The upstream or Linear did not answer, which says nothing either way.
    NoAnswer,
}

/// Whose stored upstream credential a sign-in with `scope` uses. Admin
/// sessions use the gateway's shared one, everyone else their own subject,
/// matching how the gateway selects a credential for each caller.
fn credential_subject<'a>(subject: &'a str, scope: &str) -> &'a str {
    if scope.split_whitespace().any(|s| s == "lab:admin") {
        GATEWAY_SUBJECT
    } else {
        subject
    }
}

impl McpLogin {
    pub(crate) fn new(
        config: LinearMcpLogin,
        redirect_uri: Url,
        key: EncryptionKey,
        http: reqwest::Client,
    ) -> Self {
        Self {
            mcp_team: None,
            upstream: config.upstream,
            url: config.url,
            redirect_uri,
            key,
            http,
            client: Arc::new(tokio::sync::OnceCell::new()),
            rechecks: Arc::default(),
        }
    }

    pub(crate) fn new_mcp_team(
        config: crate::config::McpTeamConfig,
        redirect_uri: Url,
        key: EncryptionKey,
    ) -> Result<Self, AuthError> {
        config.validate()?;
        crate::provider_http::install_rustls_default_once();
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| {
                AuthError::Config("could not create the Verified team MCP OAuth client".into())
            })?;
        let mut login = Self::new(config.mcp.clone(), redirect_uri, key, http);
        login.mcp_team = Some(config);
        Ok(login)
    }

    pub(crate) fn identity_issuer(&self) -> &str {
        self.mcp_team
            .as_ref()
            .map_or(crate::linear::LINEAR_ISSUER, |config| {
                config.identity_issuer()
            })
    }

    pub(crate) fn configured_client(&self) -> &str {
        &self.upstream
    }

    fn provider_label(&self) -> &'static str {
        if self.mcp_team.is_some() {
            "Verified team MCP"
        } else {
            "Linear MCP"
        }
    }

    fn identity_label(&self) -> &'static str {
        if self.mcp_team.is_some() {
            "MCP team"
        } else {
            "Linear"
        }
    }

    // Endpoints must stay on the upstream's own origin so the metadata
    // document cannot send the browser or the code to another host.
    fn same_origin(&self, url: &Url) -> Result<(), AuthError> {
        if url.origin() == self.url.origin()
            && (self.mcp_team.is_none()
                || (url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()))
        {
            Ok(())
        } else {
            Err(AuthError::Config(format!(
                "{} OAuth endpoints must share the upstream origin",
                self.provider_label()
            )))
        }
    }

    // Discovery and registration are rmcp's, through the upstream manager's
    // pinned HTTP client; only the code exchange below is ours, because the
    // inbound flow owns the state and PKCE verifier.
    async fn registration(&self) -> Result<&Registration, AuthError> {
        self.client
            .get_or_try_init(|| async {
                let failed = |what: &'static str| {
                    move |error: rmcp::transport::auth::AuthError| {
                        AuthError::Config(if self.mcp_team.is_some() {
                            format!("Verified team MCP {what} failed")
                        } else {
                            format!("Linear MCP {what} failed: {error}")
                        })
                    }
                };
                let mut manager = crate::upstream::http_client::authorization_manager_for_upstream(
                    self.url.as_str(),
                )
                .await
                .map_err(|error| AuthError::Config(error.to_string()))?;
                let metadata = manager
                    .resolve_metadata()
                    .await
                    .map_err(failed("OAuth discovery"))?
                    .metadata;
                if !metadata
                    .code_challenge_methods_supported
                    .iter()
                    .flatten()
                    .any(|method| method == "S256")
                {
                    return Err(AuthError::Config(format!(
                        "{} upstream does not support S256 PKCE",
                        self.provider_label()
                    )));
                }
                let parse = |value: &str| {
                    Url::parse(value).map_err(|_| {
                        AuthError::Config(format!(
                            "invalid {} OAuth endpoint",
                            self.provider_label()
                        ))
                    })
                };
                let authorization_endpoint = parse(&metadata.authorization_endpoint)?;
                let token_endpoint = parse(&metadata.token_endpoint)?;
                self.same_origin(&authorization_endpoint)?;
                self.same_origin(&token_endpoint)?;
                let issuer = metadata.issuer.clone();
                if let Some(config) = &self.mcp_team {
                    let matched = issuer
                        .as_deref()
                        .and_then(|value| Url::parse(value).ok())
                        .is_some_and(|value| value == config.issuer_url);
                    if !matched {
                        return Err(AuthError::Config(
                            "Verified team MCP OAuth issuer did not match the trusted worker"
                                .into(),
                        ));
                    }
                    let registration_endpoint =
                        metadata.registration_endpoint.as_deref().ok_or_else(|| {
                            AuthError::Config(
                                "Verified team MCP worker does not advertise client registration"
                                    .into(),
                            )
                        })?;
                    self.same_origin(&parse(registration_endpoint)?)?;
                }
                manager.set_metadata(metadata);
                let client = manager
                    .register_client("Labby", self.redirect_uri.as_str(), &[])
                    .await
                    .map_err(failed("client registration"))?;
                Ok(Registration {
                    client_id: client.client_id,
                    issuer,
                    authorization_endpoint,
                    token_endpoint,
                })
            })
            .await
    }

    /// The upstream's issuer once registration has run; the callback can only
    /// arrive after it has.
    pub(crate) fn issuer(&self) -> Option<&str> {
        self.client
            .get()
            .and_then(|registration| registration.issuer.as_deref())
    }

    pub(crate) async fn authorize_url(
        &self,
        request: &AuthorizeUrlRequest,
    ) -> Result<Url, AuthError> {
        if self.mcp_team.is_some()
            && (request.code_challenge_method != "S256"
                || request.code_challenge.is_empty()
                || request.state.is_empty())
        {
            return Err(AuthError::Validation(
                "Verified team MCP OAuth requires state and S256 PKCE".into(),
            ));
        }
        let registration = self.registration().await?;
        let mut url = registration.authorization_endpoint.clone();
        url.query_pairs_mut()
            .append_pair("client_id", &registration.client_id)
            .append_pair("redirect_uri", self.redirect_uri.as_str())
            .append_pair("response_type", "code")
            .append_pair("state", &request.state)
            .append_pair("code_challenge", &request.code_challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", self.url.as_str());
        Ok(url)
    }

    /// Exchange the code, then prove who the grant belongs to by asking
    /// Linear's `get_user("me")` through the same upstream. The upstream
    /// admits only its allowed workspace, so `workspace_id` is the operator's
    /// statement of that workspace, not something this call can check.
    pub(crate) async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        workspace_id: Option<Uuid>,
    ) -> Result<ProviderExchange, AuthError> {
        if code.is_empty() || verifier.is_empty() {
            return Err(AuthError::InvalidGrant(
                "MCP login code or verifier missing".into(),
            ));
        }
        let registration = self.registration().await?;
        let response = self
            .http
            .post(registration.token_endpoint.clone())
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", &registration.client_id),
                ("redirect_uri", self.redirect_uri.as_str()),
                ("code", code),
                ("code_verifier", verifier),
                ("resource", self.url.as_str()),
            ])
            .send()
            .await
            .map_err(|_| {
                AuthError::Network(format!("{} token exchange failed", self.provider_label()))
            })?;
        if !response.status().is_success() {
            return Err(AuthError::InvalidGrant(format!(
                "{} rejected the authorization code",
                self.provider_label()
            )));
        }
        let token: serde_json::Value = bounded_json(
            response,
            if self.mcp_team.is_some() {
                "Verified team MCP token response"
            } else {
                "Linear MCP token response"
            },
        )
        .await?;
        let access_token = token
            .get("access_token")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .filter(|_| {
                token
                    .get("token_type")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"))
            })
            .ok_or_else(|| {
                AuthError::InvalidGrant(format!(
                    "{} did not return a bearer token",
                    self.provider_label()
                ))
            })?
            .to_string();
        let user = self.current_user(&access_token).await?;
        let (subject, email) = user.verified(self.mcp_team.as_ref(), workspace_id)?;
        Ok(ProviderExchange {
            subject,
            email: Some(email),
            email_verified: Some(true),
            hosted_domain: None,
            access_token: String::new(),
            refresh_token: None,
            expires_in: None,
            granted_scopes: Vec::new(),
            id_token: None,
            upstream_grant: Some(Box::new(UpstreamGrant {
                client_id: registration.client_id.clone(),
                issuer: registration.issuer.clone(),
                token,
            })),
        })
    }

    /// The user `access_token` belongs to. `InvalidAccessToken` only when the
    /// upstream answered 401.
    async fn current_user(&self, access_token: &str) -> Result<McpUser, AuthError> {
        use rmcp::ServiceExt;
        use rmcp::model::CallToolRequestParams;
        use rmcp::transport::StreamableHttpClientTransport;
        use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

        let failed = |rejected: bool| {
            if self.mcp_team.is_some() && !rejected {
                AuthError::AuthFailed("Verified team MCP did not verify the identity. Sign in with your verified team account and approve the worker's read workflow with profile details.".into())
            } else {
                identity_lookup_failed(rejected)
            }
        };
        let mut config = StreamableHttpClientTransportConfig::with_uri(self.url.to_string());
        config.auth_header = Some(access_token.to_string());
        let transport = StreamableHttpClientTransport::with_client(
            crate::upstream::dpop::ProofHttpClient(self.http.clone()),
            config,
        );
        let call = async {
            let client = ().serve(transport).await.map_err(|error| login_refused(&error))?;
            let mut arguments = serde_json::Map::new();
            let tool = if self.mcp_team.is_some() {
                "get_current_user"
            } else {
                arguments.insert("query".into(), "me".into());
                "get_user"
            };
            let result = client
                .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
                .await
                .map_err(|error| match &error {
                    rmcp::ServiceError::TransportSend(error) => refused(error),
                    _ => false,
                });
            client.cancel().await.ok();
            result
        };
        let result = tokio::time::timeout(Duration::from_secs(15), call)
            .await
            .map_err(|_| {
                AuthError::Network(format!(
                    "{} identity lookup timed out",
                    self.provider_label()
                ))
            })?
            .map_err(failed)?;
        if result.is_error == Some(true) {
            return Err(failed(false));
        }
        if self.mcp_team.is_some() {
            return team_profile(result.structured_content);
        }
        if let Some(value) = result.structured_content {
            if let Ok(user) = serde_json::from_value(value) {
                return Ok(McpUser::Linear(user));
            }
        }
        result
            .content
            .iter()
            .filter_map(|content| content.as_text())
            .find_map(|text| serde_json::from_str(&text.text).ok())
            .map(McpUser::Linear)
            .ok_or_else(|| failed(false))
    }

    /// Ask Linear again about a signed-in user, without them, through a grant
    /// their sign-ins left. `managers` must be the gateway's own, because each
    /// grant's refresh token rotates. `overdue`: the sign-in counts for nothing
    /// until Linear answers.
    pub(crate) async fn recheck_user(
        &self,
        managers: &UpstreamOauthManagerLookup,
        workspace_id: Option<Uuid>,
        subject: &str,
        overdue: bool,
    ) -> Recheck {
        let last = Arc::clone(&self.rechecks.entry(subject.to_string()).or_default());
        let mut last = last.lock().await;
        if self.mcp_team.is_none()
            && let Some((at, result)) = &last.result
            && at.elapsed() < RECHECK_REUSE
        {
            return result.clone();
        }
        let asked = Instant::now();
        let mut result = tokio::time::timeout(
            RECHECK_TIMEOUT,
            self.ask_about(managers, workspace_id, subject),
        )
        .await
        .unwrap_or_else(|_| {
            tracing::warn!(upstream = %self.upstream, kind = "timeout", "no answer about a signed-in {} user", self.identity_label());
            Recheck::NoAnswer
        });
        let resumed = last
            .result
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() >= RECHECK_PAUSE);
        if !overdue || resumed || !matches!(result, Recheck::NoAnswer) {
            last.unanswered_since = None;
        }
        if overdue && matches!(result, Recheck::NoAnswer) {
            let since = *last.unanswered_since.get_or_insert(asked);
            if since.elapsed() >= RECHECK_OUTAGE_LIMIT {
                tracing::warn!(upstream = %self.upstream, "still no answer about a signed-in {} user; only a new sign-in can prove them", self.identity_label());
                result = Recheck::NoGrant;
            }
        }
        last.result = Some((Instant::now(), result.clone()));
        result
    }

    /// Make every stored recheck `by` older.
    #[cfg(test)]
    pub(crate) async fn age_rechecks(&self, by: Duration) {
        for last in self.rechecks.iter() {
            let mut last = last.lock().await;
            let last = &mut *last;
            if let Some((at, _)) = &mut last.result {
                *at = at.checked_sub(by).unwrap();
            }
            if let Some(since) = &mut last.unanswered_since {
                *since = since.checked_sub(by).unwrap();
            }
        }
    }

    async fn ask_about(
        &self,
        managers: &UpstreamOauthManagerLookup,
        workspace_id: Option<Uuid>,
        subject: &str,
    ) -> Recheck {
        let asked_at = crate::util::now_unix();
        let mut outcome = Recheck::NoGrant;
        // Verified team identities always own a dedicated subject grant.
        // Legacy Linear alone can use its shared administrative grant.
        let credentials: &[&str] = if self.mcp_team.is_some() {
            &[subject]
        } else {
            &[subject, GATEWAY_SUBJECT]
        };
        for &credential in credentials {
            match self.grant_user(managers, credential).await {
                Ok(Some(user)) => {
                    if let Ok((verified_subject, email)) =
                        user.verified(self.mcp_team.as_ref(), workspace_id)
                        && verified_subject == subject
                    {
                        return Recheck::SameUser { email, asked_at };
                    }
                }
                Ok(_) => {}
                Err(kind) => {
                    tracing::warn!(upstream = %self.upstream, kind, shared = credential == GATEWAY_SUBJECT, "no answer about a signed-in {} user", self.identity_label());
                    outcome = Recheck::NoAnswer;
                }
            }
        }
        outcome
    }

    /// The user a stored grant belongs to, `None` when there is no usable
    /// grant, or the error's kind when the upstream or Linear did not answer.
    async fn grant_user(
        &self,
        managers: &UpstreamOauthManagerLookup,
        credential: &str,
    ) -> Result<Option<McpUser>, &'static str> {
        let Some(manager) = managers(self.upstream.clone(), credential.to_string())
            .await
            .map_err(|error| error.kind())?
        else {
            return Ok(None);
        };
        let url = manager.upstream_config().url.as_deref();
        if url.and_then(|url| Url::parse(url).ok()).as_ref() != Some(&self.url) {
            return Ok(None);
        }
        if let Some(staff) = &self.mcp_team {
            let token = match manager
                .team_access_token_at_issuer(credential, &staff.issuer_url)
                .await
            {
                Ok(token) => token,
                Err(OauthError::NeedsReauth(_)) => return Ok(None),
                Err(error) => return Err(error.kind()),
            };
            let user = self.current_user(&token).await;
            let user = if matches!(user, Err(AuthError::InvalidAccessToken)) {
                // A rejected access token is not proof that the identity grant
                // ended. Try the canonical renewal once at the pinned issuer.
                match manager
                    .refresh_rejected_team_auth_client(credential, &token, &staff.issuer_url)
                    .await
                {
                    Ok(_) => {}
                    Err(OauthError::NeedsReauth(_)) => return Ok(None),
                    Err(error) => return Err(error.kind()),
                }
                let token = match manager
                    .team_access_token_at_issuer(credential, &staff.issuer_url)
                    .await
                {
                    Ok(token) => token,
                    Err(OauthError::NeedsReauth(_)) => return Ok(None),
                    Err(error) => return Err(error.kind()),
                };
                self.current_user(&token).await
            } else {
                user
            };
            return match user {
                Ok(user) => Ok(Some(user)),
                Err(AuthError::InvalidAccessToken) => Ok(None),
                Err(error) => Err(error.kind()),
            };
        }
        let asked = async {
            // Renewing first tells a grant the upstream ended from one it
            // could not renew just now.
            let renewed = manager.refresh_auth_client_if_due(credential).await?;
            let token = manager.access_token_for_subject(credential).await?;
            let user = self.current_user(&token).await;
            if renewed || !matches!(user, Err(AuthError::InvalidAccessToken)) {
                return Ok(user);
            }
            // The upstream dropped a token that has not expired. Renewing tells
            // whether it dropped the grant as well.
            manager
                .refresh_rejected_auth_client(credential, &token)
                .await?;
            let token = manager.access_token_for_subject(credential).await?;
            Ok(self.current_user(&token).await)
        };
        match asked.await {
            Ok(user) => user.map(Some).map_err(|error| error.kind()),
            Err(error @ OauthError::NeedsReauth(_)) => {
                tracing::warn!(upstream = %self.upstream, kind = error.kind(), shared = credential == GATEWAY_SUBJECT, "a stored {} grant is no longer usable", self.identity_label());
                Ok(None)
            }
            Err(error) => Err(error.kind()),
        }
    }

    /// Store the admitted grant for the gateway, under the credential this
    /// session will use.
    pub(crate) async fn save_grant(
        &self,
        store: &SqliteStore,
        subject: &str,
        scope: &str,
        grant: UpstreamGrant,
    ) -> Result<(), AuthError> {
        use rmcp::transport::auth::{CredentialStore, OAuthTokenResponse, StoredCredentials};

        let subject = if self.mcp_team.is_some() {
            subject
        } else {
            credential_subject(subject, scope)
        };
        let token: OAuthTokenResponse = serde_json::from_value(grant.token).map_err(|_| {
            AuthError::Decode(format!("invalid {} token response", self.provider_label()))
        })?;
        let granted_scopes = oauth2::TokenResponse::scopes(&token)
            .map(|scopes| scopes.iter().map(|scope| scope.to_string()).collect())
            .unwrap_or_default();
        let received = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        crate::upstream::store::SqliteCredentialStore::new(
            store.clone(),
            self.key.clone(),
            &self.upstream,
            subject,
        )
        .save(
            StoredCredentials::new(grant.client_id, Some(token), granted_scopes, Some(received))
                .with_issuer(grant.issuer),
        )
        .await
        .map_err(|error| {
            AuthError::Storage(format!("save {} grant: {error}", self.provider_label()))
        })
    }
}

// The upstream may authenticate its own account without implementing Linear's
// identity contract. Never infer a Labby identity from that consent alone.
fn identity_lookup_failed(rejected: bool) -> AuthError {
    if rejected {
        AuthError::InvalidAccessToken
    } else {
        AuthError::AuthFailed(
            "Linear MCP did not verify the identity: inbound Linear sign-in requires get_user(me) to return a valid Linear user ID and email. Signing in to an upstream service is separate from signing in to Labby. If the upstream has moved to a different identity contract, ask the gateway owner to review the configured Labby login and owner recovery before reconnecting the upstream.".into(),
        )
    }
}

#[cfg(test)]
#[path = "linear_mcp/diagnostics.rs"]
mod diagnostics;

/// Whether starting the session failed because the upstream answered 401.
fn login_refused(error: &rmcp::service::ClientInitializeError) -> bool {
    use rmcp::service::ClientInitializeError;
    match error {
        ClientInitializeError::TransportError { error, .. } => refused(error),
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => login_refused(fallback),
        _ => false,
    }
}

/// Whether a request failed because the upstream answered 401. rmcp's own check
/// needs a `WWW-Authenticate` header; without one it reports the status only at
/// the start of its message.
fn refused(error: &rmcp::transport::DynamicTransportError) -> bool {
    use rmcp::transport::streamable_http_client::StreamableHttpError;
    let error: &(dyn std::error::Error + 'static) = error;
    std::iter::successors(Some(error), |error| error.source()).any(|error| match error
        .downcast_ref::<StreamableHttpError<
        reqwest::Error,
    >>() {
        Some(StreamableHttpError::AuthRequired(_)) => true,
        Some(StreamableHttpError::UnexpectedServerResponse(answer)) => {
            answer.starts_with("HTTP 401 ")
        }
        _ => false,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, Request, ResponseTemplate,
        matchers::{body_string_contains, method, path},
    };

    pub(crate) fn test_key() -> EncryptionKey {
        use base64::Engine as _;
        crate::upstream::encryption::load_key(
            &base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
        )
        .unwrap()
    }

    pub(crate) fn mock_provider(origin: &str, workspace: &str) -> crate::linear::LinearProvider {
        crate::linear::LinearProvider::new(
            crate::config::LinearConfig {
                client_id: String::new(),
                mcp: Some(LinearMcpLogin {
                    upstream: "linear-qa".into(),
                    url: Url::parse(&format!("{origin}/mcp")).unwrap(),
                }),
                workspace_id: workspace.parse().unwrap(),
            },
            Url::parse("https://labby.example/auth/linear/callback").unwrap(),
            Some(test_key()),
        )
        .unwrap()
    }

    /// A Notification Worker stand-in: OAuth metadata, registration, token
    /// exchange, and an MCP endpoint whose `get_user` answers for `email`.
    pub(crate) async fn mount_worker(server: &MockServer, user_id: &str, email: &str) {
        let origin = server.uri();
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": origin,
                "authorization_endpoint": format!("{origin}/authorize"),
                "token_endpoint": format!("{origin}/token"),
                "registration_endpoint": format!("{origin}/register"),
                "code_challenge_methods_supported": ["S256"],
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/register"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "client_id": "worker-client",
                "redirect_uris": ["https://labby.example/auth/linear/callback"],
                "token_endpoint_auth_method": "none",
            })))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("client_id=worker-client"))
            .and(body_string_contains("code_verifier=upstream-verifier"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "worker-access", "token_type": "Bearer",
                "refresh_token": "worker-refresh", "expires_in": 3600,
            })))
            .mount(server)
            .await;
        let user =
            serde_json::json!({"id": user_id, "email": email, "name": "Fixture"}).to_string();
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(move |request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let authorized = request
                    .headers
                    .get("authorization")
                    .is_some_and(|value| value == "Bearer worker-access");
                if !authorized {
                    return ResponseTemplate::new(401);
                }
                let result = match body["method"].as_str() {
                    Some("initialize") => serde_json::json!({
                        "protocolVersion": body["params"]["protocolVersion"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "worker", "version": "1"},
                    }),
                    Some("tools/call")
                        if body["params"]["name"] == "get_user"
                            && body["params"]["arguments"]["query"] == "me" =>
                    {
                        serde_json::json!({"content": [{"type": "text", "text": user}]})
                    }
                    Some(_) if body.get("id").is_some() => {
                        return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                            "jsonrpc": "2.0", "id": body["id"],
                            "error": {"code": -32601, "message": "unexpected"},
                        }));
                    }
                    _ => return ResponseTemplate::new(202),
                };
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"jsonrpc": "2.0", "id": body["id"], "result": result}),
                )
            })
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn authorize_url_registers_once_and_names_the_upstream_resource() {
        let server = MockServer::start().await;
        mount_worker(
            &server,
            "c71908ed-cbbe-4563-accb-ad5cd0fe26ea",
            "a@example.com",
        )
        .await;
        let provider = mock_provider(&server.uri(), "2a5332a8-b7a7-465e-aaae-fc59f8e65566");
        let request = AuthorizeUrlRequest {
            scope: "lab".into(),
            state: "flow-state".into(),
            code_challenge: "s256-challenge".into(),
            code_challenge_method: "S256".into(),
            offline_access: false,
            force_consent: false,
        };
        for _ in 0..2 {
            let url = provider.authorize_url(&request).await.unwrap();
            assert_eq!(url.path(), "/authorize");
            let params: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
            assert_eq!(params["client_id"], "worker-client");
            assert_eq!(params["state"], "flow-state");
            assert_eq!(params["resource"], format!("{}/mcp", server.uri()));
            assert_eq!(
                params["redirect_uri"],
                "https://labby.example/auth/linear/callback"
            );
        }
    }

    #[tokio::test]
    async fn rejects_metadata_that_points_at_another_origin() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authorization_endpoint": "https://elsewhere.example/authorize",
                "token_endpoint": format!("{}/token", server.uri()),
                "registration_endpoint": format!("{}/register", server.uri()),
                "code_challenge_methods_supported": ["S256"],
            })))
            .mount(&server)
            .await;
        let provider = mock_provider(&server.uri(), "2a5332a8-b7a7-465e-aaae-fc59f8e65566");
        let request = AuthorizeUrlRequest {
            scope: "lab".into(),
            state: "s".into(),
            code_challenge: "c".into(),
            code_challenge_method: "S256".into(),
            offline_access: false,
            force_consent: false,
        };
        assert!(matches!(
            provider.authorize_url(&request).await,
            Err(AuthError::Config(_))
        ));
    }

    #[tokio::test]
    async fn exchange_fails_closed_when_get_user_does_not_answer() {
        let server = MockServer::start().await;
        mount_worker(&server, "not-a-uuid", "a@example.com").await;
        let provider = mock_provider(&server.uri(), "2a5332a8-b7a7-465e-aaae-fc59f8e65566");
        assert!(matches!(
            provider.exchange_code("code", "upstream-verifier").await,
            Err(AuthError::AuthFailed(_))
        ));
    }

    #[tokio::test]
    async fn admin_grants_go_to_the_shared_gateway_credential() {
        let server = MockServer::start().await;
        mount_worker(
            &server,
            "c71908ed-cbbe-4563-accb-ad5cd0fe26ea",
            "a@example.com",
        )
        .await;
        let provider = mock_provider(&server.uri(), "2a5332a8-b7a7-465e-aaae-fc59f8e65566");
        let exchange = provider
            .exchange_code("code", "upstream-verifier")
            .await
            .unwrap();
        let store =
            SqliteStore::open_with_key(tempfile::tempdir().unwrap().keep().join("auth.db"), None)
                .await
                .unwrap();
        provider
            .mcp
            .as_ref()
            .unwrap()
            .save_grant(
                &store,
                &exchange.subject,
                "lab lab:admin",
                *exchange.upstream_grant.unwrap(),
            )
            .await
            .unwrap();
        assert!(
            store
                .find_upstream_oauth_credentials("linear-qa", "gateway")
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .find_upstream_oauth_credentials("linear-qa", &exchange.subject)
                .await
                .unwrap()
                .is_none()
        );
    }
}
