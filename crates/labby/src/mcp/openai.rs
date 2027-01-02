//! OpenAI's MCP extensions: Labby in ChatGPT's sidebar, as its file viewer, and
//! as a source of @-mentions.
//!
//! Three tools carry them, all served while `[mcp.extensions.openai]` is on:
//!
//! - [`HOME_TOOL`] opens Labby's page from the sidebar and from a tab.
//! - [`OPEN_FILE_TOOL`] opens the same page on one file ChatGPT hands over.
//!   The page reads the file through the app, so its contents never pass
//!   through Labby.
//! - [`MENTIONS_TOOL`] answers the composer's @-mention search.
//!
//! A person starts all three from the app, so each is hidden from the model.
//! The richer forms of the same specification live in `elicitation.rs` and
//! `labby_gateway::upstream::pool::openai_forms`.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures::{FutureExt as _, StreamExt as _};
use labby_gateway::interceptors::InterceptTarget;
use labby_gateway::upstream::pool::UpstreamPool;
use labby_gateway::upstream::pool::extensions::{
    AggregatedExtensions, MENTIONS_EXTENSION_ID, MentionSource, UpstreamExtensionDeclaration,
};
use labby_gateway::upstream::pool::linked_wire::{marked_via, pass_on};
use labby_runtime::mcp_extensions::{McpExtension, enabled};
use rmcp::RoleServer;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, JsonObject, MetaObject,
    ReadResourceResult, Resource, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use serde_json::{Map, Value, json};

use crate::dispatch::error::ToolError;
use crate::mcp::context::{
    auth_context_from_extensions, code_mode_read_scope_allowed, upstream_tool_is_read_only,
};
use crate::mcp::handlers_resources::{
    admin_app_resources_visible, is_lab_owned_ui_resource_uri, openai_app_html,
    openai_app_resource, openai_app_uri,
};
use crate::mcp::native_metadata::tool_icon;
use crate::mcp::permanent_tools::is_reserved_non_upstream_tool_name;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;
use crate::registry::ToolRegistry;

/// The plugin page of a server, which names the tools that read and change it.
const SETTINGS_EXTENSION_ID: &str = "openai/settings";

pub(crate) const HOME_TOOL: &str = "labby_home";
pub(crate) const OPEN_FILE_TOOL: &str = "labby_open_file";
pub(crate) const MENTIONS_TOOL: &str = "labby_mentions";

/// File types the viewer shows better than plain text would.
const VIEWED_EXTENSIONS: &[&str] = &[
    ".md",
    ".markdown",
    ".json",
    ".jsonl",
    ".ndjson",
    ".csv",
    ".tsv",
    ".log",
    ".toml",
    ".yaml",
    ".yml",
];

const HOME_PAGE_SIZE: usize = 30;
const MAX_MENTIONS: usize = 20;
/// Most items one server's own search adds.
const MAX_MENTIONS_PER_SERVER: usize = MAX_MENTIONS / 2;
const MAX_MENTION_URI_BYTES: usize = 4096;
/// Longest text a mention item or an opened file's name carries.
const MAX_LABEL_CHARS: usize = 200;
const MAX_FILE_NAME_BYTES: usize = 1024;
const MAX_FILE_URI_BYTES: usize = 8192;
const MAX_QUERY_BYTES: usize = 1024;
/// The composer asks on each keystroke, so a slow server is left out.
const UPSTREAM_MENTION_TIMEOUT: Duration = Duration::from_secs(2);
/// Servers asked at once.
const MENTION_SEARCHES: usize = 16;
/// How long an answer waits for servers that are still connecting.
const MENTION_WARM_TIMEOUT: Duration = Duration::from_millis(500);

/// Whether `name` is one of this extension's tools.
pub(crate) fn is_tool(name: &str) -> bool {
    matches!(name, HOME_TOOL | OPEN_FILE_TOOL | MENTIONS_TOOL)
}

