use std::path::{Path, PathBuf};

use fd_lock::RwLock;

use crate::upstream::spawn_guard;
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{
    GatewayConfig, GatewayLoadoutConfig, GatewayPreferences, IN_PROCESS_UPSTREAM_PREFIX,
    ProtectedMcpRouteConfig, ProtectedMcpRouteEffectiveTarget, ProtectedMcpRouteTarget,
    UpstreamConfig, UpstreamImportTombstone, UpstreamTransport,
};

use super::params::GatewayUpdatePatch;

pub fn load_gateway_config(path: &Path) -> Result<GatewayConfig, ToolError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            refuse_emptied_config(path, &raw)?;
            parse_gateway_config(&raw, path)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GatewayConfig::default()),
        Err(e) => Err(ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to read {}: {e}", path.display()),
        }),
    }
}

/// Refuse the blank file a failed save leaves, so neither a reload nor a
/// mutation takes it for a gateway without servers.
pub(crate) fn refuse_emptied_config(path: &Path, raw: &str) -> Result<(), ToolError> {
    match labby_runtime::gateway_config::emptied_config_problem(path, raw) {
        Some(message) => Err(ToolError::InvalidParam {
            message,
            param: "config.toml".to_string(),
        }),
        None => Ok(()),
    }
}

/// The path to the one host-owned table the gateway runs on.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct HostTables {
    mcp: HostMcp,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct HostMcp {
    extensions: HostExtensions,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct HostExtensions {
    interceptors: labby_runtime::mcp_extensions::interceptors::InterceptorsConfig,
}

/// Parse, normalize, and validate gateway config text already read from `path`.
pub(crate) fn parse_gateway_config(raw: &str, path: &Path) -> Result<GatewayConfig, ToolError> {
    // Before the settings: they can mean something else in another version.
    if let Some(problem) = labby_runtime::gateway_config::unsupported_config_version(raw) {
        return Err(ToolError::InvalidParam {
            message: format!("invalid config {}: {problem}", path.display()),
            param: "config_version".to_string(),
        });
    }
    // The detail names the key and line but never the value: the file can hold
    // secrets, and this message reaches API answers and logs.
    let mut cfg = toml::from_str::<GatewayConfig>(raw).map_err(|_| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!(
            "failed to parse {}: {}",
            path.display(),
            labby_runtime::gateway_config::describe_config_parse_error::<GatewayConfig>(raw)
                .unwrap_or_else(|| "invalid configuration type or syntax".to_string())
        ),
    })?;
    // The host's table, which `GatewayConfig` does not hold as a key of its own.
    // Losing it here would switch every interceptor off on the next reload.
    cfg.interceptors = toml::from_str::<HostTables>(raw)
        .map_err(|_| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!(
                "failed to parse {}: {}",
                path.display(),
                labby_runtime::gateway_config::describe_config_parse_error::<HostTables>(raw)
                    .unwrap_or_else(|| "invalid [mcp.extensions.interceptors]".to_string())
            ),
        })?
        .mcp
        .extensions
        .interceptors;
    cfg.normalize_protected_mcp_routes()
        .map_err(|e| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("invalid config {}: {e}", path.display()),
        })?;
    normalize_config(&mut cfg)?;
    validate_config(&cfg).map_err(|error| name_config_file(error, path))?;
    Ok(cfg)
}

// Gateway-owned top-level keys. This is the labby-gateway FS-store render path
// used by tests and any caller that persists a bare `GatewayConfig`. It edits
// ONLY the gateway-owned sections, preserving every other key (including all
// non-gateway `LabConfig` sections) byte-for-byte.
//
// The PRODUCTION host store (`lab`'s `config_store`) has its own key list and
// shares the edit itself through `config_render::render_owned_config`.
pub(crate) const KNOWN_LAB_CONFIG_KEYS: &[&str] = &[
    "code_mode",
    "mcp_apps",
    "upstream_request_timeout_ms",
    "upstream_relay_timeout_ms",
    "upstream",
    "upstream_import_tombstones",
    "upstream_pending",
    "loadouts",
    "protected_mcp_routes",
    "gateway",
];

/// Compile-time assertion that KNOWN_LAB_CONFIG_KEYS contains no duplicate entries.
///
/// This check runs at compile time via a const evaluation. If you add a key,
/// ensure it does not already appear in the list — the duplicate "code_mode"
/// entry (A-L9) was the original motivation for this guard.
const _: () = {
    let keys = KNOWN_LAB_CONFIG_KEYS;
    let mut i = 0;
    while i < keys.len() {
        let mut j = i + 1;
        while j < keys.len() {
            // const-safe byte-by-byte string comparison
            let a = keys[i].as_bytes();
            let b = keys[j].as_bytes();
            if a.len() == b.len() {
                let mut k = 0;
                let mut equal = true;
                while k < a.len() {
                    if a[k] != b[k] {
                        equal = false;
                        break;
                    }
                    k += 1;
                }
                assert!(!equal, "KNOWN_LAB_CONFIG_KEYS contains a duplicate entry");
            }
            j += 1;
        }
        i += 1;
    }
};

/// Serialize `cfg` to TOML and atomically replace the file at `path`.
pub fn write_gateway_config(path: &Path, cfg: &GatewayConfig) -> Result<(), ToolError> {
    validate_config(cfg)?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to create {}: {e}", parent.display()),
        })?;
    }

    let lock_path = lock_path(path);
    let lock_file = labby_auth::util::open_restricted_lock_file(&lock_path).map_err(|error| {
        ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to open restricted gateway config lock: {error}"),
        }
    })?;
    let mut lock = RwLock::new(lock_file);
    let _guard = lock.try_write().map_err(|_| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("gateway config is locked: {}", lock_path.display()),
    })?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let raw = render_gateway_config(path, cfg)?;

    let mut tmp = labby_runtime::private_temp::new_in(parent).map_err(|e| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to create temp file in {}: {e}", parent.display()),
    })?;

    // O-M4: restrict temp file to 0o600 before writing; config.toml stores
    // upstream env refs and bearer token env names — treat it as a secret file.
    set_file_permissions_600(tmp.path()).map_err(|e| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to restrict temp config permissions: {e}"),
    })?;

    use std::io::Write as _;
    tmp.write_all(raw.as_bytes()).map_err(|e| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to write temp gateway config: {e}"),
    })?;
    tmp.as_file().sync_all().map_err(|e| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to sync temp gateway config: {e}"),
    })?;
    tmp.persist(path).map_err(|e| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to persist {}: {}", path.display(), e.error),
    })?;

    // Ensure the persisted file is 0o600 (rename preserves the temp file's
    // mode on Linux, but an explicit chmod guards against edge cases such as
    // cross-device rename or an existing file being replaced with different mode).
    set_file_permissions_600(path).map_err(|e| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to restrict config permissions: {e}"),
    })?;

    Ok(())
}

