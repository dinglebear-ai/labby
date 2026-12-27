use axum::{
    Extension,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, Response, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use labby_auth::VerifiedIdentity;
use labby_gateway::gateway::palette::{
    CapabilityDescriptor, LabbyActionLauncherEntry, LauncherCatalogView, LauncherEntryView,
    PaletteCaller, PaletteExecuteRequest, PaletteExecuteResponse, PaletteExecutionMode,
    PaletteExecutionReceipt, PaletteSearchQuery,
};
use labby_primitives::action::{ActionSpec, ParamSpec};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

use crate::api::error::ApiError;
use crate::api::extract::{Json, Query};
use crate::api::oauth::AuthContext;
use crate::api::state::AppState;
use crate::dispatch::error::ToolError;

const PALETTE_CATALOG_CACHE_TTL: Duration = Duration::from_secs(2);
const PALETTE_CATALOG_CACHE_CAPACITY: usize = 32;
static PALETTE_CATALOG_CACHE: OnceLock<Mutex<VecDeque<CachedPaletteCatalog>>> = OnceLock::new();

#[derive(Clone)]
struct CachedPaletteCatalog {
    manager: Weak<crate::dispatch::gateway::manager::GatewayManager>,
    key: String,
    expires_at: Instant,
    catalog: LauncherCatalogView,
}

pub fn routes(_state: AppState) -> crate::api::route_registry::RouteGroup {
    use crate::api::route_registry::RouteGroup;
    let mut descriptors = descriptors().into_iter();
    RouteGroup::empty()
        .route(descriptors.next().unwrap(), get(catalog))
        .route(descriptors.next().unwrap(), get(search))
        .route(descriptors.next().unwrap(), get(schema))
        .route(descriptors.next().unwrap(), get(descriptor))
        .route(descriptors.next().unwrap(), post(execute))
}

pub(crate) fn descriptors() -> Vec<crate::api::route_registry::RouteDescriptor> {
    use crate::api::route_registry::{RouteAuth, RouteDescriptor};
    [
        ("GET", "/catalog", "catalog"),
        ("GET", "/search", "search"),
        ("GET", "/schema", "schema"),
        ("GET", "/descriptor", "descriptor"),
        ("POST", "/execute", "execute"),
    ]
    .into_iter()
    .map(|(method, path, handler)| {
        RouteDescriptor::new(method, path, handler, "palette", RouteAuth::V1)
            .feature("gateway")
            .when("mounted only when API authentication and the gateway manager are configured")
    })
    .collect()
}

async fn catalog(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
) -> Result<Response<axum::body::Body>, ApiError> {
    let mut catalog =
        compact_palette_catalog(&state, &headers, auth.as_ref().map(|auth| &auth.0), None).await?;
    catalog.entries.sort_by(compare_launcher_entries);
    catalog.fingerprint = catalog_fingerprint(&catalog.entries);
    Ok(catalog_response(headers, catalog))
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SchemaQuery {
    id: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default = "default_search_limit")]
    limit: usize,
}

const fn default_search_limit() -> usize {
    30
}

async fn search(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(query): Query<SearchQuery>,
) -> Result<Response<axum::body::Body>, ApiError> {
    let auth = auth.as_ref().map(|auth| &auth.0);
    let normalized_query = PaletteSearchQuery::new(&query.q)?;
    let query_id = query.q.trim();
    let exact_labby = exact_launcher_query(query_id, "labby:");
    let exact_mcp = exact_launcher_query(query_id, "mcp:");
    let mut catalog = if exact_labby || exact_mcp {
        let caller = palette_caller(auth, request_id(&headers))?;
        if !caller.caller.can_read() {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_string(),
                message: "palette catalog requires mcp:read permission".to_string(),
            }
            .into());
        }
        let mut catalog = LauncherCatalogView {
            fingerprint: String::new(),
            entries: Vec::new(),
            truncated: false,
        };
        if exact_labby && query_id.starts_with("labby:") {
            append_labby_actions(&mut catalog, &state, auth);
            catalog.entries.retain(|entry| entry_id(entry) == query_id);
        } else if exact_mcp && query_id.starts_with("mcp:") {
            let manager = state.gateway_manager.clone().ok_or_else(missing_manager)?;
            catalog = manager
                .palette_catalog_snapshot_for_tool(&caller, query_id)
                .await?;
        }
        compact_catalog_schemas(&mut catalog);
        catalog
    } else {
        let mut catalog =
            compact_palette_catalog(&state, &headers, auth, Some(&normalized_query)).await?;
        let limit = query.limit.clamp(1, 100);
        let (entries, search_truncated) =
            search_entries_normalized(catalog.entries, &normalized_query, limit);
        catalog.entries = entries;
        catalog.truncated |= search_truncated;
        catalog
    };
    catalog.fingerprint = catalog_fingerprint(&catalog.entries);
    Ok(catalog_response(headers, catalog))
}

