//! What a stranger sees before a shared file opens. No scripts, and nothing
//! about the file or its owner.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

use super::{CSS, escape_into};

const FORM_CSS: &str = "form{display:grid;gap:12px;margin:0}label{display:grid;gap:6px}input{box-sizing:border-box;width:100%;min-height:44px;padding:10px 12px;font:inherit;font-size:16px;color:inherit;background:transparent;border:1px solid color-mix(in srgb,currentColor 45%,transparent);border-radius:10px}input:focus-visible{outline:2px solid currentColor;outline-offset:2px}[role=alert]{font-weight:600}";
const FILE_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"></path><path d="M14 2v4a2 2 0 0 0 2 2h4"></path></svg>"#;

/// The one step a visitor has to take next.
#[derive(Clone, Copy, Debug)]
pub enum SharedFileGate<'a> {
    /// Follow this address to sign in.
    SignIn { href: &'a str },
    /// Send the form back to the page's own address.
    Open { password: bool },
}

/// Ask for a step. `problem` says why the one before did not work.
pub fn shared_file_gate(
    status: StatusCode,
    message: &str,
    problem: Option<&str>,
    gate: SharedFileGate<'_>,
) -> Response {
    let mut step = String::new();
    if let Some(problem) = problem {
        step.push_str(r#"<p class="aurora-text-body" role="alert">"#);
        escape_into(problem, &mut step);
        step.push_str("</p>");
    }
    match gate {
        SharedFileGate::SignIn { href } => {
            step.push_str(r#"<a href=""#);
            escape_into(href, &mut step);
            step.push_str(r#"" class="aurora-btn aurora-btn--aurora aurora-btn--lg aurora-btn--block">Sign in</a>"#);
        }
        SharedFileGate::Open { password } => {
            step.push_str(r#"<form method="post">"#);
            if password {
                step.push_str(r#"<label><span class="aurora-text-label">Password</span><input type="password" name="password" autocomplete="off" maxlength="256" required autofocus></label>"#);
            }
            step.push_str(r#"<button type="submit" class="aurora-btn aurora-btn--aurora aurora-btn--lg aurora-btn--block">Open file</button></form>"#);
        }
    }
    page(status, "Shared file", message, &step)
}

/// Say that there is nothing to open.
pub fn shared_file_notice(status: StatusCode, title: &str, message: &str) -> Response {
    page(status, title, message, "")
}

fn page(status: StatusCode, title: &str, message: &str, step: &str) -> Response {
    let mut html = String::with_capacity(CSS.len() + 4_096);
    html.push_str(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><title>"#);
    escape_into(title, &mut html);
    html.push_str("</title><style>");
    html.push_str(CSS);
    html.push_str(FORM_CSS);
    html.push_str(r#"</style></head><body><main class="aurora-page-shell aurora-oauth-document"><section class="aurora-oauth-document-panel" aria-labelledby="title"><div class="aurora-oauth-document-heading">"#);
    html.push_str(FILE_ICON);
    html.push_str(r#"<span class="aurora-text-eyebrow">Labby</span></div><h1 class="aurora-text-display-2" id="title">"#);
    escape_into(title, &mut html);
    html.push_str(r#"</h1><p class="aurora-text-body">"#);
    escape_into(message, &mut html);
    html.push_str("</p>");
    html.push_str(step);
    html.push_str("</section></main></body></html>");
    let mut response = (status, Html(html)).into_response();
    for (name, value) in [
        (header::CACHE_CONTROL, "private, no-store"),
        // The form's own Origin must stay readable, so not `no-referrer`.
        (header::REFERRER_POLICY, "same-origin"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
        ),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
        .headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    response
}