fn render_gateway_config(path: &Path, cfg: &GatewayConfig) -> Result<String, ToolError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => {
            refuse_emptied_config(path, &raw)?;
            raw
        }
        Err(_) => String::new(),
    };
    let parse = |raw: &str| {
        let mut cfg = toml::from_str::<GatewayConfig>(raw)?;
        cfg.normalize_protected_mcp_routes()?;
        Ok(cfg)
    };
    let render = |raw: &str| {
        super::config_render::render_owned_config(raw, cfg, KNOWN_LAB_CONFIG_KEYS, &[], parse)
    };
    // Settings that cannot be loaded cannot be compared with `cfg`: replace
    // them, and keep the other sections when the file is at least valid TOML.
    render(&raw)
        .or_else(|_| {
            let mut others = raw.parse::<toml_edit::DocumentMut>().unwrap_or_default();
            others
                .as_table_mut()
                .retain(|key, _| !KNOWN_LAB_CONFIG_KEYS.contains(&key));
            render(&others.to_string())
        })
        .map_err(|error| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to render gateway config: {error}"),
        })
}

pub fn insert_upstream(cfg: &mut GatewayConfig, upstream: UpstreamConfig) -> Result<(), ToolError> {
    validate_upstream(&upstream, &cfg.gateway)?;
    if cfg
        .upstream
        .iter()
        .any(|existing| existing.name == upstream.name)
    {
        return Err(ToolError::Conflict {
            message: format!("A gateway named {} already exists.", upstream.name),
            existing_id: upstream.name.clone(),
        });
    }
    validate_managed_launch_target(&upstream)?;
    cfg.upstream_import_tombstones
        .retain(|tombstone| !tombstone_matches_upstream(tombstone, &upstream));
    cfg.upstream.push(upstream);
    Ok(())
}

pub(crate) fn update_upstream(
    cfg: &mut GatewayConfig,
    name: &str,
    patch: GatewayUpdatePatch,
) -> Result<(), ToolError> {
    let index = cfg
        .upstream
        .iter()
        .position(|existing| existing.name == name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("gateway `{name}` not found"),
        })?;

    let current = &cfg.upstream[index];
    let launch_target_changed = patch
        .command
        .as_ref()
        .is_some_and(|command| command != &current.command)
        || patch
            .args
            .as_ref()
            .is_some_and(|args| args != &current.args);
    let renamed_to = patch.name.clone().filter(|new_name| new_name != name);
    if renamed_to.is_some() {
        ensure_no_startup_mounted_subset_depends_on(cfg, name, "rename")?;
    }
    if patch.code_mode.is_some() {
        return Err(ToolError::InvalidParam {
            message: "code_mode config is gateway-wide; use gateway.code_mode.set instead of gateway.update"
                .to_string(),
            param: "code_mode".to_string(),
        });
    }
    if let Some(new_name) = patch.name {
        if new_name != name
            && cfg
                .upstream
                .iter()
                .any(|existing| existing.name == new_name)
        {
            return Err(ToolError::InvalidParam {
                message: format!("gateway `{new_name}` already exists"),
                param: "name".to_string(),
            });
        }
        cfg.upstream[index].name = new_name;
    }
    if let Some(display_name) = patch.display_name {
        cfg.upstream[index].display_name = display_name
            .map(|label| label.trim().to_string())
            .filter(|label| !label.is_empty());
    }
    if let Some(enabled) = patch.enabled {
        cfg.upstream[index].enabled = enabled;
    }
    let mut moved = false;
    if let Some(url) = patch.url {
        moved = cfg.upstream[index].url != url;
        cfg.upstream[index].url = url;
    }
    if let Some(command) = patch.command {
        if command.is_none() {
            // Only a launched server has these.
            cfg.upstream[index].secret_env.clear();
        }
        cfg.upstream[index].command = command;
    }
    if let Some(args) = patch.args {
        cfg.upstream[index].args = args;
    }
    if let Some(bearer_token_env) = patch.bearer_token_env {
        cfg.upstream[index].bearer_token_env = bearer_token_env;
    }
    if let Some(headers_env) = patch.headers_env {
        cfg.upstream[index].headers_env = headers_env;
    }
    if let Some(env) = patch.env {
        let upstream = &mut cfg.upstream[index];
        upstream
            .secret_env
            .retain(|name, _| !env.contains_key(name));
        upstream.env = env;
    }
    if let Some(headers) = patch.headers {
        cfg.upstream[index].headers = headers;
    }
    if let Some(agent_host_url) = patch.agent_host_url {
        cfg.upstream[index].agent_host_url = agent_host_url;
    } else if cfg.upstream[index].configured_agent_host().is_err()
        || (moved && !cfg.upstream[index].agent_host_is_beside_mcp())
    {
        // The link now points somewhere else, or may, so the old Labby's
        // address must neither receive the new link's token nor block the edit.
        cfg.upstream[index].agent_host_url = None;
    }
    if let Some(proxy_resources) = patch.proxy_resources {
        cfg.upstream[index].proxy_resources = proxy_resources;
    }
    if let Some(proxy_prompts) = patch.proxy_prompts {
        cfg.upstream[index].proxy_prompts = proxy_prompts;
    }
    if let Some(proxy_skills) = patch.proxy_skills {
        cfg.upstream[index].proxy_skills = proxy_skills;
    }
    if let Some(proxy_apps) = patch.proxy_apps {
        cfg.upstream[index].proxy_apps = proxy_apps;
    }
    if let Some(share_with_members) = patch.share_with_members {
        cfg.upstream[index].share_with_members = share_with_members;
    }
    // All four exposure fields share one tri-state: null = expose all,
    // [] = expose none, values = allowlist. `deserialize_nullable` on the patch
    // distinguishes an explicit null (clear the filter) from an absent field,
    // so collapsing [] to None is never needed to express "remove filter" —
    // and doing so silently inverted an operator's explicit hide-everything
    // decision into expose-everything (bead lab-sc8ba).
    if let Some(expose_tools) = patch.expose_tools {
        cfg.upstream[index].expose_tools = expose_tools;
    }
    if let Some(expose_resources) = patch.expose_resources {
        cfg.upstream[index].expose_resources = expose_resources;
    }
    if let Some(expose_prompts) = patch.expose_prompts {
        cfg.upstream[index].expose_prompts = expose_prompts;
    }
    if let Some(expose_skills) = patch.expose_skills {
        cfg.upstream[index].expose_skills = expose_skills;
    }
    if let Some(oauth) = patch.oauth {
        cfg.upstream[index].oauth = oauth;
    }
    let upstream = &cfg.upstream[index];
    validate_upstream(upstream, &cfg.gateway)?;
    // A metadata-only edit, including disabling a broken entry, must remain
    // possible even when the operator-provisioned files are unavailable.
    if launch_target_changed {
        validate_managed_launch_target(upstream)?;
    }
    if let Some(new_name) = renamed_to {
        cascade_upstream_rename(cfg, name, &new_name);
    }
    Ok(())
}

fn cascade_upstream_rename(cfg: &mut GatewayConfig, old_name: &str, new_name: &str) {
    for route in &mut cfg.protected_mcp_routes {
        if route.upstream.as_deref() == Some(old_name) {
            route.upstream = Some(new_name.to_string());
        }
        if let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &mut route.target {
            for upstream in &mut target.upstreams {
                if upstream == old_name {
                    *upstream = new_name.to_string();
                }
            }
        }
    }
}

pub fn remove_upstream(cfg: &mut GatewayConfig, name: &str) -> Result<UpstreamConfig, ToolError> {
    ensure_no_startup_mounted_subset_depends_on(cfg, name, "remove")?;
    let index = cfg
        .upstream
        .iter()
        .position(|existing| existing.name == name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("gateway `{name}` not found"),
        })?;
    let removed = cfg.upstream.remove(index);
    cascade_upstream_removal(cfg, name);
    Ok(removed)
}