fn exact_launcher_query(query: &str, prefix: &str) -> bool {
    // Recognize the shape independently of case so noncanonical full IDs cannot
    // accidentally fall back to a fuzzy match for a different identity.
    if !query
        .get(..prefix.len())
        .is_some_and(|namespace| namespace.eq_ignore_ascii_case(prefix))
    {
        return false;
    }
    query
        .get(prefix.len()..)
        .and_then(|id| id.split_once("::"))
        .is_some_and(|(source, name)| {
            !source.is_empty() && !name.is_empty() && !name.contains("::")
        })
}

async fn compact_palette_catalog(
    state: &AppState,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
    query: Option<&PaletteSearchQuery>,
) -> Result<LauncherCatalogView, ApiError> {
    let manager = state.gateway_manager.clone().ok_or_else(missing_manager)?;
    if query.is_some_and(|query| !query.is_empty()) {
        let caller = palette_caller(auth, request_id(headers))?;
        let mut catalog = manager
            .palette_catalog_snapshot_matching(&caller, query.expect("non-empty query checked"))
            .await?;
        append_labby_actions(&mut catalog, state, auth);
        compact_catalog_schemas(&mut catalog);
        return Ok(catalog);
    }
    let cache_key = palette_catalog_cache_key(state, &manager, auth);
    let cache = PALETTE_CATALOG_CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    {
        let mut cached = cache.lock().await;
        let now = Instant::now();
        cached.retain(|entry| entry.expires_at > now && entry.manager.upgrade().is_some());
        if let Some(position) = cached.iter().position(|entry| entry.key == cache_key)
            && let Some(entry) = cached.remove(position)
        {
            let catalog = entry.catalog.clone();
            cached.push_back(entry);
            return Ok(catalog);
        }
    }

    let caller = palette_caller(auth, request_id(headers))?;
    // HTTP search reads the gateway's continuously maintained snapshot. A
    // fleet-wide refresh here would make one query wait on every upstream.
    let mut catalog = manager.palette_catalog_snapshot(&caller).await?;
    append_labby_actions(&mut catalog, state, auth);
    compact_catalog_schemas(&mut catalog);
    let mut cached = cache.lock().await;
    if cached.len() == PALETTE_CATALOG_CACHE_CAPACITY {
        cached.pop_front();
    }
    cached.push_back(CachedPaletteCatalog {
        manager: Arc::downgrade(&manager),
        key: cache_key,
        expires_at: Instant::now() + PALETTE_CATALOG_CACHE_TTL,
        catalog: catalog.clone(),
    });
    Ok(catalog)
}

