//! What a stranger sees before a shared file opens. No scripts, nothing about
//! the owner, and about the file only what the caller says. See `shared/README.md` for the look.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

use super::escape_into;

const FONTS: &str = include_str!("shared/fonts.css");
const PAGE: &str = include_str!("shared/page.css");
const PAPERS: &str = include_str!("shared/papers.svg");

const LOCK: &str =
    r#"<rect x="3" y="11" width="18" height="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>"#;
const PERSON: &str =
    r#"<path d="M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2"/><circle cx="12" cy="7" r="4"/>"#;
const TICKET: &str = r#"<path d="M2 9a3 3 0 0 1 0 6v2a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-2a3 3 0 0 1 0-6V7a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2Z"/><path d="M13 5v2M13 17v2M13 11v2"/>"#;
const NO_LINK: &str = r#"<path d="M9 17H7A5 5 0 0 1 7 7M15 7h2a5 5 0 0 1 4 8M8 12h4M2 2l20 20"/>"#;
const CLOCK: &str = r#"<circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/>"#;
const FILE: &str = r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>"#;
const TEXT: &str = r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4M10 9H8M16 13H8M16 17H8"/>"#;
const CODE: &str = r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4M10 12.5 8 15l2 2.5M14 12.5l2 2.5-2 2.5"/>"#;
const TABLE: &str =
    r#"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="M12 3v18M3 9h18M3 15h18"/>"#;
const PICTURE: &str = r#"<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>"#;
const PLAY: &str = r#"<rect x="3" y="3" width="18" height="18" rx="2"/><path d="m10 8 6 4-6 4Z"/>"#;
const GLOBE: &str = r#"<circle cx="12" cy="12" r="10"/><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20M2 12h20"/>"#;
const BOX: &str = r#"<rect x="2" y="3" width="20" height="5" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8M10 12h4"/>"#;
const WARNING: &str = r#"<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m21.73 18-8-14a2 2 0 0 0-3.46 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3M12 9v4M12 17h.01"/></svg>"#;

/// The one step a visitor has to take next.
#[derive(Clone, Copy, Debug)]
pub enum SharedFileGate<'a> {
    /// Follow this address to sign in.
    SignIn { href: &'a str },
    /// Send the form back to the page's own address.
    Open { password: bool },
}

/// What a visitor may know about the file before it opens.
#[derive(Clone, Copy, Debug)]
pub struct SharedFileAbout<'a> {
    pub name: Option<&'a str>,
    pub content_type: &'a str,
    /// For people, such as "2.4 MB".
    pub size: &'a str,
    /// For people, such as "6 days". `None` for a link without an end.
    pub time_left: Option<&'a str>,
}

/// A kind of file in a word or two, and its icon.
fn kind(content_type: &str) -> (&'static str, &'static str) {
    let essence = content_type.split(';').next().unwrap_or_default().trim();
    let essence = essence.to_ascii_lowercase();
    let has = |part: &str| essence.contains(part);
    match essence.as_str() {
        "application/pdf" => ("PDF document", TEXT),
        "text/html" => ("Web page", GLOBE),
        "text/csv" => ("Spreadsheet", TABLE),
        "application/json" => ("JSON file", CODE),
        "application/zip" | "application/gzip" | "application/x-tar" => ("Archive", BOX),
        "text/plain" | "text/markdown" => ("Text", TEXT),
        "application/msword" => ("Document", TEXT),
        _ if has("spreadsheet") || has("ms-excel") => ("Spreadsheet", TABLE),
        _ if has("presentation") || has("powerpoint") => ("Slides", PICTURE),
        _ if has("wordprocessing") || has("opendocument.text") => ("Document", TEXT),
        _ if essence.starts_with("image/") => ("Picture", PICTURE),
        _ if essence.starts_with("video/") => ("Video", PLAY),
        _ if essence.starts_with("audio/") => ("Audio", PLAY),
        _ if essence.starts_with("text/") => ("Text", CODE),
        _ => ("File", FILE),
    }
}