/// IDs a protected route pins, either inline or through its named loadout.
pub(super) fn protected_upstream_ids<'a>(
    route: &'a ProtectedMcpRouteConfig,
    loadouts: &'a [GatewayLoadoutConfig],
) -> &'a [String] {
    let Some(target) = route.gateway_subset_target().filter(|_| route.enabled) else {
        return &[];
    };
    match &target.loadout {
        Some(name) => loadouts
            .iter()
            .find(|loadout| loadout.name == *name)
            .map_or(&[], |loadout| loadout.upstreams.as_slice()),
        None => &target.upstreams,
    }
}

/// Gateway-subset routes are mounted when the Axum router starts. Updating
/// their upstream membership without rebuilding that router leaves live
/// requests on the old scope, so make the restart boundary explicit rather
/// than persisting a misleading partial live update.
pub(super) fn ensure_no_startup_mounted_subset_depends_on(
    cfg: &GatewayConfig,
    upstream: &str,
    operation: &str,
) -> Result<(), ToolError> {
    let affected = cfg.protected_mcp_routes.iter().find(|route| {
        protected_upstream_ids(route, &cfg.loadouts)
            .iter()
            .any(|name| name == upstream)
    });
    let Some(route) = affected else {
        return Ok(());
    };
    Err(ToolError::Sdk {
        sdk_kind: "restart_required".to_string(),
        message: format!(
            "cannot {operation} gateway `{upstream}` while protected gateway_subset route `{}` references its ID. To change the label, set display_name. To change or remove the ID, update the route and restart Labby first",
            route.name
        ),
    })
}

fn cascade_upstream_removal(cfg: &mut GatewayConfig, removed_name: &str) {
    cfg.protected_mcp_routes.retain_mut(|route| {
        if route.upstream.as_deref() == Some(removed_name) {
            return false;
        }

        let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &mut route.target else {
            return true;
        };
        target.upstreams.retain(|upstream| upstream != removed_name);
        !target.upstreams.is_empty() || !target.services.is_empty() || target.expose_code_mode
    });
}

pub fn tombstone_removed_import(cfg: &mut GatewayConfig, removed: &UpstreamConfig) {
    let Some(imported_from) = removed.imported_from.clone() else {
        return;
    };
    cfg.upstream_import_tombstones
        .retain(|tombstone| !tombstone_matches_upstream(tombstone, removed));
    cfg.upstream_import_tombstones
        .push(UpstreamImportTombstone::now(&removed.name, imported_from));
}

pub(crate) fn tombstone_matches_upstream(
    tombstone: &UpstreamImportTombstone,
    upstream: &UpstreamConfig,
) -> bool {
    if tombstone.name == upstream.name {
        let Some(source) = upstream.imported_from.as_ref() else {
            return true;
        };
        return tombstone_source_matches_upstream(tombstone, source)
            && tombstone
                .imported_from
                .server_name
                .as_deref()
                .is_none_or(|server_name| source.server_name.as_deref() == Some(server_name))
            && tombstone_transport_matches_upstream(tombstone, upstream);
    }

    let Some(source) = upstream.imported_from.as_ref() else {
        return false;
    };
    tombstone_source_matches_upstream(tombstone, source)
        && tombstone.imported_from.server_name.is_some()
        && tombstone.imported_from.server_name == source.server_name
        && tombstone_transport_matches_upstream(tombstone, upstream)
}

fn tombstone_source_matches_upstream(
    tombstone: &UpstreamImportTombstone,
    source: &labby_runtime::gateway_config::ImportSource,
) -> bool {
    tombstone.imported_from.client == source.client && tombstone.imported_from.path == source.path
}

fn tombstone_transport_matches_upstream(
    tombstone: &UpstreamImportTombstone,
    upstream: &UpstreamConfig,
) -> bool {
    let Some(tombstone_fingerprint) = tombstone.imported_from.transport_fingerprint.as_deref()
    else {
        return true;
    };
    upstream
        .imported_from
        .as_ref()
        .and_then(|source| source.transport_fingerprint.as_deref())
        .is_none_or(|fingerprint| fingerprint == tombstone_fingerprint)
}

pub fn insert_loadout(
    cfg: &mut GatewayConfig,
    mut loadout: GatewayLoadoutConfig,
) -> Result<GatewayLoadoutConfig, ToolError> {
    normalize_loadout(&mut loadout)?;
    if cfg
        .loadouts
        .iter()
        .any(|existing| existing.name == loadout.name)
    {
        return Err(ToolError::Conflict {
            message: format!("loadout `{}` already exists", loadout.name),
            existing_id: loadout.name.clone(),
        });
    }
    cfg.loadouts.push(loadout.clone());
    validate_loadouts(cfg)?;
    Ok(loadout)
}

pub fn update_loadout(
    cfg: &mut GatewayConfig,
    name: &str,
    mut loadout: GatewayLoadoutConfig,
) -> Result<GatewayLoadoutConfig, ToolError> {
    let index = cfg
        .loadouts
        .iter()
        .position(|existing| existing.name == name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!(
                "loadout `{name}` not found; run `gateway.loadout.list` or `labby loadout list` to discover valid names"
            ),
        })?;
    normalize_loadout(&mut loadout)?;
    if loadout.name != name
        && cfg
            .loadouts
            .iter()
            .any(|existing| existing.name == loadout.name)
    {
        return Err(ToolError::Conflict {
            message: format!("loadout `{}` already exists", loadout.name),
            existing_id: loadout.name.clone(),
        });
    }
    cfg.loadouts[index] = loadout.clone();
    if loadout.name != name {
        for route in &mut cfg.protected_mcp_routes {
            let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &mut route.target else {
                continue;
            };
            if target.loadout.as_deref() == Some(name) {
                target.loadout = Some(loadout.name.clone());
            }
        }
    }
    validate_loadouts(cfg)?;
    validate_protected_route_loadout_references(cfg)?;
    Ok(loadout)
}

pub fn remove_loadout(
    cfg: &mut GatewayConfig,
    name: &str,
) -> Result<GatewayLoadoutConfig, ToolError> {
    let index = cfg
        .loadouts
        .iter()
        .position(|existing| existing.name == name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!(
                "loadout `{name}` not found; run `gateway.loadout.list` or `labby loadout list` to discover valid names"
            ),
        })?;
    let referenced_by = cfg
        .protected_mcp_routes
        .iter()
        .filter_map(|route| {
            let ProtectedMcpRouteTarget::GatewaySubset(target) = route.target.as_ref()?;
            (target.loadout.as_deref() == Some(name)).then_some(route.name.clone())
        })
        .collect::<Vec<_>>();
    if !referenced_by.is_empty() {
        return Err(ToolError::Conflict {
            message: format!(
                "loadout `{name}` is still referenced by protected MCP route(s) {}; update or remove those routes first",
                referenced_by.join(", ")
            ),
            existing_id: name.to_string(),
        });
    }
    Ok(cfg.loadouts.remove(index))
}

