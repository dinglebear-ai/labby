use super::*;
use axum::http::HeaderValue;
use axum::http::header;
use axum::http::header::{AUTHORIZATION, COOKIE, LOCATION, SET_COOKIE};

#[test]
fn machine_id_accepts_live_names() {
    for value in [
        "devhost",
        "backuphost",
        "edgehost",
        "winhost",
        "winhost-wsl",
        "nashost",
        "laptophost-wsl",
    ] {
        assert_eq!(MachineId::parse(value).unwrap().as_str(), value);
    }
}

#[test]
fn machine_id_rejects_confusing_values() {
    for value in [
        "", ".", "..", "node/a", "node\\a", " node", "node ", "node?a", "node#a",
    ] {
        assert!(MachineId::parse(value).is_err(), "{value:?} should reject");
    }
}

#[test]
fn suffix_path_rejects_traversal_and_encoded_slash() {
    for value in [
        "/callback2/x",
        "/callback/devhost/../x",
        "/callback/devhost/%2e%2e/secret",
        "/callback/devhost/%2E/secret",
        "/callback/devhost/%2fsecret",
        "/callback/devhost/%5csecret",
        // Double-encoded traversal: `%252e%252e` never contains the
        // literal substring `%2e`, so a naive single-pattern check
        // misses it even though a downstream single-decode turns it
        // into `%2e%2e`.
        "/callback/devhost/%252e%252e/secret",
        "/callback/devhost/%2561secret",
    ] {
        assert!(
            validate_suffix_path(value).is_err(),
            "{value:?} should reject"
        );
    }
}

#[test]
fn public_limits_are_small_and_explicit() {
    assert_eq!(PUBLIC_QUERY_LIMIT_BYTES, 16 * 1024);
    assert_eq!(PUBLIC_REQUEST_BODY_LIMIT_BYTES, 64 * 1024);
    assert_eq!(PUBLIC_RESPONSE_LIMIT_BYTES, 128 * 1024);
    assert_eq!(PUBLIC_GLOBAL_CONCURRENCY, 32);
    assert_eq!(PUBLIC_PER_MACHINE_CONCURRENCY, 2);
}

#[test]
fn public_response_filter_strips_location_and_set_cookie() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(
        LOCATION,
        HeaderValue::from_static("https://example.com/leak"),
    );
    headers.insert(SET_COOKIE, HeaderValue::from_static("secret=1"));

    let filtered = filter_public_response_headers(&headers);

    assert!(filtered.contains_key(header::CONTENT_TYPE));
    assert!(!filtered.contains_key(LOCATION));
    assert!(!filtered.contains_key(SET_COOKIE));
}

#[test]
fn public_request_filter_drops_auth_and_cookie() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
    headers.insert(COOKIE, HeaderValue::from_static("lab_session=secret"));

    let filtered = filter_public_request_headers(&headers);

    assert!(filtered.contains_key(header::CONTENT_TYPE));
    assert!(!filtered.contains_key(AUTHORIZATION));
    assert!(!filtered.contains_key(COOKIE));
}
