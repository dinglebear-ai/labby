//! Request-context, auth-subject, and scope/admin gate helpers.
//!
//! Extracted from `server.rs` (bead `lab-kvji.24.1.1`). Holds:
//! - inherent `impl LabMcpServer` request-context methods (Rust permits
//!   multiple inherent impl blocks for one struct across files; the trait
//!   impl stays single-file in `server.rs`),
//! - free auth-extraction helpers,
//! - the scope/admin gate fns (widened to `pub(crate)` per Revision 2 so
//!   `call_tool*`/resource helpers can call them — visibility change only,
//!   no logic change).

use axum::http::request::Parts;
use labby_auth::auth_context::AuthContext;
use labby_runtime::caller_auth::{CALLER_AUTH_META_KEY, PropagatedCallerAuth};
use rmcp::RoleServer;
use rmcp::model::RequestMetaObject;
use rmcp::service::RequestContext;

#[cfg(feature = "gateway")]
use crate::dispatch::gateway::code_mode::CodeModeSurface;
#[cfg(feature = "gateway")]
use crate::dispatch::upstream::types::UpstreamRuntimeOwner;
use crate::mcp::server::LabMcpServer;

#[cfg(feature = "gateway")]
pub(crate) use crate::dispatch::oauth_subject::oauth_upstream_subject_for_request;

/// Network origin recorded on connected clients and usage rows.
///
/// `"local"` for stdio and in-process transports, for HTTP over a Unix socket
/// (no `ConnectInfo<SocketAddr>`), and for loopback peers; otherwise the client
/// IP as text, using the first `X-Forwarded-For` hop only when
/// `trust_forwarded_headers` is set. Descriptive only, never authority.
pub(crate) fn network_origin_from_extensions(
    extensions: &rmcp::model::Extensions,
    transport_label: &str,
    trust_forwarded_headers: bool,
) -> Option<String> {
    if transport_label != "http" {
        return Some("local".to_owned());
    }
    let parts = extensions.get::<Parts>()?;
    let Some(peer) = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0)
    else {
        return Some("local".to_owned());
    };
    let ip = crate::api::client_ip::forwarded_client_ip(
        &parts.headers,
        trust_forwarded_headers,
        Some(peer),
    )?;
    Some(if ip.is_loopback() {
        "local".to_owned()
    } else {
        ip.to_string()
    })
}

/// Self-declared `User-Agent` of an HTTP request, if any. Descriptive only.
pub(crate) fn user_agent_from_extensions(extensions: &rmcp::model::Extensions) -> Option<String> {
    extensions
        .get::<Parts>()?
        .headers
        .get(axum::http::header::USER_AGENT)?
        .to_str()
        .ok()
        .map(str::to_owned)
        .filter(|value| !value.is_empty())
}

pub(crate) fn authorized_client_id_from_extensions(
    extensions: &rmcp::model::Extensions,
) -> Option<&str> {
    let parts = extensions.get::<Parts>()?;
    parts
        .extensions
        .get::<labby_auth::auth_context::AuthorizedClientId>()
        .map(|client| client.0.as_ref())
}

/// The id of the access token that a request came with, if it had one.
#[cfg(feature = "gateway")]
pub(crate) fn access_token_id_from_extensions(
    extensions: &rmcp::model::Extensions,
) -> Option<&str> {
    let parts = extensions.get::<Parts>()?;
    let id = parts
        .extensions
        .get::<labby_auth::auth_context::AccessTokenId>()?;
    Some(id.0.as_ref())
}

pub(crate) fn redact_actor_key_for_logging(actor_key: &str) -> String {
    let suffix = actor_key
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(12)
        .collect::<String>();
    if suffix.is_empty() {
        String::new()
    } else {
        format!("sub:{suffix}")
    }
}

#[cfg(feature = "gateway")]
pub(crate) fn redacted_oauth_subject_label() -> &'static str {
    "[redacted]"
}

pub(crate) fn openai_session_fingerprint(meta: Option<&RequestMetaObject>) -> Option<String> {
    meta.and_then(|meta| meta.get("openai/session"))
        .and_then(serde_json::Value::as_str)
        .filter(|session| !session.is_empty())
        .map(labby_auth::util::fingerprint)
}

