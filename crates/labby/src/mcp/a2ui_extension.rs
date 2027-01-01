//! The A2UI extension for MCP (`org.a2ui/ui`, A2UI 1.0) between Labby and its
//! own clients.
//!
//! What passes through from upstreams is in `labby_gateway::upstream::pool::a2ui`.
//! Here is what Labby answers itself: which catalogs a client says it draws, and
//! the surface that a result carries for it. A result never depends on a client
//! that draws: its text says the same.

use std::collections::BTreeSet;
use std::time::Instant;

use labby_codemode::A2uiSurface;
use labby_gateway::upstream::pool::a2ui::{
    A2UI_EXTENSION_ID, A2UI_VERSION, carries_renderer_data, is_reserved_tool, needs_renderer,
    withhold_renderer_data, withhold_surfaces, withhold_tool_surfaces,
};
use rmcp::RoleServer;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, JsonObject,
    MetaObject, ReadResourceRequestParams, ReadResourceResponse, ResourceContents, Tool,
};
use rmcp::service::RequestContext;
use serde_json::{Value, json};

use crate::dispatch::error::ToolError;
use crate::dispatch::gateway::manager::GatewayManager;
use crate::mcp::logging::{DispatchLogOutcome, LoggingLevel};
use crate::mcp::result_format::{error_result_from_envelope, tool_error_envelope};
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

/// Most layouts that are read for one surface.
const MAX_LAYOUTS: usize = 4;
/// Most JSON that one surface adds to a result.
const MAX_SURFACE_BYTES: usize = 2 * 1024 * 1024;

/// A client that draws A2UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Renderer {
    /// The catalogs it draws, when it says which.
    catalogs: Option<BTreeSet<String>>,
}

impl Renderer {
    /// The client behind `context`, when it says for this request, or for its
    /// session, that it draws A2UI.
    pub(crate) fn of(context: &RequestContext<RoleServer>) -> Option<Self> {
        let client = context.peer.peer_info();
        Self::declared(
            context.meta.client_capabilities().as_ref(),
            context.meta.0.0.get("a2ui"),
            client.as_ref().map(|client| &client.capabilities),
        )
    }

    fn declared(
        request: Option<&ClientCapabilities>,
        older_request: Option<&Value>,
        session: Option<&ClientCapabilities>,
    ) -> Option<Self> {
        declared_settings(request, older_request, session).map(|settings| Self::from(&settings))
    }

    fn from(settings: &Value) -> Self {
        let catalogs = named_versions(settings).map(|versions| {
            let drawn = versions.get(A2UI_VERSION);
            let named = |key: &str| {
                drawn
                    .and_then(|drawn| drawn.get(key)?.as_array())
                    .into_iter()
                    .flatten()
            };
            named("supportedCatalogIds")
                .filter_map(Value::as_str)
                .chain(
                    named("inlineCatalogs")
                        .filter_map(|catalog| catalog.get("catalogId")?.as_str()),
                )
                .map(str::to_owned)
                .collect()
        });
        Self { catalogs }
    }

    /// Whether it says that it draws every one of `catalogs`.
    pub(crate) fn draws<'a>(&self, catalogs: impl IntoIterator<Item = &'a str>) -> bool {
        self.catalogs
            .as_ref()
            .is_some_and(|drawn| catalogs.into_iter().all(|id| drawn.contains(id)))
    }
}

/// The A2UI versions for which `settings` name catalogs, when they name any.
fn named_versions(settings: &Value) -> Option<&JsonObject> {
    settings
        .get("rendererCapabilities")?
        .as_object()
        .filter(|versions| !versions.is_empty())
}

