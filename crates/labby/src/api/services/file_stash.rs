//! Authenticated, streaming HTTP adapter for the principal-scoped File Stash.

use axum::{
    Json,
    body::Body,
    extract::{
        ConnectInfo, FromRequestParts, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, Version, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
};
use std::{
    convert::Infallible,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use futures::TryStreamExt;
use labby_auth::{AuthContext, VerifiedIdentity};
use serde::Deserialize;
use tokio::io::{AsyncRead, ReadBuf};
use tokio_util::{
    io::{ReaderStream, StreamReader},
    sync::CancellationToken,
};
use tracing::Instrument as _;

use crate::{
    api::{
        error::{ApiError, ToolError},
        route_registry::{RouteAuth, RouteDescriptor, RouteGroup},
        state::AppState,
    },
    dispatch::file_stash::FileStashService,
};

mod send_queue;

/// The largest `/v1/stash` action body: text that JSON may expand into a
/// six-byte escape per UTF-8 byte, or a whole inline file as base64, which
/// takes four bytes for every three, whichever is longer.
const ACTION_BODY_LIMIT: usize = {
    let text = 6 * crate::dispatch::file_stash::MAX_DOCUMENT_BYTES;
    let file = crate::dispatch::file_stash::MAX_INLINE_FILE_BYTES.div_ceil(3) * 4;
    (if text > file { text } else { file }) + 16 * 1024
};

pub fn routes(_state: AppState) -> RouteGroup {
    descriptors()
        .into_iter()
        .fold(RouteGroup::empty(), |group, descriptor| {
            let method = match (descriptor.method, descriptor.path.as_str()) {
                ("GET", "/") => get(list),
                ("POST", "/") => {
                    post(action).layer(axum::extract::DefaultBodyLimit::max(ACTION_BODY_LIMIT))
                }
                ("GET", "/stats") => get(stats),
                ("GET", "/folders") => get(folders),
                ("GET", "/changes") => get(changes::changes),
                ("POST", "/recipients") => post(recipients),
                ("POST", "/uploads") => post(upload),
                ("GET", "/files/{file_id}") => get(metadata),
                ("GET", "/files/{file_id}/content") => get(download),
                ("PATCH", "/files/{file_id}") => patch(rename),
                ("DELETE", "/files/{file_id}") => delete(remove),
                ("POST", "/files/{file_id}/grants") => post(create_grant),
                ("GET", "/files/{file_id}/grants") => get(list_grants),
                ("DELETE", "/files/{file_id}/grants/{grant_id}") => delete(revoke_grant),
                ("GET", approvals::PATH) => get(approvals::show),
                ("POST", approvals::PATH) => post(approvals::answer),
                _ => unreachable!("descriptor and route table must stay aligned"),
            };
            group.route(descriptor, method)
        })
}

pub(crate) fn descriptors() -> Vec<RouteDescriptor> {
    [
        ("GET", "/", "stash_list", "none_expected"),
        ("POST", "/", "stash_action", "action-defined"),
        ("GET", "/stats", "stash_stats", "none_expected"),
        ("GET", "/folders", "stash_folders", "none_expected"),
        ("GET", "/changes", "stash_changes", "none_expected"),
        (
            "POST",
            "/recipients",
            "stash_recipients",
            "directory lookup",
        ),
        ("POST", "/uploads", "stash_upload", "creates a file"),
        ("GET", "/files/{file_id}", "stash_metadata", "none_expected"),
        (
            "GET",
            "/files/{file_id}/content",
            "stash_download",
            "none_expected",
        ),
        (
            "PATCH",
            "/files/{file_id}",
            "stash_rename",
            "renames a file",
        ),
        (
            "DELETE",
            "/files/{file_id}",
            "stash_delete",
            "deletes a file and grants",
        ),
        (
            "POST",
            "/files/{file_id}/grants",
            "stash_grant_create",
            "creates a read grant",
        ),
        (
            "GET",
            "/files/{file_id}/grants",
            "stash_grant_list",
            "none_expected",
        ),
        (
            "DELETE",
            "/files/{file_id}/grants/{grant_id}",
            "stash_grant_revoke",
            "revokes a grant",
        ),
        ("GET", approvals::PATH, "stash_approval", "none_expected"),
        (
            "POST",
            approvals::PATH,
            "stash_approval_answer",
            "lets one waiting agent call go ahead, or refuses it",
        ),
    ]
    .into_iter()
    .map(|(method, path, handler, effects)| {
        RouteDescriptor::new(method, path, handler, "stash", RouteAuth::V1)
            .when("Linux with API auth configured; operations require runtime readiness")
            .private_no_store()
            .non_enumerating()
            .side_effects(effects)
    })
    .collect()
}

mod approvals;
mod changes;
pub(crate) use changes::StashListeners;
mod links;
mod public_links;
pub(crate) use public_links::finish_visitor_sign_in;

/// Every route of the Stash that needs no sign-in.
pub(crate) fn link_descriptors() -> Vec<RouteDescriptor> {
    let mut descriptors = links::public_descriptors();
    descriptors.extend(public_links::public_descriptors());
    descriptors
}

pub(crate) fn link_routes(state: AppState) -> RouteGroup {
    links::public_routes(state).merge(public_links::public_routes())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    cursor: Option<String>,
    limit: Option<usize>,
    query: Option<String>,
    folder: Option<String>,
    /// Where `query` looks: `name` (the default) or `content`.
    #[serde(rename = "in")]
    within: Option<String>,
    /// `agents` or `yours`: only the agents' part of the Stash, or the rest.
    space: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadQuery {
    owner_kind: Option<String>,
    owner_id: Option<String>,
    version: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipientQuery {
    query: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameRequest {
    display_name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantRequest {
    grantee_principal_id: String,
}

macro_rules! observed_handler {
    ($name:ident, $inner:ident, $action:literal, $destructive:literal, ($($arg:ident : $ty:ty),* $(,)?)) => {
        async fn $name($($arg: $ty),*) -> Result<Response, ApiError> {
            observe_api($action, None, None, $destructive, $inner($($arg),*)).await
        }
    };
}

async fn action(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    request: Result<Json<crate::api::ActionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let action = request
        .as_ref()
        .map_or("stash.action", |request| request.action.as_str())
        .to_owned();
    let destructive = action == "stash.delete";
    observe_api(&action, None, None, destructive, async move {
        let request = request.map_err(|_| stable("invalid_param"))?;
        action_impl(state, headers, auth, identity, request).await
    })
    .await
}

async fn list(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let action = if query.as_ref().is_ok_and(|query| query.query.is_some()) {
        "stash.search"
    } else {
        "stash.list"
    };
    observe_api(action, None, None, false, async move {
        let query = query.map_err(|_| stable("invalid_param"))?;
        list_impl(state, headers, auth, identity, query).await
    })
    .await
}
observed_handler!(stats, stats_impl, "stash.stats", false, (
    state: State<AppState>, headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
));
async fn recipients(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    query: Result<Json<RecipientQuery>, JsonRejection>,
) -> Result<Response, ApiError> {
    observe_api("stash.recipients.search", None, None, false, async move {
        recipients_impl(
            state,
            headers,
            auth,
            identity,
            query.map_err(|_| stable("invalid_param"))?,
        )
        .await
    })
    .await
}
async fn metadata(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    file_id: Path<String>,
) -> Result<Response, ApiError> {
    let object_id = file_id.0.clone();
    observe_api(
        "stash.metadata",
        Some(&object_id),
        None,
        false,
        metadata_impl(state, headers, auth, identity, file_id),
    )
    .await
}
async fn rename(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    file_id: Path<String>,
    body: Result<Json<RenameRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let object_id = file_id.0.clone();
    observe_api("stash.rename", Some(&object_id), None, false, async move {
        rename_impl(
            state,
            headers,
            auth,
            identity,
            file_id,
            body.map_err(|_| stable("invalid_param"))?,
        )
        .await
    })
    .await
}
async fn remove(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    file_id: Path<String>,
) -> Result<Response, ApiError> {
    let object_id = file_id.0.clone();
    observe_api(
        "stash.delete",
        Some(&object_id),
        None,
        true,
        remove_impl(state, headers, auth, identity, file_id),
    )
    .await
}
async fn create_grant(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    file_id: Path<String>,
    body: Result<Json<GrantRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let object_id = file_id.0.clone();
    observe_api(
        "stash.grants.create",
        Some(&object_id),
        None,
        false,
        async move {
            create_grant_impl(
                state,
                headers,
                auth,
                identity,
                file_id,
                body.map_err(|_| stable("invalid_param"))?,
            )
            .await
        },
    )
    .await
}
async fn list_grants(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    file_id: Path<String>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let object_id = file_id.0.clone();
    observe_api(
        "stash.grants.list",
        Some(&object_id),
        None,
        false,
        async move {
            list_grants_impl(
                state,
                headers,
                auth,
                identity,
                file_id,
                query.map_err(|_| stable("invalid_param"))?,
            )
            .await
        },
    )
    .await
}
async fn revoke_grant(
    state: State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    path: Path<(String, String)>,
) -> Result<Response, ApiError> {
    let object_id = path.0.0.clone();
    let grant_id = path.0.1.clone();
    observe_api(
        "stash.grants.revoke",
        Some(&object_id),
        Some(&grant_id),
        false,
        revoke_grant_impl(state, headers, auth, identity, path),
    )
    .await
}
observed_handler!(upload, upload_impl, "stash.upload", false, (
    state: State<AppState>, headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>, body: Body,
));
async fn action_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Json(request): Json<crate::api::ActionRequest>,
) -> Result<Response, ApiError> {
    if matches!(
        request.action.as_str(),
        "stash.rename"
            | "stash.move"
            | "stash.set_agent_access"
            | "stash.save_text"
            | "stash.save_file"
            | "stash.upload_link"
            | "stash.download_link"
            | "stash.delete"
            | "stash.restore_version"
            | "stash.grants.create"
            | "stash.grants.revoke"
            | "stash.public_links.create"
            | "stash.public_links.revoke"
    ) {
        mutation_csrf(&headers, auth.as_ref(), &request.action)?;
    }
    let action = request.action;
    let for_admins = crate::dispatch::file_stash::ACTIONS
        .iter()
        .any(|spec| spec.name == action && spec.requires_admin);
    if for_admins && !super::helpers::has_admin_scope(auth.as_ref()) {
        return Err(stable("not_found"));
    }
    let recipient_identity = identity.clone();
    let principal = selected_principal(
        &state,
        identity,
        auth.as_ref(),
        request
            .params
            .get("owner_kind")
            .and_then(serde_json::Value::as_str),
        request
            .params
            .get("owner_id")
            .and_then(serde_json::Value::as_str),
        &action,
    )
    .await?;
    crate::dispatch::helpers::require_params_object(&request.params)
        .map_err(|error| ApiError::new(error).with_service_action("stash", &action))?;
    let validated_grantee = if action == "stash.grants.create" {
        let recipient = request
            .params
            .get("grantee_principal_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| stable("invalid_param"))?
            .to_owned();
        let (_owner, recipient, lease) =
            principal_and_recipient(&state, recipient_identity, recipient).await?;
        Some((recipient, lease))
    } else {
        None
    };
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    if crate::dispatch::file_stash::saves_a_file(&action) {
        let response = tokio::spawn(async move {
            checked_action(
                &stash,
                principal,
                &action,
                request.params,
                validated_grantee,
            )
            .await
        })
        .await
        .map_err(|_| stable("service_unavailable"))??;
        return Ok(result(response));
    }
    let response = checked_action(
        &stash,
        principal,
        &action,
        request.params,
        validated_grantee,
    )
    .await
    .map_err(|error| ApiError::new(error).with_service_action("stash", &action))?;
    Ok(result(response))
}

/// Retain both authority and recipient leases inside the owned commit gate.
async fn checked_action(
    stash: &FileStashService,
    principal: crate::access::FileStashOwnerAuthorization,
    action: &str,
    params: serde_json::Value,
    validated_grantee: Option<(
        crate::access::AccessPrincipalId,
        crate::access::ActiveFileStashPrincipalLease,
    )>,
) -> Result<serde_json::Value, ToolError> {
    let owner = (*principal).clone();
    let grantee = validated_grantee
        .as_ref()
        .map(|(recipient, _)| recipient.clone());
    crate::dispatch::file_stash::dispatch_with_final_check(
        stash,
        &owner,
        "api",
        action,
        params,
        grantee.as_ref(),
        async move {
            principal
                .validate_before_commit()
                .await
                .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
            Ok((principal, validated_grantee))
        },
    )
    .await
}

async fn principal_and_recipient(
    state: &AppState,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    recipient: String,
) -> Result<
    (
        crate::access::AccessPrincipalId,
        crate::access::AccessPrincipalId,
        crate::access::ActiveFileStashPrincipalLease,
    ),
    ApiError,
> {
    let Some(axum::Extension(identity)) = identity else {
        return Err(stable("not_found"));
    };
    state
        .access_runtime
        .resolve_and_lease_file_stash_participants(identity, recipient)
        .await
        .map_err(map_principal_error)
}

fn map_principal_error(error: crate::access::FileStashPrincipalResolutionError) -> ApiError {
    match error {
        crate::access::FileStashPrincipalResolutionError::IdentityUnavailable => {
            stable("not_found")
        }
        crate::access::FileStashPrincipalResolutionError::StoreUnavailable
        | crate::access::FileStashPrincipalResolutionError::Runtime(_) => {
            stable("service_unavailable")
        }
    }
}

fn service(state: &AppState) -> FileStashService {
    let service = FileStashService::new(
        state.file_stash_runtime.clone(),
        state.access_runtime.clone(),
        usize::from(state.config.file_stash.page_size),
        state.config.file_stash.max_query_bytes,
    );
    // An upload over HTTP tells the agents that watch its folder. HTTP itself
    // has no inbox, so nothing can be watched from here.
    #[cfg(feature = "gateway")]
    let service = service.with_notices(&state.agent_notifications);
    service
}

async fn observe_api<T>(
    action: &str,
    object_id: Option<&str>,
    grant_id: Option<&str>,
    destructive: bool,
    future: impl Future<Output = Result<T, ApiError>>,
) -> Result<T, ApiError> {
    let started = std::time::Instant::now();
    let (result, details) = crate::dispatch::file_stash::collect_observation_details(future).await;
    crate::dispatch::file_stash::observe_operation(
        "api",
        action,
        if result.is_ok() { "success" } else { "error" },
        details.object_id.as_deref().or(object_id),
        details.grant_id.as_deref().or(grant_id),
        details.byte_count,
        destructive,
        u64::try_from(started.elapsed().as_millis())
            .unwrap_or(u64::MAX)
            .max(1),
        result.as_ref().err().map(|error| error.error.kind()),
    );
    result
}

/// Resolve the caller's selected owner scope and authorize `action` in it.
/// The selection (params, query, or `x-labby-owner-*` headers) never grants
/// authority; the verified identity and durable roles decide.
async fn selected_principal(
    state: &AppState,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    auth: Option<&axum::Extension<AuthContext>>,
    kind: Option<&str>,
    owner_id: Option<&str>,
    action: &str,
) -> Result<crate::access::FileStashOwnerAuthorization, ApiError> {
    let Some(axum::Extension(identity)) = identity else {
        return Err(stable("not_found"));
    };
    crate::dispatch::file_stash::authorize_owner(
        &state.access_runtime,
        identity,
        ceiling(auth),
        kind,
        owner_id,
        action,
    )
    .await
    .map_err(|error| ApiError::new(error).with_service_action("stash", action))
}

fn ceiling(auth: Option<&axum::Extension<AuthContext>>) -> crate::access::AuthorityCeiling {
    auth.map_or_else(crate::access::AuthorityCeiling::trusted_local, |auth| {
        crate::access::AuthorityCeiling::from_auth_context(&auth.0)
    })
}

fn selected_owner_headers(headers: &HeaderMap) -> (Option<&str>, Option<&str>) {
    (
        headers
            .get("x-labby-owner-kind")
            .and_then(|value| value.to_str().ok()),
        headers
            .get("x-labby-owner-id")
            .and_then(|value| value.to_str().ok()),
    )
}

fn stable(kind: &str) -> ApiError {
    ApiError::new(ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message: "File Stash operation failed".to_owned(),
    })
    .with_service_action("stash", "stash.http")
}
/// The answer with the address that opens it beside each file, as the actions
/// give it.
fn with_addresses<T: serde::Serialize>(
    stash: &FileStashService,
    principal: &crate::access::AccessPrincipalId,
    value: T,
) -> Result<Response, ApiError> {
    let value = serde_json::to_value(value).map_err(|_| stable("internal_error"))?;
    Ok(result(stash.with_addresses(principal, value)))
}
fn result<T: serde::Serialize>(value: T) -> Response {
    let mut response = Json(value).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}
fn mutation_csrf(
    headers: &HeaderMap,
    auth: Option<&axum::Extension<AuthContext>>,
    action: &str,
) -> Result<(), ApiError> {
    crate::api::services::require_session_csrf(action, headers, auth.map(|v| &v.0))
        .map_err(ApiError::from)
}

async fn list_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Query(q): Query<PageQuery>,
) -> Result<Response, ApiError> {
    let action = if q.query.is_some() {
        "stash.search"
    } else {
        "stash.list"
    };
    let within = crate::dispatch::file_stash::SearchIn::parse(q.within.as_deref())?;
    let in_agents_space = crate::dispatch::file_stash::in_agents_space(q.space.as_deref())?;
    if q.query.is_some() && q.space.is_some() {
        // A search looks everywhere.
        return Err(stable("invalid_param"));
    }
    if q.query.is_none() && q.within.is_some() {
        // `in` says where a query looks, so it means nothing without one.
        return Err(stable("invalid_param"));
    }
    let (kind, id) = selected_owner_headers(&headers);
    let principal = selected_principal(&state, identity, auth.as_ref(), kind, id, action).await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let page = if let Some(query) = q.query {
        let stash = service(&state);
        let page = crate::dispatch::file_stash::observe_result(
            "api",
            "stash.search",
            None,
            None,
            None,
            false,
            stash.search_in_folder(
                &principal,
                &query,
                within,
                q.cursor.as_deref(),
                q.limit,
                q.folder.as_deref(),
            ),
        )
        .await?;
        crate::dispatch::file_stash::capture_observation_details(None, None, None);
        page
    } else {
        let stash = service(&state);
        let page = crate::dispatch::file_stash::observe_result(
            "api",
            "stash.list",
            None,
            None,
            None,
            false,
            stash.list_space(
                &principal,
                q.cursor.as_deref(),
                q.limit,
                q.folder.as_deref(),
                in_agents_space,
            ),
        )
        .await?;
        crate::dispatch::file_stash::capture_observation_details(None, None, None);
        page
    };
    with_addresses(&service(&state), &principal, page)
}
async fn stats_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
) -> Result<Response, ApiError> {
    let (kind, id) = selected_owner_headers(&headers);
    let principal =
        selected_principal(&state, identity, auth.as_ref(), kind, id, "stash.stats").await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    let stats = crate::dispatch::file_stash::observe_result(
        "api",
        "stash.stats",
        None,
        None,
        None,
        false,
        stash.stats(&principal),
    )
    .await?;
    crate::dispatch::file_stash::capture_observation_details(
        None,
        None,
        Some(stats.owned_committed_bytes),
    );
    Ok(result(stats))
}

async fn folders(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    observe_api("stash.folders", None, None, false, async {
        let Query(q) = query.map_err(|_| stable("invalid_param"))?;
        let (kind, id) = selected_owner_headers(&headers);
        let principal =
            selected_principal(&state, identity, auth.as_ref(), kind, id, "stash.folders").await?;
        let page = service(&state)
            .folders(&principal, q.cursor.as_deref(), q.limit)
            .await?;
        principal
            .validate_before_commit()
            .await
            .map_err(map_principal_error)?;
        Ok(result(page))
    })
    .await
}
async fn recipients_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Json(q): Json<RecipientQuery>,
) -> Result<Response, ApiError> {
    mutation_csrf(&headers, auth.as_ref(), "stash.recipients.search")?;
    if !super::helpers::has_admin_scope(auth.as_ref()) {
        return Err(stable("not_found"));
    }
    let Some(axum::Extension(identity)) = identity else {
        return Err(stable("not_found"));
    };
    // Recipient search performs its own bounded AccessStore operation. Resolve
    // the caller without retaining the connection-admission lease so the
    // search can acquire it and install a cancellable SQLite deadline.
    let principal = state
        .access_runtime
        .resolve_file_stash_principal(identity)
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    let values = crate::dispatch::file_stash::observe_result(
        "api",
        "stash.recipients.search",
        None,
        None,
        None,
        false,
        stash.recipients(&principal, &q.query),
    )
    .await?;
    Ok(result(serde_json::json!({"recipients": values})))
}
async fn metadata_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(file_id): Path<String>,
) -> Result<Response, ApiError> {
    let (kind, id) = selected_owner_headers(&headers);
    let principal =
        selected_principal(&state, identity, auth.as_ref(), kind, id, "stash.metadata").await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    let file = crate::dispatch::file_stash::observe_result(
        "api",
        "stash.metadata",
        Some(&file_id),
        None,
        None,
        false,
        stash.metadata(&principal, &file_id),
    )
    .await?;
    crate::dispatch::file_stash::capture_observation_details(
        Some(&file_id),
        None,
        Some(file.size_bytes),
    );
    with_addresses(&stash, &principal, file)
}
async fn rename_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(file_id): Path<String>,
    Json(body): Json<RenameRequest>,
) -> Result<Response, ApiError> {
    mutation_csrf(&headers, auth.as_ref(), "stash.rename")?;
    let (kind, id) = selected_owner_headers(&headers);
    let principal =
        selected_principal(&state, identity, auth.as_ref(), kind, id, "stash.rename").await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    let file = crate::dispatch::file_stash::observe_result(
        "api",
        "stash.rename",
        Some(&file_id),
        None,
        None,
        false,
        checked_action(
            &stash,
            principal,
            "stash.rename",
            serde_json::json!({"file_id":file_id,"display_name":body.display_name}),
            None,
        ),
    )
    .await?;
    crate::dispatch::file_stash::capture_observation_details(
        Some(&file_id),
        None,
        file.get("size_bytes").and_then(serde_json::Value::as_u64),
    );
    Ok(result(file))
}
async fn remove_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(file_id): Path<String>,
) -> Result<Response, ApiError> {
    mutation_csrf(&headers, auth.as_ref(), "stash.delete")?;
    let (kind, id) = selected_owner_headers(&headers);
    let principal =
        selected_principal(&state, identity, auth.as_ref(), kind, id, "stash.delete").await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    crate::dispatch::file_stash::observe_result(
        "api",
        "stash.delete",
        Some(&file_id),
        None,
        None,
        true,
        checked_action(
            &stash,
            principal,
            "stash.delete",
            serde_json::json!({"file_id":file_id}),
            None,
        ),
    )
    .await?;
    crate::dispatch::file_stash::capture_observation_details(Some(&file_id), None, None);
    Ok(StatusCode::NO_CONTENT.into_response())
}
async fn create_grant_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(file_id): Path<String>,
    Json(body): Json<GrantRequest>,
) -> Result<Response, ApiError> {
    mutation_csrf(&headers, auth.as_ref(), "stash.grants.create")?;
    let recipient_identity = identity.clone();
    let (kind, id) = selected_owner_headers(&headers);
    let principal = selected_principal(
        &state,
        identity,
        auth.as_ref(),
        kind,
        id,
        "stash.grants.create",
    )
    .await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let (_owner, grantee, _lease) =
        principal_and_recipient(&state, recipient_identity, body.grantee_principal_id).await?;
    let stash = service(&state);
    let grant = crate::dispatch::file_stash::observe_result(
        "api",
        "stash.grants.create",
        Some(&file_id),
        None,
        None,
        false,
        checked_action(
            &stash,
            principal,
            "stash.grants.create",
            serde_json::json!({"file_id":file_id}),
            Some((grantee, _lease)),
        ),
    )
    .await?;
    crate::dispatch::file_stash::capture_observation_details(
        Some(&file_id),
        grant.get("grant_id").and_then(serde_json::Value::as_str),
        None,
    );
    Ok((StatusCode::CREATED, result(grant)).into_response())
}
async fn list_grants_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(file_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> Result<Response, ApiError> {
    let (kind, id) = selected_owner_headers(&headers);
    let principal = selected_principal(
        &state,
        identity,
        auth.as_ref(),
        kind,
        id,
        "stash.grants.list",
    )
    .await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    let grants = crate::dispatch::file_stash::observe_result(
        "api",
        "stash.grants.list",
        Some(&file_id),
        None,
        None,
        false,
        stash.grants(&principal, &file_id, q.cursor.as_deref(), q.limit),
    )
    .await?;
    crate::dispatch::file_stash::capture_observation_details(Some(&file_id), None, None);
    Ok(result(grants))
}
async fn revoke_grant_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path((file_id, grant_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    mutation_csrf(&headers, auth.as_ref(), "stash.grants.revoke")?;
    let (kind, id) = selected_owner_headers(&headers);
    let principal = selected_principal(
        &state,
        identity,
        auth.as_ref(),
        kind,
        id,
        "stash.grants.revoke",
    )
    .await?;
    principal
        .validate_before_commit()
        .await
        .map_err(map_principal_error)?;
    let stash = service(&state);
    crate::dispatch::file_stash::observe_result(
        "api",
        "stash.grants.revoke",
        Some(&file_id),
        Some(&grant_id),
        None,
        false,
        checked_action(
            &stash,
            principal,
            "stash.grants.revoke",
            serde_json::json!({"file_id":file_id,"grant_id":grant_id}),
            None,
        ),
    )
    .await?;
    crate::dispatch::file_stash::capture_observation_details(Some(&file_id), Some(&grant_id), None);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /uploads`: delete the file by itself this many seconds after storing.
const EXPIRES_IN_HEADER: &str = "x-labby-stash-expires-in";
/// `POST /uploads`: the agent or task the file is from, percent-encoded.
const SAVED_BY_HEADER: &str = "x-labby-stash-saved-by";

fn content_type_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
}

async fn upload_impl(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    body: Body,
) -> Result<Response, ApiError> {
    validate_header_budget(&headers, state.config.file_stash.max_header_bytes)?;
    mutation_csrf(&headers, auth.as_ref(), "stash.upload")?;
    let (kind, id) = selected_owner_headers(&headers);
    let principal =
        selected_principal(&state, identity, auth.as_ref(), kind, id, "stash.upload").await?;
    let display_name = headers
        .get("x-labby-stash-filename")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .ok()
        })
        .map(|value| value.into_owned())
        .ok_or_else(|| stable("validation_failed"))?;
    let declared = exact_content_length(&headers)?;
    let folder = headers
        .get("x-labby-stash-folder")
        .map(|value| {
            let value = value.to_str().map_err(|_| stable("invalid_param"))?;
            let decoded = percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .map_err(|_| stable("invalid_param"))?;
            crate::dispatch::file_stash::normalize_folder(&decoded).map_err(ApiError::from)
        })
        .transpose()?
        .unwrap_or_default();
    let retain_seconds = headers
        .get(EXPIRES_IN_HEADER)
        .map(|value| {
            let seconds = value.to_str().ok().and_then(|value| value.parse().ok());
            let seconds = seconds.ok_or_else(|| stable("invalid_param"))?;
            crate::dispatch::file_stash::lifetime(Some(seconds), EXPIRES_IN_HEADER)
                .map_err(ApiError::from)
        })
        .transpose()?
        .flatten();
    let saved_by = headers
        .get(SAVED_BY_HEADER)
        .map(|value| {
            let value = value.to_str().map_err(|_| stable("invalid_param"))?;
            let named = percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .map_err(|_| stable("invalid_param"))?;
            crate::dispatch::file_stash::saver(Some(&named), None).map_err(ApiError::from)
        })
        .transpose()?
        .flatten();
    let content_type = crate::dispatch::file_stash::stored_type(
        crate::dispatch::file_stash::uploaded_type(content_type_header(&headers)).as_deref(),
        &display_name,
    )?;
    crate::dispatch::file_stash::capture_observation_details(None, None, Some(declared));
    validate_transfer_headers(&headers)?;
    let svc = service(&state);
    let stream = body.into_data_stream().map_err(std::io::Error::other);
    let reader = StreamReader::new(stream);
    let cancel = CancellationToken::new();
    let mut guard = CancelOnDrop(Some(cancel.clone()));
    let owner: crate::access::AccessPrincipalId = (*principal).clone();
    let uploader = owner.clone();
    // Own the complete side-effect transaction in one spawned task. Reserving,
    // finalizing, final authority validation, and compensating cleanup must all
    // outlive the cancellable HTTP request future; otherwise a disconnect after
    // the file commit can skip the revocation-at-commit check and leave a file
    // behind under authority the caller no longer holds.
    let upload = tokio::spawn(async move {
        let (reservation, admission) = svc
            .reserve_document_upload(
                &owner,
                &display_name,
                declared,
                crate::file_stash::UploadMetadata {
                    folder,
                    content_type,
                    retain_seconds,
                    saved_by,
                    // As when an agent saves a name again: the old content stays
                    // as an older copy.
                    replace: true,
                },
            )
            .await?;
        let blob_key = reservation.upload_id.clone();
        let file_id = svc
            .finalize_upload(reservation, admission, reader, cancel)
            .await?;
        if let Err(error) = principal.validate_before_commit().await {
            let saved = crate::dispatch::file_stash::SavedContent {
                file_id: file_id.clone(),
                blob_key,
            };
            if let Err(cleanup) = svc.undo_save(&principal, &saved).await {
                tracing::warn!(
                    file_id = %file_id,
                    error = %cleanup,
                    "File Stash upload authority changed before commit and the compensating delete failed"
                );
            }
            return Err(map_principal_error(error).error);
        }
        // Stored and still allowed: tell whoever watches the folder.
        svc.announce_landed(&owner, &file_id);
        Ok(file_id)
    });
    let file_id = crate::dispatch::file_stash::observe_result(
        "api",
        "stash.upload",
        None,
        None,
        Some(declared),
        false,
        async {
            upload.await.map_err(|_| ToolError::Sdk {
                sdk_kind: "service_unavailable".into(),
                message: "File Stash operation failed".into(),
            })?
        },
    )
    .await?;
    guard.0 = None;
    crate::dispatch::file_stash::capture_observation_details(Some(&file_id), None, Some(declared));
    Ok((
        StatusCode::CREATED,
        with_addresses(
            &service(&state),
            &uploader,
            serde_json::json!({"file_id": file_id, "uri": format!("stash://me/files/{file_id}")}),
        )?,
    )
        .into_response())
}

/// How a download request arrived.
struct DownloadTransport {
    method: Method,
    /// TCP peer whose connection carries this response alone. HTTP/2 shares one
    /// connection between responses, and Unix sockets have no peer port.
    peer: Option<SocketAddr>,
}

impl<S: Send + Sync> FromRequestParts<S> for DownloadTransport {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Infallible> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(peer)| *peer)
            .filter(|peer| peer.port() != 0 && parts.version <= Version::HTTP_11);
        Ok(Self {
            method: parts.method.clone(),
            peer,
        })
    }
}

async fn download(
    State(state): State<AppState>,
    DownloadTransport { method, peer }: DownloadTransport,
    headers: HeaderMap,
    auth: Option<axum::Extension<AuthContext>>,
    identity: Option<axum::Extension<VerifiedIdentity>>,
    Path(file_id): Path<String>,
    crate::api::extract::Query(owner): crate::api::extract::Query<DownloadQuery>,
) -> Result<Response, ApiError> {
    let started = std::time::Instant::now();
    let result: Result<Response, ApiError> = async {
        let (header_kind, header_id) = selected_owner_headers(&headers);
        let kind = owner.owner_kind.as_deref().or(header_kind);
        let id = owner.owner_id.as_deref().or(header_id);
        let principal =
            selected_principal(&state, identity, auth.as_ref(), kind, id, "stash.download").await?;
        let stash = service(&state);
        let (file, opened) = stash
            .open_version(&principal, &file_id, owner.version, false)
            .await?;
        principal
            .validate_before_commit()
            .await
            .map_err(map_principal_error)?;
        attachment(opened, &file, method == Method::HEAD, started, peer)
    }
    .await;
    // Once a body exists it records its own terminal outcome.
    let terminal = match &result {
        Err(error) => Some(("error", None, Some(error.error.kind()))),
        Ok(_) if method == Method::HEAD => Some(("success", Some(0), None)),
        Ok(_) => None,
    };
    if let Some((outcome, byte_count, kind)) = terminal {
        crate::dispatch::file_stash::observe_operation(
            "api",
            "stash.download",
            outcome,
            Some(&file_id),
            None,
            byte_count,
            false,
            u64::try_from(started.elapsed().as_millis())
                .unwrap_or(u64::MAX)
                .max(1),
            kind,
        );
    }
    result
}

/// The file as an attachment that a browser saves and never runs.
fn attachment(
    opened: crate::file_stash::OpenedBlob,
    file: &crate::dispatch::file_stash::FileView,
    head: bool,
    started: std::time::Instant,
    peer: Option<SocketAddr>,
) -> Result<Response, ApiError> {
    attachment_or(opened, file, head, started, peer, None)
}

/// What to do when a download ends before any byte was handed to the HTTP
/// layer, so that whatever the download used up can be given back.
type Unsent = Box<dyn FnOnce() + Send>;

/// [`attachment`], with `unsent` run if the body ends having sent nothing.
fn attachment_or(
    opened: crate::file_stash::OpenedBlob,
    file: &crate::dispatch::file_stash::FileView,
    head: bool,
    started: std::time::Instant,
    peer: Option<SocketAddr>,
    unsent: Option<Unsent>,
) -> Result<Response, ApiError> {
    let size = opened.size;
    // `HEAD` declares the size but transfers no content, so it has no body
    // to observe and gives its admission back here.
    let body = if head {
        drop(opened);
        Body::empty()
    } else {
        blob_body_or(opened, file.file_id.clone(), started, peer, unsent)
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&size.to_string()).map_err(|_| stable("integrity_error"))?,
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&content_disposition(&file.display_name))
            .map_err(|_| stable("integrity_error"))?,
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    Ok(response)
}

/// Async reader that owns the opened blob until its last byte, a drop, or a
/// deadline. The HTTP layer neither polls nor drops a body it cannot write, so
/// both deadlines run in their own tasks, release the file and its admission
/// there, and leave the next poll, if one comes, an error.
///
/// The download succeeds when the declared byte count has been handed to the
/// HTTP layer. That layer stops reading once `Content-Length` is satisfied, so
/// EOF cannot be the signal. A body dropped earlier is `cancelled`.
///
/// Handing over is all this layer can observe. It does not prove the client
/// received the bytes: the last ones may still sit in HTTP or socket buffers
/// when the connection breaks, and that download is recorded as a success.
struct HeldBlob {
    blob: crate::file_stash::OpenedBlob,
    /// Declared bytes not yet handed to the HTTP layer.
    remaining: u64,
    release: crate::file_stash::DownloadRelease,
    observation: DownloadObservation,
    /// Run when the body ends before its first byte was handed over.
    unsent: Option<Unsent>,
}

impl HeldBlob {
    fn new(
        blob: crate::file_stash::OpenedBlob,
        file_id: String,
        started: std::time::Instant,
        peer: Option<SocketAddr>,
    ) -> Self {
        let release = blob.release_handle();
        let observation = {
            let release = release.clone();
            DownloadObservation::new(file_id, started, async move { release.released().await })
        };
        tokio::spawn(
            release_when_idle(
                Arc::clone(&observation.state),
                release.clone(),
                blob.idle_timeout,
                peer,
            )
            .instrument(tracing::Span::current()),
        );
        Self {
            remaining: blob.size,
            blob,
            release,
            observation,
            unsent: None,
        }
    }

    fn or_unsent(mut self, unsent: Option<Unsent>) -> Self {
        self.unsent = unsent;
        self
    }
}

impl AsyncRead for HeldBlob {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            this.observation.finish("success", None);
            return Poll::Ready(Ok(()));
        }
        let before = buf.filled().len();
        match Pin::new(&mut this.blob).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let count = buf.filled().len() - before;
                let remaining = this
                    .remaining
                    .checked_sub(u64::try_from(count).unwrap_or(u64::MAX))
                    .filter(|_| count > 0);
                let Some(remaining) = remaining else {
                    // The blob ended early, or this read ran past its declared
                    // size.
                    this.observation.finish("error", Some("integrity_error"));
                    return Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "File Stash blob does not match its declared size",
                    )));
                };
                this.remaining = remaining;
                // From here the caller has part of the file.
                this.unsent = None;
                this.observation.add_bytes(count);
                if remaining == 0 {
                    this.observation.finish("success", None);
                    // The HTTP layer keeps the body until it has flushed what
                    // it buffered, which takes as long as the client likes.
                    this.release.release();
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => {
                let kind = if error.kind() == std::io::ErrorKind::TimedOut {
                    "timeout"
                } else {
                    "service_unavailable"
                };
                this.observation.finish("error", Some(kind));
                if let Some(unsent) = this.unsent.take() {
                    unsent();
                }
                Poll::Ready(Err(error))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// End the download once neither the HTTP layer has taken bytes nor the client
/// has drained the connection for `idle`, checked every tenth of it.
async fn release_when_idle(
    observation: Arc<Mutex<DownloadObservationState>>,
    release: crate::file_stash::DownloadRelease,
    idle: std::time::Duration,
    peer: Option<SocketAddr>,
) {
    let expired = async {
        let mut transferred = 0;
        let mut queued = None;
        let mut progress = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(idle / 10).await;
            let now_transferred = lock_observation(&observation).transferred_bytes;
            if now_transferred != transferred {
                transferred = now_transferred;
                queued = None;
                progress = tokio::time::Instant::now();
                continue;
            }
            // The kernel asks for more only once a good part of its send
            // buffer is free. A slow client drains it for far longer than the
            // deadline before the body is read again.
            if let Some(peer) = peer {
                let now_queued =
                    tokio::task::spawn_blocking(move || send_queue::unacknowledged_bytes(peer))
                        .await
                        .ok()
                        .flatten();
                if now_queued.is_some() {
                    if queued.is_some() && queued != now_queued {
                        progress = tokio::time::Instant::now();
                    }
                    queued = now_queued;
                }
            }
            if progress.elapsed() >= idle {
                return;
            }
        }
    };
    tokio::select! {
        () = expired => {
            finish_download_observation(&observation, "error", Some("timeout"));
            release.release();
        }
        () = release.released() => {}
    }
}

impl Drop for HeldBlob {
    fn drop(&mut self) {
        // The HTTP layer never reads the body of an empty file.
        if self.remaining == 0 {
            self.observation.finish("success", None);
        } else {
            self.observation.finish("error", Some("cancelled"));
            if let Some(unsent) = self.unsent.take() {
                unsent();
            }
        }
    }
}

struct DownloadObservation {
    state: Arc<Mutex<DownloadObservationState>>,
}

struct DownloadObservationState {
    file_id: String,
    started: std::time::Instant,
    transferred_bytes: u64,
    finished: bool,
}

impl DownloadObservation {
    fn new(
        file_id: String,
        started: std::time::Instant,
        cancelled: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(DownloadObservationState {
            file_id,
            started,
            transferred_bytes: 0,
            finished: false,
        }));
        let watchdog_state = Arc::clone(&state);
        let request_span = tracing::Span::current();
        tokio::spawn(
            async move {
                cancelled.await;
                finish_download_observation(&watchdog_state, "error", Some("timeout"));
            }
            .instrument(request_span),
        );
        Self { state }
    }

    fn add_bytes(&self, count: usize) {
        let mut state = lock_observation(&self.state);
        if !state.finished {
            state.transferred_bytes = state
                .transferred_bytes
                .saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
        }
    }

    fn finish(&self, result: &'static str, kind: Option<&str>) {
        finish_download_observation(&self.state, result, kind);
    }
}

fn lock_observation(
    observation: &Mutex<DownloadObservationState>,
) -> std::sync::MutexGuard<'_, DownloadObservationState> {
    observation
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn finish_download_observation(
    observation: &Arc<Mutex<DownloadObservationState>>,
    result: &'static str,
    kind: Option<&str>,
) {
    let terminal = {
        let mut state = lock_observation(observation);
        if state.finished {
            return;
        }
        state.finished = true;
        (
            state.file_id.clone(),
            state.transferred_bytes,
            u64::try_from(state.started.elapsed().as_millis())
                .unwrap_or(u64::MAX)
                .max(1),
        )
    };
    crate::dispatch::file_stash::observe_operation(
        "api",
        "stash.download",
        result,
        Some(&terminal.0),
        None,
        Some(terminal.1),
        false,
        terminal.2,
        kind,
    );
}

impl Drop for DownloadObservation {
    fn drop(&mut self) {
        self.finish("error", Some("cancelled"));
    }
}

#[cfg(all(test, target_os = "linux"))]
fn blob_body(
    opened: crate::file_stash::OpenedBlob,
    file_id: String,
    started: std::time::Instant,
    peer: Option<SocketAddr>,
) -> Body {
    blob_body_or(opened, file_id, started, peer, None)
}

fn blob_body_or(
    opened: crate::file_stash::OpenedBlob,
    file_id: String,
    started: std::time::Instant,
    peer: Option<SocketAddr>,
    unsent: Option<Unsent>,
) -> Body {
    Body::from_stream(ReaderStream::new(
        HeldBlob::new(opened, file_id, started, peer).or_unsent(unsent),
    ))
}

fn validate_header_budget(headers: &HeaderMap, limit: usize) -> Result<(), ApiError> {
    let total = headers.iter().try_fold(0usize, |total, (name, value)| {
        // Include conservative HTTP delimiter overhead in addition to the
        // bytes controlled by the caller.
        total
            .checked_add(name.as_str().len())?
            .checked_add(value.as_bytes().len())?
            .checked_add(4)
    });
    if total.is_some_and(|total| total <= limit) {
        Ok(())
    } else {
        Err(stable("invalid_param"))
    }
}

fn exact_content_length(headers: &HeaderMap) -> Result<u64, ApiError> {
    let values = headers.get_all(header::CONTENT_LENGTH);
    let mut iter = values.iter();
    let value = iter.next().ok_or_else(|| stable("invalid_param"))?;
    if iter.next().is_some() {
        return Err(stable("invalid_param"));
    }
    value
        .to_str()
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| stable("invalid_param"))
}
fn validate_transfer_headers(headers: &HeaderMap) -> Result<(), ApiError> {
    if headers.contains_key(header::TRANSFER_ENCODING) {
        return Err(stable("invalid_param"));
    }
    let mut encodings = headers.get_all(header::CONTENT_ENCODING).iter();
    if let Some(value) = encodings.next() {
        if encodings.next().is_some()
            || !value
                .to_str()
                .is_ok_and(|value| value.trim().eq_ignore_ascii_case("identity"))
        {
            return Err(stable("invalid_param"));
        }
    }
    Ok(())
}
fn content_disposition(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '/' | ';') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = rfc5987(name.as_bytes());
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}
fn rfc5987(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            )
        {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}
struct CancelOnDrop(Option<CancellationToken>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() {
            token.cancel();
        }
    }
}

#[cfg(test)]
#[path = "file_stash"]
mod tests {
    #[cfg(target_os = "linux")]
    mod changes_tests;
    #[cfg(target_os = "linux")]
    mod link_tests;
    #[cfg(target_os = "linux")]
    mod public_link_tests;
    mod regressions;
    #[cfg(target_os = "linux")]
    mod search_tests;
    #[cfg(all(target_os = "linux", feature = "gateway"))]
    mod watch_tests;

    use super::*;
    #[cfg(target_os = "linux")]
    use axum::body::Bytes;
    use axum::{Router, http::Request};
    #[cfg(target_os = "linux")]
    use std::sync::Arc;
    use tower::ServiceExt as _;
    use tracing_subscriber::prelude::*;

    fn mounted(state: AppState) -> Router {
        Router::new()
            .nest("/v1/stash", routes(state.clone()).router)
            .merge(link_routes(state.clone()).router)
            .with_state(state)
    }

    #[test]
    fn upload_requires_one_decimal_content_length() {
        let mut headers = HeaderMap::new();
        assert!(exact_content_length(&headers).is_err());
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("12"));
        assert_eq!(exact_content_length(&headers).unwrap(), 12);
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("-1"));
        assert!(exact_content_length(&headers).is_err());
        headers.append(header::CONTENT_LENGTH, HeaderValue::from_static("1"));
        assert!(exact_content_length(&headers).is_err());
    }

    #[tokio::test]
    async fn api_terminal_observation_covers_outer_handler_failures() {
        let _lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let logs = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_ansi(false)
                .without_time()
                .with_writer(logs.clone()),
        );
        let dispatch = tracing::Dispatch::new(subscriber);
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        crate::test_support::rebuild_tracing_interest_cache();
        let request = tracing::info_span!("http.request", request_id = "request-api-123");
        let _request = request.enter();

        let response = mounted(AppState::new())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{"))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let output = crate::test_support::captured_logs(&logs);
        assert_eq!(output.matches("file stash operation").count(), 1);
        assert!(output.contains("\"surface\":\"api\""));
        assert!(output.contains("\"action\":\"stash.action\""));
        assert!(output.contains("\"result\":\"error\""));
        assert!(output.contains("\"kind\":\"invalid_param\""));
        assert!(output.contains("request-api-123"));
    }

    #[tokio::test]
    async fn download_observation_tracks_eof_partial_drop_and_unpolled_timeout_exactly_once() {
        let _lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let logs = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_ansi(false)
                .without_time()
                .with_writer(logs.clone()),
        );
        let dispatch = tracing::Dispatch::new(subscriber);
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        crate::test_support::rebuild_tracing_interest_cache();

        let eof_cancel = CancellationToken::new();
        let eof = DownloadObservation::new(
            "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
            std::time::Instant::now(),
            eof_cancel.clone().cancelled_owned(),
        );
        eof.add_bytes(7);
        eof.finish("success", None);
        eof_cancel.cancel();
        drop(eof);

        let partial_cancel = CancellationToken::new();
        let partial = DownloadObservation::new(
            "01ARZ3NDEKTSV4RRFFQ69G5FAW".into(),
            std::time::Instant::now(),
            partial_cancel.clone().cancelled_owned(),
        );
        partial.add_bytes(3);
        drop(partial);
        partial_cancel.cancel();

        let timeout_cancel = CancellationToken::new();
        let timeout = {
            let request =
                tracing::info_span!("http.request", request_id = "request-download-timeout-123");
            let _request = request.enter();
            DownloadObservation::new(
                "01ARZ3NDEKTSV4RRFFQ69G5FAX".into(),
                std::time::Instant::now(),
                timeout_cancel.clone().cancelled_owned(),
            )
        };
        timeout_cancel.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if crate::test_support::captured_logs(&logs).contains("\"kind\":\"timeout\"") {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(timeout);

        let output = crate::test_support::captured_logs(&logs);
        assert_eq!(output.matches("file stash operation").count(), 3);
        assert!(output.contains("\"result\":\"success\""));
        assert!(output.contains("\"byte_count\":7"));
        assert!(output.contains("\"kind\":\"cancelled\""));
        assert!(output.contains("\"byte_count\":3"));
        assert_eq!(output.matches("\"kind\":\"timeout\"").count(), 1);
        let timeout_event = output
            .lines()
            .find(|line| line.contains("\"kind\":\"timeout\""))
            .expect("timeout terminal event");
        assert!(timeout_event.contains("request-download-timeout-123"));
    }

    #[test]
    fn upload_rejects_transfer_and_nonidentity_content_codings() {
        let mut headers = HeaderMap::new();
        assert!(validate_transfer_headers(&headers).is_ok());
        headers.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        assert!(validate_transfer_headers(&headers).is_ok());
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert!(validate_transfer_headers(&headers).is_err());
        headers.remove(header::CONTENT_ENCODING);
        headers.insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );
        assert!(validate_transfer_headers(&headers).is_err());
    }

    #[test]
    fn upload_header_budget_accepts_boundary_and_rejects_one_byte_over() {
        let mut headers = HeaderMap::new();
        headers.insert("x", HeaderValue::from_static("1234"));
        assert!(validate_header_budget(&headers, 9).is_ok());
        assert!(validate_header_budget(&headers, 8).is_err());
        assert_eq!(
            crate::config::FileStashPreferences::default().max_header_bytes,
            16 * 1024
        );
    }

    #[test]
    fn attachment_header_has_safe_fallback_and_rfc5987_name() {
        assert_eq!(
            content_disposition("résumé \"final\"/v1.txt"),
            "attachment; filename=\"r_sum___final__v1.txt\"; filename*=UTF-8''r%C3%A9sum%C3%A9%20%22final%22%2Fv1.txt"
        );
    }

    #[test]
    fn route_inventory_is_private_authenticated_and_non_enumerating() {
        let descriptors = descriptors();
        assert_eq!(descriptors.len(), 16);
        assert!(descriptors.iter().all(|route| route.auth == RouteAuth::V1));
        assert!(
            descriptors
                .iter()
                .all(|route| route.cache_posture == "private, no-store")
        );
        assert!(
            descriptors
                .iter()
                .all(|route| route.failure_disclosure == "uniform non-enumerating denial")
        );
    }

    #[test]
    fn cookie_mutations_require_exact_csrf_while_bearer_does_not() {
        let browser = AuthContext {
            sub: "principal".into(),
            issuer: "https://issuer.example".into(),
            scopes: Vec::new(),
            actor_key: None,
            email: None,
            via_session: true,
            csrf_token: Some("secret".into()),
        };
        let mut browser = axum::Extension(browser);
        assert!(mutation_csrf(&HeaderMap::new(), Some(&browser), "stash.rename").is_err());
        let mut headers = HeaderMap::new();
        headers.insert(
            labby_auth::session::BROWSER_CSRF_HEADER_NAME,
            HeaderValue::from_static("secret"),
        );
        assert!(mutation_csrf(&headers, Some(&browser), "stash.rename").is_ok());
        browser.0.via_session = false;
        browser.0.csrf_token = None;
        assert!(mutation_csrf(&HeaderMap::new(), Some(&browser), "stash.rename").is_ok());
    }

    #[tokio::test]
    async fn router_fails_closed_without_a_verified_identity() {
        let response = mounted(AppState::new())
            .oneshot(
                Request::builder()
                    .uri("/v1/stash/stats")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn router_rejects_cookie_mutation_without_csrf_before_dispatch() {
        let auth = AuthContext {
            sub: "principal".into(),
            issuer: "https://issuer.example".into(),
            scopes: Vec::new(),
            actor_key: None,
            email: None,
            via_session: true,
            csrf_token: Some("secret".into()),
        };
        let response = mounted(AppState::new())
            .layer(axum::Extension(auth))
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/v1/stash/files/01J00000000000000000000000")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"display_name":"renamed.txt"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn context_save_and_move_require_cookie_csrf_before_identity_resolution() {
        let auth = AuthContext {
            sub: "principal".into(),
            issuer: "https://issuer.example".into(),
            scopes: vec!["lab".into()],
            actor_key: None,
            email: None,
            via_session: true,
            csrf_token: Some("secret".into()),
        };
        let router = mounted(AppState::new()).layer(axum::Extension(auth));
        for action in ["stash.save_text", "stash.move", "stash.restore_version"] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/stash")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({"action":action,"params":{}}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn router_rejects_oversized_upload_headers_before_identity_resolution() {
        let state = AppState::new();
        let oversized = "x".repeat(state.config.file_stash.max_header_bytes);
        let response = mounted(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash/uploads")
                    .header("x-labby-stash-filename", "a.txt")
                    .header("x-fill", oversized)
                    .header(header::CONTENT_LENGTH, "0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn response_body_holds_download_admission_until_drop() {
        let temp = tempfile::TempDir::new().unwrap();
        let preferences = crate::config::FileStashPreferences {
            max_file_bytes: 16,
            principal_quota_bytes: 16,
            instance_quota_bytes: 16,
            max_concurrent_downloads: 1,
            database_deadline_ms: 10_000,
            janitor_interval_seconds: 3_600,
            ..crate::config::FileStashPreferences::default()
        };
        let runtime = Arc::new(
            crate::file_stash::FileStashRuntime::initialize_with_preferences(
                std::fs::canonicalize(temp.path()).unwrap().join("stash"),
                preferences,
            )
            .await,
        );
        let service = FileStashService::new(
            Arc::clone(&runtime),
            Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            50,
            256,
        );
        let principal = crate::access::AccessPrincipalId::for_test("owner");
        let (reservation, admission) = service
            .reserve_upload(&principal, "held.txt", 1)
            .await
            .unwrap();
        let file_id = service
            .finalize_upload(reservation, admission, &b"x"[..], CancellationToken::new())
            .await
            .unwrap();

        let (_, opened) = service
            .open_download(&principal, &file_id, false)
            .await
            .unwrap();
        let body = blob_body(opened, file_id.clone(), std::time::Instant::now(), None);
        assert!(
            service
                .open_download(&principal, &file_id, false)
                .await
                .is_err()
        );
        drop(body);
        service
            .open_download(&principal, &file_id, false)
            .await
            .unwrap();
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    async fn ready_router_fixture() -> (
        Router,
        FileStashService,
        crate::access::AccessPrincipalId,
        Arc<crate::file_stash::FileStashRuntime>,
        tempfile::TempDir,
    ) {
        ready_router_fixture_with(crate::config::FileStashPreferences::default()).await
    }

    #[cfg(target_os = "linux")]
    async fn ready_router_fixture_with(
        preferences: crate::config::FileStashPreferences,
    ) -> (
        Router,
        FileStashService,
        crate::access::AccessPrincipalId,
        Arc<crate::file_stash::FileStashRuntime>,
        tempfile::TempDir,
    ) {
        use labby_auth::Authenticator;
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::TempDir::new().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let access =
            Arc::new(crate::access::AccessRuntime::initialize(root.join("access.db")).await);
        let identity = VerifiedIdentity::external(
            Authenticator::BrowserSession,
            "https://accounts.google.com",
            "owner",
        )
        .unwrap();
        access
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(identity.clone(), "Local", "Default")
                    .unwrap(),
            )
            .await
            .unwrap();
        let principal = access
            .resolve_file_stash_principal(identity.clone())
            .await
            .unwrap();
        let stash = Arc::new(
            crate::file_stash::FileStashRuntime::initialize_with_preferences(
                root.join("stash"),
                preferences,
            )
            .await
            .with_public_url(Some("https://labby.example/")),
        );
        let state = AppState::new()
            .with_access_runtime(Arc::clone(&access))
            .with_file_stash_runtime(Arc::clone(&stash));
        let service = service(&state);
        let auth = AuthContext {
            sub: "owner".into(),
            issuer: "https://accounts.google.com".into(),
            scopes: vec!["lab".into()],
            actor_key: None,
            email: None,
            via_session: false,
            csrf_token: None,
        };
        let router = mounted(state)
            .layer(axum::Extension(identity))
            // A test that signs in with other scopes keeps them.
            .layer(axum::middleware::map_request(
                move |mut request: Request<Body>| {
                    let auth = auth.clone();
                    async move {
                        request.extensions_mut().get_or_insert_with(|| auth);
                        request
                    }
                },
            ));
        (router, service, principal, stash, temp)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn checked_generic_move_and_dedicated_rename_delete_preserve_http_contracts() {
        use http_body_util::BodyExt as _;
        let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
        let saved = service
            .save_text(&principal, "handoff.md", "context", None, Some("original"))
            .await
            .unwrap();
        let moved = router.clone().oneshot(Request::builder().method("POST").uri("/v1/stash")
            .header(header::CONTENT_TYPE,"application/json")
            .body(Body::from(serde_json::json!({"action":"stash.move","params":{"file_id":saved.file_id,"folder":"repo"}}).to_string())).unwrap()).await.unwrap();
        assert_eq!(moved.status(), StatusCode::OK);
        let moved: serde_json::Value =
            serde_json::from_slice(&moved.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(moved["folder"], "repo");
        assert_eq!(moved["uri"], saved.uri);
        let renamed = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/v1/stash/files/{}", saved.file_id))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"display_name":"renamed.md"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(renamed.status(), StatusCode::OK);
        let renamed: serde_json::Value =
            serde_json::from_slice(&renamed.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(renamed["display_name"], "renamed.md");
        assert_eq!(renamed["folder"], "repo");
        assert_eq!(renamed["uri"], saved.uri);
        let removed = router
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/stash/files/{}", saved.file_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(removed.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            service
                .metadata(&principal, &saved.file_id)
                .await
                .unwrap_err()
                .kind(),
            "not_found"
        );
        assert_eq!(
            service
                .stats(&principal)
                .await
                .unwrap()
                .owned_committed_bytes,
            0
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn context_document_http_round_trip_and_folder_selection() {
        use http_body_util::BodyExt as _;
        let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
        let content = "# Context\nDecisions and café 🦀\n";
        let response = router.clone().oneshot(Request::builder().method("POST").uri("/v1/stash")
            .header(header::CONTENT_TYPE,"application/json")
            .body(Body::from(serde_json::json!({"action":"stash.save_text","params":{"filename":"handoff.md","content":content,"folder":"dinglebear-ai/labby"}}).to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(saved["folder"], "dinglebear-ai/labby");
        assert_eq!(saved["content_type"], "text/markdown");
        let uri = saved["uri"].as_str().unwrap();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"action":"stash.read_text","params":{"uri":uri}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let read: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(read["content"], content);
        for (version, status) in [("1", 200), ("2", 404), ("x", 422)] {
            let id = saved["file_id"].as_str().unwrap();
            let uri = format!("/v1/stash/files/{id}/content?version={version}");
            let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status, "{version}");
        }
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/stash?folder=dinglebear-ai%2Flabby")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(page["files"].as_array().unwrap().len(), 1);
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/stash/folders")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let folders: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(folders["folders"][0]["folder"], "dinglebear-ai/labby");
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash/uploads")
                    .header("x-labby-stash-filename", "binary.dat")
                    .header("x-labby-stash-folder", "dinglebear-ai%2Flabby")
                    .header(header::CONTENT_LENGTH, "2")
                    .body(Body::from(vec![0xff, 0]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let files = service
            .list_in_folder(&principal, None, None, None, Some("dinglebear-ai/labby"))
            .await
            .unwrap();
        assert_eq!(files.files.len(), 2);
        assert!(
            files
                .files
                .iter()
                .any(|file| file.display_name == "binary.dat"
                    && file.content_type == "application/octet-stream")
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn context_save_accepts_the_document_byte_limit_even_when_json_expands() {
        let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
        let content = "\u{1}".repeat(crate::dispatch::file_stash::MAX_DOCUMENT_BYTES);
        let body = serde_json::json!({"action":"stash.save_text","params":{"filename":"escaped.txt","format":"text","content":content}}).to_string();
        assert!(body.len() > 2 * 1024 * 1024);
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            service
                .stats(&principal)
                .await
                .unwrap()
                .owned_committed_bytes,
            crate::dispatch::file_stash::MAX_DOCUMENT_BYTES as u64
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn router_reports_raw_body_length_mismatch_without_committing_usage() {
        let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash/uploads")
                    .header("x-labby-stash-filename", "a.txt")
                    .header(header::CONTENT_LENGTH, "2")
                    .body(Body::from("x"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            service
                .stats(&principal)
                .await
                .unwrap()
                .owned_committed_bytes,
            0
        );
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn router_surfaces_reservation_refusal_from_the_spawned_upload() {
        // Reservation runs inside the spawned upload task so a dropped request
        // cannot strand it. Its refusals must still reach the caller as the
        // reservation's own error rather than a join failure.
        let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
        let oversized = crate::config::FileStashPreferences::default().max_file_bytes + 1;
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/stash/uploads")
                    .header("x-labby-stash-filename", "huge.txt")
                    .header(header::CONTENT_LENGTH, oversized.to_string())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let stats = service.stats(&principal).await.unwrap();
        assert_eq!(stats.owned_reserved_bytes, 0);
        assert_eq!(stats.owned_committed_bytes, 0);
        runtime.shutdown().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropped_router_upload_cancels_and_releases_reserved_usage() {
        let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
        let pending = futures::stream::pending::<Result<Bytes, std::io::Error>>();
        let request = Request::builder()
            .method("POST")
            .uri("/v1/stash/uploads")
            .header("x-labby-stash-filename", "pending.txt")
            .header(header::CONTENT_LENGTH, "1")
            .body(Body::from_stream(pending))
            .unwrap();
        let task = tokio::spawn(router.oneshot(request));
        async fn wait_for_reserved_bytes(
            service: &FileStashService,
            principal: &crate::access::AccessPrincipalId,
            expected: u64,
        ) {
            let mut last_observation = String::from("no completed stats read");
            let settled = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    match service.stats(principal).await {
                        Ok(stats) => {
                            last_observation = format!(
                                "reserved={}, committed={}",
                                stats.owned_reserved_bytes, stats.owned_committed_bytes
                            );
                            if stats.owned_reserved_bytes == expected {
                                assert_eq!(stats.owned_committed_bytes, 0);
                                return;
                            }
                        }
                        // The bounded store queue can be occupied by reservation
                        // or cancellation cleanup. Retry only this transient state;
                        // every other error still fails immediately.
                        Err(error) if error.kind() == "busy" => {
                            last_observation = "store admission busy".into();
                        }
                        Err(error) => panic!("stats failed while awaiting reservation: {error}"),
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await;
            assert!(
                settled.is_ok(),
                "reserved bytes did not reach {expected} within 10s; {last_observation}"
            );
        }
        wait_for_reserved_bytes(&service, &principal, 1).await;
        task.abort();
        drop(task.await);
        wait_for_reserved_bytes(&service, &principal, 0).await;
        runtime.shutdown().await;
    }
}
