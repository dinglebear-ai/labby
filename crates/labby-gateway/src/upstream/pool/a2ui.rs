//! The A2UI extension for MCP (`org.a2ui/ui`, A2UI 1.0) as it passes through
//! the gateway.
//!
//! The generic extension passthrough forwards the capability, and
//! `native_ui` routes `a2ui://` reads. What is particular to A2UI is
//! here: where a tool names its layouts, which tools a model may see, how the
//! catalog lists of several upstreams become one, and what Labby does with A2UI
//! from an upstream whose UI the operator has not trusted (`proxy_apps`).

use std::collections::BTreeSet;

use labby_codemode::A2uiSurface;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ContentBlock, DetailedTask,
    JsonObject, MetaObject, RequestMetaObject, ResourceContents, TaskPayload, Tool,
};
use serde_json::{Value, json};

use super::extensions::bounded_passthrough_map;

/// Extension key, and the `_meta` key of its tool and result metadata.
pub const A2UI_EXTENSION_ID: &str = "org.a2ui/ui";
/// Media type of A2UI messages.
pub const A2UI_MIME: &str = "application/a2ui+json";
/// Protocol version that Labby speaks.
pub const A2UI_VERSION: &str = "1.0";

/// Tools that carry a surface's own events to its server. The extension
/// forbids showing them to a model or letting one call them, whatever their
/// metadata says.
const RESERVED_TOOLS: &[&str] = &[
    "a2ui_action",
    "a2ui_error",
    "a2ui_call_function",
    "a2ui_function_response",
];

/// Whether `name` is one of the four tools reserved for A2UI surfaces.
#[must_use]
pub fn is_reserved_tool(name: &str) -> bool {
    // Behind a linked Labby the name carries its upstream: `server::a2ui_action`.
    let bare = name.rsplit("::").next().unwrap_or(name);
    RESERVED_TOOLS.contains(&bare)
}

fn metadata(meta: &MetaObject) -> Option<&JsonObject> {
    meta.0.get(A2UI_EXTENSION_ID)?.as_object()
}

/// Who may call a tool: A2UI's own list, else the one of MCP Apps.
pub(super) fn visibility(meta: &MetaObject) -> Option<&Vec<Value>> {
    metadata(meta)
        .and_then(|a2ui| a2ui.get("visibility"))
        .or_else(|| meta.0.get("ui")?.get("visibility"))
        .and_then(Value::as_array)
}

/// Whether only an A2UI surface may call this tool, so no model may see it.
/// A tool without A2UI metadata is left to the rules of MCP Apps.
#[must_use]
pub fn is_surface_only_tool(tool: &Tool) -> bool {
    if is_reserved_tool(&tool.name) {
        return true;
    }
    tool.meta
        .as_ref()
        .filter(|meta| metadata(meta).is_some())
        .and_then(visibility)
        .is_some_and(|callers| {
            callers.iter().any(|caller| caller == "app")
                && !callers.iter().any(|caller| caller == "model")
        })
}

/// Whether a tool means nothing to a client that draws no A2UI: only a surface
/// calls it, and no MCP App does.
#[must_use]
pub fn needs_renderer(tool: &Tool) -> bool {
    is_surface_only_tool(tool)
        && (is_reserved_tool(&tool.name)
            || tool
                .meta
                .as_ref()
                .is_none_or(|meta| !meta.0.contains_key("ui")))
}

/// What `meta` says about layouts under its `resourceUri`, where A2UI's own key
/// goes before that of MCP Apps, which earlier A2UI servers use. `None` when it
/// says nothing, so the tool's own layouts count.
fn declared_layouts(meta: &MetaObject) -> Option<&[Value]> {
    if let Some(a2ui) = metadata(meta) {
        let mime = a2ui.get("mimeType").and_then(Value::as_str);
        if mime.is_some_and(|mime| !is_a2ui_mime(Some(mime))) {
            return Some(&[]);
        }
        if let Some(declared) = a2ui.get("resourceUri") {
            return Some(one_or_many(declared));
        }
    }
    let legacy = one_or_many(meta.0.get("ui")?.get("resourceUri")?);
    legacy
        .iter()
        .any(|uri| uri.as_str().is_some_and(is_layout_uri))
        .then_some(legacy)
}

fn one_or_many(declared: &Value) -> &[Value] {
    match declared {
        Value::Array(many) => many,
        one => std::slice::from_ref(one),
    }
}

/// Whether `uri` names an A2UI layout.
#[must_use]
pub fn is_layout_uri(uri: &str) -> bool {
    uri.get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("a2ui://"))
}

/// The `a2ui://` layouts that `meta` names.
pub(super) fn layout_uris(meta: &MetaObject) -> impl Iterator<Item = &str> {
    declared_layouts(meta)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .filter(|uri| is_layout_uri(uri))
}

