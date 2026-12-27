use super::*;

#[test]
fn client_values_are_cut_before_logging() {
    assert_eq!(loggable_request_path("/v1/things"), "/v1/things");
    assert_eq!(
        loggable_request_path("/mcp/labby-files/secret"),
        "/mcp/labby-files/<ticket>"
    );
    let long = format!("/{}", "a".repeat(60_000));
    assert!(loggable_request_path(&long).len() < 600);
    let relay = loggable_request_path(&format!("{long}/labby-files/secret")).into_owned();
    assert!(relay.len() < 600 && relay.ends_with("/labby-files/<ticket>"));
    assert!(loggable_client_value(&"\u{e9}".repeat(600)).ends_with("..."));
}

#[test]
fn only_one_short_token_is_kept_as_a_request_id() {
    let kept = |values: &[&[u8]]| {
        let mut request = axum::http::Request::new(());
        for value in values {
            request.headers_mut().append(
                "x-request-id",
                axum::http::HeaderValue::from_bytes(value).unwrap(),
            );
        }
        keep_only_safe_request_id(request)
            .headers()
            .contains_key("x-request-id")
    };
    let longest = "a".repeat(MAX_REQUEST_ID_BYTES);
    let too_long = "a".repeat(MAX_REQUEST_ID_BYTES + 1);
    assert!(kept(&[b"6489aa89-1439-4932-b53a-5a23a3cb372c"]));
    assert!(kept(&[b"0HMVD9KGQ3L5F:00000001"]));
    assert!(kept(&[b"Root=1-67891233-abcdef012345678912345678"]));
    assert!(kept(&[longest.as_bytes()]));
    for refused in [
        b"".as_slice(),
        b"two words",
        b"\"quoted\"",
        b"caf\xe9",
        too_long.as_bytes(),
    ] {
        assert!(!kept(&[refused]), "{refused:?}");
    }
    assert!(!kept(&[b"first", b"second"]));
}
