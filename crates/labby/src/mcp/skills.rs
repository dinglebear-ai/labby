//! Native MCP adapter for Agent Skills (SEP-2640).
//!
//! Canonical list/get/read semantics live in crate::skills::facade. This module
//! owns only MCP authorization, JSON-RPC shapes, request-context projection,
//! and native extension observability.

pub(crate) use crate::skills::is_skill_uri;
use std::future::Future;
use std::time::Instant;

use labby_runtime::error::ToolError;
use labby_runtime::skills::wire::{
    CACHE_SCOPE_PRIVATE, SKILLS_GET_METHOD, SKILLS_LIST_METHOD, SkillsGetParams, SkillsGetResult,
    SkillsListParams, SkillsListResult,
};
use rmcp::RoleServer;
use rmcp::model::{CustomRequest, CustomResult, ErrorData};
use rmcp::service::RequestContext;

#[cfg(feature = "gateway")]
use crate::mcp::context::AbsentAuth;
#[cfg(feature = "gateway")]
use crate::mcp::context::oauth_upstream_subject_for_request;
use crate::mcp::context::{auth_context_from_extensions, code_mode_read_scope_allowed};
use crate::mcp::server::LabMcpServer;
use crate::skills::aggregate::ToolAccess;
#[cfg(test)]
use crate::skills::facade::list_visible_skills;
use crate::skills::facade::{
    SkillCallerScope, SkillRegistryContext, get_visible_skill, list_visible_skills_page,
};

/// Adapt the shared operation's wire DTO without narrowing future cache hints
/// into a decoding failure or allowing a broader cache than the source permits.
pub(super) fn native_skills_result<T: serde::de::DeserializeOwned>(
    result: CustomResult,
) -> Result<T, ErrorData> {
    let mut value = result.0;
    if value
        .get("cacheScope")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|scope| !matches!(scope, "public" | "private"))
    {
        value["cacheScope"] = serde_json::Value::String(CACHE_SCOPE_PRIVATE.to_owned());
    }
    serde_json::from_value(value)
        .map_err(|error| ErrorData::internal_error(error.to_string(), None))
}

#[cfg(test)]
mod native_wire_tests;

#[cfg(feature = "gateway")]
fn skill_oauth_subject<'a>(
    auth: Option<&labby_auth::auth_context::AuthContext>,
    request_subject: Option<&'a str>,
    absent_auth: AbsentAuth,
) -> Option<std::borrow::Cow<'a, str>> {
    if auth.is_none() && absent_auth == AbsentAuth::Untrusted {
        return None;
    }
    oauth_upstream_subject_for_request(auth, request_subject)
}

fn optional_header_str<'a>(
    headers: &'a axum::http::HeaderMap,
    name: &'static str,
) -> Result<Option<&'a str>, ToolError> {
    headers
        .get(name)
        .map(|value| {
            value.to_str().map_err(|_| ToolError::InvalidParam {
                message: "Skill Library request header is invalid".to_owned(),
                param: name.to_owned(),
            })
        })
        .transpose()
}

