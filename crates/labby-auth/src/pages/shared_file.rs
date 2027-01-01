//! What a stranger sees before a shared file opens. No scripts, nothing about
//! the owner, and about the file only what the caller says. See `shared/README.md` for the look.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

use super::escape_into;
use crate::config::InboundProviderKind;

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
// From Simple Icons (CC0).
const GOOGLE: &str = r#"<path d="M12.48 10.92v3.28h7.84c-.24 1.84-.853 3.187-1.787 4.133-1.147 1.147-2.933 2.4-6.053 2.4-4.827 0-8.6-3.893-8.6-8.72s3.773-8.72 8.6-8.72c2.6 0 4.507 1.027 5.907 2.347l2.307-2.307C18.747 1.44 16.133 0 12.48 0 5.867 0 .307 5.387.307 12s5.56 12 12.173 12c3.573 0 6.267-1.173 8.373-3.36 2.16-2.16 2.84-5.213 2.84-7.667 0-.76-.053-1.467-.173-2.053H12.48z"/>"#;
const AUTHELIA: &str = r#"<path d="M10.624.191c-.324.023-.655.011-.97.073-2.883.568-5.244 2.01-7.074 4.3C1.42 6.014.624 7.652.243 9.48c-.25 1.2-.294 2.402-.191 3.627.237 2.832 1.377 5.233 3.345 7.26.332.341.775.348 1.1.055.39-.35.442-.735.124-1.149-.271-.353-.588-.671-.85-1.03-1.625-2.208-2.343-4.674-2.04-7.411.305-2.773 1.6-5.022 3.723-6.795 1.517-1.267 3.288-1.983 5.248-2.24.272-.037.552-.083.803-.186.32-.132.478-.564.4-.923-.085-.384-.355-.483-.702-.477-.194.004-.387 0-.58 0v-.02zm4.639 3.41c-.312-.008-.582.197-.722.512-.176.4-.027.854.367 1.096.123.075.256.134.385.199 1.485.737 2.619 1.834 3.319 3.342.257.554.423 1.15.636 1.726.162.441.509.656.92.579.425-.08.67-.392.668-.952-.016-.081-.035-.261-.082-.435-.535-1.97-1.579-3.616-3.21-4.847-.598-.453-1.28-.812-1.958-1.14a.782.782 0 0 0-.323-.08zm-6.939.23a.903.903 0 0 0-.492.144c-.648.388-1.325.764-1.88 1.266-2.323 2.098-3.262 4.755-2.905 7.84.55 4.74 4.6 8.021 8.9 7.904l.868-.001a.99.99 0 0 0 .109-.007c2.491-.312 4.58-1.387 6.146-3.36.488-.615.86-1.336 1.2-2.049.248-.523-.032-.982-.56-1.12-.38-.1-.72.112-.974.509-.473.737-.89 1.54-1.491 2.16-1.479 1.52-3.322 2.28-5.466 2.199-2.405-.091-4.337-1.127-5.758-3.056-1.088-1.475-1.49-3.168-1.32-4.984.184-1.987 1.038-3.644 2.57-4.927.423-.354.908-.633 1.365-.946.458-.314.568-.715.314-1.15-.153-.262-.371-.413-.626-.422zm3.417 2.167C8.724 6.056 6.02 8.625 6 12 5.98 15.29 8.712 18.017 12 18.02c3.339.005 6.078-2.618 6.062-6.025C18.048 8.45 15.192 5.911 12.034 6a5.726 5.726 0 0 0-.293-.002zm10.752 1.164a.91.91 0 0 0-.137.002c-.404.033-.642.295-.74.646-.053.187-.01.432.064.62a9.546 9.546 0 0 1 .648 3.753 9.994 9.994 0 0 1-1.32 4.76c-1.617 2.84-4.04 4.53-7.243 5.12-.343.063-.694.095-1.033.174-.434.103-.688.473-.641.882.044.38.34.646.769.684.132.012.265.002.398.002l-.001-.003c.145 0 .29.005.434-.002.084-.004.167-.028.25-.04 1.847-.282 3.518-.99 5.037-2.068 1.708-1.213 3.001-2.78 3.897-4.665 1.1-2.317 1.375-4.752.906-7.264-.13-.694-.354-1.376-.584-2.046-.125-.362-.389-.537-.704-.555zm-10.449.862c.13 0 .261.016.392.05.708.18 1.16.787 1.158 1.553.027.504-.211.888-.588 1.183-.207.163-.236.32-.176.558.264 1.052.52 2.107.763 3.164.13.568-.019.872-.522 1.174-.675.404-1.666.354-2.29-.13-.315-.244-.427-.573-.331-.966.252-1.031.494-2.064.762-3.09.086-.33.041-.554-.225-.794-.581-.523-.682-1.253-.317-1.903a1.57 1.57 0 0 1 1.374-.8z"/>"#;
const WARNING: &str = r#"<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m21.73 18-8-14a2 2 0 0 0-3.46 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3M12 9v4M12 17h.01"/></svg>"#;

/// The one step a visitor has to take next.
#[derive(Clone, Copy, Debug)]
pub enum SharedFileGate<'a> {
    /// Follow this address to sign in.
    SignIn {
        href: &'a str,
        provider: InboundProviderKind,
    },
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

/// A provider that people know by name is on the button, with its mark.
fn sign_in_label(provider: InboundProviderKind) -> String {
    let (name, mark) = match provider {
        InboundProviderKind::Google => ("Google", GOOGLE),
        InboundProviderKind::Authelia => ("Authelia", AUTHELIA),
        _ => return "Sign in".to_owned(),
    };
    format!(
        r#"<svg width="18" height="18" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">{mark}</svg>Continue with {name}"#
    )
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
        SharedFileGate::SignIn { href, provider } => {
            step.push_str(&why);
            step.push_str(r#"<a class="go" href=""#);
            escape_into(href, &mut step);
            step.push_str(r#"">"#);
            step.push_str(&sign_in_label(provider));
            step.push_str("</a>");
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