/// Whether this route serves the extension. The page and the mentions are made
/// of resources, so a route that withholds those serves none of it.
pub(crate) fn served_on(registry: &ToolRegistry, route: &McpRouteScope) -> bool {
    enabled(McpExtension::OpenAi)
        && !registry.is_proxy_aggregate()
        && route.exposes_tools()
        && route.exposes_resources()
        && route.allows_service("stash")
}

/// The `openai/mentions` entry of Labby's capabilities.
pub(crate) fn mentions_capability() -> JsonObject {
    Map::from_iter([
        ("searchTool".to_owned(), json!(MENTIONS_TOOL)),
        (
            "searchHint".to_owned(),
            json!("files, skills and server resources"),
        ),
    ])
}

/// The extension's tools, before Labby's shared tool metadata is added.
///
/// `permanent_tools.rs` is the only caller, so every listing agrees.
#[allow(clippy::disallowed_methods)] // Built for the permanent registry.
pub(super) fn tools() -> [Tool; 3] {
    static EMPTY_OK: LazyLock<Arc<JsonObject>> = LazyLock::new(|| {
        schema(json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Find files by name or contents." },
                "cursor": { "type": "string", "description": "The next_cursor of the page before." }
            },
            "additionalProperties": false
        }))
    });
    static FILE: LazyLock<Arc<JsonObject>> = LazyLock::new(|| {
        schema(json!({
            "type": "object",
            "properties": {
                "file": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "File name with its extension." },
                        "resourceUri": { "type": "string", "description": "Opaque address the app reads the file at." }
                    },
                    "required": ["name", "resourceUri"]
                }
            },
            "required": ["file"]
        }))
    });
    static QUERY: LazyLock<Arc<JsonObject>> = LazyLock::new(|| {
        schema(json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search text; may be empty." }
            },
            "required": ["query"]
        }))
    });
    static HOME_OUTPUT: LazyLock<Arc<JsonObject>> = LazyLock::new(|| {
        schema(json!({
            "type":"object",
            "required":["files","next_cursor","files_error","servers","servers_error"],
            "properties":{
                "files":{"type":["array","null"],"items":{"type":"object",
                    "required":["id","uri","name","folder","content_type","size_bytes","updated_at","owned","snippet"],
                    "properties":{"id":{"type":"string"},"uri":{"type":"string"},"name":{"type":"string"},
                        "folder":{"type":"string"},"content_type":{"type":"string"},"size_bytes":{"type":"integer","minimum":0},
                        "updated_at":{"type":"integer"},"owned":{"type":"boolean"},"snippet":{"type":["string","null"]}}}},
                "next_cursor":{"type":["string","null"]},"files_error":{"type":["string","null"]},
                "servers":{"type":["array","null"],"items":{"type":"object","required":["name","enabled","connected","warnings"],
                    "properties":{"name":{"type":"string"},"enabled":{"type":"boolean"},"connected":{"type":"boolean"},
                        "warnings":{"type":"integer","minimum":0}}}},
                "servers_error":{"type":["string","null"]}
            }
        }))
    });
    static ITEMS: LazyLock<Arc<JsonObject>> = LazyLock::new(|| {
        schema(json!({
            "type": "object",
            "properties": {
                "items": { "type": "array", "items": { "type": "object", "required":["type","uri","name"], "properties":{"type":{"const":"resource_link"},"uri":{"type":"string"},"name":{"type":"string"},"title":{"type":"string"},"description":{"type":"string"},"mimeType":{"type":"string"},"size":{"type":"integer"}} } }
            },
            "required": ["items"]
        }))
    });
    let read_only = || {
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false)
    };
    [
        Tool::new(
            HOME_TOOL,
            "Labby's page in the app's sidebar: your Stash files and, for administrators, the connected servers.",
            Arc::clone(&EMPTY_OK),
        )
        .with_title("Labby")
        .with_raw_output_schema(Arc::clone(&HOME_OUTPUT))
        .with_annotations(read_only())
        .with_meta(app_meta(json!([{ "type": "global" }, { "type": "thread" }]))),
        Tool::new(
            OPEN_FILE_TOOL,
            "Open a file from the app in Labby's viewer.",
            Arc::clone(&FILE),
        )
        .with_title("Labby viewer")
        .with_raw_output_schema(Arc::clone(&FILE))
        .with_annotations(read_only())
        .with_meta(app_meta(
            json!([{ "type": "file", "extensions": VIEWED_EXTENSIONS }]),
        )),
        Tool::new(
            MENTIONS_TOOL,
            "Search for Labby items to @-mention: Stash files, skills and resources of connected servers.",
            Arc::clone(&QUERY),
        )
        .with_title("Labby mentions")
        .with_annotations(read_only())
        .with_raw_output_schema(Arc::clone(&ITEMS))
        .with_meta(MetaObject(Map::from_iter([(
            "ui".to_owned(),
            json!({ "visibility": ["app"] }),
        )]))),
    ]
}