pub fn insert_protected_mcp_route(
    cfg: &mut GatewayConfig,
    mut route: ProtectedMcpRouteConfig,
) -> Result<ProtectedMcpRouteConfig, ToolError> {
    normalize_protected_mcp_route(&mut route)?;
    validate_protected_mcp_route(&route)?;
    validate_protected_route_upstream(cfg, &route)?;
    if cfg
        .protected_mcp_routes
        .iter()
        .any(|existing| existing.name == route.name)
    {
        return Err(ToolError::Conflict {
            message: format!("protected MCP route `{}` already exists", route.name),
            existing_id: route.name.clone(),
        });
    }
    if cfg
        .protected_mcp_routes
        .iter()
        .filter(|existing| existing.enabled && route.enabled)
        .any(|existing| {
            existing
                .public_host
                .eq_ignore_ascii_case(&route.public_host)
                && existing.public_path == route.public_path
        })
    {
        return Err(ToolError::Conflict {
            message: format!(
                "protected MCP route for {}{} already exists",
                route.public_host, route.public_path
            ),
            existing_id: route.name.clone(),
        });
    }
    cfg.protected_mcp_routes.push(route.clone());
    validate_protected_route_loadout_references(cfg)?;
    Ok(route)
}

pub fn update_protected_mcp_route(
    cfg: &mut GatewayConfig,
    name: &str,
    mut route: ProtectedMcpRouteConfig,
) -> Result<ProtectedMcpRouteConfig, ToolError> {
    let index = cfg
        .protected_mcp_routes
        .iter()
        .position(|existing| existing.name == name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("protected MCP route `{name}` not found"),
        })?;
    normalize_protected_mcp_route(&mut route)?;
    validate_protected_mcp_route(&route)?;
    validate_protected_route_upstream(cfg, &route)?;
    if route.name != name
        && cfg
            .protected_mcp_routes
            .iter()
            .any(|existing| existing.name == route.name)
    {
        return Err(ToolError::Conflict {
            message: format!("protected MCP route `{}` already exists", route.name),
            existing_id: route.name.clone(),
        });
    }
    if cfg
        .protected_mcp_routes
        .iter()
        .enumerate()
        .filter(|(existing_index, existing)| {
            *existing_index != index && existing.enabled && route.enabled
        })
        .any(|(_, existing)| {
            existing
                .public_host
                .eq_ignore_ascii_case(&route.public_host)
                && existing.public_path == route.public_path
        })
    {
        return Err(ToolError::Conflict {
            message: format!(
                "protected MCP route for {}{} already exists",
                route.public_host, route.public_path
            ),
            existing_id: route.name.clone(),
        });
    }
    cfg.protected_mcp_routes[index] = route.clone();
    validate_protected_route_loadout_references(cfg)?;
    Ok(route)
}

pub fn remove_protected_mcp_route(
    cfg: &mut GatewayConfig,
    name: &str,
) -> Result<ProtectedMcpRouteConfig, ToolError> {
    let index = cfg
        .protected_mcp_routes
        .iter()
        .position(|existing| existing.name == name)
        .ok_or_else(|| ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("protected MCP route `{name}` not found"),
        })?;
    Ok(cfg.protected_mcp_routes.remove(index))
}

pub fn validate_protected_mcp_routes(routes: &[ProtectedMcpRouteConfig]) -> Result<(), ToolError> {
    let mut names = std::collections::HashSet::new();
    let mut enabled_keys = std::collections::HashSet::new();
    for route in routes {
        validate_protected_mcp_route(route)?;
        if !names.insert(route.name.clone()) {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "protected MCP route `{}` appears more than once",
                    route.name
                ),
                param: "name".to_string(),
            });
        }
        if route.enabled {
            let key = (
                route.public_host.to_ascii_lowercase(),
                route.public_path.clone(),
            );
            if !enabled_keys.insert(key) {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "duplicate enabled protected MCP route for {}{}",
                        route.public_host, route.public_path
                    ),
                    param: "public_path".to_string(),
                });
            }
        }
    }
    Ok(())
}

/// Prefix a validation error read from disk with the file it came from, so a
/// failed reload names both the key and the file. The error kind and `param`
/// stay as they were.
fn name_config_file(error: ToolError, path: &Path) -> ToolError {
    match error {
        ToolError::InvalidParam { message, param } => ToolError::InvalidParam {
            message: format!("invalid config {}: {message}", path.display()),
            param,
        },
        other => other,
    }
}

/// The validation a gateway runs before it accepts a startup config, for hosts
/// that must know the answer without starting one.
pub fn validate_startup_config(mut cfg: GatewayConfig) -> Result<(), ToolError> {
    normalize_config(&mut cfg)?;
    validate_config(&cfg)
}

pub(crate) fn validate_config(cfg: &GatewayConfig) -> Result<(), ToolError> {
    // Startup checks these in `LabConfig::validate`; a reload must too, or
    // SIGUSR1 could apply a timeout startup would have refused.
    cfg.validate_upstream_timeouts().map_err(|error| {
        let param = match error {
            labby_runtime::gateway_config::ConfigError::InvalidUpstreamRelayTimeout { .. } => {
                "upstream_relay_timeout_ms"
            }
            _ => "upstream_request_timeout_ms",
        };
        ToolError::InvalidParam {
            message: error.to_string(),
            param: param.to_string(),
        }
    })?;
    labby_runtime::gateway_config::validate_upstream_max_tools(cfg.gateway.upstream_max_tools)
        .map_err(|error| ToolError::InvalidParam {
            message: error.to_string(),
            param: "gateway.upstream_max_tools".to_string(),
        })?;
    cfg.interceptors
        .validate()
        .map_err(|(param, message)| ToolError::InvalidParam {
            message,
            param: param.to_string(),
        })?;
    validate_code_mode(&cfg.code_mode)?;
    validate_upstreams(&cfg.upstream, &cfg.gateway)?;
    validate_loadouts(cfg)?;
    validate_protected_mcp_routes(&cfg.protected_mcp_routes)?;
    validate_protected_route_loadout_references(cfg)
}

pub(crate) fn normalize_config(cfg: &mut GatewayConfig) -> Result<(), ToolError> {
    for loadout in &mut cfg.loadouts {
        normalize_loadout(loadout)?;
    }
    for route in &mut cfg.protected_mcp_routes {
        normalize_protected_mcp_route(route)?;
    }
    Ok(())
}

fn normalize_loadout(loadout: &mut GatewayLoadoutConfig) -> Result<(), ToolError> {
    loadout.name = loadout.name.trim().to_string();
    loadout.description = loadout
        .description
        .take()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    loadout.upstreams = normalize_name_list(std::mem::take(&mut loadout.upstreams), "upstreams")?;
    loadout.services = normalize_name_list(std::mem::take(&mut loadout.services), "services")?;
    for (items, param) in [
        (&mut loadout.skills, "skills"),
        (&mut loadout.snippets, "snippets"),
        (&mut loadout.files, "files"),
    ] {
        if let Some(list) = items.take() {
            *items = Some(normalize_name_list(list, param)?);
        }
    }
    for binding in &mut loadout.credential_bindings {
        binding.upstream_name = binding.upstream_name.trim().to_owned();
        binding.binding_id = binding.binding_id.trim().to_owned();
    }
    loadout.credential_bindings.sort_by(|left, right| {
        left.upstream_name
            .cmp(&right.upstream_name)
            .then_with(|| left.binding_id.cmp(&right.binding_id))
    });
    Ok(())
}

