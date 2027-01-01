//! The MCP filesystems extension (`io.modelcontextprotocol/resource-operations`):
//! list, look up, search and conditionally write Stash files as resources.
//!
//! This module is the wire format only. What an address means, who may see a
//! file and when a write is refused is decided by
//! `dispatch/file_stash/resource_ops.rs`. Operations on a connected server's
//! resources go to that server (see [`upstream`]).
//!
//! The specification leaves search out, so Labby serves its own method for it
//! under its own capability key. Everything here is off until
//! `[mcp.extensions.filesystems]` turns it on.

use base64::Engine as _;
use labby_runtime::agent_error::{AgentErrorContext, AgentSideEffectRisk};
use labby_runtime::mcp_extensions::{McpExtension, enabled};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CustomRequest, CustomResult, ErrorCode, JsonObject,
    Resource, ResourceTemplate, ServerCapabilities,
};
#[cfg(feature = "gateway")]
use rmcp::model::{ReadResourceRequestParams, ReadResourceResult, ResourceContents};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::dispatch::error::ToolError;
use crate::dispatch::file_stash::{
    NewContents, Precondition, ResourceEntry, ResourceOpError, ResourcePage, SearchRequest,
    WrittenResource,
};
use crate::mcp::server::LabMcpServer;

#[cfg(feature = "gateway")]
mod upstream;
#[cfg(feature = "gateway")]
mod upstream_search;

const EXTENSION_KEY: &str = "io.modelcontextprotocol/resource-operations";
const SEARCH_KEY: &str = "ai.dinglebear.labby/resource-search";
const SKILLS_KEY: &str = "io.modelcontextprotocol/skills";
const DIRECTORY_READ: &str = "directoryRead";
pub(crate) const REVISION_META: &str = "io.modelcontextprotocol/resource-revision";
/// The address that stays the file's when it is moved or renamed.
const FILE_META: &str = "ai.dinglebear.labby/file";
/// When the file deletes itself.
const EXPIRES_META: &str = "ai.dinglebear.labby/expires-at";
/// Longest revision of a connected server that an error message repeats.
#[cfg(feature = "gateway")]
const MAX_REVISION_IN_MESSAGE: usize = 256;
const SNIPPET_META: &str = "ai.dinglebear.labby/snippet";
/// How many excerpts of one search go through the interceptors together.
#[cfg(feature = "gateway")]
const EXCERPTS_AT_ONCE: usize = 8;
const DIRECTORY_TYPE: &str = "inode/directory";
/// Provisional codes of the specification.
const PRECONDITION_FAILED: ErrorCode = ErrorCode(-32010);
const NOT_SUPPORTED: ErrorCode = ErrorCode(-32011);

pub(crate) fn is_enabled() -> bool {
    enabled(McpExtension::Filesystems)
}

#[cfg(feature = "gateway")]
pub(crate) fn require_enabled() -> Result<(), ToolError> {
    if is_enabled() {
        return Ok(());
    }
    Err(ToolError::Sdk {
        sdk_kind: "not_found".to_owned(),
        message: "operations on resources are off on this Labby; the setting is [mcp.extensions.filesystems] enabled = true".to_owned(),
    })
}

/// What Labby announces while the extension is on.
pub(super) fn capabilities() -> Vec<(&'static str, JsonObject)> {
    vec![
        (
            EXTENSION_KEY,
            // The SDK serves directory reads only in builds with Skills.
            JsonObject::from_iter([(DIRECTORY_READ.into(), cfg!(feature = "skills").into())]),
        ),
        (SEARCH_KEY, JsonObject::new()),
    ]
}

/// Let the SDK hand over `resources/directory/read`. It refuses the method
/// unless the handler's own capabilities declare it under Skills, and the
/// filesystems extension declares it under a key the SDK does not know. Apply
/// this to `get_info` only, never to what a client is told.
pub(crate) fn open_directory_read(capabilities: &mut ServerCapabilities) {
    let Some(extensions) = &mut capabilities.extensions else {
        return;
    };
    let declares = |settings: &JsonObject| settings.get(DIRECTORY_READ) == Some(&Value::Bool(true));
    if extensions.get(EXTENSION_KEY).is_some_and(declares) {
        extensions
            .entry(SKILLS_KEY.to_owned())
            .or_default()
            .insert(DIRECTORY_READ.into(), true.into());
    }
}