fn schema(value: Value) -> Arc<JsonObject> {
    match value {
        Value::Object(map) => Arc::new(map),
        _ => Arc::default(),
    }
}

/// Bind a tool to the page and to the places the app opens it from. Entry
/// points ignore `visibility`, which here keeps the tool from the model.
fn app_meta(entrypoints: Value) -> MetaObject {
    MetaObject(Map::from_iter([
        (
            "ui".to_owned(),
            json!({ "resourceUri": openai_app_uri(), "visibility": ["app"] }),
        ),
        (
            "openai/ui".to_owned(),
            json!({ "entrypoints": entrypoints }),
        ),
    ]))
}

/// A string argument of at most `max` bytes; absent and empty are both `None`.
fn text_argument<'a>(
    arguments: &'a JsonObject,
    name: &str,
    max: usize,
) -> Result<Option<&'a str>, ToolError> {
    let invalid = |message: String| ToolError::InvalidParam {
        param: name.to_owned(),
        message,
    };
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.len() > max => {
            Err(invalid(format!("must be at most {max} bytes")))
        }
        Some(Value::String(text)) => Ok(Some(text.trim()).filter(|text| !text.is_empty())),
        Some(_) => Err(invalid("must be a string".to_owned())),
    }
}

/// The file the app hands over, checked and bounded.
fn opened_file(arguments: &JsonObject) -> Result<Value, ToolError> {
    let Some(Value::Object(file)) = arguments.get("file") else {
        return Err(ToolError::InvalidParam {
            param: "file".into(),
            message: "must be an object with name and resourceUri".into(),
        });
    };
    let required = |name: &str, max| {
        text_argument(file, name, max)?.ok_or_else(|| ToolError::InvalidParam {
            param: format!("file.{name}"),
            message: "must not be empty".into(),
        })
    };
    let name = required("name", MAX_FILE_NAME_BYTES)?;
    required("resourceUri", MAX_FILE_URI_BYTES)?;
    // The address is the app's own, so it goes back exactly as it came.
    Ok(json!({ "file": { "name": name, "resourceUri": file["resourceUri"] } }))
}

/// The tools an OpenAI declaration tells the app to call, empty when it leaves
/// one out. `None` for any other declaration.
fn named_tools<'a>(key: &str, settings: &'a JsonObject) -> Option<Vec<&'a str>> {
    let names: &[&str] = match key {
        MENTIONS_EXTENSION_ID => &["searchTool"],
        SETTINGS_EXTENSION_ID => &["readTool", "updateTool"],
        _ => return None,
    };
    Some(
        names
            .iter()
            .map(|name| settings.get(*name)?.as_str())
            .collect::<Option<_>>()
            .unwrap_or_default(),
    )
}

/// What a connected server's item may carry into the composer. Its texts are
/// shown for a moment, its pictures would be fetched from anywhere.
fn from_server(mut item: Resource) -> Resource {
    item.icons = None;
    item.annotations = None;
    item.mime_type = item.mime_type.filter(|kind| kind.len() <= MAX_LABEL_CHARS);
    item
}

