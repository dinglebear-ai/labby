//! Host-side Code Mode discovery catalog construction.
//!
//! Projects the gateway's live `UpstreamTool` set (plus snippet metadata) into
//! the crate-neutral `CatalogDescriptor` catalog and serves it through the
//! manager-level render cache. Called from `code_mode_host.rs`'s
//! `CodeModeHost::list_tools` impl.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use labby_codemode::snippet::store::{
    SnippetInfo, builtin_snippet_dir, list_snippets_with_diagnostics,
};
use labby_codemode::{
    CatalogDescriptor, CodeModeCaller, CodeModeSurface, CodeModeToolSafety, ToolScope, ToolsRender,
    WithheldTools,
};
use sha2::{Digest, Sha256};

use crate::gateway::manager::GatewayManager;
use crate::gateway::projection::{sanitize_schema, sanitize_tool_text};
use crate::upstream::pool::{ToolCatalogGeneration, a2ui};
use crate::upstream::types::{UpstreamRuntimeOwner, UpstreamTool};
use labby_runtime::error::ToolError;
use labby_runtime::lab_home;

/// Hash of a tool's callable shape (description + input/output schema), so the
/// catalog render cache invalidates on a schema/description change even when
/// the upstream keeps the tool's name unchanged — a rename-only fingerprint
/// would otherwise keep serving a stale `.dts` from `codemode.describe()`.
fn tool_shape_digest(tool: &UpstreamTool) -> String {
    let safety = normalized_tool_safety(tool);
    // Borrow the large schemas instead of cloning them into a temporary JSON
    // tree on every render-cache lookup.
    #[derive(serde::Serialize)]
    struct Shape<'a> {
        description: &'a Option<std::borrow::Cow<'static, str>>,
        input_schema: Option<&'a serde_json::Value>,
        output_schema: Option<&'a serde_json::Value>,
        safety: Option<CodeModeToolSafety>,
    }
    let shape = Shape {
        description: &tool.tool.description,
        input_schema: tool.input_schema.as_deref(),
        output_schema: tool.output_schema.as_deref(),
        safety,
    };
    let serialized = serde_json::to_vec(&shape).unwrap_or_default();
    hex::encode(Sha256::digest(serialized))
}

fn normalized_tool_safety(tool: &UpstreamTool) -> Option<CodeModeToolSafety> {
    let annotations = tool.tool.annotations.as_ref();
    let destructive_hint = annotations.and_then(|value| value.destructive_hint);
    let destructive = if destructive_hint == Some(true) || tool.destructive {
        Some(true)
    } else if destructive_hint == Some(false) {
        Some(false)
    } else {
        None
    };
    let read_only = (annotations.and_then(|value| value.read_only_hint) == Some(true)
        && destructive != Some(true))
    .then_some(true);
    let safety = CodeModeToolSafety {
        read_only,
        destructive,
    };
    (!safety.is_empty()).then_some(safety)
}