fn validate_skills_list_params(request: &CustomRequest) -> Result<(), ErrorData> {
    request
        .params_as::<SkillsListParams>()
        .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn dispatch_at_in_process_boundary(
    registry: &SkillRegistryContext,
    action: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ToolError> {
    crate::dispatch::skills::dispatch_with_context(registry, action, params).await
}

#[cfg(all(test, feature = "skills"))]
fn parse_public_import_params(
    params: serde_json::Value,
) -> Result<crate::dispatch::skill_library::params::ImportParams, ToolError> {
    serde_json::from_value(params).map_err(|_| ToolError::InvalidParam {
        message: "Skill Library import parameters are invalid".to_owned(),
        param: "params".to_owned(),
    })
}

#[cfg(all(test, feature = "skills"))]
async fn dispatch_public_import<F, Fut>(
    params: serde_json::Value,
    execute: F,
) -> Result<serde_json::Value, ToolError>
where
    F: FnOnce(crate::dispatch::skill_library::params::ImportParams) -> Fut,
    Fut: Future<Output = Result<serde_json::Value, ToolError>>,
{
    execute(parse_public_import_params(params)?).await
}

impl LabMcpServer {
    fn product_credential_bound_for_skills(
        &self,
        parts: &axum::http::request::Parts,
        project_id: &str,
    ) -> bool {
        let Some(identity) = parts.extensions.get::<labby_auth::VerifiedIdentity>() else {
            return false;
        };
        if identity.authenticator() != labby_auth::Authenticator::ProductCredential {
            return false;
        }
        let source = parts
            .extensions
            .get::<labby_primitives::product_credential::ProductCredentialGrant>();
        let bound = parts
            .extensions
            .get::<labby_primitives::product_credential::BoundAccessGrant>();
        source.zip(bound).is_some_and(|(source, bound)| {
            crate::dispatch::skill_library::auth::product_grants_are_route_bound(source, bound)
                && bound.project_id == project_id
                && self.route_scope.matches_product_route(&bound.route_id)
                && self.route_scope.allows_service("skills")
                && self.route_scope.exposes_skills()
        })
    }

    pub(crate) async fn artifact_access_for_request(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<crate::skills::facade::ArtifactAccessSnapshot>, ToolError> {
        let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
            return Ok(None);
        };
        let (Some(identity), Some(auth), Some(project_header)) = (
            parts.extensions.get::<labby_auth::VerifiedIdentity>(),
            parts
                .extensions
                .get::<labby_auth::auth_context::AuthContext>(),
            parts.headers.get("x-labby-project-id"),
        ) else {
            return Ok(None);
        };
        let project_id = project_header
            .to_str()
            .map_err(|_| ToolError::InvalidParam {
                message: "Skill Library project context is invalid".to_owned(),
                param: "x-labby-project-id".to_owned(),
            })?;
        let transport = if self.product_credential_bound_for_skills(parts, project_id) {
            crate::dispatch::skill_library::auth::SkillLibraryTransport::product_bearer(
                crate::dispatch::skill_library::auth::SkillLibrarySurface::Mcp,
            )
        } else {
            crate::dispatch::skill_library::auth::SkillLibraryTransport::bearer(
                crate::dispatch::skill_library::auth::SkillLibrarySurface::Mcp,
                true,
            )
        };
        // Native reads are held to a Team-bound route's Team as well.
        let selected_team_id = bound_skill_library_context(
            None,
            self.route_scope.bound_team_id(),
            project_id,
            optional_header_str(&parts.headers, "x-labby-team-id")?,
        )?;
        let caller = crate::dispatch::skill_library::auth::SkillLibraryCaller::new(
            identity.clone(),
            auth.scopes.clone(),
            transport,
        )
        .with_selected_team_id(selected_team_id.clone());
        // A client request ID is useful context, but it must not become the audit
        // deduplication key. Mint a fresh server correlation for every native read so
        // repeated reads by the same actor always produce distinct audit events.
        let _client_request_id = optional_header_str(&parts.headers, "x-request-id")?;
        let correlation =
            crate::dispatch::skill_library::audit::SkillLibraryCorrelationId::server("mcp-skills");
        let decision = crate::dispatch::skill_library::auth::authorize_at_boundary(
            &self.access_runtime,
            caller,
            project_id,
            crate::dispatch::skill_library::auth::SkillLibraryAction::List,
            &crate::dispatch::skill_library::audit::CanonicalArtifactId::parse("library").map_err(
                |_| ToolError::Sdk {
                    sdk_kind: "internal_error".to_owned(),
                    message: "Skill Library authorization request is invalid".to_owned(),
                },
            )?,
            crate::dispatch::skill_library::auth::SkillLibraryTarget::SharedActive,
            &correlation,
        )
        .await
        .map_err(|error| {
            crate::dispatch::skill_library::map_dispatch_error(
                crate::dispatch::skill_library::dispatch::SkillLibraryDispatchError::Authorization(
                    error,
                ),
            )
        })?;
        Ok(Some(decision.artifact_access_snapshot()))
    }

    #[cfg(feature = "skills")]
    async fn dispatch_skill_library_management(
        &self,
        context: &RequestContext<RoleServer>,
        action: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ToolError> {
        if matches!(action, "help" | "schema") {
            return crate::dispatch::artifacts::dispatch(action, params).await;
        }
        let parts = context
            .extensions
            .get::<axum::http::request::Parts>()
            .ok_or_else(|| ToolError::Forbidden {
                message: "Skill Library requires an authenticated transport context".to_owned(),
                required_scopes: Vec::new(),
            })?;
        let boundary = super::call_tool::skill_library_callback_boundary(parts)?;
        let project_id =
            optional_header_str(&parts.headers, "x-labby-project-id")?.ok_or_else(|| {
                ToolError::Forbidden {
                    message: "Skill Library project context is required".to_owned(),
                    required_scopes: Vec::new(),
                }
            })?;
        #[cfg(feature = "gateway")]
        let bound_project = match crate::mcp::bound_access::project_execution_binding(
            &context.extensions,
            std::time::SystemTime::now(),
        ) {
            crate::mcp::bound_access::ProjectExecutionBinding::Bound { transport, .. } => {
                Some(transport.core().route().project_id().to_owned())
            }
            _ => None,
        };
        #[cfg(not(feature = "gateway"))]
        let bound_project: Option<String> = None;
        let product_credential_bound = self.product_credential_bound_for_skills(parts, project_id);
        let request_id = optional_header_str(&parts.headers, "x-request-id")?;
        let correlation = super::call_tool::skill_library_callback_correlation(request_id)?;
        let transport = if boundary.product_credential_bound && product_credential_bound {
            crate::dispatch::skill_library::auth::SkillLibraryTransport::product_app_callback()
        } else {
            crate::dispatch::skill_library::auth::SkillLibraryTransport::app_callback(true, true)
        };
        // A Project-bound route acts only in its own Project and Team: the
        // headers may restate them but never redirect the call elsewhere.
        let selected_team_id = bound_skill_library_context(
            bound_project.as_deref(),
            self.route_scope.bound_team_id(),
            project_id,
            optional_header_str(&parts.headers, "x-labby-team-id")?,
        )?;
        let caller = crate::dispatch::skill_library::auth::SkillLibraryCaller::new(
            boundary.identity.clone(),
            boundary.scopes.clone(),
            transport,
        )
        .with_selected_team_id(selected_team_id.clone());
        let service =
            crate::dispatch::skill_library::process_service().ok_or_else(|| ToolError::Sdk {
                sdk_kind: "service_unavailable".to_owned(),
                message: "Skill Library is unavailable".to_owned(),
            })?;
        crate::dispatch::skill_library::surface::dispatch_authorized_action(
            &service,
            crate::dispatch::skill_library::process_imports(),
            &self.access_runtime,
            caller,
            project_id,
            action,
            params,
            &correlation,
        )
        .await
    }

    /// Project MCP route/auth state into the transport-neutral Skills context.
    pub(crate) async fn skill_registry_context(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<SkillRegistryContext, ToolError> {
        #[cfg(feature = "gateway")]
        {
            let Some(manager) = self.gateway_manager.as_ref() else {
                return Ok(SkillRegistryContext::first_party_only()
                    .with_only_skills(self.route_scope.only_skills().cloned()));
            };
            let access = if manager.code_mode_enabled().await {
                ToolAccess::CodeModeOnly
            } else {
                ToolAccess::Direct
            };
            let auth = auth_context_from_extensions(&context.extensions);
            let absent_auth = self.absent_auth_trust();
            // A team binding must not turn an untrusted in-process request with
            // no propagated identity into an authorized Skills caller.
            let subject = if auth.is_none() && absent_auth == AbsentAuth::Untrusted {
                None
            } else {
                self.route_oauth_subject(skill_oauth_subject(
                    auth,
                    self.request_subject(context),
                    absent_auth,
                ))
                .map(std::borrow::Cow::into_owned)
            };
            let scope = match self.route_scope.allowed_upstreams() {
                None => SkillCallerScope::root(subject, access),
                Some(allowed) => {
                    SkillCallerScope::restricted(allowed.iter().cloned(), subject, access)
                }
            };
            let registry =
                SkillRegistryContext::with_manager(std::sync::Arc::clone(manager), scope)
                    .with_only_skills(self.route_scope.only_skills().cloned());
            return Ok(match self.artifact_access_for_request(context).await? {
                Some(access) => registry.with_artifact_access(access),
                None => registry,
            });
        }

        #[cfg(not(feature = "gateway"))]
        {
            let registry = SkillRegistryContext::first_party_only()
                .with_only_skills(self.route_scope.only_skills().cloned());
            Ok(match self.artifact_access_for_request(context).await? {
                Some(access) => registry.with_artifact_access(access),
                None => registry,
            })
        }
    }

    /// Dispatch the Artifact Library tool behind a heap boundary.
    ///
    /// `call_tool_impl` is already a large async state machine. Returning an
    /// erased boxed future here prevents the concrete Skills list/get/read
    /// future from inflating that parent stack frame while preserving the same
    /// caller-scoped registry and authorization semantics.
    pub(crate) fn dispatch_artifact_tool_boxed<'a>(
        &'a self,
        context: &'a RequestContext<RoleServer>,
        action: &'a str,
        params: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<serde_json::Value, ToolError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.dispatch_skill_library_management(context, action, params)
                .await
        })
    }

    /// Answer native Skills extension list/get requests.
    pub(crate) async fn handle_skills_request(
        &self,
        request: &CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let start = Instant::now();
        let action = if request.method == SKILLS_GET_METHOD {
            "skills.get"
        } else {
            "skills.list"
        };
        let subject_log = self.request_subject_log_tag(context);
        // Attribute the facade's skill usage rows to this caller, like
        // read_resource and call_tool.
        let outcome = labby_runtime::usage_actor::scope_attributed(
            self.request_usage_attribution(context),
            self.dispatch_skills_request(request, context),
        )
        .await;

        match &outcome {
            Ok(_) => tracing::info!(
                surface = "mcp",
                service = "labby",
                action,
                subject = %subject_log,
                elapsed_ms = start.elapsed().as_millis(),
                "dispatch finish"
            ),
            Err(error) => tracing::warn!(
                surface = "mcp",
                service = "labby",
                action,
                subject = %subject_log,
                elapsed_ms = start.elapsed().as_millis(),
                kind = error.data.as_ref().and_then(|data| data.get("kind")).and_then(serde_json::Value::as_str).unwrap_or(match error.code {
                    rmcp::model::ErrorCode::INVALID_PARAMS => "invalid_param",
                    rmcp::model::ErrorCode::INVALID_REQUEST => "invalid_request",
                    _ => "internal_error",
                }),
                rpc_code = error.code.0,
                "dispatch error"
            ),
        }
        outcome
    }

    async fn dispatch_skills_request(
        &self,
        request: &CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let auth = auth_context_from_extensions(&context.extensions);
        if !code_mode_read_scope_allowed(auth) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode::INVALID_REQUEST,
                "reading skills requires the lab:read scope".to_string(),
                None,
            ));
        }
        if request.method == SKILLS_LIST_METHOD {
            validate_skills_list_params(request)?;
        }
        if !self.route_scope.exposes_skills() {
            if request.method == SKILLS_GET_METHOD {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode::INVALID_REQUEST,
                    "Agent Skills are disabled by this loadout; ask the operator to enable Skills and Resources for this loadout".to_string(),
                    None,
                ));
            }
            tracing::info!(
                surface = "mcp",
                service = "labby",
                action = "skills.list",
                route_scope = %self.route_scope.label(),
                "Skills catalog hidden by loadout"
            );
            return serde_json::to_value(SkillsListResult {
                result_type: Default::default(),
                skills: Vec::new(),
                next_cursor: None,
                ttl_ms: Some(0),
                cache_scope: Some(CACHE_SCOPE_PRIVATE.to_string()),
                meta: None,
            })
            .map(CustomResult::new)
            .map_err(|error| ErrorData::internal_error(error.to_string(), None));
        }

        #[allow(unused_mut, reason = "only a gateway answers linked Labbys")]
        let mut registry = self
            .skill_registry_context(context)
            .await
            .map_err(skill_read_error)?;
        // A linked Labby that waits for this list is not asked for its own.
        #[cfg(feature = "gateway")]
        {
            let via = labby_gateway::upstream::pool::linked_wire::marked_via(Some(&context.meta));
            if !via.is_empty()
                && let Some(pool) = self.current_upstream_pool().await
            {
                // The registry keeps to the route: a listed skill can be of a
                // server whose tools the route does not have.
                let (mut names, links) = pool.split_links(None, &via).await;
                names.extend(links);
                registry = registry.asking_only(&names);
            }
        }
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            method = %request.method,
            skill_generation = registry.generation_id(),
            skill_generation_digest = registry.generation_digest(),
            "captured Skill generation"
        );
        let mut result = dispatch_native_with_registry(request, &registry).await?;
        if self.route_runtime.hide_bundled_skills && request.method == SKILLS_LIST_METHOD {
            hide_bundled_skills(&mut result.0);
        }
        Ok(result)
    }
}

