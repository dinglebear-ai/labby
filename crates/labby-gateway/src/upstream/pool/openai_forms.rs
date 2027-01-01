//! OpenAI's extended forms (`openai/elicitation` in openai/mcp-extensions).
//!
//! The same form has two spellings. A 2026-07-28 connection carries it as an
//! ordinary `elicitation/create` with an empty core schema and the real one in
//! `_meta["openai/elicitation"].requestedSchema`. An older connection sends the
//! schema directly with the method `openai/elicitation/create`. Labby keeps the
//! newer spelling inside and converts at the edge of an older connection, so a
//! server and a client of different ages can still use one form.

use rmcp::model::{
    ClientCapabilities, CustomRequest, ElicitRequest, ElicitRequestParams, ElicitationSchema,
    InputRequest, MetaObject, RequestMetaObject, RequestParamsMeta, ServerRequest,
};
use serde_json::{Value, json};

/// The client capability, and the `_meta` key of an extended form.
pub const ELICITATION_EXTENSION: &str = "openai/elicitation";
/// The request method on connections older than 2026-07-28.
pub const LEGACY_METHOD: &str = "openai/elicitation/create";

/// Whether the client can show an extended form.
#[must_use]
pub fn supported(capabilities: &ClientCapabilities) -> bool {
    capabilities
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get(ELICITATION_EXTENSION))
        .and_then(|settings| settings.get("form"))
        .is_some_and(Value::is_object)
}

/// The extended schema `request` carries, if any.
fn schema_of(request: &ElicitRequest) -> Option<&Value> {
    // A link to open is not a form, whatever its `_meta` says.
    if !matches!(
        request.params,
        ElicitRequestParams::FormElicitationParams { .. }
    ) {
        return None;
    }
    // rmcp moves a received request's `_meta` into its extensions.
    let metas = [
        request.params.meta().map(|meta| &meta.0.0),
        request.extensions.get::<MetaObject>().map(|meta| &meta.0),
        request
            .extensions
            .get::<RequestMetaObject>()
            .map(|meta| &meta.0.0),
    ];
    metas
        .into_iter()
        .flatten()
        .find_map(|meta| meta.get(ELICITATION_EXTENSION))
        .and_then(|form| form.get("requestedSchema"))
}

/// Whether `request` is an extended form.
#[must_use]
pub fn is_extended(request: &ElicitRequest) -> bool {
    schema_of(request).is_some()
}

/// An extended form in the 2026-07-28 spelling.
#[must_use]
pub fn extended_form(message: String, schema: Value) -> Option<ElicitRequest> {
    let empty = ElicitationSchema::builder().build().ok()?;
    let mut meta = RequestMetaObject::new();
    meta.insert(
        ELICITATION_EXTENSION.to_owned(),
        json!({ "requestedSchema": schema }),
    );
    Some(ElicitRequest::new(
        ElicitRequestParams::FormElicitationParams {
            meta: Some(meta),
            message,
            requested_schema: empty,
        },
    ))
}

/// The request that puts `request` to a client on an older connection.
#[must_use]
pub fn for_older_client(request: ElicitRequest) -> ServerRequest {
    let Some(schema) = schema_of(&request).cloned() else {
        return ServerRequest::ElicitRequest(request);
    };
    let ElicitRequestParams::FormElicitationParams { message, .. } = request.params else {
        return ServerRequest::ElicitRequest(request);
    };
    ServerRequest::CustomRequest(CustomRequest::new(
        LEGACY_METHOD,
        Some(json!({ "mode": "form", "message": message, "requestedSchema": schema })),
    ))
}

/// Read a form that an older server sent with [`LEGACY_METHOD`]. `None` when
/// it isn't one.
#[must_use]
pub fn from_older_server(request: &CustomRequest) -> Option<InputRequest> {
    let params = request.params.as_ref()?;
    if params.get("mode").is_some_and(|mode| mode != "form") {
        return None;
    }
    let message = params.get("message")?.as_str()?.to_owned();
    let schema = params.get("requestedSchema")?.clone();
    extended_form(message, schema).map(InputRequest::Elicitation)
}

#[cfg(test)]
#[path = "openai_forms_tests.rs"]
mod tests;
