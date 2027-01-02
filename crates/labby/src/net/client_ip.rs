//! Client network address resolution shared by HTTP surfaces.
//!
//! The result is descriptive only: the first `X-Forwarded-For` hop is
//! client-supplied when a proxy appends to it, so callers must never treat it
//! as authority. It is used for browser-pairing admission budgets and for the
//! network origin shown on connected clients and usage rows.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;

/// Resolve the client IP for a request.
///
/// When `trust_forwarded_headers` is set (Labby runs behind a reverse proxy),
/// the first `X-Forwarded-For` hop wins; a present but unparsable header yields
/// `None` rather than falling back to the proxy's address. Otherwise the TCP
/// peer address is used.
pub(crate) fn forwarded_client_ip(
    headers: &HeaderMap,
    trust_forwarded_headers: bool,
    peer: Option<SocketAddr>,
) -> Option<IpAddr> {
    if trust_forwarded_headers
        && let Some(forwarded) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
    {
        return forwarded
            .split(',')
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .and_then(|value| value.parse().ok());
    }
    peer.map(|address| address.ip())
}

#[cfg(test)]
mod tests;
