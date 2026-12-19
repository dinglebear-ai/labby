//! Strict `Origin` checks in front of rmcp's Streamable HTTP service.
//!
//! rmcp 3.16 already rejects a non-UTF-8 or unparseable `Origin` and matches
//! an explicit allowlist port against the scheme default (upstream #1270). It
//! still reads only the first `Origin` field, accepts a path, query or
//! userinfo after the authority, and treats an out-of-range port such as
//! `:65536` as absent, which then matches the default port. This layer rejects
//! those requests before rmcp sees them, so Labby needs no SDK patch for it.
//!
//! rmcp also lets an allowlist entry without a port match any port (deprecated
//! upstream). Labby therefore writes every allowlist entry with an explicit
//! port; see [`explicit_port_origin`].

use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode, header::ORIGIN},
    middleware::Next,
    response::{IntoResponse, Response},
};

/// Reject a request whose `Origin` is repeated or not a bare serialized origin.
///
/// An absent `Origin` stays valid for non-browser clients. Whether a
/// well-formed `Origin` is allowed is still decided by rmcp's allowlist.
pub(crate) async fn reject_ambiguous_origin(request: Request, next: Next) -> Response {
    match check_origin_headers(request.headers()) {
        Ok(()) => next.run(request).await,
        Err(reason) => {
            tracing::warn!(
                surface = "mcp",
                service = "labby",
                action = "origin.reject",
                reason,
                "rejected request with an ambiguous Origin header"
            );
            (StatusCode::FORBIDDEN, format!("Forbidden: {reason}")).into_response()
        }
    }
}

pub(crate) fn check_origin_headers(headers: &HeaderMap) -> Result<(), &'static str> {
    let mut values = headers.get_all(ORIGIN).iter();
    let Some(value) = values.next() else {
        return Ok(());
    };
    if values.next().is_some() {
        return Err("Multiple Origin headers");
    }
    let value = value
        .to_str()
        .map_err(|_| "Invalid Origin header encoding")?;
    if is_serialized_origin(value) {
        Ok(())
    } else {
        Err("Invalid Origin header")
    }
}

/// True for `null` or `scheme://host[:port]` with nothing after the authority.
fn is_serialized_origin(value: &str) -> bool {
    let value = value.trim();
    if value.eq_ignore_ascii_case("null") {
        return true;
    }
    let Some((scheme, authority)) = value.split_once("://") else {
        return false;
    };
    let scheme_ok = scheme
        .bytes()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'));
    if !scheme_ok || authority.is_empty() || authority.contains(['/', '?', '#', '@', '\\']) {
        return false;
    }
    let port = if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return false;
        };
        if host.is_empty() {
            return false;
        }
        match after {
            "" => None,
            _ => match after.strip_prefix(':') {
                Some(port) => Some(port),
                None => return false,
            },
        }
    } else {
        match authority.split_once(':') {
            Some((host, port)) if !host.is_empty() && !port.contains(':') => Some(port),
            Some(_) => return false,
            None => None,
        }
    };
    // An empty port (`host:`) means the scheme default, as in rmcp.
    port.is_none_or(|port| {
        port.is_empty()
            || (port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok())
    })
}

/// Serialize `url`'s origin with its port always written out.
///
/// `Url::origin` and `Url::as_str` drop a scheme default port, and rmcp still
/// lets a portless allowlist entry match every port. Writing `:443` or `:80`
/// keeps the entry to the one port the URL means.
pub(crate) fn explicit_port_origin(url: &url::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    Some(format!("{}://{host}:{port}", url.scheme()))
}

#[cfg(test)]
#[path = "origin_guard_tests.rs"]
mod tests;