/// What a client says about A2UI, from the first place, in the order of the
/// extension, that names catalogs, else the first that is there.
fn declared_settings(
    request: Option<&ClientCapabilities>,
    older_request: Option<&Value>,
    session: Option<&ClientCapabilities>,
) -> Option<Value> {
    let extension = |capabilities: Option<&ClientCapabilities>| {
        capabilities?
            .extensions
            .as_ref()?
            .get(A2UI_EXTENSION_ID)
            .cloned()
            .map(Value::Object)
    };
    // A request that carries capabilities speaks for itself.
    let session = session.filter(|_| request.is_none());
    let mut places: Vec<_> = [
        extension(request),
        older_request.cloned(),
        extension(session),
        session.and_then(|session| session.extra.get("a2ui").cloned()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let first = places
        .iter()
        .position(|settings| named_versions(settings).is_some())
        .unwrap_or_default();
    (first < places.len()).then(|| places.swap_remove(first))
}

/// What the client behind `context` says about A2UI, for the servers that a
/// Code Mode run calls for it.
pub(crate) fn client_settings(context: &RequestContext<RoleServer>) -> Option<Value> {
    let client = context.peer.peer_info();
    declared_settings(
        context.meta.client_capabilities().as_ref(),
        context.meta.0.0.get("a2ui"),
        client.as_ref().map(|client| &client.capabilities),
    )
}

/// Which upstream tools a client gets to see, and with what A2UI.
pub(crate) struct SurfaceTools {
    draws: bool,
    /// The one upstream that gets events.
    upstream: Option<String>,
    /// The upstreams whose tools may name layouts.
    trusted: BTreeSet<String>,
}

impl SurfaceTools {
    /// For a client that `draws` A2UI or not, on one route. Both `tools/list`
    /// and the contract behind its change notices go by this.
    pub(crate) async fn on_route(
        draws: bool,
        route_scope: &McpRouteScope,
        gateway_manager: Option<&GatewayManager>,
    ) -> Self {
        Self {
            draws,
            upstream: drawing_upstream(route_scope, gateway_manager).await,
            trusted: match gateway_manager {
                Some(manager) => manager.trusted_app_upstreams().await,
                None => BTreeSet::new(),
            },
        }
    }

    /// `tool` as the client may have it. `None` when it is of no use to the
    /// client, or would take the events of another server's surfaces.
    pub(crate) fn admit(&self, upstream: &str, mut tool: Tool) -> Option<Tool> {
        let hidden = needs_renderer(&tool)
            && (!self.draws
                || is_reserved_tool(&tool.name) && self.upstream.as_deref() != Some(upstream));
        if hidden {
            return None;
        }
        if !self.trusted.contains(upstream) {
            withhold_tool_surfaces(&mut tool);
        }
        Some(tool)
    }
}

/// The one upstream on a route whose surfaces a client can have drawn, if it is
/// clear which.
///
/// A client draws every surface as Labby's, so its events name no upstream.
/// They can only be a single visible upstream's whose UI is trusted: Labby's own
/// surfaces send none. One that says nothing about A2UI counts too, because its
/// results can still draw.
async fn drawing_upstream(
    route_scope: &McpRouteScope,
    gateway_manager: Option<&GatewayManager>,
) -> Option<String> {
    if !route_scope.exposes_tools() {
        return None;
    }
    gateway_manager?
        .sole_trusted_app_upstream(route_scope.allowed_upstreams())
        .await
}

/// The catalogs that `messages` name.
fn catalogs(messages: &[Value]) -> BTreeSet<&str> {
    let mut found = BTreeSet::new();
    for message in messages {
        let create = message.get("createSurface");
        found.extend(create.and_then(|create| create.get("catalogId")?.as_str()));
        let parts = create.or_else(|| message.get("updateComponents"));
        found.extend(
            parts
                .and_then(|parts| parts.get("components")?.as_array())
                .into_iter()
                .flatten()
                .filter_map(|component| component.get("@catalogId")?.as_str()),
        );
        called_catalogs(message, &mut found);
    }
    found
}

/// The catalogs of the function calls in `value`.
fn called_catalogs<'a>(value: &'a Value, found: &mut BTreeSet<&'a str>) {
    match value {
        Value::Array(entries) => entries
            .iter()
            .for_each(|entry| called_catalogs(entry, found)),
        Value::Object(entries) => {
            if entries.contains_key("@call") {
                found.extend(entries.get("catalogId").and_then(Value::as_str));
            }
            entries
                .values()
                .for_each(|entry| called_catalogs(entry, found));
        }
        _ => {}
    }
}

/// The surface that one message is about.
fn surface_of(message: &Value) -> Option<&str> {
    message
        .as_object()?
        .values()
        .find_map(|body| body.get("surfaceId")?.as_str())
}

/// The message that fills a surface with the call's own data, which a client
/// does itself when it reads the layout: Labby's result holds something else.
fn data_message(surface: &A2uiSurface, layout: &[Value]) -> Option<Value> {
    let data = surface.data.as_ref()?;
    let target = match surface.data_surface.as_deref() {
        Some(named) => named,
        None => {
            let drawn: BTreeSet<_> = layout.iter().filter_map(surface_of).collect();
            let mut drawn = drawn.into_iter();
            drawn.next().filter(|_| drawn.next().is_none())?
        }
    };
    let set = surface.messages.iter().any(|message| {
        surface_of(message).is_some_and(|id| id == target)
            && (message.get("updateDataModel").is_some()
                || message.pointer("/createSurface/dataModel").is_some())
    });
    (!set).then(|| {
        json!({
            "version": A2UI_VERSION,
            "updateDataModel": { "surfaceId": target, "path": "/", "value": data },
        })
    })
}

/// `messages` with each surface deleted before it is created, which does nothing
/// to one that is not there. Without that, the same surface again is an error.
pub(crate) fn replacing(messages: Vec<Value>) -> Vec<Value> {
    let mut all = Vec::with_capacity(messages.len() + 1);
    for message in messages {
        if let Some(id) = message.pointer("/createSurface/surfaceId") {
            all.push(json!({ "version": A2UI_VERSION, "deleteSurface": { "surfaceId": id } }));
        }
        all.push(message);
    }
    all
}

/// Put `messages` on `result` for a client that draws them.
pub(crate) fn attach(result: &mut CallToolResult, messages: Vec<Value>) {
    result
        .meta
        .get_or_insert_with(MetaObject::default)
        .0
        .insert(
            A2UI_EXTENSION_ID.to_owned(),
            json!({ "messages": messages }),
        );
}

/// Take the surface out of the answer to `a2ui.show`, and say in it whether the
/// client draws it. `None` when it does not: it then gets the text alone.
pub(crate) fn take_drawn_surface(
    shown: &mut Value,
    context: &RequestContext<RoleServer>,
) -> Option<Vec<Value>> {
    let (messages, catalogs) = crate::dispatch::a2ui::take_surface(shown)?;
    let drawn = Renderer::of(context)
        .is_some_and(|renderer| renderer.draws(catalogs.iter().map(String::as_str)));
    shown["drawn"] = json!(drawn);
    drawn.then(|| replacing(messages))
}

impl LabMcpServer {
    /// Which upstream tools for surfaces the client behind `context` gets.
    pub(crate) async fn surface_tools(&self, context: &RequestContext<RoleServer>) -> SurfaceTools {
        SurfaceTools::on_route(
            Renderer::of(context).is_some(),
            &self.route_scope,
            self.gateway_manager.as_deref(),
        )
        .await
    }

    /// The one upstream that gets what happens on a surface.
    async fn surface_upstream(&self) -> Option<String> {
        let only = drawing_upstream(&self.route_scope, self.gateway_manager.as_deref()).await?;
        self.route_team_credential_valid(&only)
            .await
            .then_some(only)
    }

    /// Let what a person does on a surface reach no server but the one it is
    /// from. A client sends each event to Labby, without a word on whose surface
    /// it was, and the data of its surfaces along with every call.
    pub(crate) async fn keep_surface_input_home(
        &self,
        upstream: &str,
        request: &mut CallToolRequestParams,
    ) -> Result<(), ToolError> {
        let reserved = is_reserved_tool(&request.name);
        let data = request
            .meta
            .as_ref()
            .is_some_and(|meta| carries_renderer_data(&meta.0.0));
        if !(reserved || data) || self.surface_upstream().await.as_deref() == Some(upstream) {
            return Ok(());
        }
        if reserved {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_owned(),
                message: format!(
                    "Labby cannot tell which server's surface `{}` is about: it passes events on only where `proxy_apps` is on for a single server.",
                    request.name
                ),
            });
        }
        if let Some(meta) = &mut request.meta {
            withhold_renderer_data(&mut meta.0.0);
        }
        Ok(())
    }

    /// The answer to a call that [`Self::keep_surface_input_home`] refused.
    pub(crate) fn surface_input_denial(
        &self,
        tool: &str,
        denied: &ToolError,
        start: Instant,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResponse {
        let elapsed_ms = start.elapsed().as_millis();
        tracing::warn!(
            surface = "mcp",
            service = "a2ui",
            action = "surface.event",
            tool,
            elapsed_ms,
            kind = "forbidden",
            "an A2UI event was kept from a server whose surface it may not be from"
        );
        self.trace_dispatch_outcome(
            context,
            tool,
            "call_tool",
            elapsed_ms,
            DispatchLogOutcome::Failure {
                level: LoggingLevel::Warning,
                kind: "forbidden".into(),
            },
        );
        error_result_from_envelope(tool_error_envelope(tool, "call_tool", denied)).into()
    }

    /// Keep a client from drawing A2UI of an upstream without `proxy_apps`.
    pub(crate) async fn withhold_untrusted_surfaces(
        &self,
        upstream: &str,
        result: &mut CallToolResult,
    ) {
        let trusted = match &self.gateway_manager {
            Some(manager) => manager.trusts_upstream_ui(upstream).await,
            None => false,
        };
        if !trusted {
            withhold_surfaces(result);
        }
    }

    /// Put the surface of a Code Mode run's last drawn call on its `result`.
    ///
    /// The layouts go along as messages: a client would fill a layout that it
    /// reads itself with the run's own structured result, which is its trace.
    pub(crate) async fn attach_code_mode_surface(
        &self,
        result: &mut CallToolResult,
        surface: &A2uiSurface,
        subject: &str,
        context: &RequestContext<RoleServer>,
    ) {
        let Some(renderer) = Renderer::of(context) else {
            return;
        };
        match self.surface_messages(surface, subject, context).await {
            Ok(messages) if messages.is_empty() => {}
            // The upstream was told the client's catalogs. A client that names
            // none leaves the choice to the upstream.
            Ok(messages) if renderer.catalogs.is_some() && !renderer.draws(catalogs(&messages)) => {
                tracing::debug!(
                    surface = "mcp",
                    service = "a2ui",
                    action = "surface.attach",
                    "the client does not draw this surface's catalog"
                );
            }
            Ok(messages) => {
                // One drawing of a call is enough; a client without this
                // catalog keeps the widget.
                if let Some(meta) = &mut result.meta {
                    meta.0.remove("ui");
                }
                attach(result, messages);
            }
            Err(why) => tracing::warn!(
                surface = "mcp",
                service = "a2ui",
                action = "surface.attach",
                error = %why,
                "an A2UI surface was left out of a Code Mode result"
            ),
        }
    }

    async fn surface_messages(
        &self,
        surface: &A2uiSurface,
        subject: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<Value>, String> {
        if surface.layouts.len() > MAX_LAYOUTS {
            return Err(format!("it names more than {MAX_LAYOUTS} layouts"));
        }
        let mut messages = Vec::new();
        for uri in &surface.layouts {
            let layout = self
                .read_layout(uri, surface.upstream.as_deref(), subject, context)
                .await?;
            messages.extend(replacing(layout));
        }
        // Without a layout, the call's structured result is a surface's data
        // only if the tool says so.
        let data = data_message(surface, &messages);
        let fills = !messages.is_empty() || surface.data_surface.is_some();
        messages.extend(surface.messages.iter().cloned());
        messages.extend(data.filter(|_| fills));
        let bytes = serde_json::to_vec(&messages).map_or(usize::MAX, |json| json.len());
        if bytes > MAX_SURFACE_BYTES {
            return Err(format!("it has more than {MAX_SURFACE_BYTES} bytes"));
        }
        Ok(messages)
    }

    /// The messages of one layout of `upstream`, under the rules of a direct read.
    async fn read_layout(
        &self,
        uri: &str,
        upstream: Option<&str>,
        subject: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<Value>, String> {
        let pool = self
            .current_upstream_pool()
            .await
            .ok_or("no server is connected")?;
        let response = self
            .read_upstream_ui_resource_impl(
                &pool,
                ReadResourceRequestParams::new(uri),
                upstream,
                subject,
                Instant::now(),
                context,
            )
            .await
            .map_err(|error| format!("its layout could not be read: {}", error.message))?;
        let ReadResourceResponse::Complete(read) = response else {
            return Err("its layout asks for input".to_owned());
        };
        layout_messages(&read.contents)
    }
}

/// The messages that a layout resource holds. Calls of functions have no place
/// there: a client ignores them in a layout, and would run them as messages.
fn layout_messages(contents: &[ResourceContents]) -> Result<Vec<Value>, String> {
    let mut messages = Vec::new();
    let mut found = false;
    for contents in contents {
        let ResourceContents::TextResourceContents { text, .. } = contents else {
            continue;
        };
        found = true;
        messages.extend(
            serde_json::from_str::<Vec<Value>>(text)
                .map_err(|_| "its layout is no list of messages".to_owned())?,
        );
    }
    messages.retain(|message| {
        message.get("callRendererFunction").is_none()
            && message.get("agentFunctionResponse").is_none()
    });
    found
        .then_some(messages)
        .ok_or_else(|| "its layout has no text".to_owned())
}

#[cfg(test)]
#[path = "a2ui_extension_tests.rs"]
mod tests;
