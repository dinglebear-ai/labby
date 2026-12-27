//! `GET /v1/docs`: the OpenAPI spec as one self-contained page.
//!
//! The page is served to signed-in administrators on the console's origin, so
//! it holds no script and loads nothing: every value comes from the spec this
//! binary generates, and the response policy refuses any other source.

use std::fmt::Write as _;

use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use serde_json::Value;

const HEADERS: [(HeaderName, HeaderValue); 5] = [
    (
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    ),
    (
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    ),
    (
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    ),
    (
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    ),
    (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
];

const STYLE: &str = "\
:root{color-scheme:light dark}\
body{font:15px/1.5 system-ui,sans-serif;max-width:70rem;margin:2rem auto;padding:0 1rem}\
details{border-top:1px solid color-mix(in srgb,currentColor 20%,transparent);padding:.5rem 0}\
summary{cursor:pointer;overflow-wrap:anywhere}\
pre{overflow:auto;padding:.75rem;background:color-mix(in srgb,currentColor 7%,transparent)}\
.method{display:inline-block;min-width:4.5rem;font-weight:600}";

pub(super) fn response(page: &str) -> Response {
    (HEADERS, Html(page.to_owned())).into_response()
}

/// Render the generated spec. An unreadable spec still gives a page that links
/// to the raw document.
pub(super) fn render(spec: &str) -> String {
    let spec: Value = serde_json::from_str(spec).unwrap_or_default();
    let mut page = String::from(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>Labby API docs</title><style>",
    );
    page.push_str(STYLE);
    page.push_str("</style></head><body><h1>Labby API docs</h1><p>");
    push_text(&mut page, &spec["info"]["description"]);
    page.push_str(" The machine-readable document is <a href=\"openapi.json\">openapi.json</a>.</p><h2>Operations</h2>");
    for (path, item) in entries(&spec["paths"]) {
        for (method, operation) in entries(item) {
            push_operation(&mut page, path, method, operation);
        }
    }
    page.push_str("<h2>Schemas</h2>");
    for (name, schema) in entries(&spec["components"]["schemas"]) {
        page.push_str("<details id=\"schema-");
        push_escaped(&mut page, name);
        page.push_str("\"><summary><code>");
        push_escaped(&mut page, name);
        page.push_str("</code></summary>");
        push_json(&mut page, schema);
        page.push_str("</details>");
    }
    page.push_str("</body></html>");
    page
}

fn push_operation(page: &mut String, path: &str, method: &str, operation: &Value) {
    page.push_str("<details><summary><code class=\"method\">");
    push_escaped(page, &method.to_ascii_uppercase());
    page.push_str("</code> <code>");
    push_escaped(page, path);
    page.push_str("</code> ");
    push_text(page, &operation["summary"]);
    page.push_str("</summary><p>");
    push_text(page, &operation["description"]);
    page.push_str("</p>");
    if let Some(parameters) = operation.get("parameters") {
        page.push_str("<h3>Parameters</h3>");
        push_json(page, parameters);
    }
    if let Some(body) = operation.get("requestBody") {
        page.push_str("<h3>Request body</h3>");
        push_content(page, body);
    }
    page.push_str("<h3>Responses</h3>");
    for (status, response) in entries(&operation["responses"]) {
        page.push_str("<p><code>");
        push_escaped(page, status);
        page.push_str("</code> ");
        push_text(page, &response["description"]);
        page.push_str("</p>");
        push_content(page, response);
    }
    page.push_str("</details>");
}

/// Media types of a body: a link for a named schema, the schema itself for an
/// inline one.
fn push_content(page: &mut String, body: &Value) {
    for (media_type, content) in entries(&body["content"]) {
        page.push_str("<p><code>");
        push_escaped(page, media_type);
        page.push_str("</code>");
        let schema = &content["schema"];
        let named = schema["$ref"]
            .as_str()
            .and_then(|reference| reference.strip_prefix("#/components/schemas/"));
        if let Some(name) = named {
            page.push_str(" <a href=\"#schema-");
            push_escaped(page, name);
            page.push_str("\">");
            push_escaped(page, name);
            page.push_str("</a></p>");
        } else {
            page.push_str("</p>");
            push_json(page, schema);
        }
    }
}

fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn push_json(page: &mut String, value: &Value) {
    page.push_str("<pre>");
    push_escaped(page, &format!("{value:#}"));
    page.push_str("</pre>");
}

fn push_text(page: &mut String, value: &Value) {
    push_escaped(page, value.as_str().unwrap_or_default());
}

fn push_escaped(page: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' | '<' | '>' | '"' | '\'' => {
                let _ = write!(page, "&#{};", u32::from(character));
            }
            _ => page.push(character),
        }
    }
}

#[cfg(test)]
#[path = "openapi_docs_tests.rs"]
mod tests;