/// Whether a file of this type is text to whoever edits it.
pub(crate) fn is_text_type(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence.starts_with("text/")
        || ["+json", "+xml", "+yaml"]
            .iter()
            .any(|suffix| essence.ends_with(suffix))
        || matches!(
            essence.as_str(),
            "application/json"
                | "application/javascript"
                | "application/toml"
                | "application/x-sh"
                | "application/x-toml"
                | "application/x-yaml"
                | "application/xml"
                | "application/yaml"
        )
}

/// The operations on resources that this module serves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Method {
    Stat,
    List,
    Search,
    Write,
    Delete,
}

impl Method {
    /// By the name Code Mode gives it.
    #[cfg(feature = "gateway")]
    pub(crate) fn of_code_mode(operation: &str) -> Option<Self> {
        Some(match operation {
            "stat_resource" => Self::Stat,
            "list_directory" => Self::List,
            "search_resources" => Self::Search,
            "write_resource" => Self::Write,
            "delete_resource" => Self::Delete,
            _ => return None,
        })
    }

    /// Listing is not here: it shares its method with Skills, see
    /// [`LabMcpServer::list_resource_directory`].
    pub(super) fn parse(method: &str) -> Option<Self> {
        [Self::Stat, Self::Search, Self::Write, Self::Delete]
            .into_iter()
            .find(|known| known.name() == method)
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Stat => "resources/stat",
            Self::List => "resources/directory/read",
            Self::Search => "ai.dinglebear.labby/resources/search",
            Self::Write => "resources/write",
            Self::Delete => "resources/delete",
        }
    }

    /// The name in logs.
    const fn action(self) -> &'static str {
        match self {
            Self::Stat => "stash.resources.stat",
            Self::List => "stash.resources.directory",
            Self::Search => "stash.resources.search",
            Self::Write => "stash.resources.write",
            Self::Delete => "stash.resources.delete",
        }
    }

    pub(crate) const fn changes(self) -> bool {
        matches!(self, Self::Write | Self::Delete)
    }
}

/// The parameters of every method; each uses some of them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    uri: String,
    cursor: Option<String>,
    glob: Option<String>,
    query: Option<String>,
    contents: Option<Contents>,
    if_match: Option<String>,
    if_none_match: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contents {
    mime_type: Option<String>,
    text: Option<String>,
    blob: Option<String>,
}

fn invalid(message: impl Into<String>) -> ResourceOpError {
    ResourceOpError::InvalidParams(message.into())
}

impl Params {
    fn parse(method: Method, params: &Value) -> Result<Self, ErrorData> {
        let parsed: Self = serde_json::from_value(params.clone())
            .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?;
        let checked = match method {
            Method::Write => parsed.precondition().map(|_| ()),
            Method::Delete => parsed.revision_to_delete().map(|_| ()),
            _ => Ok(()),
        };
        checked.map_err(|error| operation_error(method, &parsed.uri, error))?;
        Ok(parsed)
    }

    fn precondition(&self) -> Result<Precondition, ResourceOpError> {
        match (&self.if_match, self.if_none_match.as_deref()) {
            (Some(revision), None) => Ok(Precondition::Revision(revision.clone())),
            (None, Some("*")) => Ok(Precondition::Absent),
            (None, Some(_)) => Err(invalid("ifNoneMatch must be \"*\"")),
            _ => Err(invalid(
                "give exactly one of ifMatch (the revision you read) and ifNoneMatch: \"*\" (a new resource)",
            )),
        }
    }

    fn revision_to_delete(&self) -> Result<&str, ResourceOpError> {
        match (&self.if_match, &self.if_none_match) {
            (Some(revision), None) => Ok(revision),
            _ => Err(invalid("a delete needs ifMatch and nothing else")),
        }
    }