pub(crate) fn request_openai_session_fingerprint(
    context: &RequestContext<RoleServer>,
) -> Option<String> {
    openai_session_fingerprint(Some(&context.meta))
}

/// Whether this caller may use the upstreams that run with the installation's
/// own access (`UpstreamConfig::is_admin_only`) on the root route.
///
/// Administrators may, and so does a caller without an `AuthContext`: only a
/// local stdio session or a listener without authentication has none, and Labby
/// binds such a listener to loopback alone. An agent that an administrator
/// started may too, although its token carries `lab` instead of `lab:admin`.
#[cfg(feature = "gateway")]
pub(crate) fn admin_only_upstreams_allowed(
    auth: Option<&AuthContext>,
    access_token_id: Option<&str>,
) -> bool {
    auth.is_none_or(|auth| auth.scopes.iter().any(|scope| scope == "lab:admin"))
        || access_token_id.is_some_and(crate::dispatch::agent_host::is_administrators_agent)
}

/// Upstreams that this caller cannot share by naming them in a Team's route or
/// Loadout, because only administrators may use them.
#[cfg(feature = "gateway")]
pub(crate) async fn upstreams_not_shareable_by(
    manager: &crate::dispatch::gateway::manager::GatewayManager,
    auth: Option<&AuthContext>,
    access_token_id: Option<&str>,
) -> std::collections::BTreeSet<String> {
    if admin_only_upstreams_allowed(auth, access_token_id) {
        return std::collections::BTreeSet::new();
    }
    manager.upstreams_by_audience().await.1
}

impl LabMcpServer {
    /// This handler as the caller of one request sees it.
    ///
    /// On the root route, anybody but an administrator goes without the
    /// upstreams that run with the installation's access and are not shared.
    /// Every request handler starts from this view, so listing, direct use,
    /// Code Mode, completions, tasks and subscriptions follow one rule. A
    /// protected route is an administrator's explicit choice of upstreams and
    /// stays as it is.
    #[cfg(feature = "gateway")]
    pub(crate) async fn for_caller(
        &self,
        extensions: &rmcp::model::Extensions,
    ) -> std::borrow::Cow<'_, Self> {
        use crate::mcp::route_scope::McpRouteScope;
        let Some(manager) = &self.gateway_manager else {
            return std::borrow::Cow::Borrowed(self);
        };
        if self.route_scope != McpRouteScope::Root
            || admin_only_upstreams_allowed(
                auth_context_from_extensions(extensions),
                access_token_id_from_extensions(extensions),
            )
        {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut view = self.clone();
        view.route_scope = McpRouteScope::member_root(manager).await;
        std::borrow::Cow::Owned(view)
    }

