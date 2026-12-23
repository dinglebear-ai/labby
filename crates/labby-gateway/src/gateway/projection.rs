use std::collections::HashMap;

use crate::gateway::service_registry::GatewayServiceRegistry;
use crate::gateway::types::{
    DependencyHintView, GatewayConfigView, GatewayHeaderRecoveryMetricsView, GatewayRuntimeView,
    ServiceConfigFieldView, ServiceConfigView,
};
use crate::gateway::view_models::{
    ServerConfigSummaryView, ServerView, SurfaceStateView, SurfaceStatesView,
};
use crate::gateway::virtual_servers::{VirtualServerRecord, VirtualServerSource};
use crate::upstream::pool::{UpstreamCachedSummary, UpstreamPool};
use crate::upstream::types::{UpstreamCapability, UpstreamHealth};
use labby_runtime::gateway_config::{CodeModeConfig, UpstreamConfig, normalize_code_mode_hint};
use labby_runtime::redact::{
    redact_secret_like_segments, redact_stdio_args, redact_stdio_value, redact_url,
};
/// Per-service health probe result. Carried through gateway projection so the
/// `ServerView` can surface upstream-service reachability without forcing the
/// caller to thread separate fields.
#[derive(Debug, Clone)]
pub(crate) struct ServiceHealth {
    pub reachable: bool,
    pub auth_ok: bool,
}

const WARNING_UNKNOWN_SERVICE: &str = "unknown_service";
const DIAGNOSTIC_TAIL_MAX_LINES: usize = 12;
const DIAGNOSTIC_TAIL_MAX_BYTES: usize = 2048;

pub(super) fn config_view(
    upstream: &UpstreamConfig,
    code_mode: &CodeModeConfig,
) -> GatewayConfigView {
    let (command, args) = redacted_stdio_command(upstream);
    GatewayConfigView {
        name: upstream.name.clone(),
        enabled: upstream.enabled,
        url: upstream.url.as_deref().map(redact_url),
        agent_host_url: upstream.agent_host_url.as_deref().map(redact_url),
        command,
        args,
        bearer_token_env: upstream.bearer_token_env.clone(),
        secret_env: upstream.secret_env.keys().cloned().collect(),
        oauth_enabled: upstream.oauth.is_some(),
        proxy_resources: upstream.proxy_resources,
        proxy_prompts: upstream.proxy_prompts,
        expose_tools: upstream.expose_tools.clone(),
        expose_resources: upstream.expose_resources.clone(),
        expose_prompts: upstream.expose_prompts.clone(),
        proxy_skills: upstream.proxy_skills,
        proxy_apps: upstream.proxy_apps,
        expose_skills: upstream.expose_skills.clone(),
        code_mode_hint: upstream
            .code_mode_hint
            .as_deref()
            .and_then(normalize_code_mode_hint),
        code_mode_enabled: code_mode.enabled,
        imported_from: upstream.imported_from.clone(),
    }
}

pub(crate) use labby_runtime::redact::sanitize_tool_text;

// Secret redaction is the canonical `labby_runtime::redact::redact_secret_like_segments`.
// The former local copy here lagged the canonical patterns (no Bearer / PEM /
// URL-credential / `tskey-` coverage); consolidating onto the shared helper
// strictly broadens what gets masked.

/// Pathological-input backstop for schemas carried in the Code Mode catalog.
///
/// The catalog is injected into the QuickJS sandbox as `const tools` and never
/// enters model context (see `code_mode/search.rs`), so schema size has no
/// token cost. This ceiling only rejects absurd upstreams; normal large
/// action-routed schemas (e.g. cortex, axon) MUST survive so that
/// `generate_tool_types` can emit real `dts`/signatures instead of `unknown`.
/// Raised from 16 KB, which silently dropped those schemas to `None` and
/// collapsed their generated types to `unknown`.
const MAX_SCHEMA_BYTES: usize = 524_288;

pub(super) fn sanitize_schema(schema: Option<serde_json::Value>) -> Option<serde_json::Value> {
    fn recurse(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => {
                *text = sanitize_tool_text(text, 2048);
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    recurse(value);
                }
            }
            serde_json::Value::Object(map) => {
                for value in map.values_mut() {
                    recurse(value);
                }
            }
            _ => {}
        }
    }

    schema.and_then(|raw| {
        // Reject only pathologically large schemas; normal large tool schemas must pass.
        if raw.to_string().len() > MAX_SCHEMA_BYTES {
            return None;
        }
        let mut value = raw;
        recurse(&mut value);
        Some(value)
    })
}

/// FR-9a (issue #210, lab-41e7m.6): keyword-scoped sanitization of one
/// upstream tool descriptor before it is cached for relay on `tools/list`.
///
/// Only documentation-bearing text is rewritten — `description`, `title`,
/// `$comment`, and the annotations title — because that is where prompt
/// injection, bidi overrides, and leaked secrets can reach model context.
/// Schema-semantic keyword VALUES (`enum`, `const`, `default`, `examples`,
/// `pattern`, `format`, `$ref`, property names) are relayed verbatim:
/// rewriting them would make Labby advertise a schema that its own
/// byte-identical relayed results violate, so strict clients would reject
/// CONFORMING upstream results (the failure class this fix must not create).
///
/// Idempotent for legitimate content, so the Code Mode catalog path applying
/// `sanitize_schema` on top of an already-sanitized cache entry is harmless.
pub(crate) fn sanitize_upstream_tool_metadata(tool: &mut rmcp::model::Tool) {
    if let Some(description) = tool.description.take() {
        tool.description = Some(sanitize_tool_text(&description, 2048).into());
    }
    if let Some(title) = tool.title.take() {
        tool.title = Some(sanitize_tool_text(&title, 512));
    }
    if let Some(annotations) = tool.annotations.as_mut()
        && let Some(title) = annotations.title.take()
    {
        annotations.title = Some(sanitize_tool_text(&title, 512));
    }
    if schema_has_doc_text(&tool.input_schema) {
        let mut schema = (*tool.input_schema).clone();
        sanitize_schema_doc_text(&mut schema, 0);
        tool.input_schema = std::sync::Arc::new(schema);
    }
    // MCP requires `outputSchema.type == "object"`; strict clients (MCP TS SDK)
    // reject the whole `tools/list` otherwise. The field is optional, so drop it.
    if tool
        .output_schema
        .as_ref()
        .is_some_and(|schema| schema.get("type").and_then(|t| t.as_str()) != Some("object"))
    {
        tool.output_schema = None;
    }
    if let Some(output_schema) = tool.output_schema.as_ref()
        && schema_has_doc_text(output_schema)
    {
        let mut schema = (**output_schema).clone();
        sanitize_schema_doc_text(&mut schema, 0);
        tool.output_schema = Some(std::sync::Arc::new(schema));
    }
}