async fn descriptor(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(query): Query<SchemaQuery>,
) -> Result<Json<CapabilityDescriptor>, ApiError> {
    if !query.id.starts_with("mcp:") {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{}` was not found", query.id),
        }
        .into());
    }
    let manager = state.gateway_manager.clone().ok_or_else(missing_manager)?;
    let caller = palette_caller(auth.as_ref().map(|auth| &auth.0), request_id(&headers))?;
    Ok(Json(manager.palette_descriptor(&caller, &query.id).await?))
}

fn palette_catalog_cache_key(
    state: &AppState,
    manager: &Arc<crate::dispatch::gateway::manager::GatewayManager>,
    auth: Option<&AuthContext>,
) -> String {
    let mut key = format!("manager:{:p}", Arc::as_ptr(manager));
    key.push_str("|services:");
    let mut services = state
        .enabled_services
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    services.sort_unstable();
    key.push_str(&services.join(","));
    if let Some(auth) = auth {
        let mut scopes = auth.scopes.clone();
        scopes.sort_unstable();
        key.push_str("|sub:");
        key.push_str(&auth.sub);
        key.push_str("|scopes:");
        key.push_str(&scopes.join(","));
    } else {
        key.push_str("|anonymous");
    }
    key
}

async fn schema(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(query): Query<SchemaQuery>,
) -> Result<Json<Value>, ApiError> {
    if query.id.starts_with("labby:") {
        return Ok(Json(labby_schema_response(
            &state,
            auth.as_ref().map(|auth| &auth.0),
            &query.id,
        )?));
    }
    let manager = state.gateway_manager.clone().ok_or_else(missing_manager)?;
    let caller = palette_caller(auth.as_ref().map(|auth| &auth.0), request_id(&headers))?;
    let schema = manager.palette_schema(&caller, &query.id).await?;
    Ok(Json(json!({ "id": query.id, "inputSchema": schema })))
}

async fn execute(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    Json(request): Json<PaletteExecuteRequest>,
) -> Result<Json<PaletteExecuteResponse>, ApiError> {
    if request.id.starts_with("labby:") {
        return execute_labby_action(state, peer, headers, auth, identity, request).await;
    }
    let manager = state.gateway_manager.clone().ok_or_else(missing_manager)?;
    let caller = palette_caller(auth.as_ref().map(|auth| &auth.0), request_id(&headers))?;
    Ok(Json(manager.palette_execute(&caller, request).await?))
}

fn palette_caller(
    auth: Option<&AuthContext>,
    request_id: Option<&str>,
) -> Result<PaletteCaller, ToolError> {
    let Some(auth) = auth else {
        return Err(ToolError::Sdk {
            sdk_kind: "auth_failed".to_string(),
            message: "palette routes require authenticated API context".to_string(),
        });
    };
    if auth.scopes.iter().any(|scope| scope == "lab:admin") {
        return Ok(PaletteCaller::admin(Some(&auth.sub), request_id));
    }

    let allowed_upstreams = auth
        .scopes
        .iter()
        .filter_map(|scope| scope.strip_prefix("gateway:"))
        .filter(|name| !name.is_empty() && *name != "*")
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    Ok(PaletteCaller::scoped(
        &auth.sub,
        request_id,
        auth.scopes.clone(),
        allowed_upstreams,
    ))
}

fn request_id(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
}

fn missing_manager() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "not_found".to_string(),
        message: "palette routes require an active gateway manager".to_string(),
    }
}

fn append_labby_actions(
    catalog: &mut LauncherCatalogView,
    state: &AppState,
    auth: Option<&AuthContext>,
) {
    for service in state
        .registry
        .services()
        .iter()
        .filter(|service| service.status == "available")
        .filter(|service| state.enabled_services.contains(service.name))
    {
        for action in palette_actions(service.name, service.actions) {
            if !labby_action_visible(action, auth) {
                continue;
            }
            let input_schema = labby_action_schema(action);
            let schema_fingerprint = input_schema.as_ref().map(stable_json_fingerprint);
            let id = format!("labby:{}::{}", service.name, action.name);
            let contract_hash =
                labby_action_contract_hash(&id, action, schema_fingerprint.as_deref());
            catalog
                .entries
                .push(LauncherEntryView::LabbyAction(LabbyActionLauncherEntry {
                    id,
                    label: format!("{} {}", service.name, action.name),
                    description: action.description.to_string(),
                    source: service.name.to_string(),
                    destructive: action.destructive,
                    input_schema,
                    schema_fingerprint,
                    contract_hash,
                    service: service.name.to_string(),
                    action: action.name.to_string(),
                }));
        }
    }
}

fn compact_catalog_schemas(catalog: &mut LauncherCatalogView) {
    for entry in &mut catalog.entries {
        match entry {
            LauncherEntryView::LabbyAction(entry) => entry.input_schema = None,
            LauncherEntryView::McpTool(entry) => entry.input_schema = None,
        }
    }
}

fn compare_launcher_entries(
    left: &LauncherEntryView,
    right: &LauncherEntryView,
) -> std::cmp::Ordering {
    launcher_rank(left)
        .cmp(&launcher_rank(right))
        .then_with(|| entry_id(left).cmp(entry_id(right)))
}

#[cfg(test)]
fn search_entries(
    entries: Vec<LauncherEntryView>,
    query: &str,
    limit: usize,
) -> (Vec<LauncherEntryView>, bool) {
    let needle = query.trim().to_ascii_lowercase();
    let query = PaletteSearchQuery::new(&needle).expect("test query is bounded");
    search_entries_normalized(entries, &query, limit)
}

fn search_entries_normalized(
    entries: Vec<LauncherEntryView>,
    query: &PaletteSearchQuery,
    limit: usize,
) -> (Vec<LauncherEntryView>, bool) {
    let mut scored = entries
        .into_iter()
        .filter_map(|entry| {
            let score = query.score_entry(&entry);
            (score > 0 || query.is_empty()).then_some((entry, score))
        })
        .collect::<Vec<_>>();
    let limit = limit.max(1);
    let truncated = scored.len() > limit;
    if truncated {
        scored.select_nth_unstable_by(limit, |(left, left_score), (right, right_score)| {
            right_score
                .cmp(left_score)
                .then_with(|| compare_launcher_entries(left, right))
        });
        scored.truncate(limit);
    }
    scored.sort_by(|(left, left_score), (right, right_score)| {
        right_score
            .cmp(left_score)
            .then_with(|| compare_launcher_entries(left, right))
    });
    (
        scored.into_iter().map(|(entry, _)| entry).collect(),
        truncated,
    )
}

fn launcher_rank(entry: &LauncherEntryView) -> u8 {
    match entry {
        LauncherEntryView::LabbyAction(entry) if entry.destructive => 40,
        LauncherEntryView::LabbyAction(_) => 10,
        LauncherEntryView::McpTool(entry) if entry.destructive => 50,
        LauncherEntryView::McpTool(_) => 20,
    }
}

fn catalog_response(
    headers: HeaderMap,
    catalog: LauncherCatalogView,
) -> Response<axum::body::Body> {
    let etag = format!("\"{}\"", catalog.fingerprint);
    let client_etag = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if etag_matches(client_etag, &etag) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        insert_catalog_cache_headers(response.headers_mut(), &etag);
        return response;
    }
    let mut response = Json(catalog).into_response();
    insert_catalog_cache_headers(response.headers_mut(), &etag);
    response
}

fn insert_catalog_cache_headers(headers: &mut HeaderMap, etag: &str) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=15, stale-while-revalidate=60"),
    );
    if let Ok(value) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, value);
    }
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate == etag)
}

fn labby_schema_response(
    state: &AppState,
    auth: Option<&AuthContext>,
    id: &str,
) -> Result<Value, ToolError> {
    let (service_name, action_name) = parse_labby_launcher_id(id)?;
    let service = state
        .registry
        .service(service_name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{id}` was not found"),
        })?;
    let action = palette_actions(service_name, service.actions)
        .iter()
        .find(|action| action.name == action_name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{id}` was not found"),
        })?;
    if !labby_action_visible(action, auth) {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{id}` was not found"),
        });
    }
    Ok(json!({ "id": id, "inputSchema": labby_action_schema(action) }))
}