/// Most single items of one kind in one Loadout.
const MAX_LOADOUT_ITEMS: usize = 1_024;

/// Check the shape of the single items. Whether one exists is not checked: it
/// can be turned off or come back later, and until then it is not reachable.
fn validate_loadout_items(loadout: &GatewayLoadoutConfig) -> Result<(), ToolError> {
    let invalid = |param: &str, message: String| ToolError::InvalidParam {
        message: format!("loadout `{}` {message}", loadout.name),
        param: param.to_string(),
    };
    for (items, param) in [
        (&loadout.skills, "skills"),
        (&loadout.snippets, "snippets"),
        (&loadout.files, "files"),
    ] {
        if items
            .as_ref()
            .is_some_and(|items| items.len() > MAX_LOADOUT_ITEMS)
        {
            return Err(invalid(
                param,
                format!("lists more than {MAX_LOADOUT_ITEMS} {param}"),
            ));
        }
    }
    for uri in loadout.skills.iter().flatten() {
        if !labby_runtime::skills::parse_skill_uri(uri).is_ok_and(|uri| uri.is_skill_md()) {
            return Err(invalid(
                "skills",
                format!(
                    "lists `{uri}`, which is not a skill URI such as `skill://labby/using-labby/SKILL.md`"
                ),
            ));
        }
    }
    for name in loadout.snippets.iter().flatten() {
        if labby_codemode::snippet::store::validate_snippet_name(name).is_err() {
            return Err(invalid(
                "snippets",
                format!("lists `{name}`, which is not a snippet name"),
            ));
        }
    }
    for id in loadout.files.iter().flatten() {
        if id.len() != 26 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(invalid(
                "files",
                format!("lists `{id}`, which is not a File Stash file ID"),
            ));
        }
    }
    // An item that nothing on the route can reach is a mistake worth naming.
    let holds = |items: &Option<Vec<String>>| items.as_ref().is_some_and(|items| !items.is_empty());
    let runs_snippets =
        loadout.expose_code_mode || loadout.services.iter().any(|service| service == "snippets");
    if holds(&loadout.snippets) && !runs_snippets {
        return Err(invalid(
            "snippets",
            "lists snippets but disables Code Mode, which runs them; enable it or clear the list"
                .to_string(),
        ));
    }
    if holds(&loadout.files) && !loadout.expose_resources && !loadout.expose_tools {
        return Err(invalid(
            "files",
            "lists files but disables Resources and Tools; enable one of them or clear the list"
                .to_string(),
        ));
    }
    if !loadout.expose_skills && holds(&loadout.skills) {
        return Err(invalid(
            "skills",
            "lists skills but disables Agent Skills; enable them or clear the list".to_string(),
        ));
    }
    Ok(())
}

fn validate_loadouts(cfg: &GatewayConfig) -> Result<(), ToolError> {
    let upstream_names = cfg
        .upstream
        .iter()
        .map(|upstream| upstream.name.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut names = std::collections::HashSet::new();
    for loadout in &cfg.loadouts {
        let selected_upstreams = loadout
            .upstreams
            .iter()
            .map(String::as_str)
            .collect::<std::collections::HashSet<_>>();
        if loadout.name.is_empty() {
            return Err(ToolError::InvalidParam {
                message: "loadout name must not be empty".to_string(),
                param: "name".to_string(),
            });
        }
        if !names.insert(loadout.name.as_str()) {
            return Err(ToolError::InvalidParam {
                message: format!("loadout `{}` appears more than once", loadout.name),
                param: "name".to_string(),
            });
        }
        validate_loadout_items(loadout)?;
        if loadout.expose_skills && !loadout.expose_resources {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "loadout `{}` exposes Agent Skills but disables Resources; Skills-over-MCP skill files are read through MCP resources, so enable resources or disable skills",
                    loadout.name
                ),
                param: "expose_resources".to_string(),
            });
        }
        if !(loadout.expose_tools
            || loadout.expose_resources
            || loadout.expose_prompts
            || loadout.expose_skills
            || loadout.expose_code_mode)
        {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "loadout `{}` exposes no MCP capability categories; enable at least one of tools, resources, prompts, skills, or Code Mode",
                    loadout.name
                ),
                param: "loadout".to_string(),
            });
        }
        for upstream in &loadout.upstreams {
            if upstream.starts_with(IN_PROCESS_UPSTREAM_PREFIX) {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "loadout `{}` upstream `{upstream}` uses reserved prefix `{IN_PROCESS_UPSTREAM_PREFIX}`; put built-in services in `services` instead",
                        loadout.name
                    ),
                    param: "upstreams".to_string(),
                });
            }
            if !upstream_names.contains(upstream.as_str()) {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "loadout `{}` references unknown upstream `{upstream}`; add the upstream first or remove it from the loadout",
                        loadout.name
                    ),
                    param: "upstreams".to_string(),
                });
            }
        }
        let mut credential_upstreams = std::collections::HashSet::new();
        for binding in &loadout.credential_bindings {
            if binding.generation == 0
                || binding.binding_id.is_empty()
                || binding.binding_id.len() > 256
                || binding.binding_id.chars().any(char::is_control)
            {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "loadout `{}` has an invalid credential binding reference",
                        loadout.name
                    ),
                    param: "credential_bindings".to_string(),
                });
            }
            if !selected_upstreams.contains(binding.upstream_name.as_str()) {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "loadout `{}` binds a credential for unselected upstream `{}`",
                        loadout.name, binding.upstream_name
                    ),
                    param: "credential_bindings".to_string(),
                });
            }
            if !credential_upstreams.insert(binding.upstream_name.as_str()) {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "loadout `{}` has more than one credential binding for upstream `{}`",
                        loadout.name, binding.upstream_name
                    ),
                    param: "credential_bindings".to_string(),
                });
            }
        }
    }
    Ok(())
}

/// A route to a named upstream forwards HTTP requests, so the upstream needs an
/// HTTP address. One that is not configured yet may still be added.
fn validate_protected_route_upstream(
    cfg: &GatewayConfig,
    route: &ProtectedMcpRouteConfig,
) -> Result<(), ToolError> {
    let ProtectedMcpRouteEffectiveTarget::Upstream { name } = route.effective_target() else {
        return Ok(());
    };
    let forwardable = cfg
        .upstream
        .iter()
        .find(|upstream| upstream.name == name)
        .is_none_or(|upstream| upstream.effective_transport() == Some(UpstreamTransport::Http));
    if forwardable || !route.enabled {
        return Ok(());
    }
    Err(ToolError::InvalidParam {
        message: format!(
            "upstream `{name}` has no HTTP address that a route can forward to; publish it with a gateway_subset target that lists `{name}` under upstreams"
        ),
        param: "upstream".to_string(),
    })
}

fn validate_protected_route_loadout_references(cfg: &GatewayConfig) -> Result<(), ToolError> {
    let loadout_names = cfg
        .loadouts
        .iter()
        .map(|loadout| loadout.name.as_str())
        .collect::<std::collections::HashSet<_>>();
    for route in &cfg.protected_mcp_routes {
        let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &route.target else {
            continue;
        };
        let Some(loadout) = target.loadout.as_deref() else {
            continue;
        };
        if !loadout_names.contains(loadout) {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "protected MCP route `{}` references unknown loadout `{loadout}`; create the loadout or update the route",
                    route.name
                ),
                param: "target.loadout".to_string(),
            });
        }
    }
    Ok(())
}