/// How well `resource` answers `query`: 0 is best, `None` is no match.
fn rank(resource: &Resource, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }
    let name = resource.name.to_lowercase();
    let title = resource.title.as_deref().unwrap_or_default().to_lowercase();
    let last = name.rsplit('/').next().unwrap_or(&name);
    if last.starts_with(query) || title.starts_with(query) {
        Some(0)
    } else if name.contains(query) || title.contains(query) {
        Some(1)
    } else if resource
        .description
        .as_deref()
        .is_some_and(|text| text.to_lowercase().contains(query))
        || resource.uri.to_lowercase().contains(query)
    {
        Some(2)
    } else {
        None
    }
}

/// Pick what the composer shows: the best matches, and among equals the order
/// the sources came in.
fn pick(candidates: Vec<(u8, Resource)>) -> Vec<Value> {
    let mut candidates = candidates;
    candidates.sort_by_key(|(rank, _)| *rank);
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|(_, resource)| {
            resource.uri.len() <= MAX_MENTION_URI_BYTES
                && !resource.uri.contains(char::is_control)
                && seen.insert(resource.uri.clone())
        })
        .take(MAX_MENTIONS)
        .filter_map(|(_, mut resource)| {
            let short = |text: String| text.chars().take(MAX_LABEL_CHARS).collect::<String>();
            resource.meta = None;
            resource.name = short(resource.name);
            resource.title = resource.title.map(short);
            resource.description = resource.description.map(short);
            serde_json::to_value(ContentBlock::ResourceLink(resource)).ok()
        })
        .collect()
}

impl LabMcpServer {
    /// Keep what connected servers declare of OpenAI's extensions only where
    /// the app can act on it: those settings name tools the app calls with the
    /// person's authority, so each must be the declaring server's own, and on
    /// the wire. Behind Code Mode none is.
    ///
    /// On a route that does not serve Labby's own search, the one server that
    /// offers @-mentions keeps doing so.
    pub(super) async fn settle_openai_declarations(
        &self,
        aggregated: &mut AggregatedExtensions,
        pool: &UpstreamPool,
        declarations: &[&UpstreamExtensionDeclaration],
    ) {
        if !enabled(McpExtension::OpenAi) {
            // As without the extension, except for a tool of a linked Labby
            // whose name this one reserves and so never lists.
            let reachable = |key: &String, settings: &mut JsonObject| {
                named_tools(key, settings).is_none_or(|tools| {
                    !tools
                        .iter()
                        .any(|tool| is_reserved_non_upstream_tool_name(tool))
                })
            };
            aggregated.extensions.retain(reachable);
            aggregated.experimental.retain(reachable);
            return;
        }
        // Servers that agree on the names would still share one app page, so
        // only a server that is alone in declaring it keeps its settings.
        aggregated.extensions.remove(SETTINGS_EXTENSION_ID);
        aggregated.experimental.remove(SETTINGS_EXTENSION_ID);
        if self.code_mode_visibility().await.hides_raw_tools() {
            return;
        }
        let mut declaring = declarations.iter().filter_map(|declaration| {
            let settings = declaration
                .extensions
                .get(SETTINGS_EXTENSION_ID)
                .or_else(|| declaration.experimental.get(SETTINGS_EXTENSION_ID))?;
            Some((&declaration.upstream, settings))
        });
        if let (Some((upstream, settings)), None) = (declaring.next(), declaring.next())
            && let Some(tools) = named_tools(SETTINGS_EXTENSION_ID, settings)
            && self.lists_own_tools(pool, upstream, &tools).await
        {
            aggregated
                .extensions
                .insert(SETTINGS_EXTENSION_ID.to_owned(), settings.clone());
        }
        if served_on(&self.registry, &self.route_scope) {
            return;
        }
        let mut offering = Vec::new();
        for source in pool.upstream_mention_sources().await {
            if self
                .lists_own_tools(pool, &source.upstream, &[&source.search_tool])
                .await
            {
                offering.push(source);
            }
        }
        if let [only] = offering.as_slice() {
            aggregated
                .extensions
                .insert(MENTIONS_EXTENSION_ID.to_owned(), only.settings.clone());
        }
    }