async fn execute_labby_action(
    state: AppState,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    identity: Option<Extension<VerifiedIdentity>>,
    request: PaletteExecuteRequest,
) -> Result<Json<PaletteExecuteResponse>, ApiError> {
    let request_id = request_id(&headers).map(str::to_owned);
    let Some(auth_context) = auth.as_ref().map(|auth| &auth.0) else {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "auth_failed".to_string(),
            message: "palette routes require authenticated API context".to_string(),
        }));
    };
    let (service_name, action_name) = parse_labby_launcher_id(&request.id)?;
    let service = state
        .registry
        .service(service_name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{}` was not found", request.id),
        })?;
    let action = palette_actions(service_name, service.actions)
        .iter()
        .find(|action| action.name == action_name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{}` was not found", request.id),
        })?;
    if !labby_action_visible(action, Some(auth_context)) {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{}` was not found", request.id),
        }));
    }
    if action_requires_admin(action) && !has_admin_scope(auth_context) {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "forbidden".to_string(),
            message: format!("action `{service_name}.{action_name}` requires admin scope"),
        }));
    }
    let input_schema = labby_action_schema(action);
    let schema_fingerprint = input_schema.as_ref().map(stable_json_fingerprint);
    let contract_hash =
        labby_action_contract_hash(&request.id, action, schema_fingerprint.as_deref());
    if request.expected_contract_hash != contract_hash {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "contract_changed".to_string(),
            message: format!(
                "launcher entry `{}` changed; refresh its contract and review it again",
                request.id
            ),
        }));
    }
    if action.destructive && !request.confirm_destructive {
        return Err(ApiError::new(ToolError::Sdk {
            sdk_kind: "confirmation_required".to_string(),
            message: format!("action `{service_name}.{action_name}` is destructive"),
        }));
    }
    validate_labby_action_params(action, &request.params)?;
    let forwarded = crate::api::ActionRequest {
        action: action_name.to_string(),
        params: request.params,
    };
    let result = match service_name {
        // These decide by who is asking, which registry dispatch is not told:
        // it takes a request without a caller as the local owner's.
        "gateway" => {
            let Json(result) = super::gateway::handle(
                State(state.clone()),
                peer,
                headers,
                auth,
                identity,
                Json(forwarded),
            )
            .await?;
            result
        }
        "snippets" => {
            let Json(result) = super::snippets::handle(
                State(state.clone()),
                peer,
                headers,
                auth,
                None,
                Json(forwarded),
            )
            .await?;
            result
        }
        #[cfg(feature = "skills")]
        "artifacts" => {
            let Json(result) = super::skills::handle(
                State(state.clone()),
                peer,
                headers,
                auth,
                identity,
                Json(forwarded),
            )
            .await?;
            result
        }
        _ => (service.dispatch)(forwarded.action, forwarded.params).await?,
    };
    Ok(Json(PaletteExecuteResponse {
        receipt: PaletteExecutionReceipt {
            request_id: request_id.unwrap_or_else(|| "unavailable".to_string()),
            tool_id: request.id.clone(),
            contract_hash: contract_hash.clone(),
            catalog_revision: contract_hash,
            execution_mode: PaletteExecutionMode::LabbyAction,
            truncated: false,
        },
        id: request.id,
        result,
        ui: None,
    }))
}

fn palette_actions<'a>(service: &str, registered: &'a [ActionSpec]) -> &'a [ActionSpec] {
    #[cfg(feature = "skills")]
    if service == "artifacts" {
        return crate::dispatch::skills::api_actions();
    }
    registered
}

fn parse_labby_launcher_id(id: &str) -> Result<(&str, &str), ToolError> {
    let rest = id.strip_prefix("labby:").ok_or_else(|| ToolError::Sdk {
        sdk_kind: "not_found".to_string(),
        message: format!("launcher entry `{id}` was not found"),
    })?;
    let Some((service, action)) = rest.split_once("::") else {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{id}` was not found"),
        });
    };
    if service.is_empty() || action.is_empty() || action.contains("::") {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("launcher entry `{id}` was not found"),
        });
    }
    Ok((service, action))
}