/// Drop Labby's bundled skills from a `skills/list` page. The client already
/// has them installed locally; `skills/get` and `resources/read` still serve
/// them by URI.
fn hide_bundled_skills(result: &mut serde_json::Value) {
    if let Some(skills) = result
        .get_mut("skills")
        .and_then(serde_json::Value::as_array_mut)
    {
        skills.retain(|skill| {
            !skill
                .get("uri")
                .and_then(serde_json::Value::as_str)
                .is_some_and(crate::skills::is_bundled_skill_uri)
        });
    }
}

async fn dispatch_native_with_registry(
    request: &CustomRequest,
    registry: &SkillRegistryContext,
) -> Result<CustomResult, ErrorData> {
    if request.method == SKILLS_GET_METHOD {
        let params = request
            .params_as::<SkillsGetParams>()
            .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?
            .ok_or_else(|| ErrorData::invalid_params("skills/get requires uri", None))?;
        let entry = get_visible_skill(registry, &params.uri)
            .await
            .map_err(skill_read_error)?
            .ok_or_else(|| {
                ErrorData::invalid_params(
                    format!("'{}' is not a skill this server serves", params.uri),
                    None,
                )
            })?;
        let result = SkillsGetResult {
            result_type: Default::default(),
            skill: entry,
            ttl_ms: Some(0),
            cache_scope: Some(CACHE_SCOPE_PRIVATE.to_string()),
        };
        return serde_json::to_value(result)
            .map(CustomResult::new)
            .map_err(|error| ErrorData::internal_error(error.to_string(), None));
    }

    validate_skills_list_params(request)?;

    let params = request
        .params_as::<SkillsListParams>()
        .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?
        .unwrap_or_default();
    let result = list_visible_skills_page(registry, params.cursor.as_deref())
        .await
        .map_err(skill_read_error)?;
    serde_json::to_value(result)
        .map(CustomResult::new)
        .map_err(|error| ErrorData::internal_error(error.to_string(), None))
}

