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