pub fn validate_code_mode(
    code_mode: &labby_runtime::gateway_config::CodeModeConfig,
) -> Result<(), ToolError> {
    use labby_runtime::gateway_config::ConfigError::InvalidCodeModeMaxProgrammaticResponseBytes as ProgrammaticBytes;
    code_mode.validate().map_err(|e| match e {
        labby_runtime::gateway_config::ConfigError::InvalidCodeModeTimeout { .. } => {
            ToolError::InvalidParam {
                message: e.to_string(),
                param: "code_mode.timeout_ms".to_string(),
            }
        }
        labby_runtime::gateway_config::ConfigError::InvalidCodeModeMaxResponseBytes { .. } => {
            ToolError::InvalidParam {
                message: e.to_string(),
                param: "code_mode.max_response_bytes".to_string(),
            }
        }
        labby_runtime::gateway_config::ConfigError::InvalidCodeModeMaxResponseTokens { .. } => {
            ToolError::InvalidParam {
                message: e.to_string(),
                param: "code_mode.max_response_tokens".to_string(),
            }
        }
        ProgrammaticBytes { .. } => ToolError::InvalidParam {
            message: e.to_string(),
            param: "code_mode.max_programmatic_response_bytes".to_string(),
        },
        labby_runtime::gateway_config::ConfigError::InvalidSemanticSearchBlendWeight { .. } => {
            ToolError::InvalidParam {
                message: e.to_string(),
                param: "code_mode.semantic_search.blend_weight".to_string(),
            }
        }
        labby_runtime::gateway_config::ConfigError::InvalidSemanticSearchTeiUrl { .. } => {
            ToolError::InvalidParam {
                message: e.to_string(),
                param: "code_mode.semantic_search.tei_url".to_string(),
            }
        }
        _ => ToolError::InvalidParam {
            message: e.to_string(),
            param: "code_mode".to_string(),
        },
    })
}

fn validate_upstreams(
    upstreams: &[UpstreamConfig],
    prefs: &GatewayPreferences,
) -> Result<(), ToolError> {
    let mut names = std::collections::HashSet::new();
    for upstream in upstreams {
        validate_upstream(upstream, prefs)?;
        if !names.insert(upstream.name.clone()) {
            return Err(ToolError::InvalidParam {
                message: format!("gateway `{}` appears more than once", upstream.name),
                param: "name".to_string(),
            });
        }
    }
    Ok(())
}

fn normalize_protected_mcp_route(route: &mut ProtectedMcpRouteConfig) -> Result<(), ToolError> {
    route.name = route.name.trim().to_string();
    route.public_host = normalize_public_host(&route.public_host)?;
    route.public_path = normalize_route_path(&route.public_path, "public_path")?;
    route.upstream = route
        .upstream
        .take()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty());
    let legacy_backend_path = normalize_route_path(&route.backend_mcp_path, "backend_mcp_path")?;
    route.backend_url = if route.backend_url.trim().is_empty() {
        String::new()
    } else {
        normalize_backend_url(&route.backend_url, &legacy_backend_path)?
    };
    route.backend_mcp_path = default_backend_mcp_path();
    route.scopes = normalize_scopes(&route.scopes)?;
    if let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &mut route.target {
        target.loadout = target
            .loadout
            .take()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        target.upstreams =
            normalize_name_list(std::mem::take(&mut target.upstreams), "target.upstreams")?;
        target.services =
            normalize_name_list(std::mem::take(&mut target.services), "target.services")?;
    }
    if let Some(path) = route.health_path.take() {
        let trimmed = path.trim();
        route.health_path = if trimmed.is_empty() {
            None
        } else {
            Some(normalize_route_path(trimmed, "health_path")?)
        };
    }
    Ok(())
}

fn validate_protected_mcp_route(route: &ProtectedMcpRouteConfig) -> Result<(), ToolError> {
    if route.name.is_empty() {
        return Err(ToolError::InvalidParam {
            message: "protected MCP route name must not be empty".to_string(),
            param: "name".to_string(),
        });
    }
    validate_safe_public_path(&route.public_path)?;
    if route.target.is_some() && (route.upstream.is_some() || !route.backend_url.is_empty()) {
        return Err(ToolError::InvalidParam {
            message: "protected MCP route target cannot be combined with upstream or backend_url"
                .to_string(),
            param: "target".to_string(),
        });
    }

    if let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &route.target {
        if target.loadout.is_some() {
            if !target.upstreams.is_empty()
                || !target.services.is_empty()
                || target.expose_code_mode
            {
                return Err(ToolError::InvalidParam {
                    message: "gateway_subset target with `loadout` cannot also set inline upstreams, services, or expose_code_mode; edit the loadout instead".to_string(),
                    param: "target.loadout".to_string(),
                });
            }
            return Ok(());
        }
        if target.upstreams.is_empty() && target.services.is_empty() && !target.expose_code_mode {
            return Err(ToolError::InvalidParam {
                message:
                    "gateway_subset target must set a loadout or expose at least one upstream, service, or Code Mode"
                        .to_string(),
                param: "target".to_string(),
            });
        }
        return Ok(());
    }

    match (route.upstream.as_deref(), route.backend_url.is_empty()) {
        (Some(_), true) => {}
        (None, false) => validate_backend_target(&route.backend_url)?,
        (Some(_), false) => {
            return Err(ToolError::InvalidParam {
                message: "protected MCP route must set either upstream or backend_url, not both"
                    .to_string(),
                param: "upstream".to_string(),
            });
        }
        (None, true) => {
            return Err(ToolError::InvalidParam {
                message: "protected MCP route must set upstream or backend_url".to_string(),
                param: "backend_url".to_string(),
            });
        }
    }
    Ok(())
}

fn normalize_name_list(values: Vec<String>, param: &str) -> Result<Vec<String>, ToolError> {
    let mut normalized = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(ToolError::InvalidParam {
                message: format!("{param} entries must not be empty"),
                param: param.to_string(),
            });
        }
        let name = trimmed.to_string();
        if !normalized.contains(&name) {
            normalized.push(name);
        }
    }
    Ok(normalized)
}

fn normalize_public_host(raw: &str) -> Result<String, ToolError> {
    labby_runtime::gateway_config::normalize_public_host_port(raw.trim()).ok_or_else(|| {
        ToolError::InvalidParam {
            message: "public_host must be a host with an optional port, without scheme, path, or user info"
                .to_string(),
            param: "public_host".to_string(),
        }
    })
}

fn normalize_route_path(raw: &str, param: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return Err(ToolError::InvalidParam {
            message: format!("{param} must start with /"),
            param: param.to_string(),
        });
    }
    if trimmed.len() > 1 && trimmed.ends_with('/') {
        return Ok(trimmed.trim_end_matches('/').to_string());
    }
    Ok(trimmed.to_string())
}