/// The file in two lines: its name if it may be known, and what it is.
fn describe(about: &SharedFileAbout<'_>, html: &mut String) {
    let (kind, icon) = kind(about.content_type);
    html.push_str(r#"<div class="file"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">"#);
    html.push_str(icon);
    html.push_str(r#"</svg><div><p class="name"><bdi>"#);
    escape_into(about.name.unwrap_or(kind), html);
    html.push_str(r#"</bdi></p><p class="facts">"#);
    if about.name.is_some() {
        html.push_str(kind);
        html.push_str(" · ");
    }
    escape_into(about.size, html);
    if let Some(left) = about.time_left {
        html.push_str(" · link ends in ");
        escape_into(left, html);
    }
    html.push_str("</p></div></div>");
}

/// Why there is nothing to open, for the picture beside the words.
#[derive(Clone, Copy, Debug)]
pub enum SharedFileNotice {
    /// The link opens nothing, now or later.
    Ended,
    /// Too many wrong passwords.
    Locked,
    /// It may work in a moment.
    Busy,
}

/// Ask for a step. `problem` says why the one before did not work.
pub fn shared_file_gate(
    status: StatusCode,
    about: &SharedFileAbout<'_>,
    message: &str,
    problem: Option<&str>,
    gate: SharedFileGate<'_>,
) -> Response {
    let mut why = String::new();
    if let Some(problem) = problem {
        why.push_str(r#"<p class="problem" id="problem" role="alert">"#);
        why.push_str(WARNING);
        why.push_str("<span>");
        escape_into(problem, &mut why);
        why.push_str("</span></p>");
    }
    let mut step = String::new();
    let icon = match gate {
        SharedFileGate::SignIn { href } => {
            step.push_str(&why);
            step.push_str(r#"<a class="go" href=""#);
            escape_into(href, &mut step);
            step.push_str(r#"">Sign in</a>"#);
            PERSON
        }
        SharedFileGate::Open { password } => {
            step.push_str(r#"<form method="post">"#);
            if password {
                step.push_str(r#"<label for="password">Password</label><input id="password" type="password" name="password" autocomplete="off" maxlength="256" required autofocus"#);
                if problem.is_some() {
                    step.push_str(r#" aria-invalid="true" aria-describedby="problem""#);
                }
                step.push('>');
            }
            step.push_str(&why);
            step.push_str(r#"<button class="go" type="submit">Open file</button></form>"#);
            if password { LOCK } else { TICKET }
        }
    };
    let mood = if problem.is_some() { "wrong" } else { "" };
    let title = "Someone shared a file with you";
    let mut file = String::new();
    describe(about, &mut file);
    page(status, mood, icon, title, &file, message, &step)
}

/// Say that there is nothing to open.
pub fn shared_file_notice(
    status: StatusCode,
    notice: SharedFileNotice,
    title: &str,
    message: &str,
) -> Response {
    let (mood, icon) = match notice {
        SharedFileNotice::Ended => ("ended", NO_LINK),
        SharedFileNotice::Locked => ("waits", LOCK),
        SharedFileNotice::Busy => ("waits", CLOCK),
    };
    page(status, mood, icon, title, "", message, "")
}

fn page(
    status: StatusCode,
    mood: &str,
    icon: &str,
    title: &str,
    file: &str,
    message: &str,
    step: &str,
) -> Response {
    let mut html =
        String::with_capacity(FONTS.len() + PAGE.len() + PAPERS.len() + step.len() + 2_048);
    html.push_str(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><meta name="color-scheme" content="dark light"><title>"#);
    escape_into(title, &mut html);
    html.push_str("</title><style>");
    html.push_str(FONTS);
    html.push_str(PAGE);
    html.push_str(r#"</style></head><body class=""#);
    html.push_str(mood);
    html.push_str(r#""><div class="picture"><span class="brand">Labby</span>"#);
    html.push_str(PAPERS);
    html.push_str(icon);
    html.push_str(r#"</svg></g></svg></div><main><div class="step"><h1>"#);
    escape_into(title, &mut html);
    html.push_str("</h1>");
    html.push_str(file);
    html.push_str(r#"<p class="says">"#);
    escape_into(message, &mut html);
    html.push_str("</p>");
    html.push_str(step);
    html.push_str("</div></main></body></html>");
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

#[cfg(test)]
#[path = "shared_file_tests.rs"]
mod tests;