    /// Whether a call of each of `tools` on this route reaches `upstream`.
    async fn lists_own_tools(&self, pool: &UpstreamPool, upstream: &str, tools: &[&str]) -> bool {
        if tools.is_empty()
            || !self.route_scope.exposes_tools()
            || !self.route_scope.allows_upstream(upstream)
            || !self.route_team_credential_valid(upstream).await
        {
            return false;
        }
        for tool in tools {
            let owners = pool
                .find_exposed_tool_candidates_allowed(tool, self.route_scope.allowed_upstreams())
                .await;
            if is_reserved_non_upstream_tool_name(tool)
                || self.registry.service(tool).is_some()
                || !matches!(owners.as_slice(), [(owner, _)] if owner == upstream)
            {
                return false;
            }
        }
        true
    }

    /// Whether this caller may use the extension on this route.
    pub(super) fn openai_visible(&self, context: &RequestContext<RoleServer>) -> bool {
        served_on(&self.registry, &self.route_scope)
            && code_mode_read_scope_allowed(auth_context_from_extensions(&context.extensions))
            && matches!(
                super::bound_access::project_execution_binding(
                    &context.extensions,
                    std::time::SystemTime::now()
                ),
                super::bound_access::ProjectExecutionBinding::Legacy
            )
    }

    /// The page as `resources/read` returns it. `None` is an unknown address,
    /// or one this caller may not read.
    pub(super) fn read_openai_app(
        &self,
        uri: &str,
        context: &RequestContext<RoleServer>,
    ) -> Option<ReadResourceResult> {
        if !self.openai_visible(context) {
            return None;
        }
        let html = openai_app_html(uri)?;
        let resource = openai_app_resource();
        let contents = rmcp::model::ResourceContents::text(html, uri.to_owned())
            .with_mime_type(resource.mime_type.unwrap_or_default());
        Some(ReadResourceResult::new(vec![match resource.meta {
            Some(meta) => contents.with_meta(meta),
            None => contents,
        }]))
    }