fn normalize_backend_url(raw: &str, default_path: &str) -> Result<String, ToolError> {
    let parsed = url::Url::parse(raw.trim()).map_err(|e| ToolError::InvalidParam {
        message: format!("invalid backend_url: {e}"),
        param: "backend_url".to_string(),
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => {
            return Err(ToolError::InvalidParam {
                message: "backend_url must use http:// or https://".to_string(),
                param: "backend_url".to_string(),
            });
        }
    }
    if parsed.host_str().is_none() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ToolError::InvalidParam {
            message: "backend_url must not include query or fragment".to_string(),
            param: "backend_url".to_string(),
        });
    }
    let path = if parsed.path() == "/" {
        default_path.to_string()
    } else {
        normalize_route_path(parsed.path(), "backend_url")?
    };
    let mut backend = format!(
        "{}://{}",
        parsed.scheme(),
        parsed.host_str().unwrap_or_default().to_ascii_lowercase()
    );
    if let Some(port) = parsed.port() {
        backend.push(':');
        backend.push_str(&port.to_string());
    }
    backend.push_str(&path);
    Ok(backend)
}

fn default_backend_mcp_path() -> String {
    "/mcp".to_string()
}

fn normalize_scopes(raw: &[String]) -> Result<Vec<String>, ToolError> {
    let scopes = if raw.is_empty() {
        vec!["mcp:read".to_string(), "mcp:write".to_string()]
    } else {
        raw.iter()
            .map(|scope| scope.trim().to_string())
            .collect::<Vec<_>>()
    };
    if scopes.iter().any(|scope| scope.is_empty()) {
        return Err(ToolError::InvalidParam {
            message: "route scopes must not contain empty values".to_string(),
            param: "scopes".to_string(),
        });
    }
    Ok(scopes)
}

fn validate_safe_public_path(path: &str) -> Result<(), ToolError> {
    if path == "/" {
        return Err(ToolError::InvalidParam {
            message: "public_path must include a service segment".to_string(),
            param: "public_path".to_string(),
        });
    }
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("/.well-known") || lower.starts_with("/v1") {
        return Err(ToolError::InvalidParam {
            message: "public_path conflicts with Lab reserved routes".to_string(),
            param: "public_path".to_string(),
        });
    }
    if lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%2e")
        || path.contains('\\')
        || path
            .split('/')
            .any(|segment| segment == "." || segment == "..")
        || path.contains("//")
    {
        return Err(ToolError::InvalidParam {
            message: "public_path contains unsafe or ambiguous path segments".to_string(),
            param: "public_path".to_string(),
        });
    }
    Ok(())
}

fn validate_backend_target(origin: &str) -> Result<(), ToolError> {
    let parsed = url::Url::parse(origin).map_err(|e| ToolError::InvalidParam {
        message: format!("invalid backend_url: {e}"),
        param: "backend_url".to_string(),
    })?;
    // A trailing dot only marks the name as fully qualified.
    let host = parsed
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return Err(ToolError::InvalidParam {
            message: "backend_url must not target localhost".to_string(),
            param: "backend_url".to_string(),
        });
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        // `::ffff:a.b.c.d` reaches the IPv4 address it embeds.
        let blocked = match ip.to_canonical() {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || v4.octets() == [169, 254, 169, 254]
                    || (v4.octets()[0] == 169 && v4.octets()[1] == 254)
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || ((v6.segments()[0] & 0xffc0) == 0xfe80)
            }
        };
        if blocked {
            return Err(ToolError::InvalidParam {
                message: "backend_url targets an unsafe local/link-local address".to_string(),
                param: "backend_url".to_string(),
            });
        }
    }
    Ok(())
}

fn invalid_transport_param(reason: &str) -> &'static str {
    if reason.contains("agent_host_url") {
        "agent_host_url"
    } else if reason.contains("socket_path") {
        "socket_path"
    } else if reason.contains("header") || reason.contains("Authorization") {
        "headers"
    } else if reason.contains("bearer_token_env") {
        "bearer_token_env"
    } else if reason.contains("OAuth") || reason.contains("oauth") {
        "oauth"
    } else if reason.contains("command") {
        "command"
    } else if reason.contains("url") {
        "url"
    } else {
        "transport"
    }
}

pub(crate) fn validate_upstream(
    upstream: &UpstreamConfig,
    prefs: &GatewayPreferences,
) -> Result<(), ToolError> {
    // Validate bearer_token_env if present — reject raw token values.
    if let Some(env_name) = &upstream.bearer_token_env {
        validate_bearer_token_env_name(env_name)?;
    }

    // Reject invalid names, mutually-exclusive auth shapes, and invalid URLs.
    // Name validation lives in UpstreamConfig::validate() so it runs on the
    // TOML load path as well (lab-qxl8.2 / lab-wsed).
    upstream.validate().map_err(|e| {
        let message = e.to_string();
        match e {
            labby_runtime::gateway_config::ConfigError::InvalidName { .. } => {
                ToolError::InvalidParam {
                    message: e.to_string(),
                    param: "name".to_string(),
                }
            }
            labby_runtime::gateway_config::ConfigError::ConflictingAuth { .. } => {
                ToolError::InvalidParam {
                    message: e.to_string(),
                    param: "bearer_token_env".to_string(),
                }
            }
            labby_runtime::gateway_config::ConfigError::MissingOauthUrl { .. }
            | labby_runtime::gateway_config::ConfigError::InvalidUrl { .. } => {
                ToolError::InvalidParam {
                    message: e.to_string(),
                    param: "url".to_string(),
                }
            }
            labby_runtime::gateway_config::ConfigError::NothingToShare { .. } => {
                ToolError::InvalidParam {
                    message,
                    param: "share_with_members".to_string(),
                }
            }
            labby_runtime::gateway_config::ConfigError::InvalidTransport { reason, .. } => {
                ToolError::InvalidParam {
                    message,
                    param: invalid_transport_param(&reason).to_string(),
                }
            }
            other => ToolError::Sdk {
                sdk_kind: "internal_error".to_string(),
                message: other.to_string(),
            },
        }
    })?;

    validate_secret_env_mapping(upstream)?;

    match (&upstream.url, &upstream.command) {
        (Some(_), Some(_)) => Err(ToolError::InvalidParam {
            message: "gateway must not set both `url` and `command`".to_string(),
            param: "url".to_string(),
        }),
        (None, None) => Err(ToolError::InvalidParam {
            message: "gateway must set either `url` or `command`".to_string(),
            param: "url".to_string(),
        }),
        (Some(url), None) => validate_gateway_url(url),
        (None, Some(command)) => {
            let Some(adapter) = crate::security::guided_stdio::GuidedStdio::from_command(command)
            else {
                return validate_stdio_upstream(command, &upstream.args, &upstream.env, prefs);
            };
            if prefs.disable_spawn_guard {
                return Err(ToolError::InvalidParam {
                    message: "guided adapters require the stdio spawn guard to be enabled".into(),
                    param: "command".into(),
                });
            }
            adapter.validate(upstream)
        }
    }
}

// This is only for a new or changed launch target, not a global config scan.
// Runtime prepares the same target again before every connection attempt.
fn validate_managed_launch_target(upstream: &UpstreamConfig) -> Result<(), ToolError> {
    if let Some(adapter) = upstream
        .command
        .as_deref()
        .and_then(crate::security::guided_stdio::GuidedStdio::from_command)
    {
        adapter.prepare(upstream, &upstream.args)?;
    }
    Ok(())
}