    fn contents(&mut self) -> Result<NewContents, ResourceOpError> {
        let contents = self
            .contents
            .take()
            .ok_or_else(|| invalid("a write needs contents"))?;
        let (bytes, text) = match (contents.text, contents.blob) {
            (Some(text), None) => (text.into_bytes(), true),
            (None, Some(blob)) => (
                base64::engine::general_purpose::STANDARD
                    .decode(blob)
                    .map_err(|_| invalid("contents.blob must be base64"))?,
                false,
            ),
            _ => return Err(invalid("contents needs exactly one of text and blob")),
        };
        Ok(NewContents {
            bytes,
            content_type: contents.mime_type,
            text,
        })
    }
}

/// An entry as a core `Resource`.
fn resource(entry: ResourceEntry) -> Value {
    let mut meta = JsonObject::new();
    let mut resource = json!({ "uri": entry.uri, "name": entry.name });
    match entry.file {
        Some(file) => {
            resource["mimeType"] = file.content_type.into();
            resource["size"] = file.size_bytes.into();
            if let Ok(at) = jiff::Timestamp::from_second(file.modified_at) {
                resource["annotations"] = json!({ "lastModified": at.to_string() });
            }
            meta.insert(FILE_META.into(), file.file_uri.into());
            if let Some(Ok(at)) = file.expires_at.map(jiff::Timestamp::from_second) {
                meta.insert(EXPIRES_META.into(), at.to_string().into());
            }
            if let Some(revision) = entry.revision {
                meta.insert(REVISION_META.into(), revision.into());
            }
        }
        None => resource["mimeType"] = DIRECTORY_TYPE.into(),
    }
    if let Some(snippet) = entry.snippet {
        meta.insert(SNIPPET_META.into(), snippet.into());
    }
    if !meta.is_empty() {
        resource["_meta"] = meta.into();
    }
    resource
}

fn page(page: ResourcePage) -> Value {
    let mut result = json!({
        "resources": page.entries.into_iter().map(resource).collect::<Vec<_>>(),
        "ttlMs": 0,
        "cacheScope": "private",
    });
    if let Some(cursor) = page.next_cursor {
        result["nextCursor"] = cursor.into();
    }
    result
}

fn stat(entry: ResourceEntry) -> Value {
    let revision = entry.revision.clone();
    json!({
        "resource": resource(entry),
        "revision": revision,
        "ttlMs": 0,
        "cacheScope": "private",
    })
}

fn written(written: WrittenResource) -> Value {
    let mut change = json!({
        "uri": written.entry.uri,
        "effect": if written.previous.is_some() { "updated" } else { "created" },
        "revision": written.revision,
    });
    if let Some(previous) = written.previous {
        change["previousRevision"] = previous.into();
    }
    json!({
        "resource": resource(written.entry),
        "revision": written.revision,
        "changes": [change],
    })
}

fn deleted(uri: &str, previous: &Value) -> Value {
    json!({
        "changes": [{ "uri": uri, "effect": "deleted", "previousRevision": previous }],
    })
}