    /// Serve a call of one of the extension's tools.
    pub(super) async fn call_openai_tool(
        &self,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResult {
        let start = Instant::now();
        let tool = request.name.as_ref();
        let arguments = request.arguments.clone().unwrap_or_default();
        let (action, answer) = match tool {
            HOME_TOOL => ("open", self.openai_home(&arguments, context).await),
            OPEN_FILE_TOOL => ("open", opened_file(&arguments)),
            _ => ("search", self.openai_mentions(&arguments, context).await),
        };
        let content = match (&answer, tool) {
            // The specification's example leaves the content empty.
            (Ok(_), MENTIONS_TOOL) => Vec::new(),
            (Ok(answer), _) => vec![ContentBlock::text(summary(answer))],
            (Err(_), _) => Vec::new(),
        };
        let structured = answer.as_ref().ok().cloned();
        let elapsed_ms = start.elapsed().as_millis();
        let (mut result, outcome) = super::result_format::format_dispatch_result(
            answer.map_err(anyhow::Error::from),
            tool,
            action,
            elapsed_ms,
            &self.request_subject_log_tag(context),
            self.request_actor_key(context),
            super::result_format::estimate_tokens_args(&arguments),
        );
        // The app reads these shapes from the specification, not Labby's
        // envelope.
        if structured.is_some() {
            result.content = content;
            result.structured_content = structured;
        }
        self.trace_dispatch_outcome(context, tool, action, elapsed_ms, outcome);
        result
    }

    async fn openai_home(
        &self,
        arguments: &JsonObject,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ToolError> {
        let query = text_argument(arguments, "query", MAX_QUERY_BYTES)?;
        let cursor = text_argument(arguments, "cursor", MAX_QUERY_BYTES)?;
        let files = self
            .file_stash_page(context, query, cursor, HOME_PAGE_SIZE)
            .await;
        let (files, next_cursor, files_error) = match files {
            Ok(Some(page)) => (
                Some(page.files.iter().map(home_file).collect::<Vec<_>>()),
                page.next_cursor,
                None,
            ),
            Ok(None) => (None, None, None),
            // A search or a later page that fails is the answer; on the first
            // page the servers are still worth showing.
            Err(error) if query.is_some() || cursor.is_some() => return Err(error),
            Err(error) => (None, None, Some(error.user_message().to_owned())),
        };
        let servers = if query.is_none() && cursor.is_none() {
            self.openai_home_servers(context).await
        } else {
            None
        };
        let (servers, servers_error) = match servers {
            Some(Ok(servers)) => (Some(servers), None),
            Some(Err(error)) => (None, Some(error.user_message().to_owned())),
            None => (None, None),
        };
        Ok(json!({
            "files": files,
            "next_cursor": next_cursor,
            "files_error": files_error,
            "servers": servers,
            "servers_error": servers_error,
        }))
    }

    /// The connected servers, for callers who may list them.
    async fn openai_home_servers(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Option<Result<Vec<Value>, ToolError>> {
        if !admin_app_resources_visible(auth_context_from_extensions(&context.extensions))
            || self.gateway_manager.is_none()
            || !self.route_scope.allows_service("gateway")
        {
            return None;
        }
        let rows = match self.gateway_status_rows(context, false).await {
            Ok(rows) => rows,
            Err(error) => return Some(Err(error)),
        };
        Some(Ok(rows
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["source"] == "custom_gateway")
            .map(|row| {
                json!({
                    "name": row["name"],
                    "enabled": row["enabled"],
                    "connected": row["connected"],
                    "warnings": row["warnings"].as_array().map_or(0, Vec::len),
                })
            })
            .collect()))
    }

    async fn openai_mentions(
        &self,
        arguments: &JsonObject,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ToolError> {
        let query = text_argument(arguments, "query", MAX_QUERY_BYTES)?.unwrap_or_default();
        let folded = query.to_lowercase();
        let connected = async {
            self.warm_mention_sources(context, query.is_empty()).await;
            tokio::join!(
                self.upstream_mentions(context, query).boxed(),
                self.upstream_resource_mentions(context),
            )
        };
        let (files, skills, (answers, resources)) = tokio::join!(
            self.file_stash_mentions(context, query),
            self.skill_mentions(context),
            connected,
        );
        let mut candidates = Vec::new();
        // The Stash and each server already matched their own answers.
        let matched = files.into_iter().chain(answers);
        candidates.extend(matched.map(|item| (rank(&item, &folded).unwrap_or(2), item)));
        let listed = skills.into_iter().chain(resources);
        candidates.extend(listed.filter_map(|item| Some((rank(&item, &folded)?, item))));
        Ok(json!({ "items": pick(candidates) }))
    }

    async fn file_stash_mentions(
        &self,
        context: &RequestContext<RoleServer>,
        query: &str,
    ) -> Vec<Resource> {
        let limit = if query.is_empty() {
            MAX_MENTIONS / 2
        } else {
            MAX_MENTIONS
        };
        let query = Some(query).filter(|query| !query.is_empty());
        let subscribable = self.stash_changes_served();
        match self.file_stash_page(context, query, None, limit).await {
            Ok(page) => page
                .map(|page| page.files)
                .unwrap_or_default()
                .into_iter()
                .map(|file| super::file_stash::resource_for_file(file, subscribable))
                .map(|file| file.with_icons(vec![tool_icon("stash")]))
                .collect(),
            // Already logged by the Stash; the other sources still answer.
            Err(_) => Vec::new(),
        }
    }

    #[cfg(feature = "skills")]
    async fn skill_mentions(&self, context: &RequestContext<RoleServer>) -> Vec<Resource> {
        if !self.route_scope.exposes_skills() {
            return Vec::new();
        }
        let Ok(registry) = Box::pin(self.skill_registry_context(context)).await else {
            return Vec::new();
        };
        crate::skills::facade::first_party_skill_listing(&registry)
            .skills
            .iter()
            .map(super::handlers_resources::skill_manifest_resource)
            .map(|skill| skill.with_icons(vec![tool_icon("skills")]))
            .collect()
    }
    #[cfg(not(feature = "skills"))]
    async fn skill_mentions(&self, _: &RequestContext<RoleServer>) -> Vec<Resource> {
        Vec::new()
    }

    /// Contact the servers Labby has not reached yet, as a listing would. One
    /// that takes longer keeps connecting and appears in a later answer.
    /// Only the search that opens the list waits for long: a server that never
    /// connects must not slow down every keystroke.
    async fn warm_mention_sources(&self, context: &RequestContext<RoleServer>, opening: bool) {
        let (Some(manager), Some(pool)) =
            (&self.gateway_manager, self.current_upstream_pool().await)
        else {
            return;
        };
        let (here, _) = pool
            .split_links(
                self.route_scope.allowed_upstreams(),
                &marked_via(Some(&context.meta)),
            )
            .await;
        if !opening && !pool.mention_warm_up_due(&here) {
            return;
        }
        manager
            .warm_resource_upstreams(
                &pool,
                Some(&here),
                manager.current_config().await,
                if opening {
                    MENTION_WARM_TIMEOUT
                } else {
                    MENTION_WARM_TIMEOUT / 5
                },
            )
            .await;
    }

    /// Resources of connected servers, from the lists Labby already holds: a
    /// keystroke must not ask every server again.
    async fn upstream_resource_mentions(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Vec<Resource> {
        let Some(pool) = self.current_upstream_pool().await else {
            return Vec::new();
        };
        let via = marked_via(Some(&context.meta));
        pool.cached_upstream_resources_with_provenance_allowed(self.route_scope.allowed_upstreams())
            .await
            .into_iter()
            .filter_map(|mut listed| {
                (!listed.native_uri.starts_with("ui://")
                    && !is_lab_owned_ui_resource_uri(&listed.native_uri)
                    && pass_on(&mut listed.resource.meta, &via))
                .then(|| from_server(listed.resource))
            })
            .collect()
    }

    /// What the connected servers that offer @-mentions themselves answer.
    async fn upstream_mentions(
        &self,
        context: &RequestContext<RoleServer>,
        query: &str,
    ) -> Vec<Resource> {
        let Some(pool) = self.current_upstream_pool().await else {
            return Vec::new();
        };
        let searches = pool.upstream_mention_sources().await.into_iter().map(
            |MentionSource {
                 upstream,
                 search_tool,
                 ..
             }| {
                let pool = &pool;
                async move {
                    if !self.route_scope.allows_upstream(&upstream)
                        || !self.route_team_credential_valid(&upstream).await
                    {
                        return Vec::new();
                    }
                    let Some(tool) = pool
                        .healthy_tool_for_upstream(&upstream, &search_tool)
                        .await
                    else {
                        return Vec::new();
                    };
                    // `labby_mentions` promises to change nothing, whoever asks.
                    if !upstream_tool_is_read_only(&tool.tool) {
                        return Vec::new();
                    }
                    let mut call = CallToolRequestParams::new(search_tool)
                        .with_arguments(Map::from_iter([("query".to_owned(), json!(query))]));
                    let mut intercepted = match &self.gateway_manager {
                        Some(manager) => match manager
                            .intercept_tool_call(InterceptTarget::upstream(&upstream), &mut call)
                            .await
                        {
                            Ok(intercepted) => intercepted,
                            Err(_) => return Vec::new(),
                        },
                        None => None,
                    };
                    let Some(result) = pool
                        .search_mentions(
                            &upstream,
                            call,
                            UPSTREAM_MENTION_TIMEOUT,
                            &context.ct,
                            || {
                                if let Some(call) = intercepted.as_mut() {
                                    call.commit();
                                }
                            },
                        )
                        .await
                    else {
                        return Vec::new();
                    };
                    let result = match intercepted {
                        Some(call) => match call.respond(result).await {
                            Ok(result) => result,
                            Err(_) => return Vec::new(),
                        },
                        None => result,
                    };
                    let mut items = Vec::new();
                    for mut link in mention_links(result) {
                        // Offer only what Labby would then read.
                        if pool.serves_resource(&upstream, &link.uri).await {
                            link.uri = format!("lab://upstream/{upstream}/{}", link.uri);
                            items.push(from_server(link));
                        }
                    }
                    items
                }
            },
        );
        answers_within(UPSTREAM_MENTION_TIMEOUT * 2, searches).await
    }
}

/// What `searches` found within `limit`, in their order. Those that are not
/// done by then, or whose turn never came, are left out.
async fn answers_within<T>(
    limit: Duration,
    searches: impl Iterator<Item = impl Future<Output = Vec<T>>>,
) -> Vec<T> {
    let deadline = tokio::time::Instant::now() + limit;
    let searches = searches
        .enumerate()
        .map(|(turn, search)| async move { (turn, search.await) })
        .collect::<Vec<_>>();
    let mut running =
        std::pin::pin!(futures::stream::iter(searches).buffer_unordered(MENTION_SEARCHES));
    let mut answers = Vec::new();
    while let Ok(Some(answer)) = tokio::time::timeout_at(deadline, running.next()).await {
        answers.push(answer);
    }
    answers.sort_by_key(|(turn, _)| *turn);
    answers.into_iter().flat_map(|(_, found)| found).collect()
}

/// The links in a connected server's mention answer.
fn mention_links(result: CallToolResult) -> Vec<Resource> {
    if result.is_error == Some(true) {
        return Vec::new();
    }
    let Some(Value::Array(items)) = result
        .structured_content
        .and_then(|mut answer| answer.get_mut("items").map(Value::take))
    else {
        return Vec::new();
    };
    items
        .into_iter()
        .take(MAX_MENTIONS_PER_SERVER)
        .filter_map(|item| serde_json::from_value::<ContentBlock>(item).ok())
        .filter_map(|item| match item {
            ContentBlock::ResourceLink(link) => Some(link),
            _ => None,
        })
        .collect()
}

fn home_file(file: &crate::dispatch::file_stash::FileView) -> Value {
    json!({
        "id": file.file_id,
        "uri": file.uri,
        "name": file.display_name,
        "folder": file.folder,
        "content_type": file.content_type,
        "size_bytes": file.size_bytes,
        "updated_at": file.updated_at,
        "owned": file.owned,
        "snippet": file.snippet,
    })
}

/// One line for an app that shows no page.
fn summary(answer: &Value) -> String {
    if let Some(name) = answer["file"]["name"].as_str() {
        return format!("Opened {name} in Labby's viewer.");
    }
    let mut parts = Vec::new();
    if let Some(files) = answer["files"].as_array() {
        // A page is not the whole Stash.
        let more = if answer["next_cursor"].is_null() {
            ""
        } else {
            "+"
        };
        parts.push(format!("{}{more} Stash files", files.len()));
    }
    if let Some(servers) = answer["servers"].as_array() {
        let connected = servers
            .iter()
            .filter(|server| server["connected"] == true)
            .count();
        parts.push(format!(
            "{connected} of {} servers connected",
            servers.len()
        ));
    }
    if parts.is_empty() {
        return "Labby.".to_owned();
    }
    format!("Labby: {}.", parts.join(", "))
}

#[cfg(all(test, feature = "proxy-testkit"))]
#[path = "openai_tests.rs"]
mod tests;