/// Drop the layouts of `meta` that `keep` refuses, under either key. What else it
/// says, such as who may call the tool, stays.
pub fn unlink_layouts(meta: &mut MetaObject, keep: impl Fn(&str) -> bool) {
    unlink_legacy_layouts(&mut meta.0, &keep);
    let Some(a2ui) = meta
        .0
        .get_mut(A2UI_EXTENSION_ID)
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let Some(declared) = a2ui.get("resourceUri") else {
        return;
    };
    let declared = one_or_many(declared);
    let kept: Vec<_> = declared
        .iter()
        .filter(|uri| uri.as_str().is_some_and(&keep))
        .cloned()
        .collect();
    // An empty list stays: on a result it turns off the layout of the tool.
    if kept.len() == declared.len() {
        return;
    }
    a2ui.insert("resourceUri".to_owned(), Value::Array(kept));
}

/// Drop the `a2ui://` layouts that `keep` refuses from the key of MCP Apps, whose
/// own `ui://` widgets stay.
fn unlink_legacy_layouts(meta: &mut JsonObject, keep: impl Fn(&str) -> bool) {
    let Some(ui) = meta.get_mut("ui").and_then(Value::as_object_mut) else {
        return;
    };
    let refused = |uri: &Value| {
        uri.as_str()
            .is_some_and(|uri| is_layout_uri(uri) && !keep(uri))
    };
    let nothing_left = match ui.get_mut("resourceUri") {
        Some(Value::Array(many)) => {
            let before = many.len();
            many.retain(|uri| !refused(uri));
            many.is_empty() && before > 0
        }
        Some(one) => refused(one),
        None => false,
    };
    if nothing_left {
        ui.remove("resourceUri");
    }
}

fn is_a2ui_mime(mime: Option<&str>) -> bool {
    mime.and_then(|mime| mime.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case(A2UI_MIME))
}

/// What an A2UI client needs to draw a finished tool call, for a caller that
/// hands on only part of the result, as Code Mode does.
///
/// `upstream` is the server that was called, when it is not Labby itself, and
/// `result` the whole `CallToolResult` as JSON. A layout that the result
/// names replaces the one of its `tool`, and an empty list turns it off.
pub(crate) fn captured_surface(
    upstream: Option<&str>,
    result: &Value,
    tool: Option<&Tool>,
) -> Option<A2uiSurface> {
    let on_result = result
        .get("_meta")
        .cloned()
        .and_then(|meta| serde_json::from_value::<MetaObject>(meta).ok())
        .unwrap_or_default();
    let on_tool = tool
        .and_then(|tool| tool.meta.as_ref())
        .filter(|_| declared_layouts(&on_result).is_none());
    let mut layouts = Vec::<String>::new();
    for uri in layout_uris(&on_result).chain(on_tool.into_iter().flat_map(layout_uris)) {
        if !layouts.iter().any(|known| known == uri) {
            layouts.push(uri.to_owned());
        }
    }
    let mut messages = metadata(&on_result)
        .and_then(|a2ui| a2ui.get("messages")?.as_array())
        .cloned()
        .unwrap_or_default();
    messages.extend(embedded_messages(result));
    let named_surface = |meta: &MetaObject| {
        let named = metadata(meta)?.get("structuredContentSurfaceId")?;
        named.as_str().map(str::to_owned)
    };
    let data = result
        .get("structuredContent")
        .filter(|data| data.is_object())
        .cloned();
    let on_result_surface = named_surface(&on_result);
    // Without anything to draw, a call can still fill a surface that is there
    // already. A result that turns the tool's layout off does not.
    let fills = data.is_some()
        && (on_result_surface.is_some()
            || on_tool.is_some_and(|meta| named_surface(meta).is_some()));
    if layouts.is_empty() && messages.is_empty() && !fills {
        return None;
    }
    Some(A2uiSurface {
        upstream: upstream.map(str::to_owned),
        layouts,
        messages,
        data,
        data_surface: on_result_surface.or_else(|| named_surface(tool?.meta.as_ref()?)),
    })
}

/// The messages in a result's embedded A2UI resources, in order, without those
/// meant for the model alone. A block that is not a JSON list is left out.
fn embedded_messages(result: &Value) -> impl Iterator<Item = Value> {
    result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| {
            let for_people = block
                .pointer("/annotations/audience")
                .and_then(Value::as_array)
                .is_none_or(|audience| audience.iter().any(|reader| reader == "user"));
            for_people && is_a2ui_mime(block.pointer("/resource/mimeType").and_then(Value::as_str))
        })
        .filter_map(|block| block.pointer("/resource/text")?.as_str())
        .filter_map(|text| serde_json::from_str::<Vec<Value>>(text).ok())
        .flatten()
}