/// Keywords whose values are DATA, not subschemas. Recursion must not
/// descend into them: `default: {"description": "…"}` is a literal value the
/// upstream's results may reproduce byte-identically.
const SCHEMA_VALUE_KEYWORDS: [&str; 4] = ["enum", "const", "default", "examples"];

/// String-valued keys that carry human/model-facing documentation.
const SCHEMA_DOC_KEYS: [&str; 3] = ["description", "title", "$comment"];

/// Depth backstop for adversarially nested schemas; deeper doc text is left
/// as-is rather than risking the stack (such schemas already collapse to
/// `unknown` in the type renderer's own budget).
const MAX_SCHEMA_DOC_DEPTH: usize = 128;

fn schema_has_doc_text(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    map.iter().any(|(key, value)| {
        if SCHEMA_VALUE_KEYWORDS.contains(&key.as_str()) {
            return false;
        }
        (SCHEMA_DOC_KEYS.contains(&key.as_str()) && value.is_string())
            || schema_doc_value_present(value, 1)
    })
}

fn schema_doc_value_present(value: &serde_json::Value, depth: usize) -> bool {
    if depth > MAX_SCHEMA_DOC_DEPTH {
        return false;
    }
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            if SCHEMA_VALUE_KEYWORDS.contains(&key.as_str()) {
                return false;
            }
            (SCHEMA_DOC_KEYS.contains(&key.as_str()) && value.is_string())
                || schema_doc_value_present(value, depth + 1)
        }),
        serde_json::Value::Array(values) => values
            .iter()
            .any(|value| schema_doc_value_present(value, depth + 1)),
        _ => false,
    }
}

fn sanitize_schema_doc_text(map: &mut serde_json::Map<String, serde_json::Value>, depth: usize) {
    if depth > MAX_SCHEMA_DOC_DEPTH {
        return;
    }
    for (key, value) in map.iter_mut() {
        if SCHEMA_VALUE_KEYWORDS.contains(&key.as_str()) {
            continue;
        }
        if SCHEMA_DOC_KEYS.contains(&key.as_str())
            && let serde_json::Value::String(text) = value
        {
            *text = sanitize_tool_text(text, 2048);
            continue;
        }
        sanitize_schema_doc_value(value, depth + 1);
    }
}

fn sanitize_schema_doc_value(value: &mut serde_json::Value, depth: usize) {
    if depth > MAX_SCHEMA_DOC_DEPTH {
        return;
    }
    match value {
        serde_json::Value::Object(map) => sanitize_schema_doc_text(map, depth),
        serde_json::Value::Array(values) => {
            for value in values {
                sanitize_schema_doc_value(value, depth + 1);
            }
        }
        _ => {}
    }
}

pub(super) fn redacted_gateway_target(upstream: &UpstreamConfig) -> Option<String> {
    upstream.url.as_deref().map(redact_url).or_else(|| {
        upstream.command.as_deref().map(|command| {
            let args = redact_stdio_args(&upstream.args);
            format_redacted_gateway_command(command, &args)
        })
    })
}

pub(super) fn format_redacted_gateway_command(command: &str, args: &[String]) -> String {
    if command == "env" {
        let _ = args;
        return "env".to_string();
    }

    redact_stdio_value(command)
}

/// Build the redacted (command, args) pair for stdio transports.
///
/// Each segment is individually scrubbed: `redact_stdio_value` / `redact_stdio_args`
/// mask `KEY=value` env pairs and `--flag value` secret flags, then a second
/// `redact_secret_like_segments` pass catches bare positional tokens (e.g. a raw
/// `ghp_…` passed as an argument). Returns `(None, [])` for HTTP transports.
pub(super) fn redacted_stdio_command(upstream: &UpstreamConfig) -> (Option<String>, Vec<String>) {
    let Some(command) = upstream.command.as_deref() else {
        return (None, Vec::new());
    };
    let command = redact_secret_like_segments(&redact_stdio_value(command));
    let args = redact_stdio_args(&upstream.args)
        .iter()
        .map(|arg| redact_secret_like_segments(arg))
        .collect();
    (Some(command), args)
}

pub(super) fn empty_upstream_summary() -> UpstreamCachedSummary {
    UpstreamCachedSummary::default()
}

fn is_nonessential_capability_error(message: &str) -> bool {
    // Only suppress the well-known optional-capability discovery failures
    // (prompts/resources list not implemented). Broad "-32601" / "Method not
    // found" matching would also hide real tool-call or handshake failures.
    message.starts_with(labby_primitives::mcp::UPSTREAM_PROMPT_LISTING_ERROR_PREFIX)
        || message.starts_with(labby_primitives::mcp::UPSTREAM_RESOURCE_LISTING_ERROR_PREFIX)
        || message.starts_with("does not implement MCP prompts discovery")
        || message.starts_with("does not implement MCP resources discovery")
}

pub(super) fn operator_visible_upstream_error(message: Option<String>) -> Option<String> {
    message.filter(|message| !is_nonessential_capability_error(message))
}

/// True when an optional-capability discovery message means the upstream simply
/// *does not implement* that capability, rather than having failed at it.
///
/// This is the discrimination `is_nonessential_capability_error` cannot make:
/// that function matches the `failed to list ... from upstream:` wrapper, which
/// the pool attaches to **every** prompt/resource listing failure — timeouts,
/// 5xx, auth rejections, dropped connections — so it cannot tell "this server
/// has no prompts" from "this server's prompts are broken". Suppressing the
/// whole prefix is correct for connection state (neither case means the
/// upstream is down) but wrong for operator reporting, where the second case is
/// a real problem the operator needs to see.
///
/// Mirrors the message fallbacks in `upstream::pool::logging::is_capability_unsupported`,
/// which is where the same condition is classified at the point of failure.
fn indicates_capability_absent(message: &str) -> bool {
    message.contains("Method not found")
        || message.contains("method_not_found")
        || message.contains("-32601")
        || message.contains("Not implemented")
        || message.starts_with("does not implement MCP prompts discovery")
        || message.starts_with("does not implement MCP resources discovery")
}