fn labby_action_visible(action: &ActionSpec, auth: Option<&AuthContext>) -> bool {
    !action_requires_admin(action) || auth.is_some_and(has_admin_scope)
}

fn action_requires_admin(action: &ActionSpec) -> bool {
    action.requires_admin
}

fn has_admin_scope(auth: &AuthContext) -> bool {
    auth.scopes.iter().any(|scope| scope == "lab:admin")
}

fn validate_labby_action_params(action: &ActionSpec, params: &Value) -> Result<(), ToolError> {
    let Some(map) = params.as_object() else {
        return Err(ToolError::InvalidParam {
            param: "params".to_string(),
            message: "params must be a JSON object".to_string(),
        });
    };
    for param in action.params {
        let value = map.get(param.name);
        if param.required && value.is_none() {
            return Err(ToolError::Sdk {
                sdk_kind: "missing_param".to_string(),
                message: format!("missing required param `{}`", param.name),
            });
        }
        let Some(value) = value else {
            continue;
        };
        if !param_value_matches(param.ty, value) {
            return Err(ToolError::InvalidParam {
                param: param.name.to_string(),
                message: format!("param `{}` must be {}", param.name, param.ty),
            });
        }
    }
    Ok(())
}

fn param_value_matches(ty: &str, value: &Value) -> bool {
    match ty {
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string[]" => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "integer[]" => value.as_array().is_some_and(|items| {
            items
                .iter()
                .all(|item| item.as_i64().is_some() || item.as_u64().is_some())
        }),
        ty if ty.contains('|') => value
            .as_str()
            .is_some_and(|text| ty.split('|').any(|allowed| allowed == text)),
        _ => true,
    }
}