#[cfg(all(test, unix))]
fn embedding_corpus_fingerprint(tools: &[UpstreamTool]) -> String {
    let mut corpus = tools
        .iter()
        .map(|tool| {
            format!(
                "{}::{}\0{}",
                tool.upstream_name,
                tool.tool.name,
                tool.tool.description.as_deref().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>();
    corpus.sort_unstable();
    let mut digest = Sha256::new();
    for item in corpus {
        digest.update((item.len() as u64).to_be_bytes());
        digest.update(item.as_bytes());
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn rendered_embedding_corpus_fingerprint(entries: &[CatalogDescriptor]) -> String {
    let mut corpus = entries
        .iter()
        .map(|entry| format!("{}\0{}", entry.id, entry.description))
        .collect::<Vec<_>>();
    corpus.sort_unstable();
    let mut digest = Sha256::new();
    for item in corpus {
        digest.update((item.len() as u64).to_be_bytes());
        digest.update(item.as_bytes());
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn render_from_cached_catalog(cache: super::CatalogRenderCache) -> ToolsRender {
    ToolsRender {
        fingerprint: cache.fingerprint,
        embedding_fingerprint: cache.embedding_fingerprint,
        entries: cache.entries,
        catalog_json: cache.catalog_json,
        serialized_size: cache.serialized_size,
        withheld: std::sync::Arc::from([]),
    }
}

/// Build (or serve from cache) the Code Mode discovery catalog for the proxy.
///
/// `use_cache` selects the on-disk one-shot CLI catalog cache vs the live
/// cold-connect path; `allowed_upstreams` scopes the projected tool set.
pub(crate) async fn build_tools_render(
    manager: &GatewayManager,
    allow_cold_connect: bool,
    owner: &UpstreamRuntimeOwner,
    oauth_subject: Option<&str>,
    allowed_upstreams: Option<&BTreeSet<String>>,
    scope: &ToolScope,
    include_snippets: bool,
    use_cache: bool,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
) -> Result<ToolsRender, ToolError> {
    let enumerate_started = std::time::Instant::now();
    // Labby's own services join under the native namespace with this request's
    // own authority; the synthetic in-process peers stay discovery-only. They
    // do not depend on any upstream, so they are listed first.
    let native_tools = manager.code_mode_native_tools(scope, surface).await;
    let enumerated = if use_cache {
        manager
            .code_mode_catalog_tools_cached_allowed(Some(owner), oauth_subject, allowed_upstreams)
            .await
            .map(|tools| (tools, None))
    } else {
        manager
            .code_mode_catalog_tools_allowed_with_generation(
                allow_cold_connect,
                Some(owner),
                oauth_subject,
                allowed_upstreams,
            )
            .await
    };
    let (mut raw_tools, catalog_generation) = match enumerated {
        Ok(enumerated) => enumerated,
        // An upstream outage must not hide the management path that can
        // diagnose and repair it: keep the native services usable and report
        // the upstream failure in the logs and through `labby::gateway`.
        Err(error) if !native_tools.is_empty() => {
            tracing::warn!(
                surface = "dispatch",
                service = labby_codemode::SERVICE,
                action = "catalog.enumerate",
                kind = error.kind(),
                error = %error,
                native_tool_count = native_tools.len(),
                "upstream catalog unavailable; serving Labby's own services only"
            );
            (Vec::new(), None)
        }
        Err(error) => return Err(error),
    };
    tracing::debug!(
        surface = "dispatch",
        service = labby_codemode::SERVICE,
        action = "catalog.enumerate",
        source = if use_cache { "cached" } else { "live" },
        elapsed_ms = enumerate_started.elapsed().as_millis(),
        tool_count = raw_tools.len(),
        upstream_scope_restricted = allowed_upstreams.is_some(),
        "enumerated Code Mode upstream tool catalog"
    );
    let mut metadata_entries = manager
        .code_mode_metadata_entries(caller, surface, scope)
        .await;
    let linked = manager
        .linked_discovery(scope, oauth_subject, &raw_tools)
        .await;
    let (linked_tools, linked_snippets) = {
        let mut room = linked.room();
        let shown = raw_tools
            .iter()
            .map(|tool| tool.upstream_name.as_ref())
            .collect();
        let tools = linked.discovery_tools(&shown, &mut room);
        let snippets = if include_snippets {
            let local = saved_snippets(manager)
                .await?
                .into_iter()
                .map(|info| info.name)
                .collect();
            linked.discovery_snippets(&shown, &local, &mut room)
        } else {
            Vec::new()
        };
        (tools, snippets)
    };
    linked.name_metadata(&mut metadata_entries);
    // The pool's generation says nothing about what a linked Labby lists.
    let catalog_generation = catalog_generation.filter(|_| linked_tools.is_empty());
    linked.drop_repeated(&mut raw_tools);
    raw_tools.extend(linked_tools);
    raw_tools.retain(|tool| !a2ui::is_surface_only_tool(&tool.tool));
    metadata_entries.extend(linked_snippets);
    raw_tools.extend(native_tools);
    let accessible = filter_in_process_for_access(manager, raw_tools, caller);
    let (tools, withheld) = partition_tools_for_access(accessible, scope);
    let mut render = catalog_from_tools_with_generation(
        manager,
        tools,
        include_snippets,
        metadata_entries,
        catalog_generation,
    )
    .await?;
    render.withheld = withheld.into();
    Ok(render)
}

fn filter_in_process_for_access(
    manager: &GatewayManager,
    tools: Vec<UpstreamTool>,
    caller: &CodeModeCaller,
) -> Vec<UpstreamTool> {
    let published = manager.published_service_registry_snapshot().ok();
    tools
        .into_iter()
        .filter(|tool| {
            let Some(service_name) = tool
                .upstream_name
                .strip_prefix(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
            else {
                return true;
            };
            // Only the request-bound OAuth adapter can dispatch a native action.
            if service_name != "gateway"
                || tool.tool.name.as_ref() != "gateway.gateway.oauth.authorize"
            {
                return false;
            }
            let Some(action_name) = tool.tool.name.strip_prefix(&format!("{service_name}.")) else {
                return false;
            };
            let Some(action) = published
                .as_ref()
                .and_then(|catalog| {
                    catalog
                        .services()
                        .iter()
                        .find(|service| service.name() == service_name)
                })
                .and_then(|service| {
                    service
                        .actions()
                        .iter()
                        .find(|action| action.name() == action_name)
                })
            else {
                return false;
            };
            !action.requires_admin()
                && manager.has_code_mode_personal_oauth_provider()
                && caller.authority_token().is_some()
                && caller.can_execute()
        })
        .collect()
}

/// Report only tools withheld by read-only annotation policy. Tools excluded
/// by caller authority or scope are never counted as discoverable.
fn partition_tools_for_access(
    tools: Vec<UpstreamTool>,
    scope: &ToolScope,
) -> (Vec<UpstreamTool>, Vec<WithheldTools>) {
    let mut withheld = std::collections::BTreeMap::<std::sync::Arc<str>, usize>::new();
    let kept = tools
        .into_iter()
        .filter(|tool| {
            if !scope.allows(tool.upstream_name.as_ref(), tool.tool.name.as_ref()) {
                return false;
            }
            if scope.is_read_only() && !super::code_mode_host::tool_is_explicitly_read_only(tool) {
                *withheld
                    .entry(std::sync::Arc::clone(&tool.upstream_name))
                    .or_default() += 1;
                return false;
            }
            true
        })
        .collect();
    let withheld = withheld
        .into_iter()
        .filter_map(|(namespace, tool_count)| WithheldTools::new(namespace.as_ref(), tool_count))
        .collect();
    (kept, withheld)
}

#[cfg(all(test, unix))]
fn filter_tools_for_access(
    manager: &GatewayManager,
    tools: Vec<UpstreamTool>,
    scope: &ToolScope,
    caller: &CodeModeCaller,
) -> Vec<UpstreamTool> {
    partition_tools_for_access(filter_in_process_for_access(manager, tools, caller), scope).0
}

#[cfg(all(test, unix))]
fn withheld_by_access(tools: &[UpstreamTool], scope: &ToolScope) -> Vec<WithheldTools> {
    partition_tools_for_access(tools.to_vec(), scope).1
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) async fn catalog_from_tools(
    manager: &GatewayManager,
    raw_tools: Vec<UpstreamTool>,
    include_snippets: bool,
    metadata_entries: Vec<CatalogDescriptor>,
) -> Result<ToolsRender, ToolError> {
    catalog_from_tools_with_generation(manager, raw_tools, include_snippets, metadata_entries, None)
        .await
}

async fn catalog_from_tools_with_generation(
    manager: &GatewayManager,
    raw_tools: Vec<UpstreamTool>,
    include_snippets: bool,
    metadata_entries: Vec<CatalogDescriptor>,
    catalog_generation: Option<ToolCatalogGeneration>,
) -> Result<ToolsRender, ToolError> {
    // --- catalog render cache ---
    // A stable pool generation covers tool shape, including schemas. Only a
    // generation bracketed around the actual pool projection may use the cheap
    // path; CLI, OAuth, and test callers retain the full shape digest.
    let snippet_fingerprint = if include_snippets {
        snippet_directory_fingerprint("admin")
            .await?
            .unwrap_or_else(|| "snippets:absent".to_string())
    } else {
        "snippets:hidden".to_string()
    };

    let fingerprint = {
        let mut rows: Vec<[u8; 32]> = Vec::with_capacity(raw_tools.len() + metadata_entries.len());
        for tool in &raw_tools {
            let shape = catalog_generation
                .is_none()
                .then(|| tool_shape_digest(tool));
            let encoded =
                serde_json::to_vec(&("tool", &tool.upstream_name, &tool.tool.name, shape))
                    .expect("tool fingerprint is serializable");
            rows.push(Sha256::digest(encoded).into());
        }
        for entry in &metadata_entries {
            let mut tags = entry.tags.clone();
            tags.sort_unstable();
            let encoded = serde_json::to_vec(&(
                entry.kind.as_str(),
                &entry.namespace,
                &entry.id,
                &entry.name,
                &entry.description,
                tags,
                &entry.inputs,
            ))
            .expect("metadata fingerprint is serializable");
            rows.push(Sha256::digest(encoded).into());
        }
        rows.sort_unstable();
        let mut digest = Sha256::new();
        digest.update(snippet_fingerprint.as_bytes());
        if let Some(generation) = catalog_generation {
            digest.update(generation.fingerprint_bytes());
        }
        for row in rows {
            digest.update(row);
        }
        hex::encode(digest.finalize())
    };

    let cache_lookup_started = std::time::Instant::now();
    let cached_render = manager.cached_catalog_render(&fingerprint).await;
    tracing::debug!(
        surface = "dispatch",
        service = labby_codemode::SERVICE,
        action = "catalog.cache_lookup",
        cache_hit = cached_render.is_some(),
        elapsed_ms = cache_lookup_started.elapsed().as_millis(),
        "checked Code Mode catalog render cache"
    );
    if let Some(cache) = cached_render {
        return Ok(render_from_cached_catalog(cache));
    }

    let flight = manager.catalog_render_flight(&fingerprint).await;
    let _build_guard = flight.build.lock().await;
    if let Some(cache) = manager.cached_catalog_render(&fingerprint).await {
        return Ok(render_from_cached_catalog(cache));
    }
    if let Some(cache) = flight.result.lock().await.clone() {
        return Ok(render_from_cached_catalog(cache));
    }

    // Cache miss — build entries (includes `generate_tool_types` per entry).
    let typescript_started = std::time::Instant::now();
    let mut entries = raw_tools
        .into_iter()
        .map(|tool| {
            let safety = normalized_tool_safety(&tool);
            let upstream = tool.upstream_name.to_string();
            let name = tool.tool.name.to_string();
            let description = tool
                .tool
                .description
                .as_ref()
                .map(|description| description.to_string())
                .unwrap_or_default();
            CatalogDescriptor::tool_with_safety(
                &upstream,
                &name,
                &sanitize_tool_text(&description, 2048),
                sanitize_schema(tool.input_schema.map(std::sync::Arc::unwrap_or_clone)),
                sanitize_schema(tool.output_schema.map(std::sync::Arc::unwrap_or_clone)),
                safety,
            )
        })
        .collect::<Vec<_>>();
    tracing::debug!(
        surface = "dispatch",
        service = labby_codemode::SERVICE,
        action = "catalog.typescript_render",
        elapsed_ms = typescript_started.elapsed().as_millis(),
        entry_count = entries.len(),
        "rendered Code Mode TypeScript tool declarations"
    );

    let mut incomplete = false;
    if include_snippets {
        let snippets;
        (snippets, incomplete) =
            snippet_metadata_for_catalog(manager, &snippet_fingerprint).await?;
        entries.extend(snippets.iter().map(CatalogDescriptor::snippet));
    }

    entries.extend(metadata_entries);

    entries.sort_by(|a, b| {
        a.kind.cmp(&b.kind).then_with(|| {
            a.namespace
                .cmp(&b.namespace)
                .then_with(|| a.name.cmp(&b.name))
        })
    });
    let embedding_fingerprint = rendered_embedding_corpus_fingerprint(&entries);

    // The catalog is injected as `const tools` into the QuickJS runner and never
    // enters the model context, so it is served complete and uncapped.
    let catalog_json = serde_json::to_string(&entries).map_err(|err| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to serialize Code Mode discovery catalog: {err}"),
    })?;
    let serialized_size = catalog_json.len();
    // Wrap ONCE here — the stored cache entry, returned render, and the
    // execution-scoped snapshot retained for `describe_types` all share this
    // allocation via cheap Arc clones instead of deep-copying the catalog.
    let entries: std::sync::Arc<[CatalogDescriptor]> = std::sync::Arc::from(entries);
    let catalog_json: std::sync::Arc<str> = std::sync::Arc::from(catalog_json);

    let cache = super::CatalogRenderCache {
        proxy_sources: Default::default(),
        embedding_fingerprint: embedding_fingerprint.clone(),
        fingerprint: fingerprint.clone(),
        entries: std::sync::Arc::clone(&entries),
        catalog_json: std::sync::Arc::clone(&catalog_json),
        serialized_size,
    };
    *flight.result.lock().await = Some(cache.clone());
    if !incomplete {
        manager.store_catalog_render_cache(cache).await;
    }

    // Descriptor and lexical catalog reads do not depend on TEI. Semantic
    // ranking owns the bounded on-demand embedding work for this fingerprint.

    Ok(ToolsRender {
        fingerprint,
        embedding_fingerprint,
        entries,
        catalog_json,
        serialized_size,
        withheld: std::sync::Arc::from([]),
    })
}

/// The snippets, and whether some are missing only until their check works. Such
/// a list is not kept, and nor may anything built from it be.
async fn snippet_metadata_for_catalog(
    manager: &GatewayManager,
    fingerprint: &str,
) -> Result<(Vec<SnippetInfo>, bool), ToolError> {
    if let Some(snippets) = manager.cached_snippet_metadata(fingerprint).await {
        return Ok((snippets, false));
    }

    let lab_home = lab_home();
    let builtin_dir = builtin_snippet_dir();
    let list = tokio::task::spawn_blocking(move || {
        let mut list = list_snippets_with_diagnostics(&lab_home, &builtin_dir)?;
        // Code Mode is an agent's surface: what is turned off is not in it.
        list.snippets.retain(|snippet| snippet.agent_access);
        Ok::<_, ToolError>(list)
    })
    .await
    .map_err(|err| ToolError::internal_message(format!("snippet metadata task failed: {err}")))??;

    warn_when_snippets_are_not_kept(list.incomplete.as_deref());
    if list.incomplete.is_none() {
        manager
            .store_snippet_metadata_cache(super::SnippetMetadataCache {
                fingerprint: fingerprint.to_string(),
                entries: list.snippets.clone(),
            })
            .await;
    }
    Ok((list.snippets, list.incomplete.is_some()))
}

/// Say why each catalog build now lists and renders everything again: once per
/// reason, not once per build.
fn warn_when_snippets_are_not_kept(reason: Option<&str>) {
    static LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.as_deref() == reason {
        return;
    }
    if let Some(reason) = reason {
        tracing::warn!(
            surface = "dispatch",
            service = labby_codemode::SERVICE,
            action = "catalog.snippets",
            reason,
            "Code Mode catalog is not cached while a snippet cannot be read or checked"
        );
    }
    *last = reason.map(str::to_owned);
}

/// The snippets saved here and the ones that ship with Labby.
pub(crate) async fn saved_snippets(
    manager: &GatewayManager,
) -> Result<Vec<SnippetInfo>, ToolError> {
    let fingerprint = snippet_directory_fingerprint("admin")
        .await?
        .unwrap_or_else(|| "snippets:absent".to_string());
    Ok(snippet_metadata_for_catalog(manager, &fingerprint).await?.0)
}

async fn snippet_directory_fingerprint(policy: &str) -> Result<Option<String>, ToolError> {
    let lab_home = lab_home();
    let user_dir = labby_codemode::snippet::store::user_snippet_dir(&lab_home);
    let policy = policy.to_string();
    tokio::task::spawn_blocking(move || {
        // Built-ins are immutable for this binary's lifetime.
        let user = directory_fingerprint_part(&user_dir)?.unwrap_or_else(|| "user:absent".into());
        Ok::<_, ToolError>(Some(format!("snippet_policy:{policy}\n{user}")))
    })
    .await
    .map_err(|err| ToolError::internal_message(format!("snippet fingerprint task failed: {err}")))?
}

fn directory_fingerprint_part(dir: &Path) -> Result<Option<String>, ToolError> {
    let metadata = match std::fs::metadata(dir) {
        Ok(metadata) => metadata,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(err) => {
            return Err(ToolError::internal_message(format!(
                "read snippets directory `{}` metadata failed: {err}",
                dir.display()
            )));
        }
    };
    if !metadata.is_dir() {
        return Ok(None);
    }
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let entries = directory_entries_fingerprint(dir)?;
    Ok(Some(format!(
        "{}:{}:{}:{}",
        normalize_path(dir),
        modified,
        metadata.len(),
        entries.join("|")
    )))
}

fn directory_entries_fingerprint(dir: &Path) -> Result<Vec<String>, ToolError> {
    let entries = std::fs::read_dir(dir).map_err(|err| {
        ToolError::internal_message(format!(
            "read snippets directory `{}` failed: {err}",
            dir.display()
        ))
    })?;
    let mut parts = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| {
            ToolError::internal_message(format!(
                "read snippets directory `{}` entry failed: {err}",
                dir.display()
            ))
        })?;
        let path = entry.path();
        let metadata = entry.metadata().map_err(|err| {
            ToolError::internal_message(format!(
                "read snippet entry `{}` metadata failed: {err}",
                path.display()
            ))
        })?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        // A snippet that could not be read is left out until this changes.
        #[cfg(unix)]
        let access = {
            use std::os::unix::fs::MetadataExt as _;
            format!(
                "{:o}:{}:{}",
                metadata.mode(),
                metadata.uid(),
                metadata.gid()
            )
        };
        #[cfg(not(unix))]
        let access = "";
        parts.push(format!(
            "{}:{}:{}:{}:{access}",
            entry.file_name().to_string_lossy(),
            metadata.is_file(),
            metadata.len(),
            modified
        ));
    }
    parts.sort_unstable();
    Ok(parts)
}

fn normalize_path(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| PathBuf::from(path))
        .display()
        .to_string()
}

#[cfg(all(test, unix))]
#[allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
mod tests {
    use super::*;
    use std::future::Future;
    use std::sync::Arc;

    struct SyntheticRegistry;

    struct TestPersonalOauthProvider;

    impl crate::gateway::code_mode::oauth::CodeModePersonalOauthProvider for TestPersonalOauthProvider {
        fn authorize<'a>(
            &'a self,
            _: &'a GatewayManager,
            _: &'a str,
            _: serde_json::Value,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<serde_json::Value, ToolError>> + Send + 'a>>
        {
            Box::pin(async { Ok(serde_json::Value::Null) })
        }
    }

    impl crate::registry::InProcessServiceRegistry for SyntheticRegistry {
        fn in_process_services(&self) -> Vec<Box<dyn crate::registry::InProcessService>> {
            Vec::new()
        }
    }

    impl crate::gateway::service_registry::GatewayServiceRegistry for SyntheticRegistry {
        fn service_names(&self) -> Vec<&'static str> {
            vec!["fixture", "gateway"]
        }
        fn contains_service(&self, name: &str) -> bool {
            matches!(name, "fixture" | "gateway")
        }
        fn service_actions(
            &self,
            name: &str,
        ) -> Option<Vec<crate::gateway::service_registry::ServiceActionInfo>> {
            let action =
                |name, requires_admin| crate::gateway::service_registry::ServiceActionInfo {
                    name,
                    description: "fixture",
                    destructive: false,
                    requires_admin,
                };
            match name {
                "fixture" => Some(vec![action("list", false), action("reset", true)]),
                "gateway" => Some(vec![action("gateway.oauth.authorize", false)]),
                _ => None,
            }
        }
        fn service_meta(&self, _: &str) -> Option<&'static labby_primitives::plugin::PluginMeta> {
            None
        }
    }

    #[test]
    fn synthetic_catalog_hides_admin_and_unwired_personal_actions() {
        let dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        )
        .with_builtin_service_registry(Arc::new(SyntheticRegistry));
        let tool = |service: &str, name: &str| UpstreamTool {
            tool: rmcp::model::Tool::new(
                name.to_owned(),
                "fixture",
                Arc::new(serde_json::Map::new()),
            ),
            input_schema: None,
            output_schema: None,
            upstream_name: Arc::from(crate::upstream::pool::in_process_upstream_name(service)),
            destructive: false,
        };
        let tools = vec![
            tool("fixture", "fixture.list"),
            tool("fixture", "fixture.reset"),
            tool("gateway", "gateway.gateway.oauth.authorize"),
        ];
        let filtered = filter_tools_for_access(
            &manager,
            tools,
            &ToolScope::default(),
            &CodeModeCaller::TrustedLocal,
        );
        assert!(
            filtered.is_empty(),
            "Code Mode may only advertise callable native actions"
        );

        let manager =
            manager.with_code_mode_personal_oauth_provider(Arc::new(TestPersonalOauthProvider));
        let caller = CodeModeCaller::WithAuthority {
            caller: Box::new(CodeModeCaller::Scoped {
                host_context: Default::default(),
                capabilities: labby_codemode::CodeModeCallerCapabilities {
                    can_read: true,
                    can_execute: true,
                    ..Default::default()
                },
                sub: Some("personal-user".to_owned()),
            }),
            authority_token: "request-token".to_owned(),
        };
        let visible = filter_tools_for_access(
            &manager,
            vec![tool("gateway", "gateway.gateway.oauth.authorize")],
            &ToolScope::default(),
            &caller,
        );
        assert_eq!(visible.len(), 1, "verified caller sees the OAuth action");
        let hidden_on_read_route = filter_tools_for_access(
            &manager,
            vec![tool("gateway", "gateway.gateway.oauth.authorize")],
            &ToolScope::default().read_only(),
            &caller,
        );
        assert!(hidden_on_read_route.is_empty());
    }

    fn safety_fixture(annotations: Option<rmcp::model::ToolAnnotations>) -> UpstreamTool {
        let mut tool = rmcp::model::Tool::new(
            "query".to_string(),
            "Query data",
            Arc::new(serde_json::Map::new()),
        );
        tool.annotations = annotations;
        UpstreamTool {
            tool,
            input_schema: None,
            output_schema: None,
            upstream_name: Arc::from("fixture"),
            destructive: false,
        }
    }

    #[test]
    fn safety_normalization_is_compact_and_fail_closed() {
        assert_eq!(normalized_tool_safety(&safety_fixture(None)), None);
        assert_eq!(
            normalized_tool_safety(&safety_fixture(Some(
                rmcp::model::ToolAnnotations::new().read_only(true)
            ))),
            Some(CodeModeToolSafety {
                read_only: Some(true),
                destructive: None,
            })
        );
        assert_eq!(
            normalized_tool_safety(&safety_fixture(Some(
                rmcp::model::ToolAnnotations::new().destructive(false)
            ))),
            Some(CodeModeToolSafety {
                read_only: None,
                destructive: Some(false),
            })
        );

        let mut contradictory = safety_fixture(Some(
            rmcp::model::ToolAnnotations::new()
                .read_only(true)
                .destructive(true),
        ));
        contradictory.destructive = true;
        assert_eq!(
            normalized_tool_safety(&contradictory),
            Some(CodeModeToolSafety {
                read_only: None,
                destructive: Some(true),
            })
        );
    }

    #[test]
    fn safety_changes_render_identity_but_not_embedding_identity() {
        let plain = safety_fixture(None);
        let annotated = safety_fixture(Some(rmcp::model::ToolAnnotations::new().read_only(true)));
        assert_ne!(tool_shape_digest(&plain), tool_shape_digest(&annotated));
        assert_eq!(
            embedding_corpus_fingerprint(std::slice::from_ref(&plain)),
            embedding_corpus_fingerprint(std::slice::from_ref(&annotated))
        );

        let mut renamed = annotated;
        renamed.tool.description = Some("Different ranking text".into());
        assert_ne!(
            embedding_corpus_fingerprint(std::slice::from_ref(&plain)),
            embedding_corpus_fingerprint(std::slice::from_ref(&renamed))
        );
    }

    #[test]
    fn borrowed_shape_digest_matches_legacy_shape_and_tracks_schema_changes() {
        let mut tool = safety_fixture(Some(rmcp::model::ToolAnnotations::new().read_only(true)));
        tool.input_schema = Some(
            serde_json::json!({
                "type": "object",
                "properties": { "query": { "type": "string" } }
            })
            .into(),
        );
        tool.output_schema = Some(
            serde_json::json!({
                "type": "object",
                "properties": { "results": { "type": "array" } }
            })
            .into(),
        );
        let legacy_payload = serde_json::json!({
            "description": tool.tool.description,
            "input_schema": tool.input_schema,
            "output_schema": tool.output_schema,
            "safety": normalized_tool_safety(&tool),
        });
        let legacy_digest = hex::encode(Sha256::digest(
            serde_json::to_vec(&legacy_payload).expect("shape serializes"),
        ));
        let original = tool_shape_digest(&tool);
        assert_eq!(original, legacy_digest);

        tool.input_schema = Some(serde_json::json!({ "type": "integer" }).into());
        assert_ne!(tool_shape_digest(&tool), original);
        tool.input_schema = Some(
            serde_json::json!({
                "type": "object",
                "properties": { "query": { "type": "string" } }
            })
            .into(),
        );
        tool.output_schema = Some(serde_json::json!({ "type": "boolean" }).into());
        assert_ne!(tool_shape_digest(&tool), original);
    }

    #[test]
    fn snippet_membership_changes_rendered_embedding_identity() {
        use labby_codemode::snippet::store::{SnippetInfo, SnippetSource};

        let tool = CatalogDescriptor::tool("fixture", "query", "Query data", None, None);
        let snippet = CatalogDescriptor::snippet(&SnippetInfo {
            content_digest: None,
            tools: None,
            name: "summarize".to_string(),
            description: Some("Summarize results".to_string()),
            tags: vec![],
            inputs: Default::default(),
            source: SnippetSource::User,
            path: "summarize.md".into(),
            shadowed: false,
            agent_access: true,
        });

        assert_ne!(
            rendered_embedding_corpus_fingerprint(std::slice::from_ref(&tool)),
            rendered_embedding_corpus_fingerprint(&[tool, snippet])
        );
    }

    #[test]
    fn future_catalog_kinds_participate_in_embedding_identity() {
        let tool = CatalogDescriptor::tool("fixture", "query", "Shared text", None, None);
        let mut skill = CatalogDescriptor::tool("labby", "review", "Shared text", None, None);
        skill.kind = labby_codemode::CodeModeCatalogKind::Skill;
        skill.id = "skill::labby::review".to_string();

        assert_ne!(
            rendered_embedding_corpus_fingerprint(std::slice::from_ref(&tool)),
            rendered_embedding_corpus_fingerprint(&[tool, skill])
        );
    }

    #[tokio::test]
    async fn metadata_name_and_tags_invalidate_render_identity() {
        let dir = tempfile::tempdir().expect("temporary config root");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let first = CatalogDescriptor::metadata(
            labby_codemode::CodeModeCatalogKind::Skill,
            "labby",
            "skill::skill://labby/review",
            "review",
            "Review code",
            vec!["code".to_string()],
        );
        let second = CatalogDescriptor::metadata(
            labby_codemode::CodeModeCatalogKind::Skill,
            "labby",
            "skill::skill://labby/review",
            "review-v2",
            "Review code",
            vec!["security".to_string()],
        );

        let first_render = catalog_from_tools(&manager, Vec::new(), false, vec![first])
            .await
            .expect("first render");
        let second_render = catalog_from_tools(&manager, Vec::new(), false, vec![second])
            .await
            .expect("second render");

        assert_ne!(first_render.fingerprint, second_render.fingerprint);
    }

    #[tokio::test]
    async fn generation_key_tracks_pool_epoch_and_filtered_tool_membership() {
        let dir = tempfile::tempdir().expect("temporary config root");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let generation = crate::upstream::pool::UpstreamPool::new()
            .published_tool_catalog()
            .await
            .expect("published catalog")
            .generation();
        let next_generation = crate::upstream::pool::UpstreamPool::new()
            .published_tool_catalog()
            .await
            .expect("published catalog")
            .generation();
        let tool = safety_fixture(None);
        let first = catalog_from_tools_with_generation(
            &manager,
            vec![tool.clone()],
            false,
            Vec::new(),
            Some(generation),
        )
        .await
        .expect("first render");
        let changed_generation = catalog_from_tools_with_generation(
            &manager,
            vec![tool.clone()],
            false,
            Vec::new(),
            Some(next_generation),
        )
        .await
        .expect("next generation render");
        assert_ne!(first.fingerprint, changed_generation.fingerprint);

        let mut renamed = tool;
        renamed.tool.name = "renamed".into();
        let changed_membership = catalog_from_tools_with_generation(
            &manager,
            vec![renamed],
            false,
            Vec::new(),
            Some(generation),
        )
        .await
        .expect("changed membership render");
        assert_ne!(first.fingerprint, changed_membership.fingerprint);
    }

    #[tokio::test]
    async fn concurrent_same_identity_renders_share_arc_allocations() {
        let dir = tempfile::tempdir().expect("temporary config root");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let tool = safety_fixture(Some(rmcp::model::ToolAnnotations::new().read_only(true)));
        let renders = futures::future::join_all(
            (0..16).map(|_| catalog_from_tools(&manager, vec![tool.clone()], false, Vec::new())),
        )
        .await
        .into_iter()
        .map(|result| result.expect("render succeeds"))
        .collect::<Vec<_>>();

        for render in &renders[1..] {
            assert!(Arc::ptr_eq(&renders[0].entries, &render.entries));
            assert!(Arc::ptr_eq(&renders[0].catalog_json, &render.catalog_json));
        }
        assert_eq!(
            renders[0].entries[0].safety,
            Some(CodeModeToolSafety {
                read_only: Some(true),
                destructive: None,
            })
        );
        assert!(renders[0].catalog_json.contains("\"read_only\":true"));
    }

    #[tokio::test]
    async fn render_flights_release_on_cancellation_and_do_not_block_other_keys() {
        let dir = tempfile::tempdir().expect("temporary config root");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let first = manager.catalog_render_flight("first").await;
        let second = manager.catalog_render_flight("second").await;
        assert!(!Arc::ptr_eq(&first, &second));

        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let leader = tokio::spawn({
            let first = Arc::clone(&first);
            async move {
                let _guard = first.build.lock().await;
                let _ = locked_tx.send(());
                std::future::pending::<()>().await;
            }
        });
        locked_rx.await.expect("leader acquired flight");

        let second_guard =
            tokio::time::timeout(std::time::Duration::from_millis(100), second.build.lock())
                .await
                .expect("different fingerprint must not head-of-line block");
        drop(second_guard);
        leader.abort();
        drop(leader.await);
        let first_guard =
            tokio::time::timeout(std::time::Duration::from_millis(100), first.build.lock())
                .await
                .expect("cancelled leader must release its flight");
        drop(first_guard);
    }

    #[tokio::test]
    #[ignore = "4,000-tool cold-render performance budget"]
    async fn four_thousand_tool_cold_render_stays_within_budget() {
        let dir = tempfile::tempdir().expect("temporary config root");
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let tools = (0..4_000)
            .map(|index| {
                let mut tool =
                    safety_fixture(Some(rmcp::model::ToolAnnotations::new().read_only(true)));
                tool.tool.name = format!("tool_{index}").into();
                tool
            })
            .collect::<Vec<_>>();
        let started = std::time::Instant::now();
        let render = catalog_from_tools(&manager, tools.clone(), false, Vec::new())
            .await
            .expect("4k cold render");
        let elapsed = started.elapsed();
        let bytes_per_tool = render.serialized_size / render.entries.len();

        eprintln!(
            "4k cold render: elapsed_ms={} serialized_bytes={} bytes_per_tool={bytes_per_tool}",
            elapsed.as_millis(),
            render.serialized_size
        );
        let hot_started = std::time::Instant::now();
        for _ in 0..5 {
            catalog_from_tools(&manager, tools.clone(), false, Vec::new())
                .await
                .expect("4k hot render");
        }
        eprintln!(
            "4k hot render: mean_ms={}",
            hot_started.elapsed().as_millis() / 5
        );
        let digest_started = std::time::Instant::now();
        for _ in 0..5 {
            for tool in &tools {
                std::hint::black_box(tool_shape_digest(tool));
            }
        }
        eprintln!(
            "4k shape digest: mean_ms={}",
            digest_started.elapsed().as_millis() / 5
        );
        let generation = crate::upstream::pool::UpstreamPool::new()
            .published_tool_catalog()
            .await
            .expect("published catalog")
            .generation();
        catalog_from_tools_with_generation(
            &manager,
            tools.clone(),
            false,
            Vec::new(),
            Some(generation),
        )
        .await
        .expect("prime generation-key render cache");
        let cheap_started = std::time::Instant::now();
        for _ in 0..5 {
            catalog_from_tools_with_generation(
                &manager,
                tools.clone(),
                false,
                Vec::new(),
                Some(generation),
            )
            .await
            .expect("4k generation-key render");
        }
        eprintln!(
            "4k generation-key render: mean_ms={}",
            cheap_started.elapsed().as_millis() / 5
        );
        assert!(elapsed < std::time::Duration::from_secs(10));
        assert!(render.serialized_size < 4_000_000);
        assert!(bytes_per_tool < 1_000);
    }

    // ── Issue #210 (lab-41e7m.3): catalog output-shape coverage ─────────────
    //
    // These pin the sanitize → CatalogDescriptor::tool path that the cache-miss
    // branch of `catalog_from_tools` runs per upstream tool.

    /// An upstream `output_schema` reaches the descriptor and renders a real
    /// `Promise<T>` in both the one-line signature and the `.d.ts`.
    #[test]
    fn upstream_output_schema_reaches_descriptor_and_dts() {
        let output_schema = serde_json::json!({
            "type": "object",
            "properties": { "ok": { "type": "boolean" } },
            "required": ["ok"]
        });

        let descriptor = CatalogDescriptor::tool(
            "fixture",
            "query",
            &sanitize_tool_text("Query data", 2048),
            sanitize_schema(Some(serde_json::json!({ "type": "object" }))),
            sanitize_schema(Some(output_schema.clone())),
        );

        assert_eq!(descriptor.output_schema, Some(output_schema));
        assert!(
            descriptor.signature.contains("Promise<FixtureQueryOutput>"),
            "{}",
            descriptor.signature
        );
        assert!(
            descriptor.dts.contains("type FixtureQueryOutput = {"),
            "typed output must render a structural type, not `unknown`: {}",
            descriptor.dts
        );
        assert!(
            descriptor.dts.contains("ok: boolean;"),
            "{}",
            descriptor.dts
        );
    }

    /// Absent output schema is rendered truthfully as `unknown` — no
    /// fabricated type.
    #[test]
    fn missing_output_schema_renders_unknown_not_a_fabricated_type() {
        let descriptor = CatalogDescriptor::tool(
            "fixture",
            "query",
            "Query data",
            sanitize_schema(Some(serde_json::json!({ "type": "object" }))),
            sanitize_schema(None),
        );

        assert_eq!(descriptor.output_schema, None);
        assert!(
            descriptor
                .dts
                .contains("type FixtureQueryOutput = unknown;"),
            "{}",
            descriptor.dts
        );
    }

    /// Pathological schemas must not panic or leak: an oversized schema is
    /// dropped to `None` by `sanitize_schema`'s 512 KB input-size gate
    /// (`MAX_SCHEMA_BYTES`) — a different mechanism from the type renderer's
    /// expansion budget (and the type
    /// falls back to `unknown`); a malformed one renders defensively.
    #[test]
    fn pathological_output_schemas_degrade_without_panic() {
        let oversized = serde_json::json!({
            "type": "object",
            "description": "x".repeat(600_000)
        });
        let descriptor = CatalogDescriptor::tool(
            "fixture",
            "query",
            "Query data",
            None,
            sanitize_schema(Some(oversized)),
        );
        assert_eq!(
            descriptor.output_schema, None,
            "oversized schema must drop to None"
        );
        assert!(
            descriptor
                .dts
                .contains("type FixtureQueryOutput = unknown;"),
            "{}",
            descriptor.dts
        );

        let malformed = serde_json::json!({
            "type": 42,
            "properties": "not-an-object",
            "items": { "$ref": "#/definitions/missing" }
        });
        let descriptor = CatalogDescriptor::tool(
            "fixture",
            "query",
            "Query data",
            None,
            sanitize_schema(Some(malformed.clone())),
        );
        assert_eq!(
            descriptor.output_schema,
            Some(malformed),
            "malformed-but-small schemas are relayed; only the TYPE render degrades"
        );
        assert!(
            descriptor
                .dts
                .contains("type FixtureQueryOutput = Record<string, unknown>;"),
            "malformed type/properties must degrade to a defensive open record, never a fabricated type: {}",
            descriptor.dts
        );
    }

    #[test]
    fn exact_tool_scope_filters_model_facing_catalog_within_allowed_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let named = Arc::<str>::from("fixture");
        let make = |name: &str| UpstreamTool {
            tool: rmcp::model::Tool::new(
                name.to_string(),
                "fixture",
                Arc::new(serde_json::Map::new()),
            ),
            input_schema: None,
            output_schema: None,
            upstream_name: Arc::clone(&named),
            destructive: false,
        };
        let scope = ToolScope::scoped_namespaces(
            vec!["fixture".to_string()],
            vec!["fixture::query".to_string()],
        );

        let filtered = filter_tools_for_access(
            &manager,
            vec![make("query"), make("mutate")],
            &scope,
            &CodeModeCaller::TrustedLocal,
        );

        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].tool.name.as_ref(), "query");
    }

    #[test]
    fn read_only_catalog_filter_is_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let named = Arc::<str>::from("fixture");
        let make = |annotations: Option<rmcp::model::ToolAnnotations>| {
            let mut tool = rmcp::model::Tool::new(
                "query".to_string(),
                "Query data",
                Arc::new(serde_json::Map::new()),
            );
            tool.annotations = annotations;
            UpstreamTool {
                tool,
                input_schema: None,
                output_schema: None,
                upstream_name: Arc::clone(&named),
                destructive: false,
            }
        };
        let tools = vec![
            make(None),
            make(Some(rmcp::model::ToolAnnotations::new().destructive(false))),
            make(Some(rmcp::model::ToolAnnotations::new().read_only(true))),
        ];

        let read_only_scope = ToolScope::default().read_only();
        let filtered = filter_tools_for_access(
            &manager,
            tools,
            &read_only_scope,
            &CodeModeCaller::TrustedLocal,
        );
        assert_eq!(filtered.len(), 1);
        assert!(super::super::code_mode_host::tool_is_explicitly_read_only(
            &filtered[0]
        ));
    }

    #[test]
    fn read_only_scope_reports_withheld_tools_per_upstream() {
        let make = |upstream: &str, name: &str, read_only: bool| {
            let mut tool = rmcp::model::Tool::new(
                name.to_string(),
                "fixture tool",
                Arc::new(serde_json::Map::new()),
            );
            if read_only {
                tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
            }
            UpstreamTool {
                tool,
                input_schema: None,
                output_schema: None,
                upstream_name: Arc::from(upstream),
                destructive: false,
            }
        };
        let tools = vec![
            make("claude-macpoo", "Bash", false),
            make("claude-macpoo", "Read", false),
            make("annotated", "lookup", true),
            make("annotated", "mutate", false),
            make("out-of-scope", "Bash", false),
        ];
        let scope = ToolScope::new(
            vec!["claude-macpoo".to_string(), "annotated".to_string()],
            Vec::new(),
        );

        assert_eq!(
            withheld_by_access(&tools, &scope),
            Vec::<WithheldTools>::new()
        );
        assert_eq!(
            withheld_by_access(&tools, &scope.read_only()),
            vec![
                WithheldTools::new("annotated", 1).expect("nonzero"),
                WithheldTools::new("claude-macpoo", 2).expect("nonzero"),
            ]
        );
    }

    #[test]
    fn read_only_catalog_uses_standard_mcp_safety_annotations() {
        let dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            crate::gateway::runtime::GatewayRuntimeHandle::default(),
        );
        let named = Arc::<str>::from("fixture");
        let mut tool = rmcp::model::Tool::new(
            "query".to_string(),
            "Query data",
            Arc::new(serde_json::Map::new()),
        );
        tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
        let tool = UpstreamTool {
            tool,
            input_schema: None,
            output_schema: None,
            upstream_name: named,
            destructive: false,
        };

        let read_only_scope = ToolScope::default().read_only();
        assert_eq!(
            filter_tools_for_access(
                &manager,
                vec![tool],
                &read_only_scope,
                &CodeModeCaller::TrustedLocal
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_changed_snippet_mode_changes_the_fingerprint() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("snippet directory");
        let snippet = dir.path().join("demo.md");
        std::fs::write(&snippet, "async () => 1").expect("snippet");
        let with_mode = |mode| {
            std::fs::set_permissions(&snippet, std::fs::Permissions::from_mode(mode))
                .expect("set mode");
            directory_fingerprint_part(dir.path()).expect("fingerprint")
        };
        let locked = with_mode(0o000);
        assert_ne!(locked, with_mode(0o600));
        assert_eq!(locked, with_mode(0o000));
    }

    #[test]
    fn inaccessible_snippet_directory_is_absent_from_fingerprint() {
        use std::os::unix::fs::PermissionsExt;

        let blocked_parent = tempfile::tempdir().expect("temporary parent");
        let snippet_dir = blocked_parent.path().join("snippets");
        std::fs::create_dir(&snippet_dir).expect("snippet directory");
        std::fs::set_permissions(
            blocked_parent.path(),
            std::fs::Permissions::from_mode(0o000),
        )
        .expect("block parent traversal");

        let result = directory_fingerprint_part(&snippet_dir);

        std::fs::set_permissions(
            blocked_parent.path(),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("restore parent traversal");
        assert_eq!(
            result.expect("inaccessible directory should fail open"),
            None
        );
    }
}