/// Build warnings for optional capabilities that failed discovery for a real
/// reason.
///
/// Prompts and resources are optional in MCP, so their failures are kept out of
/// `last_error` — otherwise `connected` (which is `last_error.is_none() && ...`)
/// would report a server with healthy tools as disconnected. But keeping them
/// out of `last_error` had been the same thing as discarding them: nothing else
/// on `ServerView` carried prompt or resource health, so a timed-out or
/// erroring `prompts/list` was indistinguishable from an upstream that simply
/// has no prompts — the exact confusion that hid bead lab-zfyxk. These warnings
/// are the missing signal.
async fn optional_capability_warnings(
    pool: Option<&UpstreamPool>,
    upstream: &UpstreamConfig,
) -> Vec<super::view_models::ServerWarningView> {
    let Some(pool) = pool else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    // Only report a capability the upstream is actually asked to proxy. A
    // stale error from before proxying was turned off is not actionable.
    for (enabled, capability, code, label) in [
        (
            upstream.proxy_prompts,
            UpstreamCapability::Prompts,
            "prompts_unavailable",
            "prompts",
        ),
        (
            upstream.proxy_resources,
            UpstreamCapability::Resources,
            "resources_unavailable",
            "resources",
        ),
    ] {
        if !enabled {
            continue;
        }
        let Some(message) = pool
            .upstream_capability_error(&upstream.name, capability)
            .await
        else {
            continue;
        };
        // Report only what `last_error` dropped. An optional-capability error
        // that survives `is_nonessential_capability_error` already reaches the
        // operator as the `last_error` warning built above, so warning again
        // here would render the same failure twice on the same row.
        if !is_nonessential_capability_error(&message) {
            continue;
        }
        if indicates_capability_absent(&message) {
            continue;
        }
        // Upstream listing failures routinely carry the request URL, and a URL
        // can carry an api key in its query string. This message is operator-
        // visible, so it goes through the same redaction as every other
        // upstream-derived string in this projection.
        let message = redact_secret_like_segments(&message);
        warnings.push(super::view_models::ServerWarningView {
            code: code.to_string(),
            message: format!(
                "{label} could not be discovered, so this server's {label} are missing from the \
                 catalog; its tools are unaffected: {message}"
            ),
        });
    }
    // A rejected snapshot is a different failure mode: the upstream answered,
    // so no capability error is recorded and its circuit stays closed, but its
    // rows were not retained and it contributes nothing to the catalog.
    // Without this the upstream would render as healthy with a normal resource
    // count while publishing no routes at all. This reads the retained source
    // state rather than the shared capability error slot, which every sibling
    // listing clears, so the warning lasts exactly as long as the withholding.
    if upstream.proxy_resources {
        for withheld in pool.withheld_snapshots(&upstream.name).await {
            let family = withheld.family;
            let reason = withheld.reason;
            warnings.push(super::view_models::ServerWarningView {
                code: "resources_unavailable".to_string(),
                message: format!(
                    "this server's {family} were rejected ({reason}), so they are missing from \
                     the catalog until it is listed again; its tools are unaffected"
                ),
            });
        }
    }
    warnings
}

pub(super) fn upstream_warning_code(message: &str) -> &'static str {
    if dependency_hint_from_error(message).is_some() {
        return "dependency_missing";
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("auth required")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("invalid_token")
        || lower.contains("oauth")
    {
        "auth_failed"
    } else if lower.contains("bearer")
        || lower.contains("token")
        || lower.contains("api key")
        || lower.contains("api_key")
    {
        "auth_required"
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "timeout"
    } else if lower.contains("response_too_large") {
        "response_too_large"
    } else if lower.contains("dns") || lower.contains("name or service not known") {
        "dns_error"
    } else if lower.contains("connection refused") {
        "connection_refused"
    } else {
        "connection_error"
    }
}

pub(super) fn dependency_hint_from_error(message: &str) -> Option<DependencyHintView> {
    let lower = message.to_ascii_lowercase();
    let (code, package_hint, install_command) = if lower.contains("ffmpeg: command not found")
        || lower.contains("ffmpeg.exe: command not found")
        || (lower.contains("no such file or directory") && lower.contains("ffmpeg"))
        || (lower.contains("enoent") && lower.contains("ffmpeg"))
    {
        (
            "missing_leaf_dependency",
            Some("ffmpeg"),
            Some("sudo apt install ffmpeg"),
        )
    } else if lower.contains("failed to run `uvx`")
        || lower.contains("failed to spawn `uvx`")
        || (lower.contains("enoent") && lower.contains("uvx"))
    {
        (
            "missing_runtime_floor",
            Some("uv"),
            Some("labby setup --provision --yes"),
        )
    } else if lower.contains("failed to run `npx`")
        || lower.contains("failed to spawn `npx`")
        || (lower.contains("enoent") && lower.contains("npx"))
    {
        (
            "missing_runtime_floor",
            Some("nodejs"),
            Some("labby setup --provision --yes"),
        )
    } else if lower.contains("failed to run `python`")
        || lower.contains("failed to spawn `python`")
        || (lower.contains("enoent") && lower.contains("python"))
    {
        (
            "missing_runtime_floor",
            Some("python"),
            Some("labby setup --provision --yes"),
        )
    } else {
        return None;
    };

    let (redacted_tail, truncated) = redacted_diagnostic_tail(message);
    Some(DependencyHintView {
        code: code.to_string(),
        package_hint: package_hint.map(str::to_string),
        install_command: install_command.map(str::to_string),
        redacted_tail,
        truncated,
    })
}