    #[cfg(not(feature = "gateway"))]
    #[allow(clippy::unused_async)] // same call shape in both builds
    pub(crate) async fn for_caller(
        &self,
        _extensions: &rmcp::model::Extensions,
    ) -> std::borrow::Cow<'_, Self> {
        std::borrow::Cow::Borrowed(self)
    }

    /// What `instructions` may describe on this route. A configuration that is
    /// being updated right now counts as Code Mode on with unknown limits.
    pub(super) fn instructions_context(&self) -> super::instructions::InstructionsContext {
        #[cfg(feature = "gateway")]
        let code_mode = self
            .gateway_manager
            .as_ref()
            .filter(|_| self.route_scope.exposes_code_mode())
            .and_then(|manager| {
                let config = manager.code_mode_config_snapshot();
                if config.as_ref().is_some_and(|config| !config.enabled) {
                    return None;
                }
                Some(super::instructions::CodeModeInstructions {
                    native_services: self.route_scope.is_root(),
                    read_tool: config
                        .as_ref()
                        .is_none_or(|config| config.read_tool_enabled),
                    limits: config.map(|config| super::instructions::CodeModeLimits {
                        timeout_ms: config.timeout_ms,
                        max_calls: labby_codemode::effective_storage_limits()["max_calls_per_run"]
                            .as_u64()
                            .unwrap_or_default(),
                        max_response_bytes: config.max_response_bytes,
                        max_response_tokens: config.max_response_tokens,
                    }),
                })
            });
        #[cfg(not(feature = "gateway"))]
        let code_mode = None;
        let skills = cfg!(feature = "skills") && self.route_scope.exposes_skills();
        super::instructions::InstructionsContext {
            skills,
            own_skills: skills && self.route_scope.only_skills().is_none(),
            stash: self.registry.service("stash").is_some()
                && self.route_scope.exposes_tools()
                && self.route_scope.allows_service("stash")
                && self.route_scope.only_files().is_none(),
            code_mode,
        }
    }

    pub(crate) fn request_usage_attribution(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> labby_runtime::usage_actor::UsageAttribution {
        let actor = self
            .request_actor_key(context)
            .map(redact_actor_key_for_logging)
            .filter(|value| !value.is_empty());
        // Use the request-scoped MCP client metadata for both modern
        // server/discover and legacy initialize lifecycles. The peer cache is
        // initialize-specific and can be absent or stale for stateless modern
        // requests. This metadata remains self-declared and descriptive only.
        let client_info = context.client_info();
        let client = client_info
            .as_ref()
            .map(|info| (info.name.as_str(), info.version.as_str()));
        let mut attribution =
            labby_runtime::usage_actor::UsageAttribution::inbound(actor, "mcp", client);
        attribution.network_origin = network_origin_from_extensions(
            &context.extensions,
            self.transport_label,
            self.route_runtime.trust_forwarded_headers(),
        );
        attribution.authorized_client_id =
            authorized_client_id_from_extensions(&context.extensions).map(str::to_owned);
        attribution
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn code_mode_surface(&self) -> CodeModeSurface {
        CodeModeSurface::Mcp
    }

    pub(crate) fn request_subject<'a>(
        &self,
        context: &'a RequestContext<RoleServer>,
    ) -> Option<&'a str> {
        subject_from_extensions(&context.extensions)
    }

    pub(crate) fn request_subject_log_tag(&self, context: &RequestContext<RoleServer>) -> String {
        self.request_actor_key(context)
            .map(redact_actor_key_for_logging)
            .unwrap_or_default()
    }

    pub(crate) fn request_actor_key<'a>(
        &self,
        context: &'a RequestContext<RoleServer>,
    ) -> Option<&'a str> {
        actor_key_from_extensions(&context.extensions)
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn request_host_provider_token<'a>(
        &self,
        context: &'a RequestContext<RoleServer>,
    ) -> Option<&'a str> {
        let parts = context.extensions.get::<Parts>()?;
        parts
            .extensions
            .get::<labby_auth::trusted_host::DelegatedActorCredential>()
            .map(|credential| credential.0.as_ref())
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn request_host_provider_request_id<'a>(
        &self,
        context: &'a RequestContext<RoleServer>,
    ) -> Option<&'a str> {
        let parts = context.extensions.get::<Parts>()?;
        parts
            .extensions
            .get::<labby_auth::trusted_host::DelegatedActorContext>()
            .map(|delegated| delegated.request_id.as_str())
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn code_mode_history_owner(&self, context: &RequestContext<RoleServer>) -> [u8; 32] {
        use sha2::{Digest as _, Sha256};
        let auth = auth_context_from_extensions(&context.extensions);
        let owner = serde_json::json!([
            self.route_scope.notification_authority_key(),
            self.transport_label,
            verified_identity_from_extensions(&context.extensions)
                .map(labby_auth::VerifiedIdentity::safe_binding_fingerprint),
            auth.map(|auth| (&auth.issuer, &auth.sub, &auth.actor_key)),
            auth.is_none().then_some(self.relay_session_id),
        ]);
        Sha256::digest(owner.to_string().as_bytes()).into()
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn request_runtime_owner(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> UpstreamRuntimeOwner {
        let subject = self.request_subject(context);
        crate::dispatch::gateway::shared::make_mcp_runtime_owner(subject)
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn oauth_upstream_configs(&self) -> Vec<crate::config::UpstreamConfig> {
        match &self.gateway_manager {
            Some(manager) => manager.oauth_upstream_configs().await,
            None => Vec::new(),
        }
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn route_scoped_oauth_upstream_configs(
        &self,
    ) -> Vec<crate::config::UpstreamConfig> {
        let mut configs = self.oauth_upstream_configs().await;
        configs.retain(|config| self.route_scope.allows_upstream(&config.name));
        if let Some(team_id) = self.route_scope.bound_team_id()
            && !configs.is_empty()
        {
            let store = match self.access_runtime.store().await {
                Ok(store) => store,
                Err(error) => {
                    // Fail closed, but never silently: an outage that hides
                    // every Team upstream must be diagnosable from the logs.
                    tracing::warn!(
                        surface = "mcp",
                        service = "gateway",
                        cause = %error,
                        kind = "service_unavailable",
                        "team credential store unavailable; hiding route upstreams"
                    );
                    return Vec::new();
                }
            };
            let bindings = match store
                .list_team_gateway_credential_bindings(team_id.to_owned())
                .await
            {
                Ok(bindings) => bindings,
                Err(error) => {
                    tracing::warn!(cause = %error, "team credential bindings unavailable; hiding route upstreams");
                    return Vec::new();
                }
            };
            let bindings: std::collections::HashMap<_, _> = bindings
                .iter()
                .map(|binding| (binding.upstream_name.as_str(), binding))
                .collect();
            configs.retain(|config| {
                self.route_scope
                    .team_credential_binding(&config.name)
                    .is_some_and(|(_, id, generation)| {
                        team_credential_binding_matches(
                            bindings.get(config.name.as_str()).copied(),
                            id,
                            generation,
                        )
                    })
            });
        }
        configs
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn route_oauth_subject<'a>(
        &self,
        personal: Option<std::borrow::Cow<'a, str>>,
    ) -> Option<std::borrow::Cow<'a, str>> {
        self.route_scope
            .team_credential_subject()
            .map(std::borrow::Cow::Owned)
            .or(personal)
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn route_team_credential_valid(&self, upstream: &str) -> bool {
        team_credential_valid(&self.route_scope, &self.access_runtime, upstream).await
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn route_team_credentials_current(&self) -> bool {
        if self.route_scope.team_credential_subject().is_none() {
            return true;
        }
        let configs = self.oauth_upstream_configs().await;
        for config in configs
            .iter()
            .filter(|config| self.route_scope.allows_upstream(&config.name))
        {
            if !self.route_team_credential_valid(&config.name).await {
                return false;
            }
        }
        true
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn oauth_upstream_config(
        &self,
        upstream_name: &str,
    ) -> Option<crate::config::UpstreamConfig> {
        match &self.gateway_manager {
            Some(manager) => manager.oauth_upstream_config(upstream_name).await,
            None => None,
        }
    }
}

/// Whether a Team route's credential binding for `upstream` is still current.
/// Always true on a route bound to no Team.
#[cfg(feature = "gateway")]
pub(crate) async fn team_credential_valid(
    route_scope: &crate::mcp::route_scope::McpRouteScope,
    access_runtime: &crate::access::AccessRuntime,
    upstream: &str,
) -> bool {
    let Some((team_id, binding_id, generation)) = route_scope.team_credential_binding(upstream)
    else {
        return route_scope.team_credential_subject().is_none();
    };
    let store = match access_runtime.store().await {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!(
                surface = "mcp",
                service = "gateway",
                cause = %error,
                kind = "service_unavailable",
                "team credential store unavailable; route credential treated as invalid"
            );
            return false;
        }
    };
    let binding = match store
        .get_team_gateway_credential_binding(team_id.to_owned(), upstream.to_owned())
        .await
    {
        Ok(binding) => binding,
        Err(error) => {
            tracing::warn!(
                surface = "mcp",
                service = "gateway",
                cause = %error,
                kind = "service_unavailable",
                "team credential binding lookup failed; route credential treated as invalid"
            );
            return false;
        }
    };
    team_credential_binding_matches(binding.as_ref(), binding_id, generation)
}

#[cfg(feature = "gateway")]
fn team_credential_binding_matches(
    binding: Option<&labby_runtime::gateway_authority::TeamCredentialBinding>,
    binding_id: &str,
    generation: u64,
) -> bool {
    binding.is_some_and(|binding| binding.binding_id == binding_id && binding.usable(generation))
}

/// Return the capability snapshot for the current request.
///
/// Even an empty capability object requires a relay connection: progress and
/// cancellation are request-scoped protocol behavior, not optional client
/// capabilities. Legacy requests without modern metadata are represented by an
/// honest empty capability set rather than falling back to connection history.
pub(crate) fn forwardable_client_capabilities(
    meta: Option<&RequestMetaObject>,
) -> rmcp::model::ClientCapabilities {
    let capabilities = meta
        .and_then(RequestMetaObject::client_capabilities)
        .unwrap_or_default();
    #[cfg(feature = "gateway")]
    let capabilities = labby_gateway::upstream::pool::relay_client_capabilities(capabilities);
    capabilities
}

/// Whether an upstream may be opened on a dedicated capability-relay
/// connection.
///
/// Most stdio servers are safe to spawn once per downstream capability set.
/// Singleton servers that own a fixed listener or other process-global state
/// can opt into the pooled connection with `MCP_UPSTREAM_RELAY_MODE=pooled`.
/// The operator is then responsible for ensuring the pooled upstream can serve
/// clients whose capabilities are not mirrored into its handshake.
#[cfg(feature = "gateway")]
pub(crate) fn upstream_uses_capability_relay(config: &crate::config::UpstreamConfig) -> bool {
    !config
        .env
        .get("MCP_UPSTREAM_RELAY_MODE")
        .is_some_and(|mode| mode.eq_ignore_ascii_case("pooled"))
}

pub(crate) fn subject_from_extensions(extensions: &rmcp::model::Extensions) -> Option<&str> {
    auth_context_from_extensions(extensions).map(|auth| auth.sub.as_str())
}

pub(crate) fn actor_key_from_extensions(extensions: &rmcp::model::Extensions) -> Option<&str> {
    auth_context_from_extensions(extensions).and_then(|auth| auth.actor_key.as_deref())
}

pub(crate) fn auth_context_from_extensions(
    extensions: &rmcp::model::Extensions,
) -> Option<&AuthContext> {
    let parts = extensions.get::<Parts>()?;
    parts.extensions.get::<AuthContext>()
}

/// Host-established identity for the request. The HTTP transport carries it
/// inside the request `Parts`; server-owned transports (in-process peer,
/// tests) may attach it directly to the rmcp extensions. Both are server-side
/// insertions a client cannot forge.
pub(crate) fn verified_identity_from_extensions(
    extensions: &rmcp::model::Extensions,
) -> Option<&labby_auth::VerifiedIdentity> {
    extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<labby_auth::VerifiedIdentity>())
        .or_else(|| extensions.get::<labby_auth::VerifiedIdentity>())
}

pub(crate) fn bound_access_grant_from_extensions(
    extensions: &rmcp::model::Extensions,
) -> Option<&labby_primitives::product_credential::BoundAccessGrant> {
    let parts = extensions.get::<Parts>()?;
    parts
        .extensions
        .get::<labby_primitives::product_credential::BoundAccessGrant>()
}

pub(crate) fn tool_execute_scope_allowed(auth: Option<&AuthContext>) -> bool {
    auth.is_none_or(|auth| {
        auth.scopes
            .iter()
            .any(|scope| matches!(scope.as_str(), "lab" | "lab:admin"))
    })
}

/// Whether an upstream tool's own annotations declare it read-only and not
/// destructive. Absent annotations are not read-only: an unannotated tool may
/// write.
pub(crate) fn upstream_tool_is_read_only(tool: &rmcp::model::Tool) -> bool {
    tool.annotations.as_ref().is_some_and(|annotations| {
        annotations.read_only_hint == Some(true) && annotations.destructive_hint != Some(true)
    })
}

/// The read/execute ceiling for a raw upstream tool: a caller without an
/// execute scope (`lab`/`lab:admin`) may only list and call tools that declare
/// themselves read-only, the same rule `codemode_read` applies.
pub(crate) fn upstream_tool_allowed_for_scope(
    auth: Option<&AuthContext>,
    tool: &rmcp::model::Tool,
) -> bool {
    tool_execute_scope_allowed(auth) || upstream_tool_is_read_only(tool)
}

/// Returns `true` when the caller is allowed to read Code Mode resources.
///
/// Code Mode app resources require at least `lab:read`; executable Code Mode
/// calls require the stronger `lab` or `lab:admin`.
/// `None` auth means stdio transport — trusted by design (no per-request AuthContext).
pub(crate) fn code_mode_read_scope_allowed(auth: Option<&AuthContext>) -> bool {
    auth.is_none_or(|auth| {
        auth.scopes
            .iter()
            .any(|scope| matches!(scope.as_str(), "lab:read" | "lab" | "lab:admin"))
    })
}

/// Whether an absent `AuthContext` may be read as "trusted local stdio".
///
/// The stdio trust model treats a missing per-request auth context as a local
/// operator at a terminal. That inference is only sound on a transport that
/// *would* have carried auth for a remote caller. The in-process peer
/// (`mcp/in_process_peer.rs`) is served over `tokio::io::duplex`, which has no
/// HTTP layer, so `auth_context_from_extensions` finds no `Parts` and resolves
/// to `None` for **every** caller — including a remote, non-admin OAuth caller
/// who reached it through Code Mode. On that transport an absent context proves
/// nothing and must not be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AbsentAuth {
    /// No auth context means a local stdio caller. Applies to transports that
    /// inject one for every authenticated remote caller.
    TrustedLocal,
    /// No auth context proves nothing about the caller. Applies to the
    /// in-process peer, whose transport cannot carry auth at all.
    ///
    /// This is the *fallback* for that transport, not its normal path: the
    /// gateway propagates the real caller's authorization in `_meta`, and
    /// [`CallerAuthorization::Propagated`] carries it. Reaching `Untrusted` means the
    /// propagation was missing, so the request fails closed.
    Untrusted,
}

/// How a request's authorization was established, once transport is accounted
/// for.
///
/// Built by [`resolve_caller_authorization`] so every gate sees the same
/// resolution rather than each re-deriving it.
#[derive(Debug, Clone)]
pub(crate) enum CallerAuthorization<'a> {
    /// The request carried its own `AuthContext`.
    Direct(&'a AuthContext),
    /// No context, but the transport implies a trusted local operator.
    TrustedLocal,
    /// No context, but the gateway propagated the real caller across the
    /// in-process hop.
    Propagated(PropagatedCallerAuth),
    /// No context and nothing to stand in for one.
    Unknown,
}

impl CallerAuthorization<'_> {
    /// Whether this caller satisfies a read-scoped action.
    #[must_use]
    pub(crate) fn can_read(&self) -> bool {
        match self {
            Self::Direct(auth) => auth
                .scopes
                .iter()
                .any(|scope| matches!(scope.as_str(), "lab:read" | "lab" | "lab:admin")),
            Self::TrustedLocal => true,
            Self::Propagated(auth) => {
                auth.trusted_local
                    || auth
                        .scopes
                        .iter()
                        .any(|scope| matches!(scope.as_str(), "lab:read" | "lab" | "lab:admin"))
            }
            Self::Unknown => false,
        }
    }

    /// Whether this caller satisfies an admin-gated action.
    #[must_use]
    pub(crate) fn is_admin(&self) -> bool {
        match self {
            Self::Direct(auth) => auth.scopes.iter().any(|scope| scope == "lab:admin"),
            Self::TrustedLocal => true,
            Self::Propagated(auth) => auth.is_admin(),
            Self::Unknown => false,
        }
    }

    /// Whether this caller is a trusted local operator, which is what the
    /// credential-minting `setup` actions require.
    #[must_use]
    pub(crate) fn is_trusted_local(&self) -> bool {
        match self {
            Self::TrustedLocal => true,
            Self::Propagated(auth) => auth.trusted_local,
            Self::Direct(_) | Self::Unknown => false,
        }
    }
}

/// Read caller authorization propagated across the in-process peer hop.
///
/// Returns `None` unless the request carries the reserved `_meta` key. Callers
/// MUST only consult this on the in-process transport — see
/// `labby_runtime::caller_auth` for why that restriction is the whole basis for
/// trusting it.
pub(crate) fn propagated_caller_auth(
    meta: Option<&RequestMetaObject>,
) -> Option<PropagatedCallerAuth> {
    let value = meta?.get(CALLER_AUTH_META_KEY)?;
    serde_json::from_value(value.clone()).ok()
}

/// Resolve a request's authorization, accounting for transport and any
/// authorization the gateway propagated across the in-process hop.
///
/// `propagated` is read **only** when the transport cannot carry an
/// `AuthContext` of its own — see `labby_runtime::caller_auth` for why that
/// restriction is what makes trusting it sound.
pub(crate) fn resolve_caller_authorization(
    auth: Option<&AuthContext>,
    absent_auth: AbsentAuth,
    propagated: Option<PropagatedCallerAuth>,
) -> CallerAuthorization<'_> {
    if let Some(auth) = auth {
        // A real context always wins. Propagated facts never override or widen
        // an authorization the caller actually presented.
        return CallerAuthorization::Direct(auth);
    }
    match absent_auth {
        AbsentAuth::TrustedLocal => CallerAuthorization::TrustedLocal,
        AbsentAuth::Untrusted => match propagated {
            Some(propagated) => CallerAuthorization::Propagated(propagated),
            None => CallerAuthorization::Unknown,
        },
    }
}