/// The specification's error for `error`. `data.kind` is Labby's own name for
/// it, which Code Mode reports.
fn operation_error(method: Method, uri: &str, error: ResourceOpError) -> ErrorData {
    let typed = |code, message: String, reason: &str, kind: &str, current: Option<String>| {
        let mut data = json!({ "reason": reason, "uri": uri, "kind": kind });
        if let Some(current) = current {
            data["currentRevision"] = current.into();
        }
        ErrorData::new(code, message, Some(data))
    };
    match error {
        ResourceOpError::NotFound => typed(
            ErrorCode::INVALID_PARAMS,
            "no such resource".into(),
            "notFound",
            "not_found",
            None,
        ),
        ResourceOpError::InvalidUri => typed(
            ErrorCode::INVALID_PARAMS,
            match method {
                Method::List | Method::Search => "not the URI of a directory",
                _ => "not a resource URI",
            }
            .into(),
            "invalidUri",
            "invalid_param",
            None,
        ),
        ResourceOpError::RevisionMismatch { current } => typed(
            PRECONDITION_FAILED,
            format!(
                "the resource changed since you read it and is now at revision {current}; read it again before you {}",
                if method == Method::Delete {
                    "delete it"
                } else {
                    "write"
                }
            ),
            "revisionMismatch",
            "conflict",
            Some(current),
        ),
        ResourceOpError::AlreadyExists { current } => typed(
            PRECONDITION_FAILED,
            format!(
                "the resource exists already, at revision {current}; read it, then write with ifMatch"
            ),
            "alreadyExists",
            "conflict",
            Some(current),
        ),
        ResourceOpError::NotSupported(message) => typed(
            NOT_SUPPORTED,
            message,
            "notSupported",
            "validation_failed",
            None,
        ),
        ResourceOpError::InvalidParams(message) => {
            ErrorData::invalid_params(message, Some(json!({ "kind": "invalid_param" })))
        }
        // A caller who may not use the Stash learns no more than that nothing
        // is there, as for a read.
        ResourceOpError::Failed(error) if error.kind() == "forbidden" => {
            operation_error(method, uri, ResourceOpError::NotFound)
        }
        ResourceOpError::Failed(error) => {
            let context = AgentErrorContext {
                resource: Some(uri.to_owned()),
                side_effects: (!method.changes()).then_some(AgentSideEffectRisk::NoneExpected),
                ..AgentErrorContext::for_service_action("stash", method.action())
            };
            let code = match error.kind() {
                "invalid_param" => ErrorCode::INVALID_PARAMS,
                "quota_exceeded" | "access_setup_required" => ErrorCode::INVALID_REQUEST,
                _ => ErrorCode::INTERNAL_ERROR,
            };
            ErrorData::new(
                code,
                error.user_message().to_owned(),
                Some(error.to_agent_value_with_context(&context)),
            )
        }
    }
}

/// What a script is told. A server's own error keeps the meaning that the
/// specification gives its reason.
#[cfg(feature = "gateway")]
pub(crate) fn code_mode_error(error: &ErrorData) -> ToolError {
    let text = |key: &str| error.data.as_ref()?.get(key)?.as_str();
    let kind = match text("reason") {
        Some("notFound") => "not_found",
        Some("invalidUri") => "invalid_param",
        Some("revisionMismatch" | "alreadyExists") => "conflict",
        Some("notSupported") => "validation_failed",
        _ => labby_gateway::upstream::tool_error::mcp_error_data_kind(error),
    };
    let mut message = error.message.to_string();
    if let Some(current) = text("currentRevision")
        && current.len() <= MAX_REVISION_IN_MESSAGE
        && !message.contains(current)
    {
        message.push_str(&format!(" (currentRevision: {current})"));
    }
    ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message,
    }
}

/// The same failure for the log, which has one vocabulary for all surfaces.
fn logged(error: &ResourceOpError) -> ToolError {
    let kind = match error {
        ResourceOpError::NotFound => "not_found",
        ResourceOpError::InvalidUri | ResourceOpError::InvalidParams(_) => "invalid_param",
        ResourceOpError::RevisionMismatch { .. } | ResourceOpError::AlreadyExists { .. } => {
            "conflict"
        }
        ResourceOpError::NotSupported(_) => "validation_failed",
        ResourceOpError::Failed(error) => error.kind(),
    };
    ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message: "File Stash operation failed".to_owned(),
    }
}

/// Labby's answer to a delete that the person has not agreed to. The caller makes
/// the same request again once they have.
fn unapproved(uri: &str, answer: &CallToolResponse) -> ErrorData {
    let mut error = match answer {
        CallToolResponse::Complete(result) => result
            .structured_content
            .as_ref()
            .and_then(|envelope| envelope.get("error"))
            .cloned(),
        _ => None,
    }
    .filter(Value::is_object)
    .unwrap_or_else(|| json!({ "kind": "confirmation_required" }));
    let message = error["message"]
        .as_str()
        .unwrap_or("this needs a yes from the person; nothing was done")
        .to_owned();
    error["uri"] = uri.into();
    ErrorData::new(ErrorCode::INVALID_REQUEST, message, Some(error))
}

/// The write scope a caller lacks.
fn needs_write_scope(method: Method, uri: &str) -> ErrorData {
    ErrorData::new(
        ErrorCode::INVALID_REQUEST,
        format!("{} needs the `lab` or `lab:admin` scope", method.name()),
        Some(json!({ "kind": "forbidden", "uri": uri })),
    )
}