fn labby_action_schema(action: &ActionSpec) -> Option<Value> {
    if action.params.is_empty() {
        return None;
    }
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for param in action.params {
        properties.insert(param.name.to_string(), param_schema(param));
        if param.required {
            required.push(Value::String(param.name.to_string()));
        }
    }
    let mut schema = serde_json::Map::new();
    schema.insert("type".to_string(), Value::String("object".to_string()));
    schema.insert("properties".to_string(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".to_string(), Value::Array(required));
    }
    Some(Value::Object(schema))
}

fn param_schema(param: &ParamSpec) -> Value {
    let mut schema = match param.ty {
        "string" => json!({ "type": "string" }),
        "integer" => json!({ "type": "integer" }),
        "number" => json!({ "type": "number" }),
        "boolean" => json!({ "type": "boolean" }),
        "object" => json!({ "type": "object" }),
        "array" => json!({ "type": "array" }),
        "string[]" => json!({ "type": "array", "items": { "type": "string" } }),
        "integer[]" => json!({ "type": "array", "items": { "type": "integer" } }),
        ty if ty.contains('|') => {
            let values: Vec<Value> = ty
                .split('|')
                .filter(|value| !value.is_empty())
                .map(|value| Value::String(value.to_string()))
                .collect();
            json!({ "type": "string", "enum": values })
        }
        _ => json!({ "type": "string" }),
    };
    if let Value::Object(map) = &mut schema {
        map.insert(
            "description".to_string(),
            Value::String(param.description.to_string()),
        );
    }
    schema
}

fn entry_id(entry: &LauncherEntryView) -> &str {
    match entry {
        LauncherEntryView::LabbyAction(entry) => &entry.id,
        LauncherEntryView::McpTool(entry) => &entry.id,
    }
}

fn catalog_fingerprint(entries: &[LauncherEntryView]) -> String {
    let mut hasher = Sha256::new();
    for entry in entries {
        match serde_json::to_vec(entry) {
            Ok(bytes) => hasher.update(bytes),
            Err(_) => hasher.update(entry_id(entry).as_bytes()),
        }
        hasher.update([0xff]);
    }
    hex_digest(hasher.finalize().as_slice())
}

fn stable_json_fingerprint(value: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.to_string().as_bytes());
    hex_digest(hasher.finalize().as_slice())
}

fn labby_action_contract_hash(
    id: &str,
    action: &ActionSpec,
    schema_fingerprint: Option<&str>,
) -> String {
    stable_json_fingerprint(&json!({
        "contractVersion": 1,
        "id": id,
        "schemaFingerprint": schema_fingerprint,
        "destructive": action.destructive,
        "requiresAdmin": action_requires_admin(action),
    }))
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
#[path = "palette_invalid_input_tests.rs"]
mod invalid_input_tests;

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
mod tests;
