use super::*;
use axum::http::HeaderValue;
use axum::http::header::{AUTHORIZATION, COOKIE, LOCATION, SET_COOKIE};

#[test]
fn request_filter_drops_auth_and_cookie() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
    headers.insert(COOKIE, HeaderValue::from_static("lab_session=secret"));

    let filtered = filter_headers(&headers, REQUEST_HEADER_ALLOWLIST);

    assert!(filtered.contains_key(header::CONTENT_TYPE));
    assert!(!filtered.contains_key(AUTHORIZATION));
    assert!(!filtered.contains_key(COOKIE));
}

#[test]
fn response_filter_strips_location_and_set_cookie() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(
        LOCATION,
        HeaderValue::from_static("https://example.com/leak"),
    );
    headers.insert(SET_COOKIE, HeaderValue::from_static("secret=1"));

    let filtered = filter_headers(&headers, RESPONSE_HEADER_ALLOWLIST);

    assert!(filtered.contains_key(header::CONTENT_TYPE));
    assert!(!filtered.contains_key(LOCATION));
    assert!(!filtered.contains_key(SET_COOKIE));
}

#[test]
fn local_response_filter_preserves_location_but_strips_set_cookie() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(
        LOCATION,
        HeaderValue::from_static("https://example.com/success"),
    );
    headers.insert(SET_COOKIE, HeaderValue::from_static("secret=1"));

    let filtered = filter_headers(&headers, LOCAL_RESPONSE_HEADER_ALLOWLIST);

    assert!(filtered.contains_key(header::CONTENT_TYPE));
    assert!(filtered.contains_key(LOCATION));
    assert!(!filtered.contains_key(SET_COOKIE));
}

#[test]
fn connection_nominated_headers_are_dropped() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("origin"));
    headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://x.example"),
    );

    let filtered = filter_headers(&headers, REQUEST_HEADER_ALLOWLIST);

    assert!(filtered.contains_key(header::CONTENT_TYPE));
    assert!(!filtered.contains_key(header::ORIGIN));
}