/// The folder a client can start from, for `resources/list`.
pub(crate) fn root_resource() -> Resource {
    super::native_metadata::native_resource(
        Resource::new("stash://me", "stash")
            .with_description("Your Stash as folders; list it with resources/directory/read")
            .with_mime_type(DIRECTORY_TYPE),
    )
}

pub(crate) fn tree_template() -> ResourceTemplate {
    super::native_metadata::native_resource_template(
        ResourceTemplate::new("stash://me/tree/{+path}", "stash/path")
            .with_description("A file or folder of your own Stash by its path"),
    )
}

impl LabMcpServer {
    /// Serve one method of the extension.
    pub(super) async fn handle_resource_operation(
        &self,
        method: Method,
        request: &CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let params = request.params.clone().unwrap_or_default();
        self.answer_resource_operation(method, params, context)
            .await
    }

    /// List a directory of the Stash or of a connected server. `None` leaves
    /// the request to Skills, which share the method.
    #[cfg(feature = "skills")]
    pub(crate) async fn list_resource_directory(
        &self,
        params: &Value,
        context: &RequestContext<RoleServer>,
    ) -> Option<Result<CustomResult, ErrorData>> {
        let uri = params.get("uri").and_then(Value::as_str)?;
        if !is_enabled() || !(uri.starts_with("stash://") || uri.starts_with("lab://upstream/")) {
            return None;
        }
        Some(
            self.answer_resource_operation(Method::List, params.clone(), context)
                .await,
        )
    }

    /// The operation as the whole of a request.
    async fn answer_resource_operation(
        &self,
        method: Method,
        params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        #[cfg(feature = "gateway")]
        let result = self
            .intercepted_resource_operation(method, params, context)
            .await;
        #[cfg(not(feature = "gateway"))]
        let result = self.resource_operation(method, params, context).await;
        // A stateless HTTP request's relay connection serves no other request.
        #[cfg(feature = "gateway")]
        self.finish_stateless_relay_session().await;
        result.map(CustomResult::new)
    }

    /// A write or delete goes through the interceptors first, as a tool call
    /// does. Code Mode runs them itself, before it asks the person.
    #[cfg(feature = "gateway")]
    async fn intercepted_resource_operation(
        &self,
        method: Method,
        mut params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let call = match &self.gateway_manager {
            Some(manager) if method.changes() => {
                self.intercept_resource_change(manager, method.name(), &mut params, context)
                    .await?
            }
            _ => None,
        };
        let result = self.resource_operation(method, params, context).await?;
        super::interceptors::respond_value(call.as_ref(), result, context).await
    }

    /// One operation as the request's caller, whichever surface it came from.
    pub(crate) async fn resource_operation(
        &self,
        method: Method,
        params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let uri = params["uri"].as_str().unwrap_or_default().to_owned();
        #[cfg_attr(not(feature = "gateway"), allow(unused_mut))]
        let mut result = self.select_resource(method, params, context).await?;
        if !uri.starts_with("stash://") {
            return Ok(result);
        }
        if method == Method::Delete {
            return Box::pin(self.delete_stash_resource(&uri, result, context)).await;
        }
        #[cfg(feature = "gateway")]
        if method == Method::Search {
            self.intercept_excerpts(&mut result, context).await;
        }
        #[cfg(feature = "gateway")]
        {
            let mut labels = None;
            super::labels::label_own_answer("stash", method.action(), &mut labels);
            if let Some(labels) = labels {
                result["_meta"] = json!(labels);
            }
        }
        Ok(result)
    }

    /// An excerpt is a part of the file, so it goes through the interceptors
    /// like a read of it. A file that they keep back is not in the result.
    #[cfg(feature = "gateway")]
    async fn intercept_excerpts(&self, result: &mut Value, context: &RequestContext<RoleServer>) {
        use futures::StreamExt as _;
        let active = match &self.gateway_manager {
            Some(manager) => manager.interceptors_active().await,
            None => false,
        };
        let Some(Value::Array(found)) = result.get_mut("resources").filter(|_| active) else {
            return;
        };
        let checks: Vec<_> = std::mem::take(found)
            .into_iter()
            .map(|entry| self.intercept_excerpt(entry, context))
            .collect();
        *found = futures::stream::iter(checks)
            .buffered(EXCERPTS_AT_ONCE)
            .filter_map(std::future::ready)
            .collect()
            .await;
    }