/// Take out of a tool's listing what lets its results draw, for an upstream whose
/// UI is not trusted: a layout can be another server's, and so can the surface
/// that its structured results would fill. Who may call the tool stays.
pub fn withhold_tool_surfaces(tool: &mut Tool) {
    let Some(meta) = &mut tool.meta else {
        return;
    };
    unlink_legacy_layouts(&mut meta.0, |_| false);
    let Some(a2ui) = meta.0.get_mut(A2UI_EXTENSION_ID) else {
        return;
    };
    let visibility = a2ui.get_mut("visibility").map(Value::take);
    match visibility {
        Some(visibility) => *a2ui = json!({ "visibility": visibility }),
        None => {
            meta.0.remove(A2UI_EXTENSION_ID);
        }
    }
}

/// Turn off every layout and message that a result's metadata names.
fn withhold_result_meta(meta: &mut JsonObject) {
    unlink_legacy_layouts(meta, |_| false);
    if let Some(a2ui) = meta.get_mut(A2UI_EXTENSION_ID) {
        *a2ui = json!({ "resourceUri": [] });
    }
}

/// Keep A2UI of an untrusted upstream from being drawn.
///
/// A host draws everything on Labby's connection as Labby's, so a surface of
/// an upstream without `proxy_apps` must not arrive as one. Its messages stay
/// readable as plain JSON; only what makes a client draw them goes. The layout
/// that the tool itself names is gone from its listing already
/// ([`withhold_tool_surfaces`]).
pub fn withhold_surfaces(result: &mut CallToolResult) {
    if let Some(meta) = &mut result.meta {
        withhold_result_meta(&mut meta.0);
    }
    for block in &mut result.content {
        let mime = match block {
            ContentBlock::Resource(resource) => match &mut resource.resource {
                ResourceContents::TextResourceContents { mime_type, .. }
                | ResourceContents::BlobResourceContents { mime_type, .. } => mime_type,
                _ => continue,
            },
            ContentBlock::ResourceLink(link) => &mut link.mime_type,
            _ => continue,
        };
        if is_a2ui_mime(mime.as_deref()) {
            *mime = Some("application/json".to_owned());
        }
    }
}

/// [`withhold_surfaces`] for the result of a finished task, which is JSON.
pub(super) fn withhold_task_surfaces(task: &mut DetailedTask) {
    let TaskPayload::Completed { result } = &mut task.payload else {
        return;
    };
    if let Some(meta) = result.get_mut("_meta").and_then(Value::as_object_mut) {
        withhold_result_meta(meta);
    }
    let blocks = result.get_mut("content").and_then(Value::as_array_mut);
    for block in blocks.into_iter().flatten() {
        for pointer in ["/resource/mimeType", "/mimeType"] {
            if let Some(mime) = block.pointer_mut(pointer)
                && is_a2ui_mime(mime.as_str())
            {
                *mime = json!("application/json");
            }
        }
    }
}

/// Where a client puts what people entered in the surfaces it draws, as
/// `(parent, key)` in a request's `_meta`.
const RENDERER_DATA: [(Option<&str>, &str); 2] = [
    (None, "org.a2ui/rendererDataModel"),
    (Some("a2ui"), "rendererDataModel"),
];

/// Whether a request carries what people entered in surfaces.
#[must_use]
pub fn carries_renderer_data(meta: &JsonObject) -> bool {
    RENDERER_DATA.iter().any(|(parent, key)| match parent {
        Some(parent) => meta
            .get(*parent)
            .is_some_and(|held| held.get(key).is_some()),
        None => meta.contains_key(*key),
    })
}

/// Take what people entered in surfaces out of a request. Labby is one server
/// to a client, which so sends the data of every surface along with each call.
pub fn withhold_renderer_data(meta: &mut JsonObject) {
    for (parent, key) in RENDERER_DATA {
        let holder = match parent {
            Some(parent) => meta.get_mut(parent).and_then(Value::as_object_mut),
            None => Some(&mut *meta),
        };
        if let Some(holder) = holder {
            holder.remove(key);
        }
    }
}

/// Add the A2UI settings that a call's own metadata declares for the client to
/// the capabilities that Code Mode declares itself.
pub(super) fn with_client_settings(
    declared: Option<RequestMetaObject>,
    call: Option<&RequestMetaObject>,
) -> Option<RequestMetaObject> {
    let mut client = call.and_then(RequestMetaObject::client_capabilities);
    let settings = client
        .as_mut()
        .and_then(|client| client.extensions.as_mut()?.remove(A2UI_EXTENSION_ID));
    let Some(settings) = settings else {
        return declared;
    };
    let mut meta = declared.unwrap_or_default();
    let mut capabilities = meta.client_capabilities().unwrap_or_default();
    capabilities
        .extensions
        .get_or_insert_with(Default::default)
        .entry(A2UI_EXTENSION_ID.to_owned())
        .or_insert(settings);
    meta.set_client_capabilities(capabilities);
    Some(meta)
}

