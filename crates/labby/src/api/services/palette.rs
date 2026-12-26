use axum::{
    Extension, Json,
    extract::{ConnectInfo, Query, State},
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
            let Json(result) =
                super::snippets::handle(State(state.clone()), peer, headers, auth, Json(forwarded))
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
        return Err(ToolError::Sdk {
            sdk_kind: "invalid_params".to_string(),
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
            return Err(ToolError::Sdk {
                sdk_kind: "invalid_params".to_string(),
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
#[allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
mod tests {
    use super::{
        LauncherEntryView, append_labby_actions, catalog_fingerprint, entry_id,
        labby_action_contract_hash, labby_action_schema, palette_caller, search_entries,
        stable_json_fingerprint,
    };
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use labby_gateway::gateway::palette::LauncherCatalogView;
    #[cfg(feature = "proxy-testkit")]
    use labby_gateway::upstream::pool::UpstreamPool;
    #[cfg(feature = "proxy-testkit")]
    use labby_gateway::upstream::types::{
        SkillExposurePolicy, ToolExposurePolicy, UpstreamEntry, UpstreamHealth, UpstreamTool,
    };
    use labby_primitives::action::{ActionSpec, ParamSpec};
    #[cfg(feature = "proxy-testkit")]
    use labby_runtime::gateway_config::UpstreamConfig;
    #[cfg(feature = "proxy-testkit")]
    use labby_runtime::gateway_config::{CodeModeConfig, GatewayConfig};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::api::oauth::AuthContext;
    use crate::api::router::build_router_with_bearer;
    use crate::api::state::AppState;
    use crate::dispatch::error::ToolError;
    use crate::dispatch::gateway::config_store::test_gateway_manager;
    use crate::dispatch::gateway::manager::GatewayRuntimeHandle;
    use crate::registry::{RegisteredService, ToolRegistry, build_default_registry};

    const TEST_ACTION_PARAMS: &[ParamSpec] = &[ParamSpec {
        name: "name",
        ty: "string",
        required: true,
        description: "Name to echo",
    }];

    const TEST_ACTIONS: &[ActionSpec] = &[
        ActionSpec {
            name: "echo.run",
            description: "Echo params",
            destructive: false,
            requires_admin: false,
            params: TEST_ACTION_PARAMS,
            returns: "object",
            output_schema: None,
        },
        ActionSpec {
            name: "admin.run",
            description: "Admin echo",
            destructive: false,
            requires_admin: true,
            params: &[],
            returns: "object",
            output_schema: None,
        },
    ];

    fn echo_dispatch(
        _action: String,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send>> {
        Box::pin(async move { Ok(params) })
    }

    fn test_registry() -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(RegisteredService::bootstrap_operator(
            "demo",
            "Demo service",
            "Test",
            TEST_ACTIONS,
            echo_dispatch,
        ));
        registry
    }

    #[test]
    fn palette_caller_carries_real_mcp_scopes_and_exact_upstream_grants() {
        let auth = AuthContext {
            sub: "alice".to_string(),
            actor_key: None,
            scopes: vec![
                "mcp:read".to_string(),
                "mcp:write".to_string(),
                "gateway:alpha".to_string(),
            ],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let caller = palette_caller(Some(&auth), Some("req-scopes")).expect("scoped caller");

        assert!(caller.caller.can_read());
        assert!(caller.caller.can_execute());
        assert_eq!(caller.caller_auth.scopes, auth.scopes);
        assert!(
            !caller
                .caller_auth
                .scopes
                .iter()
                .any(|scope| scope == "lab" || scope == "lab:admin")
        );
        let allowed = caller.scope.allowed_namespaces().expect("exact scope");
        assert!(allowed.contains("alpha"));
        assert!(
            !allowed.contains("beta"),
            "cross-upstream access stays denied"
        );
    }

    #[test]
    fn palette_caller_requires_read_to_browse_and_write_plus_upstream_to_execute() {
        let caller = |scopes: &[&str]| {
            let auth = AuthContext {
                sub: "alice".to_string(),
                actor_key: None,
                scopes: scopes.iter().map(|scope| (*scope).to_string()).collect(),
                issuer: "test".to_string(),
                via_session: false,
                csrf_token: None,
                email: None,
            };
            palette_caller(Some(&auth), None).expect("authenticated caller")
        };

        let browse = caller(&["mcp:read", "gateway:alpha"]);
        assert!(browse.caller.can_read());
        assert!(!browse.caller.can_execute());

        let execute = caller(&["mcp:write", "gateway:alpha"]);
        assert!(!execute.caller.can_read());
        assert!(execute.caller.can_execute());

        let unscoped_write = caller(&["mcp:write"]);
        assert!(!unscoped_write.caller.can_execute());
    }

    #[cfg(feature = "proxy-testkit")]
    fn test_upstream_config(name: &str) -> UpstreamConfig {
        UpstreamConfig {
            secret_env: Default::default(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            name: name.to_string(),
            url: None,
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: None,
            command: Some("true".to_string()),
            args: Vec::new(),
            env: Default::default(),
            proxy_resources: false,
            proxy_prompts: false,
            expose_tools: None,
            expose_resources: None,
            expose_prompts: None,
            proxy_skills: false,
            proxy_apps: false,
            expose_skills: None,
            code_mode_hint: None,
            oauth: None,
            imported_from: None,
            priority: 1.0,
        }
    }

    #[cfg(feature = "proxy-testkit")]
    fn healthy_upstream_entry(upstream: &str, tool_name: &str) -> UpstreamEntry {
        healthy_upstream_entry_with_schema(upstream, tool_name, None)
    }

    #[cfg(feature = "proxy-testkit")]
    fn healthy_upstream_entry_with_schema(
        upstream: &str,
        tool_name: &str,
        input_schema: Option<Value>,
    ) -> UpstreamEntry {
        let upstream_name: Arc<str> = Arc::from(upstream);
        let tool = rmcp::model::Tool::new(
            tool_name.to_string(),
            format!("{tool_name} description"),
            Arc::new(serde_json::Map::new()),
        );
        UpstreamEntry {
            name: Arc::clone(&upstream_name),
            tools: std::collections::HashMap::from([(
                tool_name.to_string(),
                UpstreamTool {
                    tool,
                    input_schema: input_schema.map(Arc::new),
                    output_schema: None,
                    upstream_name,
                    destructive: false,
                },
            )]),
            exposure_policy: ToolExposurePolicy::All,
            resource_exposure_policy: ToolExposurePolicy::All,
            prompt_exposure_policy: ToolExposurePolicy::All,
            skill_exposure_policy: SkillExposurePolicy::all(),
            proxy_skills: false,
            proxy_apps: false,
            supports_skills: None,
            extensions: None,
            proxy_resources: false,
            prompt_count: 0,
            resource_count: 0,
            skill_count: 0,
            skill_names: Vec::new(),
            prompt_names: Vec::new(),
            resource_uris: Vec::new(),
            tool_health: UpstreamHealth::Healthy,
            prompt_health: UpstreamHealth::Healthy,
            resource_health: UpstreamHealth::Healthy,
            skill_health: UpstreamHealth::Healthy,
            tool_unhealthy_since: None,
            prompt_unhealthy_since: None,
            resource_unhealthy_since: None,
            skill_unhealthy_since: None,
            tool_last_error: None,
            prompt_last_error: None,
            resource_last_error: None,
            skill_last_error: None,
        }
    }

    #[tokio::test]
    async fn palette_routes_not_mounted_without_api_auth() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-no-auth.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, None, None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn palette_routes_not_mounted_without_gateway_manager() {
        let state = AppState::from_registry(build_default_registry());
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn palette_catalog_requires_authenticated_request() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-auth.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn palette_catalog_returns_catalog_for_static_bearer_admin() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-ok.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert!(value.get("fingerprint").is_some());
        assert!(value.get("entries").and_then(Value::as_array).is_some());
    }

    #[tokio::test]
    async fn palette_catalog_includes_labby_registry_actions() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-labby-catalog.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        let entries = value["entries"].as_array().unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry["id"] == "labby:demo::echo.run")
            .expect("labby action should be present");
        assert_eq!(entry["kind"], "labbyAction");
        assert!(entry.get("inputSchema").is_none() || entry["inputSchema"].is_null());
        assert!(entry["schemaFingerprint"].as_str().is_some());
    }

    #[cfg(feature = "skills")]
    #[test]
    fn palette_projects_authenticated_artifact_management_actions() {
        let actions = super::palette_actions("artifacts", crate::dispatch::artifacts::ACTIONS);

        assert!(
            actions
                .iter()
                .any(|action| action.name == "artifacts.import")
        );
        assert!(
            actions
                .iter()
                .any(|action| action.name == "artifacts.activate")
        );
        assert_eq!(
            actions.iter().map(|action| action.name).collect::<Vec<_>>(),
            crate::dispatch::skills::api_actions()
                .iter()
                .map(|action| action.name)
                .collect::<Vec<_>>(),
            "the palette must use the authenticated API contract, not the compatibility-only registry slice"
        );
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn palette_execute_routes_artifact_import_through_authenticated_api_dispatch() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-skill-import.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let catalog_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let catalog_body = axum::body::to_bytes(catalog_response.into_body(), usize::MAX)
            .await
            .unwrap();
        let catalog: Value = serde_json::from_slice(&catalog_body).unwrap();
        let contract_hash = catalog["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == "labby:artifacts::artifacts.import")
            .and_then(|entry| entry["contractHash"].as_str())
            .expect("Artifact import should be discoverable");

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/palette/execute")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .header("x-labby-project-id", "team-project")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "id": "labby:artifacts::artifacts.import",
                            "params": {
                                "source": {"kind": "repository", "skill_uri": "skill://library/demo"},
                                "expected_library_version": 0,
                                "idempotency_key": "palette-import-1"
                            },
                            "expectedContractHash": contract_hash,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let error: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(error["kind"], "service_unavailable");
    }

    /// Runs one Labby action through the palette routes as the given caller.
    async fn execute_as(
        state: &AppState,
        identity: Option<labby_auth::VerifiedIdentity>,
        scopes: &[&str],
        (service, action): (&str, &str),
        params: Value,
    ) -> (StatusCode, Value) {
        let id = format!("labby:{service}::{action}");
        let registered = state.registry.service(service).unwrap();
        let spec = super::palette_actions(service, registered.actions)
            .iter()
            .find(|spec| spec.name == action)
            .unwrap();
        let fingerprint = labby_action_schema(spec)
            .as_ref()
            .map(stable_json_fingerprint);
        let hash = labby_action_contract_hash(&id, spec, fingerprint.as_deref());
        let auth = AuthContext {
            sub: "palette-user".into(),
            actor_key: None,
            scopes: scopes.iter().map(|scope| (*scope).to_string()).collect(),
            issuer: "test".into(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let mut request = Request::builder()
            .method("POST")
            .uri("/execute")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "id": id,
                    "params": params,
                    "expectedContractHash": hash,
                    "confirmDestructive": true,
                })
                .to_string(),
            ))
            .unwrap();
        request.extensions_mut().insert(auth);
        if let Some(identity) = identity {
            request.extensions_mut().insert(identity);
        }
        let response = super::routes(state.clone())
            .router
            .with_state(state.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice::<Value>(&body).unwrap())
    }

    /// The palette reaches the same snippet policy as `/v1/snippets`.
    #[tokio::test]
    async fn palette_snippet_actions_keep_the_callers_authority() {
        let home = tempfile::tempdir().unwrap();
        let _home = crate::dispatch::helpers::TestLabHomeGuard::set(home.path().to_path_buf());
        let stored = home.path().join("snippets/from-palette.md");
        let manager = Arc::new(test_gateway_manager(
            home.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
        let execute = async |scopes: &[&str], action: &str, params: Value| {
            execute_as(&state, None, scopes, ("snippets", action), params).await
        };
        let draft = |force: bool| {
            json!({
                "name": "from-palette",
                "body": "async () => ({ ok: true })",
                "force": force,
            })
        };

        let (status, body) = execute(&["lab:read"], "snippets.create", draft(false)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(!stored.exists());
        let (status, body) = execute(&["lab"], "snippets.create", draft(false)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["result"]["name"], "from-palette");
        let (status, body) = execute(&["lab"], "snippets.create", draft(true)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = execute(
            &["lab"],
            "snippets.create",
            json!({
                "name": "homelab-readonly-pulse",
                "body": "async () => ({ ok: true })",
                "shadow_builtin": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = execute(&["lab:admin"], "snippets.create", draft(true)).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // The listing shows user snippets to administrators only.
        let names = |body: &Value| -> Vec<String> {
            body["result"]["snippets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["name"].as_str().unwrap().to_owned())
                .collect()
        };
        let (_, body) = execute(&["lab"], "snippets.list", json!({})).await;
        assert!(!names(&body).contains(&"from-palette".to_owned()), "{body}");
        let (_, body) = execute(&["lab:admin"], "snippets.list", json!({})).await;
        assert!(names(&body).contains(&"from-palette".to_owned()), "{body}");

        // A reader has no execute authority, whichever route it takes.
        let (status, body) = execute(
            &["lab:read"],
            "snippets.exec",
            json!({"name": "from-palette", "params": {}}),
        )
        .await;
        assert!(!status.is_success(), "{body}");
        assert_eq!(body["kind"], "forbidden", "{body}");
    }

    /// Loadout and protected-route actions carry no admin flag because their
    /// policy is decided per caller; the palette applies it like `/v1/gateway`.
    #[tokio::test]
    async fn palette_gateway_actions_keep_the_callers_authority() {
        let directory = crate::access::test_support::secure_tempdir();
        let config = directory.path().join("config.toml");
        let manager = Arc::new(test_gateway_manager(
            config.clone(),
            GatewayRuntimeHandle::default(),
        ));
        let owner = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .unwrap();
        let other = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:other",
        )
        .unwrap();
        let access = Arc::new(
            crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
        );
        access
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(owner.clone(), "Local", "Default").unwrap(),
            )
            .await
            .unwrap();
        let state = AppState::from_registry(build_default_registry())
            .with_gateway_manager(Arc::clone(&manager))
            .with_access_runtime(access);
        let list = ("gateway", "gateway.loadout.list");
        let add = ("gateway", "gateway.loadout.add");
        let loadout = json!({"loadout": {"name": "focus", "services": ["snippets"]}});

        for (identity, scopes) in [
            (None, &["lab:admin"][..]),
            (Some(other.clone()), &["lab:read"][..]),
            (Some(other), &["lab"][..]),
            (Some(owner.clone()), &["lab"][..]),
        ] {
            for (action, params) in [(list, json!({})), (add, loadout.clone())] {
                let (status, body) =
                    execute_as(&state, identity.clone(), scopes, action, params).await;
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{scopes:?} {action:?} {body}"
                );
            }
        }
        assert!(!config.exists(), "a refused change must not be written");

        let admin = &["lab:admin"][..];
        let (status, body) =
            execute_as(&state, Some(owner.clone()), admin, add, loadout.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = execute_as(&state, Some(owner), admin, list, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["result"][0]["name"], "focus", "{body}");
    }

    // `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
    // which `proxy-testkit` is the documented switch for. Gating here keeps the
    // gateway crate out of the ordinary slice builds the feature contract isolates.
    #[cfg(feature = "proxy-testkit")]
    #[tokio::test]
    async fn palette_catalog_includes_configured_upstream_mcp_tools() {
        let runtime = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        runtime.swap(Some(Arc::clone(&pool))).await;
        let manager = test_gateway_manager(
            std::env::temp_dir().join("palette-upstream-catalog.toml"),
            runtime,
        );
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                code_mode: CodeModeConfig {
                    enabled: true,
                    ..CodeModeConfig::default()
                },
                upstream: vec![test_upstream_config("github")],
                ..GatewayConfig::default()
            })
            .await;
        pool.insert_entry_for_test("github", healthy_upstream_entry("github", "search_repos"))
            .await;

        let state =
            AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        let entries = value["entries"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|entry| entry["id"] == "labby:demo::echo.run"),
            "first-party Labby actions should remain in the launcher catalog"
        );
        let upstream = entries
            .iter()
            .find(|entry| entry["id"] == "mcp:github::search_repos")
            .expect("configured upstream MCP tool should be present");
        assert_eq!(upstream["kind"], "mcpTool");
        assert_eq!(upstream["source"], "github");
        assert!(upstream.get("inputSchema").is_none() || upstream["inputSchema"].is_null());
    }

    // `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
    // which `proxy-testkit` is the documented switch for. Gating here keeps the
    // gateway crate out of the ordinary slice builds the feature contract isolates.
    #[cfg(feature = "proxy-testkit")]
    #[tokio::test]
    async fn palette_schema_returns_lazy_labby_and_upstream_schemas() {
        let runtime = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        runtime.swap(Some(Arc::clone(&pool))).await;
        let manager =
            test_gateway_manager(std::env::temp_dir().join("palette-schema.toml"), runtime);
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                code_mode: CodeModeConfig {
                    enabled: true,
                    ..CodeModeConfig::default()
                },
                upstream: vec![test_upstream_config("github")],
                ..GatewayConfig::default()
            })
            .await;
        pool.insert_entry_for_test(
            "github",
            healthy_upstream_entry_with_schema(
                "github",
                "search_repos",
                Some(json!({
                    "type": "object",
                    "properties": { "q": { "type": "string" } },
                    "required": ["q"]
                })),
            ),
        )
        .await;

        let state =
            AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let labby = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/schema?id=labby:demo::echo.run")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(labby.status(), StatusCode::OK);
        let body = axum::body::to_bytes(labby.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["inputSchema"]["required"][0], "name");

        let upstream = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/schema?id=mcp:github::search_repos")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(upstream.status(), StatusCode::OK);
        let body = axum::body::to_bytes(upstream.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["inputSchema"]["required"][0], "q");
    }

    // `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
    // which `proxy-testkit` is the documented switch for. Gating here keeps the
    // gateway crate out of the ordinary slice builds the feature contract isolates.
    #[cfg(feature = "proxy-testkit")]
    #[tokio::test]
    async fn palette_descriptor_returns_the_bounded_live_mcp_contract() {
        let runtime = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        runtime.swap(Some(Arc::clone(&pool))).await;
        let manager = test_gateway_manager(
            std::env::temp_dir().join("palette-descriptor.toml"),
            runtime,
        );
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                code_mode: CodeModeConfig {
                    enabled: true,
                    ..CodeModeConfig::default()
                },
                upstream: vec![test_upstream_config("github")],
                ..GatewayConfig::default()
            })
            .await;
        pool.insert_entry_for_test(
            "github",
            healthy_upstream_entry_with_schema(
                "github",
                "search_repos",
                Some(json!({
                    "type": "object",
                    "properties": {"q": {"type": "string"}},
                    "required": ["q"]
                })),
            ),
        )
        .await;

        let state =
            AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
        let app = build_router_with_bearer(state, Some("test-token".into()), None);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/descriptor?id=mcp:github::search_repos")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["contractVersion"], 1);
        assert_eq!(value["id"], "mcp:github::search_repos");
        assert_eq!(value["upstream"], "github");
        assert_eq!(value["tool"], "search_repos");
        assert_eq!(value["inputSchema"]["required"][0], "q");
        assert_eq!(value["destructive"], false);
        assert_eq!(value["contractHash"].as_str().unwrap().len(), 64);
        assert!(
            value["catalogRevision"]
                .as_str()
                .unwrap()
                .starts_with("pool:")
        );
    }

    #[tokio::test]
    async fn palette_catalog_has_private_cache_headers_and_304() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-cache.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let first = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let etag = first.headers().get(header::ETAG).cloned().expect("etag");
        let cache_control = first
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
            .unwrap();
        assert!(cache_control.contains("private"));
        assert!(cache_control.contains("stale-while-revalidate"));

        let second = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .header(header::IF_NONE_MATCH, etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    }

    // `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
    // which `proxy-testkit` is the documented switch for. Gating here keeps the
    // gateway crate out of the ordinary slice builds the feature contract isolates.
    #[cfg(feature = "proxy-testkit")]
    #[tokio::test]
    async fn palette_catalog_filters_disabled_and_priority_zero_upstreams() {
        let runtime = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        runtime.swap(Some(Arc::clone(&pool))).await;
        let manager = test_gateway_manager(
            std::env::temp_dir().join("palette-filtered-upstreams.toml"),
            runtime,
        );
        let mut disabled = test_upstream_config("disabled");
        disabled.enabled = false;
        let mut hidden = test_upstream_config("hidden");
        hidden.priority = 0.0;
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                code_mode: CodeModeConfig {
                    enabled: true,
                    ..CodeModeConfig::default()
                },
                upstream: vec![disabled, hidden, test_upstream_config("visible")],
                ..GatewayConfig::default()
            })
            .await;
        pool.insert_entry_for_test("disabled", healthy_upstream_entry("disabled", "tool"))
            .await;
        pool.insert_entry_for_test("hidden", healthy_upstream_entry("hidden", "tool"))
            .await;
        pool.insert_entry_for_test("visible", healthy_upstream_entry("visible", "tool"))
            .await;

        let state =
            AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
        let app = build_router_with_bearer(state, Some("test-token".into()), None);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        let entries = value["entries"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|entry| entry["id"] == "mcp:visible::tool")
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry["id"] == "mcp:hidden::tool")
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry["id"] == "mcp:disabled::tool")
        );
    }

    #[tokio::test]
    async fn palette_search_filters_and_ranks_launcher_entries() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-search.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/search?q=echo.run&limit=5")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        let entries = value["entries"].as_array().unwrap();
        assert_eq!(entries[0]["id"], "labby:demo::echo.run");
        assert!(
            !entries
                .iter()
                .any(|entry| entry["id"] == "labby:demo::admin.run")
        );
        assert!(entries.len() <= 5);
    }

    #[test]
    fn exact_launcher_queries_require_complete_namespaced_ids() {
        assert!(super::exact_launcher_query("mcp:github::ping", "mcp:"));
        assert!(super::exact_launcher_query("MCP:github::ping", "mcp:"));
        assert!(super::exact_launcher_query(
            "labby:demo::echo.run",
            "labby:"
        ));
        for query in [
            "ping",
            "github::ping",
            "mcp:github",
            "mcp:::ping",
            "mcp:github::",
            "MCP:github::",
            "mcp:github::ping::extra",
            "MCP:github::ping::extra",
        ] {
            assert!(!super::exact_launcher_query(query, "mcp:"), "{query}");
        }
    }

    #[tokio::test]
    async fn exact_labby_search_preserves_read_and_admin_filters() {
        for (scopes, id, expected_count, forbidden) in [
            (vec!["mcp:read"], "labby:demo::echo.run", 1, false),
            (vec!["mcp:read"], "labby:demo::admin.run", 0, false),
            (vec!["mcp:read"], "labby:demo::missing", 0, false),
            (vec!["mcp:read"], "labby:Demo::Echo.run", 0, false),
            (vec!["mcp:read"], "LABBY:demo::echo.run", 0, false),
            (vec!["mcp:write"], "labby:demo::echo.run", 0, true),
            (vec!["mcp:write"], "mcp:github::ping", 0, true),
        ] {
            let auth = AuthContext {
                sub: "alice".to_string(),
                actor_key: None,
                scopes: scopes.into_iter().map(str::to_string).collect(),
                issuer: "test".to_string(),
                via_session: false,
                csrf_token: None,
                email: None,
            };
            // No gateway manager: a local action must not hydrate gateway catalogs.
            let response = super::search(
                axum::extract::State(AppState::from_registry(test_registry())),
                axum::http::HeaderMap::new(),
                Some(axum::Extension(auth)),
                axum::extract::Query(super::SearchQuery {
                    q: id.to_string(),
                    limit: 0,
                }),
            )
            .await;
            if forbidden {
                assert_eq!(response.unwrap_err().body()["kind"], "forbidden");
            } else {
                let response = response.unwrap();
                let body = axum::body::to_bytes(response.into_body(), 8_192)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["entries"].as_array().unwrap().len(), expected_count);
            }
        }
    }

    #[cfg(feature = "proxy-testkit")]
    #[tokio::test]
    async fn exact_search_uses_only_selected_snapshot_entries_with_code_mode_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        runtime.swap(Some(Arc::clone(&pool))).await;
        let manager = test_gateway_manager(directory.path().join("gateway.toml"), runtime);
        let mut disabled = test_upstream_config("disabled");
        disabled.enabled = false;
        let mut hidden = test_upstream_config("hidden");
        hidden.priority = 0.0;
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                code_mode: CodeModeConfig {
                    enabled: false,
                    ..CodeModeConfig::default()
                },
                upstream: vec![
                    test_upstream_config("github"),
                    test_upstream_config("unrelated"),
                    disabled,
                    hidden,
                ],
                ..GatewayConfig::default()
            })
            .await;
        let mut selected =
            healthy_upstream_entry_with_schema("github", "ping", Some(json!({"type":"object"})));
        let poison = healthy_upstream_entry_with_schema(
            "github",
            "poison",
            Some(json!({"description":"x".repeat(70_000)})),
        );
        selected.tools.extend(poison.tools);
        pool.insert_entry_for_test("github", selected).await;
        pool.insert_entry_for_test(
            "unrelated",
            healthy_upstream_entry_with_schema(
                "unrelated",
                "poison",
                Some(json!({"description":"x".repeat(70_000)})),
            ),
        )
        .await;
        pool.insert_entry_for_test("disabled", healthy_upstream_entry("disabled", "ping"))
            .await;
        pool.insert_entry_for_test("hidden", healthy_upstream_entry("hidden", "ping"))
            .await;
        let state =
            AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
        for (granted, expected_count) in [("github", 1), ("unrelated", 0)] {
            let auth = AuthContext {
                sub: "alice".to_string(),
                actor_key: None,
                scopes: vec!["mcp:read".to_string(), format!("gateway:{granted}")],
                issuer: "test".to_string(),
                via_session: false,
                csrf_token: None,
                email: None,
            };
            let response = super::search(
                axum::extract::State(state.clone()),
                axum::http::HeaderMap::new(),
                Some(axum::Extension(auth)),
                axum::extract::Query(super::SearchQuery {
                    q: "mcp:github::ping".to_string(),
                    limit: 1,
                }),
            )
            .await
            .unwrap();
            let body = axum::body::to_bytes(response.into_body(), 8_192)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["entries"].as_array().unwrap().len(), expected_count);
        }
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        for (id, expected_count) in [
            ("mcp:github::ping", 1),
            ("mcp:GitHub::Ping", 0),
            ("MCP:github::ping", 0),
            ("labby:demo::echo.run", 1),
            ("mcp:github::missing", 0),
            ("mcp:unknown::ping", 0),
            ("mcp:disabled::ping", 0),
            ("mcp:hidden::ping", 0),
        ] {
            let uri = format!("/v1/palette/search?q={id}&limit=0");
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(&uri)
                        .header(header::AUTHORIZATION, "Bearer test-token")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{id}");
            let etag = response.headers()[header::ETAG].clone();
            let body = axum::body::to_bytes(response.into_body(), 8_192)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            let entries = body["entries"].as_array().unwrap();
            assert_eq!(entries.len(), expected_count, "{id}");
            if let Some(entry) = entries.first() {
                assert_eq!(entry["id"], id);
                assert_eq!(entry.get("inputSchema"), Some(&Value::Null));
                assert_eq!(entry["contractHash"].as_str().unwrap().len(), 64);
                assert_eq!(entry["schemaFingerprint"].as_str().unwrap().len(), 64);
            }
            let cached = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(&uri)
                        .header(header::AUTHORIZATION, "Bearer test-token")
                        .header(header::IF_NONE_MATCH, etag)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        }
        let unauthorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/search?q=mcp:github::ping")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        // A fuzzy search still inspects every matching snapshot entry and detects
        // the poison schemas, proving exact searches above did not process them.
        let full = app
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/search?q=poison")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(full.status(), StatusCode::OK);
        let body = axum::body::to_bytes(full.into_body(), 8_192).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["kind"], "descriptor_unsupported");
    }

    #[test]
    fn palette_search_ranks_case_insensitive_partial_mcp_tool_matches() {
        let (entries, truncated) = search_entries(
            vec![
                LauncherEntryView::McpTool(labby_gateway::gateway::palette::McpToolLauncherEntry {
                    id: "mcp:github::list_issues".to_string(),
                    label: "list_issues".to_string(),
                    description: "List repository issues".to_string(),
                    source: "github".to_string(),
                    destructive: false,
                    input_schema: None,
                    schema_fingerprint: None,
                    contract_hash: "a".repeat(64),
                    upstream: "github".to_string(),
                    tool: "list_issues".to_string(),
                }),
                LauncherEntryView::McpTool(labby_gateway::gateway::palette::McpToolLauncherEntry {
                    id: "mcp:github::search_repos".to_string(),
                    label: "search_repos".to_string(),
                    description: "Search repositories".to_string(),
                    source: "github".to_string(),
                    destructive: false,
                    input_schema: None,
                    schema_fingerprint: None,
                    contract_hash: "b".repeat(64),
                    upstream: "github".to_string(),
                    tool: "search_repos".to_string(),
                }),
            ],
            "SeArCh",
            10,
        );

        assert_eq!(entry_id(&entries[0]), "mcp:github::search_repos");
        assert_eq!(entries.len(), 1);
        assert!(!truncated, "filtering alone must not imply truncation");

        let (_, truncated) = search_entries(vec![entries[0].clone(), entries[0].clone()], "", 1);
        assert!(truncated);
    }

    #[test]
    fn palette_catalog_fingerprint_changes_when_visible_metadata_changes() {
        let mut entry = labby_gateway::gateway::palette::McpToolLauncherEntry {
            id: "mcp:github::search_repos".to_string(),
            label: "search_repos".to_string(),
            description: "Search repositories".to_string(),
            source: "github".to_string(),
            destructive: false,
            input_schema: None,
            schema_fingerprint: None,
            contract_hash: "a".repeat(64),
            upstream: "github".to_string(),
            tool: "search_repos".to_string(),
        };
        let first = catalog_fingerprint(&[LauncherEntryView::McpTool(entry.clone())]);
        entry.description = "Search GitHub repositories".to_string();
        let second = catalog_fingerprint(&[LauncherEntryView::McpTool(entry)]);

        assert_ne!(first, second);
    }

    #[tokio::test]
    async fn palette_execute_dispatches_labby_registry_action() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-labby-execute.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);
        let catalog_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/palette/catalog")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(catalog_response.status(), StatusCode::OK);
        let catalog_body = axum::body::to_bytes(catalog_response.into_body(), usize::MAX)
            .await
            .unwrap();
        let catalog: Value = serde_json::from_slice(&catalog_body).unwrap();
        let contract_hash = catalog["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == "labby:demo::echo.run")
            .and_then(|entry| entry["contractHash"].as_str())
            .expect("Labby action catalog contract hash")
            .to_string();

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/palette/execute")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "id": "labby:demo::echo.run",
                            "params": {"name": "labby"},
                            "expectedContractHash": contract_hash,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["id"], "labby:demo::echo.run");
        assert_eq!(value["result"]["name"], "labby");
        assert_eq!(value["receipt"]["contractHash"], contract_hash);
        assert_eq!(value["receipt"]["executionMode"], "labby_action");
        assert!(value["receipt"].get("llmInvocations").is_none());
        assert!(value["receipt"].get("auditId").is_none());
    }

    /// The palette is one more way to the same actions, not a way around who may
    /// use them.
    #[tokio::test]
    async fn palette_execute_runs_snippet_actions_as_the_caller() {
        let home = tempfile::tempdir().unwrap();
        let _home = crate::dispatch::helpers::TestLabHomeGuard::set(home.path().to_path_buf());
        let manager = Arc::new(test_gateway_manager(
            home.path().join("palette-snippets.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
        let body = "async () => ({ ok: true })";
        let create = |extra: Value| {
            let mut params = json!({"name": "from-palette", "body": body});
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            params
        };
        let saved = home.path().join("snippets/from-palette.md");
        let outcome = |status: StatusCode| (status, saved.exists());
        for (scope, action, params, expected) in [
            (
                "lab:read",
                "snippets.create",
                create(json!({})),
                (StatusCode::FORBIDDEN, false),
            ),
            (
                "lab:read",
                "snippets.exec",
                json!({"name": "inline", "body": body}),
                (StatusCode::FORBIDDEN, false),
            ),
            (
                "lab",
                "snippets.create",
                create(json!({"force": true})),
                (StatusCode::FORBIDDEN, false),
            ),
            (
                "lab",
                "snippets.create",
                create(json!({"shadow_builtin": true})),
                (StatusCode::FORBIDDEN, false),
            ),
            (
                "lab",
                "snippets.create",
                create(json!({})),
                (StatusCode::OK, true),
            ),
        ] {
            let auth = AuthContext {
                sub: "user".to_string(),
                actor_key: None,
                scopes: vec![scope.to_string()],
                issuer: "test".to_string(),
                via_session: false,
                csrf_token: None,
                email: None,
            };
            let id = format!("labby:snippets::{action}");
            let spec = crate::dispatch::snippets::ACTIONS
                .iter()
                .find(|spec| spec.name == action)
                .unwrap();
            let fingerprint = labby_action_schema(spec)
                .as_ref()
                .map(stable_json_fingerprint);
            let request = json!({
                "id": id,
                "params": params,
                "expectedContractHash": labby_action_contract_hash(&id, spec, fingerprint.as_deref()),
                "confirmDestructive": true,
            });
            let app = super::routes(state.clone())
                .router
                .layer(axum::Extension(auth))
                .with_state(state.clone());
            let response = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/execute")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(request.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let answer = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                outcome(status),
                expected,
                "{scope} {action}: {}",
                String::from_utf8_lossy(&answer)
            );
        }
    }

    #[tokio::test]
    async fn palette_execute_validates_labby_action_params() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-labby-validate.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);
        let input_schema = labby_action_schema(&TEST_ACTIONS[0]);
        let schema_fingerprint = input_schema.as_ref().map(stable_json_fingerprint);
        let contract_hash = labby_action_contract_hash(
            "labby:demo::echo.run",
            &TEST_ACTIONS[0],
            schema_fingerprint.as_deref(),
        );

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/palette/execute")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "id": "labby:demo::echo.run",
                            "params": {},
                            "expectedContractHash": contract_hash,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["kind"], "missing_param");
        assert!(value.get("receipt").is_none());
    }

    #[tokio::test]
    async fn palette_execute_rejects_a_stale_labby_action_contract() {
        let manager = Arc::new(test_gateway_manager(
            std::env::temp_dir().join("palette-labby-stale.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
        let app = build_router_with_bearer(state, Some("test-token".into()), None);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/palette/execute")
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "id": "labby:demo::echo.run",
                            "params": {"name": "must-not-dispatch"},
                            "expectedContractHash": "a".repeat(64),
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["kind"], "contract_changed");
        assert!(value.get("receipt").is_none());
    }

    #[tokio::test]
    async fn palette_catalog_hides_admin_labby_actions_from_non_admin_callers() {
        let state = AppState::from_registry(test_registry());
        let auth = AuthContext {
            sub: "user".to_string(),
            actor_key: None,
            scopes: vec!["lab:read".to_string()],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let mut catalog = LauncherCatalogView {
            fingerprint: String::new(),
            entries: Vec::new(),
            truncated: false,
        };
        append_labby_actions(&mut catalog, &state, Some(&auth));

        assert!(
            catalog
                .entries
                .iter()
                .any(|entry| entry_id(entry) == "labby:demo::echo.run")
        );
        assert!(
            !catalog
                .entries
                .iter()
                .any(|entry| entry_id(entry) == "labby:demo::admin.run")
        );
    }

    #[tokio::test]
    async fn palette_catalog_does_not_expose_retired_setup_plugin_lifecycle_actions() {
        let state = AppState::from_registry(build_default_registry());
        let auth = AuthContext {
            sub: "admin".to_string(),
            actor_key: None,
            scopes: vec!["lab:read".to_string(), "lab:admin".to_string()],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let mut catalog = LauncherCatalogView {
            fingerprint: String::new(),
            entries: Vec::new(),
            truncated: false,
        };
        append_labby_actions(&mut catalog, &state, Some(&auth));

        assert!(
            catalog
                .entries
                .iter()
                .any(|entry| entry_id(entry) == "labby:setup::state")
        );
        assert!(
            !catalog
                .entries
                .iter()
                .any(|entry| entry_id(entry) == "labby:setup::plugin.install")
        );
    }
}