    #[cfg(feature = "gateway")]
    async fn intercept_excerpt(
        &self,
        mut entry: Value,
        context: &RequestContext<RoleServer>,
    ) -> Option<Value> {
        let Some(excerpt) = entry["_meta"][SNIPPET_META].as_str().map(str::to_owned) else {
            return Some(entry);
        };
        let uri = entry["uri"].as_str()?.to_owned();
        let request = ReadResourceRequestParams::new(uri.as_str());
        let call = self.intercept_resource(&request, context).await.ok()?;
        let sent = ReadResourceResult::new(vec![ResourceContents::text(excerpt, uri)]);
        let shown = super::interceptors::respond_result(call.as_ref(), sent, context)
            .await
            .ok()?;
        let ResourceContents::TextResourceContents { text, .. } =
            shown.contents.into_iter().next()?
        else {
            return None;
        };
        entry["_meta"][SNIPPET_META] = text.into();
        Some(entry)
    }

    /// [`Self::resource_operation`], except that a delete of a Stash file only
    /// finds the file: the person is still to be asked.
    async fn select_resource(
        &self,
        method: Method,
        params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let parsed = Params::parse(method, &params)?;
        let uri = parsed.uri.clone();
        #[cfg(feature = "gateway")]
        if uri.starts_with("lab://upstream/") {
            return Box::pin(self.upstream_resource_operation(method, &uri, params, context)).await;
        }
        if !uri.starts_with("stash://") {
            return Err(operation_error(
                method,
                &uri,
                ResourceOpError::NotSupported(
                    "only Stash files and the resources of connected servers can be used this way"
                        .into(),
                ),
            ));
        }
        if !self.file_stash_resources_visible(context) {
            return Err(operation_error(method, &uri, ResourceOpError::NotFound));
        }
        // A route without tools has no way to save to the Stash, so this must
        // not become one.
        if method.changes() && !self.route_scope.exposes_tools() {
            return Err(operation_error(
                method,
                &uri,
                ResourceOpError::NotSupported("this connection can only read Stash files".into()),
            ));
        }
        if method.changes() && !self.may_write(context) {
            return Err(needs_write_scope(method, &uri));
        }
        let mut failure = None;
        crate::dispatch::file_stash::observe_result(
            "mcp",
            match method {
                // The delete itself is logged as `stash.delete`.
                Method::Delete => "stash.resources.delete.find",
                _ => method.action(),
            },
            None,
            None,
            None,
            false,
            async {
                Box::pin(self.stash_operation(method, parsed, context))
                    .await
                    .map_err(|error| {
                        let log = logged(&error);
                        failure = Some(error);
                        log
                    })
            },
        )
        .await
        .map_err(|error| {
            operation_error(
                method,
                &uri,
                failure.unwrap_or(ResourceOpError::Failed(error)),
            )
        })
    }

    /// Delete a Stash file once its person has agreed on Labby's own page. The
    /// protocol lets only a few methods ask through the client, and this is not
    /// one of them.
    async fn delete_stash_resource(
        &self,
        uri: &str,
        selected: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        const ACTION: &str = "stash.delete";
        let failed =
            |error: ToolError| operation_error(Method::Delete, uri, ResourceOpError::from(error));
        if self.file_stash_runtime.public_url().is_none() {
            return Err(operation_error(
                Method::Delete,
                uri,
                ResourceOpError::NotSupported(format!(
                    "deleting needs the person's approval, and this Labby has no public address (LABBY_PUBLIC_URL) where they could give it; call the stash tool's stash.delete with {selected}, which asks them in the app"
                )),
            ));
        }
        let previous = selected["if_revision"].clone();
        let (question, person) = Box::pin(self.file_stash_question(ACTION, &selected, context))
            .await
            .map_err(failed)?
            .ok_or_else(|| failed(ToolError::internal_message("a delete asked no question")))?;
        // Without the client's capabilities, so that it is not asked there.
        let mut call = CallToolRequestParams::new("stash");
        call.arguments = json!({ "action": ACTION, "params": selected })
            .as_object()
            .cloned();
        if let Some(answer) = self.confirm_with_person(&call, context, Some((&question, &person))) {
            return Err(unapproved(uri, &answer));
        }
        let done = self
            .dispatch_caller_bound_service("stash", ACTION, question.params, context)
            .await;
        if let Err(error) = done {
            // Say what the file is at now if it changed or went meanwhile.
            if matches!(error.kind(), "conflict" | "not_found") {
                let again = json!({ "uri": uri, "ifMatch": previous });
                self.select_resource(Method::Delete, again, context).await?;
            }
            return Err(failed(error));
        }
        Ok(deleted(uri, &previous))
    }

