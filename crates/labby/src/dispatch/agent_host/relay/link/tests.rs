use super::*;

fn join(url: Option<&str>, code: &str) -> Result<(String, String), String> {
    address_and_code(url, code)
        .map(|(address, code)| (address, code.expose().to_owned()))
        .map_err(|error| error.user_message().to_owned())
}

#[test]
fn a_code_carries_the_address_it_is_for() {
    let code = SecretValue::new("abc123");
    let whole = code_with_address(Some("https://labby.example/den/"), &code);
    assert_eq!(whole, "https://labby.example/den/#relay=abc123");
    let expected = ("https://labby.example/den".to_owned(), "abc123".to_owned());
    assert_eq!(join(None, &format!(" {whole}\n")).unwrap(), expected);
    assert_eq!(
        join(Some("https://labby.example/den/?x=1"), "abc123").unwrap(),
        expected
    );
    assert_eq!(code_with_address(None, &code), "abc123");
    assert!(join(None, "abc123").unwrap_err().contains("address as url"));
}

#[test]
fn a_login_never_crosses_an_open_network() {
    for local in [
        "http://127.0.0.1:8765",
        "http://localhost:1",
        "http://[::1]:1",
    ] {
        assert_eq!(join(Some(local), "abc").unwrap().0, local);
    }
    for bad in [
        "http://labby.example",
        "http://localhost.example",
        "ftp://labby.example",
        "labby.example",
        "https://me:secret@labby.example",
    ] {
        assert!(join(Some(bad), "abc").is_err(), "{bad}");
    }
    for bad in ["", "a b", "../x", "https://labby.example/#relay="] {
        assert!(join(Some("https://labby.example"), bad).is_err(), "{bad}");
    }
}

fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> Result<Value, Failure> {
    let mut map = http::HeaderMap::new();
    for (name, value) in headers {
        let name = http::HeaderName::from_bytes(name.as_bytes()).unwrap();
        map.insert(name, value.parse().unwrap());
    }
    read(status.try_into().unwrap(), &map, body.as_bytes())
}

#[test]
fn only_the_labby_itself_can_end_a_link_or_refuse() {
    let refused = json!({"kind": KEY_REFUSED, "message": "no"}).to_string();
    assert!(matches!(
        answer(401, &[], &refused),
        Err(Failure::KeyRefused)
    ));
    // A sign-in page or a proxy between the two is something that passes.
    for (status, body) in [
        (401, "<html>Sign in</html>"),
        (403, "{\"error\":\"blocked\"}"),
        (404, ""),
        (302, ""),
        (200, "<html>Sign in</html>"),
        (500, &refused.replace(KEY_REFUSED, "internal_error")),
    ] {
        assert!(
            matches!(answer(status, &[], body), Err(Failure::Away { .. })),
            "{status}"
        );
    }
    let not_shared = json!({"kind": "not_found", "message": "gone"}).to_string();
    let Err(Failure::Refused { kind, message }) = answer(404, &[], &not_shared) else {
        panic!("a Labby's own refusal was not seen as one");
    };
    assert_eq!((kind.as_str(), message.as_str()), ("not_found", "gone"));
}

#[test]
fn the_wait_another_labby_asks_for_is_read() {
    for status in [429, 503] {
        let Err(Failure::Away {
            retry_after,
            at_once,
            ..
        }) = answer(status, &[("retry-after", "30")], "")
        else {
            panic!("{status}");
        };
        assert_eq!(
            (retry_after, at_once),
            (Some(Duration::from_secs(30)), false)
        );
    }
}