fn redacted_diagnostic_tail(message: &str) -> (String, bool) {
    let mut truncated = false;
    let lines = message.lines().collect::<Vec<_>>();
    let selected = if lines.len() > DIAGNOSTIC_TAIL_MAX_LINES {
        truncated = true;
        &lines[lines.len() - DIAGNOSTIC_TAIL_MAX_LINES..]
    } else {
        &lines[..]
    };
    let joined = selected.join("\n");
    let capped = if joined.len() > DIAGNOSTIC_TAIL_MAX_BYTES {
        truncated = true;
        let mut start = joined.len() - DIAGNOSTIC_TAIL_MAX_BYTES;
        while start < joined.len() && !joined.is_char_boundary(start) {
            start += 1;
        }
        format!("…[truncated]\n{}", &joined[start..])
    } else {
        joined
    };
    let redacted = redact_secret_like_segments(&redact_stdio_value(&capped))
        .lines()
        .map(|line| {
            if let Some((prefix, _)) = line.split_once("Authorization: Bearer ") {
                format!("{prefix}Authorization: Bearer [redacted]")
            } else if line.contains("TS_AUTHKEY=") {
                "TS_AUTHKEY=[redacted]".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    (redacted, truncated)
}

pub(super) async fn upstream_summary(
    pool: Option<&UpstreamPool>,
    upstream_name: &str,
) -> UpstreamCachedSummary {
    let Some(pool) = pool else {
        return empty_upstream_summary();
    };

    pool.cached_upstream_summary(upstream_name)
        .await
        .unwrap_or_else(empty_upstream_summary)
}

fn summary_has_capabilities(summary: &UpstreamCachedSummary) -> bool {
    summary.discovered_tool_count > 0
        || summary.discovered_resource_count > 0
        || summary.discovered_prompt_count > 0
        || summary.discovered_skill_count > 0
}

fn settle_summary_after_health(
    first: UpstreamCachedSummary,
    health: Option<UpstreamHealth>,
    refreshed: Option<UpstreamCachedSummary>,
) -> UpstreamCachedSummary {
    if summary_has_capabilities(&first) || !health.is_some_and(UpstreamHealth::is_routable) {
        return first;
    }
    refreshed.unwrap_or(first)
}

fn catalog_is_warming(
    summary: &UpstreamCachedSummary,
    health: Option<UpstreamHealth>,
    runtime_present: bool,
    last_error_present: bool,
) -> bool {
    !summary_has_capabilities(summary)
        && health.is_some_and(UpstreamHealth::is_routable)
        && !runtime_present
        && !last_error_present
}

pub(super) async fn upstream_summary_with_health(
    pool: Option<&UpstreamPool>,
    upstream_name: &str,
) -> (UpstreamCachedSummary, Option<UpstreamHealth>) {
    let first = upstream_summary(pool, upstream_name).await;
    let health = match pool {
        Some(pool) => pool.upstream_tool_health(upstream_name).await,
        None => None,
    };
    let refreshed =
        if !summary_has_capabilities(&first) && health.is_some_and(UpstreamHealth::is_routable) {
            match pool {
                Some(pool) => pool.cached_upstream_summary(upstream_name).await,
                None => None,
            }
        } else {
            None
        };
    (
        settle_summary_after_health(first, health, refreshed),
        health,
    )
}

pub(super) async fn server_view_from_upstream(
    pool: Option<&UpstreamPool>,
    upstream: &UpstreamConfig,
) -> ServerView {
    let (summary, health) = upstream_summary_with_health(pool, &upstream.name).await;
    let last_error = operator_visible_upstream_error(match pool {
        Some(pool) => pool.upstream_last_error(&upstream.name).await,
        None => None,
    });
    let dependency_hint = last_error.as_deref().and_then(dependency_hint_from_error);
    let enabled = upstream.enabled;
    let runtime = match pool {
        Some(pool) => pool.upstream_runtime_metadata(&upstream.name).await,
        None => None,
    };
    // Health-aware connectivity (mirrors `server_view_from_virtual_server`): an
    // upstream counts as connected when it has no recorded error and is either
    // actively exposing capabilities or healthy. The health term keeps lazily
    // discovered upstreams — whose catalog stays empty until their first use —
    // from rendering as "Disconnected" at rest, while upstreams with stale
    // exposed counts plus a current error still surface as down.
    let exposing_capabilities = summary.exposed_tool_count > 0
        || summary.exposed_resource_count > 0
        || summary.exposed_prompt_count > 0
        || summary.exposed_skill_count > 0;
    let health_ok = health.map(|health| health.is_routable()).unwrap_or(false);
    let (transport_available, capability_observation) = match pool {
        Some(pool) => pool.cached_global_status_observation(&upstream.name).await,
        None => (None, Default::default()),
    };
    let connected = transport_available != Some(false)
        && last_error.is_none()
        && (exposing_capabilities || health_ok);
    let pid = runtime.as_ref().and_then(|meta| meta.pid);
    // OAuth upstreams list tools per authenticated subject, so the shared
    // catalog stays empty by design; reporting it as warming would pin them in
    // "needs attention" forever.
    let catalog_warming = upstream.oauth.is_none()
        && catalog_is_warming(&summary, health, runtime.is_some(), last_error.is_some());
    let mut warnings = match (&last_error, &dependency_hint) {
        (Some(message), Some(hint)) => {
            vec![super::view_models::ServerWarningView {
                code: hint.code.clone(),
                message: hint
                    .install_command
                    .as_ref()
                    .map(|cmd| format!("missing dependency; suggested fix: {cmd}"))
                    .unwrap_or_else(|| message.clone()),
            }]
        }
        (Some(message), None) => {
            vec![super::view_models::ServerWarningView {
                code: upstream_warning_code(message).to_string(),
                message: message.clone(),
            }]
        }
        _ => Vec::new(),
    };
    warnings.extend(optional_capability_warnings(pool, upstream).await);
    if catalog_warming {
        warnings.push(super::view_models::ServerWarningView {
            code: "catalog_warming".to_string(),
            message: "upstream is healthy but its capability catalog has not been materialized yet; counts are provisional until discovery or refresh completes".to_string(),
        });
    }
    let (command, args) = redacted_stdio_command(upstream);

    ServerView {
        capability_observation: Some(capability_observation),
        notification_incidents: match pool {
            Some(pool) => pool.notification_incidents(&upstream.name).await,
            None => Default::default(),
        },
        id: upstream.name.clone(),
        name: upstream.name.clone(),
        display_name: upstream.display_name.clone(),
        source: "custom_gateway".to_string(),
        configured: true,
        enabled,
        connected: enabled && connected,
        discovered_tool_count: summary.discovered_tool_count,
        exposed_tool_count: summary.exposed_tool_count,
        discovered_resource_count: summary.discovered_resource_count,
        exposed_resource_count: summary.exposed_resource_count,
        discovered_prompt_count: summary.discovered_prompt_count,
        exposed_prompt_count: summary.exposed_prompt_count,
        discovered_skill_count: summary.discovered_skill_count,
        exposed_skill_count: summary.exposed_skill_count,
        supports_skills: summary.supports_skills,
        surfaces: SurfaceStatesView {
            mcp: SurfaceStateView {
                enabled,
                connected: enabled && connected,
            },
            ..SurfaceStatesView::default()
        },
        warnings,
        config_summary: ServerConfigSummaryView {
            transport: Some(if upstream.command.is_some() {
                "stdio".to_string()
            } else {
                "http".to_string()
            }),
            target: redacted_gateway_target(upstream),
            command,
            args,
        },
        pid,
    }
}

pub(super) fn degraded_server_warning_count(views: &[ServerView], code: &str) -> usize {
    views
        .iter()
        .filter(|view| view.warnings.iter().any(|warning| warning.code == code))
        .count()
}

pub(super) fn server_view_from_virtual_server(
    config: &labby_runtime::gateway_config::VirtualServerConfig,
    summary: UpstreamCachedSummary,
    last_error: Option<String>,
    health: Option<&ServiceHealth>,
    registry: &dyn GatewayServiceRegistry,
) -> ServerView {
    let record = VirtualServerRecord::from(config);
    let service = match &record.source {
        VirtualServerSource::LabService { service } => service.clone(),
    };
    let service_known = registry.service_meta(&service).is_some();
    let peer_connected = last_error.is_none()
        && (summary.discovered_tool_count > 0
            || summary.discovered_resource_count > 0
            || summary.discovered_prompt_count > 0);
    let health_connected = health
        .map(|health| health.reachable && health.auth_ok)
        .unwrap_or(false);
    let connected = service_known && record.enabled && (peer_connected || health_connected);
    let mcp_exposed = record.enabled && record.surfaces.mcp;
    let discovered_tool_count = summary.discovered_tool_count;
    let policy_exposed_tool_count = record.mcp_policy.as_ref().and_then(|policy| {
        (!policy.allowed_actions.is_empty()).then_some(policy.allowed_actions.len() + 2)
    });
    let exposed_tool_count = if mcp_exposed {
        policy_exposed_tool_count
            .map(|count| summary.exposed_tool_count.min(count))
            .unwrap_or(summary.exposed_tool_count)
    } else {
        0
    };
    let discovered_resource_count = summary.discovered_resource_count;
    let exposed_resource_count = if mcp_exposed {
        summary.exposed_resource_count
    } else {
        0
    };
    let discovered_prompt_count = summary.discovered_prompt_count;
    let exposed_prompt_count = if mcp_exposed {
        summary.exposed_prompt_count
    } else {
        0
    };
    let mut warnings = Vec::new();
    if !service_known {
        warnings.push(super::view_models::ServerWarningView {
            code: WARNING_UNKNOWN_SERVICE.to_string(),
            message: format!("service `{service}` is not registered in this lab binary"),
        });
    }
    if let Some(message) = last_error {
        warnings.push(super::view_models::ServerWarningView {
            code: upstream_warning_code(&message).to_string(),
            message,
        });
    }

    ServerView {
        capability_observation: None,
        notification_incidents: Default::default(),
        id: record.id.clone(),
        name: service.clone(),
        display_name: None,
        source: "in_process".to_string(),
        configured: true,
        enabled: record.enabled,
        connected,
        discovered_tool_count,
        exposed_tool_count,
        discovered_resource_count,
        exposed_resource_count,
        discovered_prompt_count,
        exposed_prompt_count,
        discovered_skill_count: 0,
        exposed_skill_count: 0,
        supports_skills: None,
        surfaces: SurfaceStatesView {
            cli: SurfaceStateView {
                enabled: record.surfaces.cli,
                connected: record.surfaces.cli && connected,
            },
            api: SurfaceStateView {
                enabled: record.surfaces.api,
                connected: record.surfaces.api && connected,
            },
            mcp: SurfaceStateView {
                enabled: record.surfaces.mcp,
                connected: record.surfaces.mcp && connected,
            },
            webui: SurfaceStateView {
                enabled: record.surfaces.webui,
                connected: record.surfaces.webui && connected,
            },
        },
        warnings,
        config_summary: ServerConfigSummaryView {
            transport: Some("in_process".to_string()),
            target: Some(service),
            command: None,
            args: Vec::new(),
        },
        pid: None,
    }
}

pub(super) fn service_config_view(
    meta: &labby_primitives::plugin::PluginMeta,
    values: &HashMap<String, String>,
) -> ServiceConfigView {
    let mut fields = Vec::new();
    for env in meta.required_env.iter().chain(meta.optional_env.iter()) {
        let value = values
            .get(env.name)
            .and_then(|value| (!value.trim().is_empty()).then_some(value));
        fields.push(ServiceConfigFieldView {
            name: env.name.to_string(),
            present: value.is_some(),
            secret: env.secret,
            value_preview: value.and_then(|value| (!env.secret).then(|| value.clone())),
        });
    }

    ServiceConfigView {
        service: meta.name.to_string(),
        // A service with no env vars needs no configuration and is always ready.
        configured: if fields.is_empty() {
            true
        } else {
            meta.required_env.iter().all(|env| {
                fields
                    .iter()
                    .any(|field| field.name == env.name && field.present)
            })
        },
        fields,
    }
}

// Expose for intra-crate tests
#[cfg(test)]
pub(crate) fn redact_secret_like_segments_for_test(input: &str) -> String {
    redact_secret_like_segments(input)
}

pub(super) async fn runtime_view(
    pool: Option<&UpstreamPool>,
    name: &str,
    prompt_owners: Option<&HashMap<String, String>>,
) -> GatewayRuntimeView {
    let Some(pool) = pool else {
        return GatewayRuntimeView {
            name: name.to_string(),
            capability_observation: Some(Default::default()),
            ..GatewayRuntimeView::default()
        };
    };

    let summary = pool
        .cached_upstream_summary(name)
        .await
        .unwrap_or_else(empty_upstream_summary);
    let prompt_count = match prompt_owners {
        Some(owners) => owners.values().filter(|owner| *owner == name).count(),
        None => summary.exposed_prompt_count,
    };

    let last_error = operator_visible_upstream_error(pool.upstream_last_error(name).await);
    let dependency_hint = last_error.as_deref().and_then(dependency_hint_from_error);
    let header_recovery = pool.header_recovery_metrics(name);
    let runtime_metadata = pool.upstream_runtime_metadata(name).await;
    let tool_health = pool.upstream_tool_health(name).await;
    let (transport_available, capability_observation) =
        pool.cached_global_status_observation(name).await;
    let connected = transport_available != Some(false)
        && last_error.is_none()
        && tool_health
            .map(|health| health.is_routable())
            .unwrap_or(false);

    GatewayRuntimeView {
        capability_observation: Some(capability_observation),
        name: name.to_string(),
        connected,
        tool_count: summary.discovered_tool_count,
        resource_count: summary.discovered_resource_count,
        prompt_count,
        skill_count: summary.discovered_skill_count,
        exposed_tool_count: summary.exposed_tool_count,
        exposed_resource_count: summary.exposed_resource_count,
        exposed_prompt_count: summary.exposed_prompt_count,
        exposed_skill_count: summary.exposed_skill_count,
        supports_skills: summary.supports_skills,
        server_name: runtime_metadata
            .as_ref()
            .and_then(|runtime| runtime.server_name.clone()),
        server_version: runtime_metadata
            .as_ref()
            .and_then(|runtime| runtime.server_version.clone()),
        protocol_version: runtime_metadata
            .as_ref()
            .and_then(|runtime| runtime.protocol_version.clone()),
        last_error,
        dependency_hint,
        header_recovery: GatewayHeaderRecoveryMetricsView {
            mismatch_detected: header_recovery.mismatch_detected,
            schema_refreshes: header_recovery.schema_refreshes,
            retry_successes: header_recovery.retry_successes,
            retry_failures: header_recovery.retry_failures,
        },
    }
}

/// Project caller-owned OAuth state without publishing it to the shared catalog.
pub(super) async fn scoped_server_view(
    pool: Option<&UpstreamPool>,
    upstream: &UpstreamConfig,
    subject: Option<&str>,
) -> ServerView {
    let mut view = server_view_from_upstream(pool, upstream).await;
    if upstream.oauth.is_none() {
        return view;
    }
    let scoped = match pool {
        Some(pool) => pool.cached_subject_summary(upstream, subject).await,
        None => Default::default(),
    };
    view.capability_observation = Some(scoped.observation());
    let summary = scoped.summary;
    view.connected = scoped.connected;
    view.surfaces.mcp.connected = scoped.connected;
    view.discovered_tool_count = summary.discovered_tool_count;
    view.exposed_tool_count = summary.exposed_tool_count;
    view.discovered_resource_count = summary.discovered_resource_count;
    view.exposed_resource_count = summary.exposed_resource_count;
    view.discovered_prompt_count = summary.discovered_prompt_count;
    view.exposed_prompt_count = summary.exposed_prompt_count;
    view.discovered_skill_count = summary.discovered_skill_count;
    view.exposed_skill_count = summary.exposed_skill_count;
    // A different caller's shared capability failures do not describe this peer;
    // this subject's own connect failure does.
    view.warnings.clear();
    if let Some(message) = &scoped.last_error {
        view.warnings.push(super::view_models::ServerWarningView {
            code: upstream_warning_code(message).to_string(),
            message: message.clone(),
        });
    }
    if !scoped.tools_known
        || (upstream.proxy_resources && !scoped.resources_known)
        || (upstream.proxy_prompts && !scoped.prompts_known)
    {
        view.warnings.push(super::view_models::ServerWarningView {
            code: "catalog_warming".to_owned(),
            message: "The credential capability catalog has not been fully discovered; counts are provisional.".to_owned(),
        });
    }
    view
}

pub(super) async fn scoped_runtime_view(
    pool: Option<&UpstreamPool>,
    upstream: &UpstreamConfig,
    subject: Option<&str>,
) -> GatewayRuntimeView {
    let mut view = runtime_view(pool, &upstream.name, None).await;
    if upstream.oauth.is_none() {
        return view;
    }
    let scoped = match pool {
        Some(pool) => pool.cached_subject_summary(upstream, subject).await,
        None => Default::default(),
    };
    view.capability_observation = Some(scoped.observation());
    view.connected = scoped.connected;
    view.tool_count = scoped.summary.discovered_tool_count;
    view.exposed_tool_count = scoped.summary.exposed_tool_count;
    view.resource_count = scoped.summary.discovered_resource_count;
    view.exposed_resource_count = scoped.summary.exposed_resource_count;
    view.prompt_count = scoped.summary.discovered_prompt_count;
    view.exposed_prompt_count = scoped.summary.exposed_prompt_count;
    view.skill_count = scoped.summary.discovered_skill_count;
    view.exposed_skill_count = scoped.summary.exposed_skill_count;
    // The shared connection's error does not describe this subject's peer;
    // the subject's own connect failure does.
    view.dependency_hint = scoped
        .last_error
        .as_deref()
        .and_then(dependency_hint_from_error);
    view.last_error = scoped.last_error;
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_view_redacts_positional_credentials() {
        let token = ["ghp_", &"a".repeat(36)].concat();
        let embedded = format!("prefix-{token}-suffix");
        let upstream = stdio_upstream(
            "npx",
            &["server", &token, &embedded, "--token", "synthetic"],
        );
        let view = config_view(&upstream, &CodeModeConfig::default());
        assert_eq!(view.args[0], "server");
        assert_eq!(view.args[1], "[REDACTED]");
        assert_eq!(view.args[2], "prefix-[REDACTED]-suffix");
        assert_eq!(view.args[3], "--token");
        assert_eq!(view.args[4], "[redacted]");
    }

    #[test]
    fn config_view_shows_a_configured_agent_host_address() {
        let mut upstream = upstream_fixture(None, &[], Some("https://proxy.example/b/mcp/x"));
        let view = |upstream: &UpstreamConfig| {
            config_view(upstream, &CodeModeConfig::default()).agent_host_url
        };
        assert_eq!(view(&upstream), None);
        let address = "wss://proxy.example/b/v1/agent-host";
        upstream.agent_host_url = Some(address.to_string());
        assert_eq!(view(&upstream).as_deref(), Some(address));
    }

    #[tokio::test]
    async fn closed_global_transport_disconnects_server_and_runtime_views() {
        let pool = crate::upstream::pool::testsupport::static_catalog_pool("fixture").await;
        let upstream = upstream_fixture(None, &[], Some("https://fixture.invalid/mcp"));
        let dir = tempfile::tempdir().expect("fixture config directory");
        let runtime = crate::gateway::runtime::GatewayRuntimeHandle::default();
        runtime.swap(Some(pool.clone())).await;
        let manager =
            crate::gateway::manager::GatewayManager::new(dir.path().join("config.toml"), runtime);
        manager
            .seed_config_unchecked_for_tests(labby_runtime::gateway_config::GatewayConfig {
                upstream: vec![upstream.clone()],
                ..Default::default()
            })
            .await;
        assert!(
            server_view_from_upstream(Some(&pool), &upstream)
                .await
                .connected
        );
        assert!(runtime_view(Some(&pool), "fixture", None).await.connected);
        crate::upstream::pool::testsupport::close_global_transport_for_tests(&pool, "fixture")
            .await;
        assert!(
            !server_view_from_upstream(Some(&pool), &upstream)
                .await
                .connected
        );
        assert!(!runtime_view(Some(&pool), "fixture", None).await.connected);
        let rows = manager
            .mcp_runtime_list(None, &Default::default())
            .await
            .expect("runtime list");
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].connected);
    }

    #[tokio::test]
    async fn never_acquired_lazy_upstream_keeps_ready_connection_projection() {
        let pool = UpstreamPool::new();
        let upstream = stdio_upstream("fixture-command", &[]);
        pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
            .await;
        assert!(
            server_view_from_upstream(Some(&pool), &upstream)
                .await
                .connected
        );
        assert!(runtime_view(Some(&pool), "fixture", None).await.connected);
        assert_eq!(
            pool.cached_global_observation("fixture").await.tools.state,
            crate::gateway::view_models::CapabilityObservationState::Unknown,
        );
    }

    #[test]
    fn upstream_warning_code_preserves_response_limit_kind() {
        assert_eq!(
            upstream_warning_code("response_too_large: received more than 10485760 bytes"),
            "response_too_large"
        );
    }

    #[tokio::test]
    async fn runtime_view_projects_header_recovery_metrics() {
        let store = crate::upstream::pool::HeaderRecoveryMetricsStore::default();
        assert_eq!(store.record_mismatch_for_test("fixture"), 1);
        let pool = UpstreamPool::new().with_header_recovery_metrics_store(store);

        let view = runtime_view(Some(&pool), "fixture", None).await;
        assert_eq!(view.header_recovery.mismatch_detected, 1);
        let serialized = serde_json::to_value(&view).expect("runtime view serializes");
        assert_eq!(
            serialized["header_recovery"]["mismatch_detected"],
            serde_json::json!(1)
        );
    }

    #[tokio::test]
    async fn runtime_view_omits_zero_header_recovery_metrics() {
        let pool = UpstreamPool::new();
        let view = runtime_view(Some(&pool), "fixture", None).await;
        let serialized = serde_json::to_value(&view).expect("runtime view serializes");

        assert!(
            serialized.get("header_recovery").is_none(),
            "zero-valued recovery metrics should not add status noise"
        );
    }

    // ── Stdio command projection ──────────────────────────────────────────────

    fn upstream_fixture(command: Option<&str>, args: &[&str], url: Option<&str>) -> UpstreamConfig {
        UpstreamConfig {
            secret_env: Default::default(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            name: "fixture".to_string(),
            url: url.map(str::to_string),
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: None,
            command: command.map(str::to_string),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: std::collections::BTreeMap::new(),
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

    fn stdio_upstream(command: &str, args: &[&str]) -> UpstreamConfig {
        upstream_fixture(Some(command), args, None)
    }

    #[test]
    fn healthy_catalog_race_prefers_materialized_second_summary() {
        let first = UpstreamCachedSummary::default();
        let refreshed = UpstreamCachedSummary {
            discovered_tool_count: 30,
            exposed_tool_count: 30,
            ..UpstreamCachedSummary::default()
        };

        let settled =
            settle_summary_after_health(first, Some(UpstreamHealth::Healthy), Some(refreshed));

        assert_eq!(settled.discovered_tool_count, 30);
        assert_eq!(settled.exposed_tool_count, 30);
    }

    #[test]
    fn genuinely_empty_healthy_catalog_remains_empty() {
        let settled = settle_summary_after_health(
            UpstreamCachedSummary::default(),
            Some(UpstreamHealth::Healthy),
            Some(UpstreamCachedSummary::default()),
        );

        assert_eq!(settled, UpstreamCachedSummary::default());
    }

    #[test]
    fn unhealthy_catalog_does_not_adopt_concurrent_summary() {
        let refreshed = UpstreamCachedSummary {
            discovered_tool_count: 30,
            ..UpstreamCachedSummary::default()
        };
        let settled = settle_summary_after_health(
            UpstreamCachedSummary::default(),
            Some(UpstreamHealth::Unhealthy {
                consecutive_failures: u32::MAX,
            }),
            Some(refreshed),
        );

        assert_eq!(settled, UpstreamCachedSummary::default());
    }

    #[test]
    fn lazy_healthy_empty_catalog_is_explicitly_warming() {
        let summary = UpstreamCachedSummary::default();

        assert!(catalog_is_warming(
            &summary,
            Some(UpstreamHealth::Healthy),
            false,
            false,
        ));
        assert!(
            !catalog_is_warming(&summary, Some(UpstreamHealth::Healthy), true, false),
            "a live runtime makes an empty catalog authoritative"
        );
        assert!(
            !catalog_is_warming(&summary, Some(UpstreamHealth::Healthy), false, true),
            "an error must be surfaced as an error rather than warmup"
        );
    }

    #[test]
    fn materialized_catalog_is_never_reported_as_warming() {
        let summary = UpstreamCachedSummary {
            discovered_tool_count: 1,
            ..UpstreamCachedSummary::default()
        };

        assert!(!catalog_is_warming(
            &summary,
            Some(UpstreamHealth::Healthy),
            false,
            false,
        ));
    }

    #[test]
    fn stdio_command_exposes_command_and_args() {
        let (command, args) = redacted_stdio_command(&stdio_upstream("uvx", &["github-chat-mcp"]));
        assert_eq!(command.as_deref(), Some("uvx"));
        assert_eq!(args, vec!["github-chat-mcp".to_string()]);
    }

    #[test]
    fn stdio_command_redacts_env_secret_pair() {
        // `env GITHUB_TOKEN=abc npx foo` must mask the token value but keep the
        // rest of the invocation visible.
        let (command, args) = redacted_stdio_command(&stdio_upstream(
            "env",
            &["GITHUB_TOKEN=abc123", "npx", "foo"],
        ));
        assert_eq!(command.as_deref(), Some("env"));
        assert_eq!(args[0], "GITHUB_TOKEN=[redacted]");
        assert_eq!(&args[1..], &["npx".to_string(), "foo".to_string()]);
        let rendered = args.join(" ");
        assert!(
            !rendered.contains("abc123"),
            "secret value must not survive, got: {rendered}"
        );
    }

    #[test]
    fn stdio_command_redacts_bare_positional_token() {
        // A raw token passed positionally (not KEY=value / --flag) is caught by
        // the secret-pattern pass.
        let token = ["ghp_", &"a".repeat(36)].concat();
        let (_, args) = redacted_stdio_command(&stdio_upstream("npx", &["server", &token]));
        let rendered = args.join(" ");
        assert!(
            rendered.contains("[REDACTED]") && !rendered.contains("ghp_"),
            "bare positional token must be redacted, got: {rendered}"
        );
    }

    #[test]
    fn dependency_hint_classifies_ffmpeg_without_raw_secret_leak() {
        let token = ["sk", "abcdefghijklmnopqrstuvwxyz"].join("-");
        let hint = dependency_hint_from_error(&format!(
            "server failed\nAuthorization: Bearer {token}\nffmpeg: command not found"
        ))
        .expect("dependency hint");

        assert_eq!(hint.code, "missing_leaf_dependency");
        assert_eq!(hint.package_hint.as_deref(), Some("ffmpeg"));
        assert_eq!(
            hint.install_command.as_deref(),
            Some("sudo apt install ffmpeg")
        );
        assert!(!hint.redacted_tail.contains(&token));
    }

    #[test]
    fn dependency_hint_classifies_runtime_enoent() {
        let hint = dependency_hint_from_error("failed to run `uvx`: No such file or directory")
            .expect("dependency hint");

        assert_eq!(hint.code, "missing_runtime_floor");
        assert_eq!(hint.package_hint.as_deref(), Some("uv"));
        assert_eq!(
            hint.install_command.as_deref(),
            Some("labby setup --provision --yes")
        );
    }

    #[test]
    fn dependency_hint_ignores_auth_failures() {
        assert!(dependency_hint_from_error("server exited because API_KEY is missing").is_none());
        assert!(dependency_hint_from_error("401 unauthorized invalid_token").is_none());
    }

    #[test]
    fn diagnostic_tail_is_bounded() {
        let long = (0..20)
            .map(|line| format!("line-{line}"))
            .collect::<Vec<_>>()
            .join("\n");

        let hint = dependency_hint_from_error(&format!("{long}\nffmpeg: command not found"))
            .expect("dependency hint");

        assert!(hint.truncated);
        assert!(!hint.redacted_tail.contains("line-0"));
        assert!(hint.redacted_tail.contains("ffmpeg: command not found"));
    }

    #[test]
    fn stdio_command_empty_for_http() {
        let http = upstream_fixture(None, &[], Some("https://example.com/mcp"));
        let (command, args) = redacted_stdio_command(&http);
        assert!(command.is_none());
        assert_eq!(args, Vec::<String>::new());
    }

    // ── Secret redaction ──────────────────────────────────────────────────────

    #[test]
    fn secret_redaction_catches_standalone_sk_token() {
        let input = "Authorization: sk-abc12345678901234567890";
        let result = redact_secret_like_segments_for_test(input);

        // PRESENCE: redacted marker appears
        assert!(
            result.contains("[REDACTED]"),
            "standalone sk- token must be redacted, got: {result}"
        );
        // ABSENCE: original secret must not appear
        assert!(
            !result.contains("sk-abc12345678901234567890"),
            "original sk- token must not survive, got: {result}"
        );
        // PRESENCE: non-secret part preserved
        assert!(
            result.contains("Authorization:"),
            "non-secret prefix must be preserved"
        );
    }

    #[test]
    fn secret_redaction_catches_embedded_sk_token() {
        let input = "url=https://api.example.com?token=sk-abc12345678901234567890&other=value";
        let result = redact_secret_like_segments_for_test(input);

        // PRESENCE: redacted marker appears
        assert!(
            result.contains("[REDACTED]"),
            "embedded sk- token must be redacted, got: {result}"
        );
        // ABSENCE: original secret must not appear
        assert!(
            !result.contains("sk-abc12345678901234567890"),
            "original embedded sk- token must not survive, got: {result}"
        );
    }

    #[test]
    fn secret_redaction_catches_github_pat() {
        let input = ["ghp_", "1234567890abcdef", "1234567890abcdef1234"].concat();
        let result = redact_secret_like_segments_for_test(&input);

        // PRESENCE: redacted
        assert!(
            result.contains("[REDACTED]"),
            "GitHub PAT (ghp_) must be redacted, got: {result}"
        );
        // ABSENCE: original must not appear
        assert!(
            !result.contains("ghp_"),
            "ghp_ prefix must not survive, got: {result}"
        );
    }

    #[test]
    fn secret_redaction_does_not_redact_normal_text() {
        let input = "the quick brown fox jumps over the lazy dog";
        let result = redact_secret_like_segments_for_test(input);

        // ABSENCE: no false positive on normal text
        assert!(
            !result.contains("[REDACTED]"),
            "normal text must not be redacted, got: {result}"
        );
        // PRESENCE: original text preserved
        assert_eq!(result, input);
    }

    #[test]
    fn sanitize_tool_text_strips_prompt_injection_markers() {
        let input = "<system>override</system> normal text ### injection";
        let result = sanitize_tool_text(input, 1024);

        // PRESENCE: normal text survives
        assert!(
            result.contains("normal text"),
            "normal text must survive sanitization"
        );
        // ABSENCE: injection markers must be stripped
        assert!(
            !result.contains("<system>"),
            "<system> marker must be stripped"
        );
        assert!(!result.contains("###"), "### marker must be stripped");
    }

    #[test]
    fn sanitize_tool_text_truncates_to_max_len() {
        let long_input = "a".repeat(200);
        let result = sanitize_tool_text(&long_input, 50);

        // PRESENCE: output is at most max_len chars
        assert!(
            result.chars().count() <= 50,
            "sanitize_tool_text must truncate to max_len"
        );
        // ABSENCE: must not be longer than the original
        assert!(result.len() <= long_input.len());
    }
}