/// Validate the names in `secret_env`. Values live in the credential file and
/// are validated where they are written.
fn validate_secret_env_mapping(upstream: &UpstreamConfig) -> Result<(), ToolError> {
    use crate::security::stdio_secret_env::{
        MAX_SECRET_ENV_ENTRIES, validate_secret_env_credential_name, validate_secret_env_name,
    };

    if upstream.secret_env.is_empty() {
        return Ok(());
    }
    let invalid = |message: String| ToolError::InvalidParam {
        message,
        param: "secret_env".to_string(),
    };
    if upstream.command.is_none() {
        return Err(invalid(
            "secret env values apply only to stdio upstreams; set `command`".to_string(),
        ));
    }
    if upstream.secret_env.len() > MAX_SECRET_ENV_ENTRIES {
        return Err(invalid(format!(
            "an upstream may hold at most {MAX_SECRET_ENV_ENTRIES} secret env values"
        )));
    }
    for (child, credential) in &upstream.secret_env {
        validate_secret_env_name(child)?;
        if upstream.env.contains_key(child) {
            return Err(invalid(format!(
                "`{child}` is set in both `env` and `secret_env`"
            )));
        }
        if upstream.bearer_token_env.as_deref() == Some(child.as_str()) {
            return Err(invalid(format!(
                "`{child}` is already this upstream's bearer_token_env variable"
            )));
        }
        validate_secret_env_credential_name(child, credential)?;
    }
    Ok(())
}

/// Default credential-file key for secret env var `child` of upstream `name`.
pub(crate) fn default_secret_env_credential_name(name: &str, child: &str) -> String {
    format!("LABBY_GW_{}_ENV_{child}", normalized_env_segment(name))
}

/// Default credential-file key for the secret header `header` of upstream `name`.
pub(crate) fn default_secret_header_credential_name(name: &str, header: &str) -> String {
    format!(
        "LABBY_GW_{}_HEADER_{}",
        normalized_env_segment(name),
        normalized_env_segment(header)
    )
}

fn normalized_env_segment(name: &str) -> String {
    let normalized = name
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect::<String>()
        .split('_')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if normalized.is_empty() {
        "GATEWAY".to_string()
    } else {
        normalized
    }
}

/// S1/S6: validate a stdio upstream's command, argv, and env against the
/// shared spawn-guard allowlists. This is the **single chokepoint** — every
/// path that writes a stdio upstream spec (add, batch_add, update, import)
/// calls `validate_upstream`, which calls this function.
///
/// Only known runtimes (npx/uvx/docker/node/…) may be persisted as the
/// `command` of a stdio upstream. Dangerous argv flags and protected env names
/// are also rejected here so no write path bypasses the checks.
fn validate_stdio_upstream(
    command: &str,
    args: &[String],
    env: &std::collections::BTreeMap<String, String>,
    prefs: &GatewayPreferences,
) -> Result<(), ToolError> {
    if command.trim().is_empty() {
        return Err(ToolError::InvalidParam {
            message: "gateway command must not be empty".to_string(),
            param: "command".to_string(),
        });
    }
    spawn_guard::validate_stdio_spec(
        command,
        args,
        env,
        &prefs.extra_stdio_commands,
        prefs.disable_spawn_guard,
    )
}

pub(crate) fn validate_bearer_token_env_name(value: &str) -> Result<(), ToolError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidParam {
            message: "bearer token env var must not be empty".to_string(),
            param: "bearer_token_env".to_string(),
        });
    }

    if looks_like_raw_bearer_token(trimmed) {
        return Err(ToolError::InvalidParam {
            message: "bearer_token_env must be an environment variable name, not the token value"
                .to_string(),
            param: "bearer_token_env".to_string(),
        });
    }

    if !is_valid_env_var_name(trimmed) {
        return Err(ToolError::InvalidParam {
            message: "bearer_token_env must be a valid environment variable name".to_string(),
            param: "bearer_token_env".to_string(),
        });
    }

    Ok(())
}

pub(crate) fn default_gateway_bearer_env_name(name: &str) -> String {
    format!("LABBY_GW_{}_AUTH_HEADER", normalized_env_segment(name))
}

fn looks_like_raw_bearer_token(value: &str) -> bool {
    // Common token prefixes: reject values that are clearly raw secrets rather
    // than env var names. is_valid_env_var_name catches most others (spaces,
    // hyphens, colons), but JWTs (eyJ...) and some API keys can pass that check.
    value.starts_with("Bearer ")
        || value.starts_with("Token ")
        || value.starts_with("Basic ")
        || value.starts_with("ghp_")
        || value.starts_with("github_pat_")
        || value.starts_with("ghu_")
        || value.starts_with("ghs_")
        || value.starts_with("ghr_")
        || value.starts_with("eyJ") // JWT header (base64url of {"alg":...})
        || value.starts_with("sk-") // OpenAI and similar
        || value.starts_with("xoxb-") // Slack bot token
        || value.starts_with("xoxp-") // Slack user token
        || value.starts_with("glpat-") // GitLab PAT
        || value.starts_with("AKIA") // AWS Access Key ID
}

fn is_valid_env_var_name(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(ch) if ch == '_' || ch.is_ascii_alphabetic() => {}
        _ => return false,
    }

    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn validate_gateway_url(url: &str) -> Result<(), ToolError> {
    // These errors reach logs, terminals and API answers; the URL may hold
    // credentials.
    let shown = || labby_runtime::redact::redact_refused_url(url);
    // Accept both http:// and https:// — OAuth and other auth layers provide
    // security for servers that need it; homelab services routinely use http://.
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(ToolError::InvalidParam {
            message: format!(
                "gateway URL must use http:// or https:// scheme, got `{}`",
                shown()
            ),
            param: "url".to_string(),
        });
    }

    let parsed = url::Url::parse(url).map_err(|e| ToolError::InvalidParam {
        message: format!("invalid gateway URL `{}`: {e}", shown()),
        param: "url".to_string(),
    })?;

    // Reject the bind-all / unspecified address — it is a listen address,
    // not a valid connection target.
    if let Some(host) = parsed.host_str() {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
            let is_unspecified = match ip {
                std::net::IpAddr::V4(v4) => v4.octets() == [0, 0, 0, 0],
                std::net::IpAddr::V6(v6) => v6 == std::net::Ipv6Addr::UNSPECIFIED,
            };
            if is_unspecified {
                return Err(ToolError::InvalidParam {
                    message: format!(
                        "gateway URL must not use the bind-all/unspecified address: {}",
                        shown()
                    ),
                    param: "url".to_string(),
                });
            }
        }
    }

    Ok(())
}

fn lock_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("{name}.lock"))
        .unwrap_or_else(|| "config.toml.lock".to_string());
    path.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(file_name)
}

/// Apply the platform-private secret-file policy (0600 on Unix, protected
/// current-user-only ACL on Windows).
pub(crate) fn set_file_permissions_600(path: &Path) -> std::io::Result<()> {
    labby_auth::util::harden_secret_file(path)
        .map_err(|error| std::io::Error::other(error.to_string()))
}

#[cfg(test)]
#[allow(clippy::panic)]
#[path = "config_tests.rs"]
pub(crate) mod tests;
