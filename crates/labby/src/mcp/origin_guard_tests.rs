use axum::http::{HeaderMap, HeaderValue, header::ORIGIN};

use super::{check_origin_headers, explicit_port_origin};

fn headers(values: &[&str]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for value in values {
        map.append(ORIGIN, HeaderValue::from_str(value).unwrap());
    }
    map
}

#[test]
fn absent_and_bare_origins_pass() {
    for value in [
        "https://lab.example.com",
        "https://lab.example.com:443",
        "https://lab.example.com:",
        "http://127.0.0.1:8765",
        "http://[::1]:8765",
        "http://[::1]",
        "null",
        "chrome-extension://abcdef",
    ] {
        assert_eq!(check_origin_headers(&headers(&[value])), Ok(()), "{value}");
    }
    assert_eq!(check_origin_headers(&HeaderMap::new()), Ok(()));
}

#[test]
fn repeated_origin_is_rejected() {
    assert_eq!(
        check_origin_headers(&headers(&[
            "https://lab.example.com",
            "https://evil.example"
        ])),
        Err("Multiple Origin headers")
    );
}

#[test]
fn non_origin_shapes_are_rejected() {
    for value in [
        "https://lab.example.com/",
        "https://lab.example.com/mcp",
        "https://lab.example.com?x=1",
        "https://lab.example.com#frag",
        "https://user@lab.example.com",
        "https://lab.example.com:65536",
        "https://lab.example.com:65979",
        "https://lab.example.com:+443",
        "https://lab.example.com:443:1",
        "https://:443",
        "https://",
        "lab.example.com",
        "1http://lab.example.com",
        "http://[::1",
        "http://[]:80",
        "http://[::1]x",
    ] {
        assert_eq!(
            check_origin_headers(&headers(&[value])),
            Err("Invalid Origin header"),
            "{value}"
        );
    }
}

#[test]
fn non_utf8_origin_is_rejected() {
    let mut map = HeaderMap::new();
    map.insert(ORIGIN, HeaderValue::from_bytes(b"https://\xfflab").unwrap());
    assert_eq!(
        check_origin_headers(&map),
        Err("Invalid Origin header encoding")
    );
}

#[test]
fn explicit_port_origin_writes_default_ports() {
    let cases = [
        (
            "https://lab.example.com/mcp",
            Some("https://lab.example.com:443"),
        ),
        ("http://lab.example.com/", Some("http://lab.example.com:80")),
        (
            "https://lab.example.com:8443/x",
            Some("https://lab.example.com:8443"),
        ),
        ("http://[::1]:9000/", Some("http://[::1]:9000")),
        ("ftp://lab.example.com/", None),
    ];
    for (input, expected) in cases {
        let url = url::Url::parse(input).unwrap();
        assert_eq!(explicit_port_origin(&url).as_deref(), expected, "{input}");
    }
}
