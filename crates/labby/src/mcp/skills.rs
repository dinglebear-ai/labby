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
mod native_wire_tests {
    use super::*;

    #[test]
    fn native_conversion_keeps_metadata_and_uses_a_private_scope_for_future_hints() {
        for scope in [None, Some("public"), Some("private"), Some("future-scope")] {
            let mut value = serde_json::json!({"resultType":"complete","skills":[],"nextCursor":"page-2","ttlMs":42,"_meta":{"preserved":true}});
            if let Some(scope) = scope {
                value["cacheScope"] = serde_json::json!(scope);
            }
            let converted: rmcp::model::ListSkillsResult =
                native_skills_result(CustomResult::new(value)).unwrap();
            let converted = serde_json::to_value(converted).unwrap();
            assert_eq!(converted["_meta"]["preserved"], true);
            assert_eq!(converted["nextCursor"], "page-2");
            assert_eq!(converted["ttlMs"], 42);
            match scope {
                None => assert!(converted.get("cacheScope").is_none()),
                Some("public") => assert_eq!(converted["cacheScope"], "public"),
                _ => assert_eq!(converted["cacheScope"], "private"),
            }
        }
    }

    #[test]
    fn hiding_bundled_skills_keeps_operator_and_upstream_skills() {
        let mut page = serde_json::json!({"skills":[
            {"uri":"skill://labby/using-labby/SKILL.md"},
            {"uri":"skill://labby/using-snippets/SKILL.md"},
            {"uri":"skill://labby/using-codemode/SKILL.md"},
            {"uri":"skill://labby/operator-notes/SKILL.md"},
            {"uri":"skill://depot/skill/acme/using-labby/SKILL.md"}
        ]});
        hide_bundled_skills(&mut page);
        let uris: Vec<&str> = page["skills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|skill| skill["uri"].as_str().unwrap())
            .collect();
        assert_eq!(
            uris,
            [
                "skill://labby/operator-notes/SKILL.md",
                "skill://depot/skill/acme/using-labby/SKILL.md"
            ]
        );
        assert!(!crate::skills::is_bundled_skill_uri(
            "skill://labby/using-labby/references/operator-cli.md"
        ));
    }
}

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
                return Ok(SkillRegistryContext::first_party_only());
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
                SkillRegistryContext::with_manager(std::sync::Arc::clone(manager), scope);
            return Ok(match self.artifact_access_for_request(context).await? {
                Some(access) => registry.with_artifact_access(access),
                None => registry,
            });
        }

        #[cfg(not(feature = "gateway"))]
        {
            let registry = SkillRegistryContext::first_party_only();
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

        let registry = self
            .skill_registry_context(context)
            .await
            .map_err(skill_read_error)?;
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
mod serve_tests {
    use super::*;

    #[cfg(feature = "gateway")]
    #[test]
    fn skills_oauth_subject_respects_transport_and_verified_scope() {
        let auth = |scopes: &[&str]| labby_auth::auth_context::AuthContext {
            sub: "reader".to_owned(),
            actor_key: None,
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            issuer: "test".to_owned(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let shared = crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
        assert_eq!(
            skill_oauth_subject(None, None, AbsentAuth::TrustedLocal).as_deref(),
            Some(shared)
        );
        assert_eq!(
            skill_oauth_subject(None, None, AbsentAuth::Untrusted),
            None,
            "an in-process peer without propagated auth cannot inherit shared credentials"
        );
        assert_eq!(
            skill_oauth_subject(
                Some(&auth(&["lab:admin"])),
                Some("admin"),
                AbsentAuth::Untrusted
            )
            .as_deref(),
            Some(shared)
        );
        assert_eq!(
            skill_oauth_subject(
                Some(&auth(&["lab:read"])),
                Some("reader"),
                AbsentAuth::Untrusted
            )
            .as_deref(),
            Some("reader")
        );
        assert_eq!(
            skill_oauth_subject(Some(&auth(&["lab:read"])), None, AbsentAuth::Untrusted),
            None
        );
    }

    #[test]
    fn skill_cursor_error_matches_other_list_error_classification() {
        let mapped = skill_read_error(ToolError::Sdk {
            sdk_kind: "invalid_cursor".into(),
            message: "skills/list cursor is invalid or stale".into(),
        });
        assert_eq!(mapped.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert_eq!(mapped.message, "Skill listing cursor is invalid or stale");
        let data = mapped.data.unwrap();
        let ordinary = crate::mcp::pagination::invalid_cursor("cursor is malformed")
            .data
            .unwrap();
        for field in ["kind", "origin", "recovery", "side_effects"] {
            assert_eq!(data[field], ordinary[field], "{field}");
        }
    }

    #[test]
    fn skill_read_error_reserves_invalid_params_for_malformed_requests() {
        let malformed = skill_read_error(ToolError::InvalidParam {
            message: "bad uri".into(),
            param: "uri".into(),
        });
        assert_eq!(malformed.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert_eq!(malformed.message, "Invalid skill request");

        let missing = skill_read_error(ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: "unavailable file".into(),
        });
        assert_eq!(missing.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(missing.data.is_none());

        for transient in [
            ToolError::Sdk {
                sdk_kind: "runtime_unavailable".into(),
                message: "connect 10.0.0.7:8443 refused".into(),
            },
            ToolError::Sdk {
                sdk_kind: "timeout".into(),
                message: "upstream timed out".into(),
            },
            ToolError::Sdk {
                sdk_kind: "service_unavailable".into(),
                message: "provider unavailable".into(),
            },
        ] {
            let kind = transient.kind().to_owned();
            let mapped = skill_read_error(transient);
            assert_ne!(
                mapped.code,
                rmcp::model::ErrorCode::INVALID_PARAMS,
                "{kind}"
            );
            assert!(!mapped.message.contains("10.0.0.7"));
            let data = mapped.data.expect("structured error data");
            assert_eq!(data["kind"], kind);
        }
    }

    #[tokio::test]
    async fn mcp_import_rejects_acquisition_bytes_and_routes_exact_selector() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = AtomicUsize::new(0);
        let raw = serde_json::json!({
            "acquisition": { "interchange": {}, "files": [] },
            "expected_library_version": 0,
            "idempotency_key": "raw-bytes"
        });
        assert!(
            dispatch_public_import(raw, |_| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::Value::Null)
            })
            .await
            .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let selector = serde_json::json!({
            "source": {
                "kind": "repository",
                "connection_id": "configured-repo",
                "artifact_id": "artifact",
                "revision_id": format!("sha256:{}", "0".repeat(64))
            },
            "expected_library_version": 0,
            "idempotency_key": "selector"
        });
        let result = dispatch_public_import(selector, |params| async {
            calls.fetch_add(1, Ordering::SeqCst);
            let crate::dispatch::skill_library::params::SourceSelector::Repository {
                connection_id,
                artifact_id,
                revision_id,
            } = params.source;
            assert_eq!(connection_id, "configured-repo");
            assert_eq!(artifact_id, "artifact");
            assert_eq!(revision_id, format!("sha256:{}", "0".repeat(64)));
            Ok(serde_json::json!({"outcome": "committed"}))
        })
        .await
        .unwrap();
        assert_eq!(result["outcome"], "committed");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn malformed_skill_library_headers_are_not_treated_as_missing() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "x-labby-project-id",
            axum::http::HeaderValue::from_bytes(b"\xff").unwrap(),
        );
        headers.insert(
            "x-request-id",
            axum::http::HeaderValue::from_bytes(b"\xfe").unwrap(),
        );

        let project_error = optional_header_str(&headers, "x-labby-project-id").unwrap_err();
        assert_eq!(project_error.kind(), "invalid_param");
        assert_eq!(project_error.extra_fields()["param"], "x-labby-project-id");
        let request_error = optional_header_str(&headers, "x-request-id").unwrap_err();
        assert_eq!(request_error.kind(), "invalid_param");
        assert_eq!(request_error.extra_fields()["param"], "x-request-id");
    }

    fn write_native_skill(root: &std::path::Path, version: &str) {
        let dir = root.join("native-race");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: native-race\ndescription: {version}\n---\n\n{version}\n"),
        )
        .unwrap();
        std::fs::write(dir.join("notes.md"), format!("support-{version}\n")).unwrap();
    }

    #[tokio::test]
    async fn native_list_and_get_are_pinned_during_refresh() {
        use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
        use labby_runtime::skills::wire::SKILLS_LIST_METHOD;

        let temp = tempfile::tempdir().unwrap();
        write_native_skill(temp.path(), "old");
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let pinned = SkillRegistryContext::from_generation(manager.generation());
        write_native_skill(temp.path(), "new");
        manager.refresh(None).unwrap();

        let listed =
            dispatch_native_with_registry(&CustomRequest::new(SKILLS_LIST_METHOD, None), &pinned)
                .await
                .unwrap();
        let listing: SkillsListResult = serde_json::from_value(listed.0).unwrap();
        let entry = listing
            .skills
            .iter()
            .find(|entry| entry.uri == "skill://labby/native-race/SKILL.md")
            .unwrap();
        assert_eq!(entry.frontmatter["description"], "old");

        let invalid_cursor = dispatch_native_with_registry(
            &CustomRequest::new(
                SKILLS_LIST_METHOD,
                Some(serde_json::json!({ "cursor": "not-issued-by-labby" })),
            ),
            &pinned,
        )
        .await
        .unwrap_err();
        assert_eq!(invalid_cursor.code, rmcp::model::ErrorCode::INVALID_PARAMS);

        let got = dispatch_native_with_registry(
            &CustomRequest::new(
                SKILLS_GET_METHOD,
                Some(serde_json::json!({ "uri": entry.uri })),
            ),
            &pinned,
        )
        .await
        .unwrap();
        assert_eq!(got.0["ttlMs"], 0);
        assert_eq!(got.0["cacheScope"], CACHE_SCOPE_PRIVATE);
        let result: SkillsGetResult = serde_json::from_value(got.0).unwrap();
        let resource = result
            .skill
            .resources
            .as_ref()
            .unwrap()
            .iter()
            .find(|resource| resource.uri.ends_with("/notes.md"))
            .unwrap();
        let file = crate::skills::facade::read_visible_skill_file(&pinned, &resource.uri)
            .await
            .unwrap();
        assert_eq!(resource.digest, file.digest);
        assert!(
            labby_runtime::skills::parse_digest(&resource.digest)
                .unwrap()
                .matches(file.text().unwrap().as_bytes())
        );
        let resource_file = crate::mcp::handlers_resources::read_skill_resource_with_registry(
            &pinned,
            &resource.uri,
        )
        .await
        .unwrap();
        assert_eq!(resource_file.digest, resource.digest);
        assert_eq!(resource_file.text(), file.text());
        assert_eq!(resource_file.text(), Some("support-old\n"));

        let current = SkillRegistryContext::from_generation(manager.generation());
        let current_file = crate::mcp::handlers_resources::read_skill_resource_with_registry(
            &current,
            &resource.uri,
        )
        .await
        .unwrap();
        assert_eq!(current_file.text(), Some("support-new\n"));
        assert_ne!(current_file.digest, resource_file.digest);
    }

    #[tokio::test]
    async fn only_a_cursor_from_the_same_current_listing_is_accepted() {
        use crate::skills::directory::{DirectoryPage, DirectoryParams, directory_page};
        use crate::skills::facade::first_party_skill_listing;
        use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};

        let temp = tempfile::tempdir().unwrap();
        write_native_skill(temp.path(), "old");
        for index in 0..140 {
            let name = format!("page-{index:03}");
            let dir = temp.path().join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Fixture\n---\n\nRead only.\n"),
            )
            .unwrap();
            std::fs::write(
                temp.path().join(format!("native-race/file-{index:03}.md")),
                "Read only.\n",
            )
            .unwrap();
        }
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let current = SkillRegistryContext::from_generation(manager.generation());
        let list = async |registry: &SkillRegistryContext, cursor: Option<&str>| {
            dispatch_native_with_registry(
                &CustomRequest::new(
                    SKILLS_LIST_METHOD,
                    Some(serde_json::json!({ "cursor": cursor })),
                ),
                registry,
            )
            .await
            .map(|result| serde_json::from_value::<SkillsListResult>(result.0).unwrap())
        };
        let directory = |registry: &SkillRegistryContext,
                         uri: &str,
                         cursor: Option<&str>|
         -> Result<DirectoryPage, ErrorData> {
            let params = DirectoryParams {
                uri: uri.to_owned(),
                cursor: cursor.map(str::to_owned),
            };
            directory_page(
                &first_party_skill_listing(registry),
                &params,
                &registry.catalog_visibility_key(),
            )
            .map_err(skill_read_error)
        };
        let folder = "skill://labby/native-race";
        let list_cursor = list(&current, None).await.unwrap().next_cursor.unwrap();
        let directory_cursor = directory(&current, folder, None)
            .unwrap()
            .next_cursor
            .unwrap();
        list(&current, Some(&list_cursor)).await.unwrap();
        directory(&current, folder, Some(&directory_cursor)).unwrap();

        let foreign = [
            String::new(),
            " ".to_owned(),
            ":".to_owned(),
            "0".to_owned(),
            "v1:100:0000000000000001".to_owned(),
            "\u{0}\u{1F9EA}:\n".to_owned(),
            "x".repeat(1 << 20),
            format!("{list_cursor} "),
            format!("{list_cursor}:128"),
            format!("{}:-128", list_cursor.rsplit_once(':').unwrap().0),
            format!("{}:{}0", list_cursor.rsplit_once(':').unwrap().0, u64::MAX),
        ];
        let mut rejected = Vec::new();
        for cursor in foreign.iter().chain([&directory_cursor]) {
            rejected.push((list(&current, Some(cursor)).await.err(), cursor));
        }
        for cursor in foreign.iter().chain([&list_cursor]) {
            rejected.push((directory(&current, folder, Some(cursor)).err(), cursor));
        }
        rejected.push((
            directory(
                &current,
                "skill://labby/using-labby",
                Some(&directory_cursor),
            )
            .err(),
            &directory_cursor,
        ));

        write_native_skill(temp.path(), "new");
        manager.refresh(None).unwrap();
        let refreshed = SkillRegistryContext::from_generation(manager.generation());
        rejected.push((
            list(&refreshed, Some(&list_cursor)).await.err(),
            &list_cursor,
        ));
        rejected.push((
            directory(&refreshed, folder, Some(&directory_cursor)).err(),
            &directory_cursor,
        ));
        for (error, cursor) in rejected {
            let cursor = cursor.chars().take(200).collect::<String>();
            let error = error.unwrap_or_else(|| panic!("accepted {cursor:?}"));
            assert_eq!(
                error.code,
                rmcp::model::ErrorCode::INVALID_PARAMS,
                "{cursor:?}"
            );
            let data = error.data.unwrap();
            assert_eq!(data["kind"], "invalid_cursor", "{cursor:?}");
            assert_eq!(data["recovery"]["action"], "rediscover", "{cursor:?}");
            assert!(!data.to_string().contains("xxx"), "cursor echoed back");
        }
        // The snapshot the cursors came from still serves them.
        list(&current, Some(&list_cursor)).await.unwrap();
        directory(&current, folder, Some(&directory_cursor)).unwrap();
    }

    #[test]
    fn native_only_capability_advertises_directory_read() {
        let extensions = crate::mcp::server::mcp_extensions_for_test();
        let declared = extensions
            .get(labby_runtime::skills::wire::SKILLS_EXTENSION_KEY)
            .expect("skills extension is advertised when the feature is on");
        assert_eq!(
            declared.get("directoryRead"),
            Some(&serde_json::Value::Bool(true))
        );
    }

    #[tokio::test]
    async fn first_party_get_rejects_a_supporting_file_uri() {
        let uri = "skill://labby/using-snippets/README.md";
        let registry = SkillRegistryContext::first_party_only();
        assert!(get_visible_skill(&registry, uri).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn every_first_party_manifest_file_verifies_against_served_bytes() {
        let registry = SkillRegistryContext::first_party_only();
        let listing = list_visible_skills(&registry).await;
        assert_ne!(
            listing.skills,
            Vec::<labby_runtime::skills::wire::SkillEntry>::new()
        );
        for entry in &listing.skills {
            for resource in entry.resources.as_ref().expect("manifest") {
                let file = crate::skills::facade::read_visible_skill_file(&registry, &resource.uri)
                    .await
                    .expect("every listed file is served");
                let digest =
                    labby_runtime::skills::parse_digest(&resource.digest).expect("valid digest");
                assert!(
                    digest.matches(file.text().unwrap().as_bytes()),
                    "{} failed",
                    resource.uri
                );
            }
        }
    }

    #[tokio::test]
    async fn unknown_first_party_skill_uris_are_not_served() {
        let registry = SkillRegistryContext::first_party_only();
        let invalid = "skill://labby/using-labby/../escape.md";
        assert!(get_visible_skill(&registry, invalid).await.is_err());
        assert!(
            crate::skills::facade::read_visible_skill_file(&registry, invalid)
                .await
                .is_err()
        );

        for uri in ["skill://labby/nonexistent/SKILL.md"] {
            assert!(get_visible_skill(&registry, uri).await.unwrap().is_none());
            let missing =
                crate::mcp::handlers_resources::read_skill_resource_with_registry(&registry, uri)
                    .await
                    .map_err(skill_read_error)
                    .unwrap_err();
            assert_eq!(missing.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            assert!(missing.data.is_none());
        }
    }

    #[test]
    fn proxied_uri_reconstruction_removes_the_gateway_label() {
        assert_eq!(
            labby_runtime::skills::parse_skill_uri("skill://gh/skill/acme/refunds/SKILL.md")
                .expect("published URI")
                .upstream_uri_for_origin("gh")
                .expect("reconstructable skill URI"),
            "skill://acme/refunds/SKILL.md"
        );
        assert!(
            labby_runtime::skills::parse_skill_uri("skill://other/skill/acme/refunds/SKILL.md")
                .expect("published URI")
                .upstream_uri_for_origin("gh")
                .is_none()
        );
    }
}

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
mod bound_context_tests {
    use super::bound_skill_library_context;

    #[test]
    fn a_bound_route_cannot_be_redirected_by_headers() {
        assert_eq!(
            bound_skill_library_context(Some("project-b"), None, "project-a", None)
                .unwrap_err()
                .kind(),
            "forbidden"
        );
        assert_eq!(
            bound_skill_library_context(None, Some("team-a"), "project-a", Some("team-b"))
                .unwrap_err()
                .kind(),
            "forbidden"
        );
        // The route's Team is injected even when the header omits it.
        assert_eq!(
            bound_skill_library_context(Some("project-a"), Some("team-a"), "project-a", None)
                .unwrap(),
            Some("team-a".to_owned())
        );
        // An unbound route keeps the caller's selection.
        assert_eq!(
            bound_skill_library_context(None, None, "project-a", Some("team-x")).unwrap(),
            Some("team-x".to_owned())
        );
    }
}