pub(crate) fn tool_execute_builtin_action_allowed(
    entry: &crate::registry::RegisteredService,
    action: &str,
    caller: &CallerAuthorization<'_>,
) -> bool {
    let bare = action
        .strip_prefix(&format!("{}.", entry.name))
        .unwrap_or(action);
    if entry.name == "setup" && crate::dispatch::setup::LOCAL_ONLY_ACTIONS.contains(&bare) {
        // These mint credentials or ask the host to probe a caller-selected
        // URL, so they are for trusted local stdio only. A remote caller always
        // carries an AuthContext and is refused; a local operator reaching them
        // through Code Mode is honored, because the propagated facts say so.
        return caller.is_trusted_local();
    }
    if !builtin_action_requires_admin(entry, action) {
        return true;
    }
    // INTENTIONAL ASYMMETRY with the HTTP API gate (`api/services/gateway.rs`,
    // which uses `is_some_and` — absent auth = DENIED). Here absent auth is
    // allowed *only* on a transport where it genuinely implies local stdio.
    // Remote MCP-over-HTTP cannot reach here unauthenticated because
    // `cli/serve.rs` refuses to bind a non-loopback address without auth
    // configured, and the `/mcp` route carries the bearer/OAuth layer when auth
    // is configured. The in-process peer is the transport that broke that
    // inference, which is why `absent_auth` is a parameter rather than a
    // constant. Do NOT widen this without proving the new transport injects an
    // AuthContext for every authenticated caller.
    caller.is_admin()
}

pub(crate) fn builtin_action_requires_admin(
    entry: &crate::registry::RegisteredService,
    action: &str,
) -> bool {
    // Catalog-driven metadata is the single source of truth for every
    // registered service. Keeping an allow-list here caused newly registered
    // services (notably Doctor) to silently bypass their admin metadata.
    let service_prefix = format!("{}.", entry.name);
    let bare = action.strip_prefix(&service_prefix).unwrap_or(action);
    if bare == "help" || bare == "schema" {
        return false;
    }
    let lookup = if entry.actions.iter().any(|spec| spec.name == action) {
        action
    } else {
        bare
    };
    entry
        .actions
        .iter()
        .find(|spec| spec.name == lookup)
        .map(|spec| spec.requires_admin)
        // Unknown actions fail closed. Dispatch will still return its normal
        // unknown-action envelope after an administrator reaches it.
        .unwrap_or(true)
}

#[cfg(test)]
mod tests;
