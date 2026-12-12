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
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn uses_forwarded_ip_only_when_proxy_headers_are_trusted() {
        let peer: SocketAddr = "127.0.0.1:8765".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 127.0.0.1"),
        );
        assert_eq!(
            forwarded_client_ip(&headers, false, Some(peer)),
            Some("127.0.0.1".parse().unwrap())
        );
        assert_eq!(
            forwarded_client_ip(&headers, true, Some(peer)),
            Some("203.0.113.9".parse().unwrap())
        );
        headers.insert("x-forwarded-for", HeaderValue::from_static("not-an-ip"));
        assert_eq!(forwarded_client_ip(&headers, true, Some(peer)), None);
    }

    #[test]
    fn trusted_without_forwarded_header_falls_back_to_peer() {
        let peer: SocketAddr = "198.51.100.7:4000".parse().unwrap();
        assert_eq!(
            forwarded_client_ip(&HeaderMap::new(), true, Some(peer)),
            Some("198.51.100.7".parse().unwrap())
        );
        assert_eq!(forwarded_client_ip(&HeaderMap::new(), true, None), None);
    }
}