    /// For a Code Mode run: the arguments of the `stash` call that deletes the
    /// file, and what the run is told when that call has worked. The host makes
    /// the call, because it can show the person's app the question.
    #[cfg(feature = "gateway")]
    pub(crate) async fn stash_delete_for_code_mode(
        &self,
        params: Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<(Value, Value), ErrorData> {
        let uri = params["uri"].as_str().unwrap_or_default().to_owned();
        let selected = self
            .select_resource(Method::Delete, params, context)
            .await?;
        let result = deleted(&uri, &selected["if_revision"]);
        Ok((
            json!({ "action": "stash.delete", "params": selected }),
            result,
        ))
    }

    fn may_write(&self, context: &RequestContext<RoleServer>) -> bool {
        self.caller_ceiling(crate::mcp::context::auth_context_from_extensions(
            &context.extensions,
        ))
        .is_some_and(|ceiling| ceiling.admits_writing())
    }

    async fn stash_operation(
        &self,
        method: Method,
        mut params: Params,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ResourceOpError> {
        let current = crate::dispatch::file_stash::map_principal_resolution;
        let action = match method {
            Method::Write => "stash.save_file",
            _ => "stash.resources.read",
        };
        let owner = self
            .file_stash_owner(context, Some(&context.meta), action)
            .await?;
        owner.validate_before_commit().await.map_err(current)?;
        let service = self.file_stash_service();
        let uri = params.uri.clone();
        let result = match method {
            Method::Stat => stat(service.stat_resource(&owner, &uri).await?),
            Method::List => page(
                service
                    .list_resources_in(&owner, &uri, params.cursor.as_deref())
                    .await?,
            ),
            Method::Search => {
                let request = SearchRequest {
                    glob: params.glob,
                    query: params.query,
                    cursor: params.cursor,
                };
                page(service.search_resources(&owner, &uri, &request).await?)
            }
            Method::Delete => {
                let wanted = params.revision_to_delete()?;
                let file_id = service.file_to_delete(&owner, &uri, wanted).await?;
                let mut selected = json!({ "file_id": file_id, "if_revision": wanted });
                // `stash.delete` takes the owner as parameters.
                let (kind, id) = super::file_stash::selected_stash_owner(Some(&context.meta))?;
                for (name, value) in [("owner_kind", kind), ("owner_id", id)] {
                    if let Some(value) = value {
                        selected[name] = value.into();
                    }
                }
                selected
            }
            Method::Write => {
                let precondition = params.precondition()?;
                let contents = params.contents()?;
                let app = context
                    .client_info()
                    .filter(|app| *app != rmcp::model::Implementation::default())
                    .map(|app| app.name);
                let saved_by = crate::dispatch::file_stash::saver(None, app.as_deref())?;
                // On its own task, a write finishes or is undone even when the
                // caller goes away.
                return tokio::spawn(async move {
                    let principal = (*owner).clone();
                    service
                        .write_resource(
                            &principal,
                            &uri,
                            contents,
                            precondition,
                            saved_by,
                            async move {
                                owner.validate_before_commit().await.map_err(current)?;
                                Ok(owner)
                            },
                        )
                        .await
                })
                .await
                .map_err(|_| {
                    ResourceOpError::Failed(ToolError::Sdk {
                        sdk_kind: "service_unavailable".into(),
                        message: "the write stopped; check the resource before you retry".into(),
                    })
                })?
                .map(written);
            }
        };
        owner.validate_before_commit().await.map_err(current)?;
        Ok(result)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