/// Declare that the client behind a Code Mode call draws A2UI with `settings`,
/// so that a server answers it with a surface.
pub(crate) fn declare_client(request: &mut CallToolRequestParams, settings: &Value) {
    let Some(extensions) = bounded_passthrough_map(Some(
        settings
            .as_object()
            .map(|settings| (A2UI_EXTENSION_ID.to_owned(), settings.clone()))
            .into_iter()
            .collect(),
    )) else {
        return;
    };
    let mut capabilities = ClientCapabilities::default();
    capabilities.extensions = Some(extensions);
    request
        .meta
        .get_or_insert_with(RequestMetaObject::default)
        .set_client_capabilities(capabilities);
}

/// The catalog ids a server's `org.a2ui/ui` settings offer.
fn offered_catalogs(settings: &JsonObject) -> impl Iterator<Item = &str> {
    settings
        .get("agentCapabilities")
        .and_then(|agent| {
            agent
                .get(A2UI_VERSION)?
                .get("supportedCatalogIds")?
                .as_array()
        })
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// Most catalog ids Labby advertises for all servers behind it.
const MAX_ADVERTISED_CATALOGS: usize = 64;

/// One `org.a2ui/ui` entry for everything a caller reaches through Labby:
/// Labby's `own` catalogs first, then those of the upstreams.
///
/// `acceptsInlineCatalogs` is true only when every server behind the entry says
/// so, because a client cannot tell them apart.
#[must_use]
pub fn advertised_settings<'a>(
    own: Option<&[String]>,
    upstreams: impl IntoIterator<Item = &'a JsonObject>,
) -> Option<JsonObject> {
    let mut seen = BTreeSet::new();
    let mut catalogs = Vec::new();
    let mut inline = own.is_none();
    let mut declared = own.is_some();
    let mut add = |id: &str| {
        if catalogs.len() < MAX_ADVERTISED_CATALOGS && seen.insert(id.to_owned()) {
            catalogs.push(id.to_owned());
        }
    };
    own.into_iter().flatten().for_each(|id| add(id));
    for settings in upstreams {
        declared = true;
        offered_catalogs(settings).for_each(&mut add);
        inline &= settings.get("agentCapabilities").and_then(|agent| {
            agent
                .get(A2UI_VERSION)?
                .get("acceptsInlineCatalogs")?
                .as_bool()
        }) == Some(true);
    }
    declared.then(|| {
        let mut settings = JsonObject::new();
        if !catalogs.is_empty() {
            settings.insert(
                "agentCapabilities".to_owned(),
                json!({ A2UI_VERSION: {
                    "supportedCatalogIds": catalogs,
                    "acceptsInlineCatalogs": inline,
                }}),
            );
        }
        settings
    })
}

/// Drop the definitions in a client's inline catalogs, which can be far larger
/// than the settings Labby forwards. Their ids stay, among the supported ones,
/// as far as the settings fit in `limit` bytes with them.
pub(super) fn without_inline_catalogs(settings: &mut JsonObject, limit: usize) {
    let mut inline = Vec::new();
    for version in renderer_versions(settings) {
        inline.push(version.remove("inlineCatalogs"));
    }
    let Ok(used) = serde_json::to_vec(settings) else {
        return;
    };
    let mut room = limit.saturating_sub(used.len());
    for (version, inline) in renderer_versions(settings).zip(inline) {
        let Some(Value::Array(inline)) = inline else {
            continue;
        };
        let mut ids: Vec<Value> = match version.get("supportedCatalogIds") {
            Some(Value::Array(ids)) => ids.clone(),
            Some(_) => continue,
            None => Vec::new(),
        };
        let known = ids.len();
        let mut left = room;
        if known == 0 {
            left = left.saturating_sub(r#""supportedCatalogIds":[],"#.len());
        }
        for id in inline.iter().filter_map(|catalog| catalog.get("catalogId")) {
            // As JSON, with the comma before the next one.
            let size = id.as_str().map(|_| id.to_string().len() + 1);
            if let Some(size) = size.filter(|size| *size <= left)
                && !ids.contains(id)
            {
                left -= size;
                ids.push(id.clone());
            }
        }
        if ids.len() > known {
            room = left;
            version.insert("supportedCatalogIds".to_owned(), Value::Array(ids));
        }
    }
}

/// What a client's settings say for each A2UI version it draws.
fn renderer_versions(settings: &mut JsonObject) -> impl Iterator<Item = &mut JsonObject> {
    settings
        .get_mut("rendererCapabilities")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|versions| versions.values_mut())
        .filter_map(Value::as_object_mut)
}

#[cfg(test)]
#[path = "a2ui_tests.rs"]
mod tests;