/// Preserve native resources/read wire semantics while the canonical reader
/// returns the shared ToolError contract.
pub(crate) fn skill_read_error(error: ToolError) -> ErrorData {
    // SEP-2640 reserves JSON-RPC -32602 for malformed parameters and the
    // definitive "not a skill this server serves" case. Runtime, authorization,
    // integrity, and upstream failures must not masquerade as absence. Keep the
    // public message stable and put the redacted structured ToolError in data.
    let kind = error.kind();
    let data = serde_json::to_value(&error).ok();
    if kind == "invalid_param" {
        return ErrorData::invalid_params("Invalid skill request", data);
    }
    if kind == "invalid_cursor" {
        return ErrorData::invalid_params("Skill listing cursor is invalid or stale", data);
    }
    if kind == "not_found" {
        return ErrorData::invalid_params("Unknown skill resource", None);
    }
    let message = match kind {
        labby_runtime::skills::KIND_SKILL_DIGEST_MISMATCH => {
            "Skill content failed integrity verification"
        }
        labby_runtime::skills::KIND_SKILL_MANIFEST_STALE => "Skill manifest is stale",
        "forbidden" => "Skill read is not authorized",
        "runtime_unavailable" | "service_unavailable" => "Skill provider is unavailable",
        _ => "Skill read failed",
    };
    ErrorData::internal_error(message, data)
}

#[cfg(test)]
mod serve_tests;

/// Resolve the Team a Skill Library management call acts in, holding it to the
/// route: on a Project-bound route the requested Project must be the route's
/// own, and on a Team-bound route the Team is the route's Team. Headers may
/// restate either but never redirect the call elsewhere.
fn bound_skill_library_context(
    bound_project: Option<&str>,
    bound_team: Option<&str>,
    project_id: &str,
    header_team: Option<&str>,
) -> Result<Option<String>, ToolError> {
    let forbidden = |message: &str| ToolError::Forbidden {
        message: message.to_owned(),
        required_scopes: Vec::new(),
    };
    if bound_project.is_some_and(|bound| bound != project_id) {
        return Err(forbidden(
            "Skill Library project context does not match this route's Project",
        ));
    }
    match (bound_team, header_team) {
        (Some(bound), Some(requested)) if bound != requested => Err(forbidden(
            "Skill Library Team context does not match this route's Team",
        )),
        (Some(bound), _) => Ok(Some(bound.to_owned())),
        (None, requested) => Ok(requested.map(str::to_owned)),
    }
}

#[cfg(test)]
mod bound_context_tests;
