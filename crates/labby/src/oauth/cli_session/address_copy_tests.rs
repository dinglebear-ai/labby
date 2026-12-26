use super::super::{server_url, setup_server_url};
use super::*;

#[test]
fn client_setup_uses_its_own_address_wording() {
    assert!(CLIENT_SETUP.https.starts_with("Client setup"));
    assert!(CLIENT_SETUP.origin.starts_with("Client setup"));
    assert!(CLIENT_SETUP.guidance.contains("--server-url"));
    assert!(!CLIENT_SETUP.guidance.contains("signing in"));
    assert!(BROWSER_SIGN_IN.https.starts_with("Browser sign-in"));
}

#[test]
fn client_setup_accepts_plain_http_only_on_this_computer() {
    for local in [
        "http://127.0.0.1:8765",
        "http://localhost:8765/",
        "http://[::1]:8765",
    ] {
        assert!(setup_server_url(local).is_ok(), "{local}");
        assert!(server_url(local).is_err(), "{local}");
    }
    assert!(setup_server_url("https://labby.example").is_ok());
    for refused in [
        "http://labby.example",
        "http://192.0.2.1:8765",
        "http://user:secret@127.0.0.1:8765",
        "http://127.0.0.1:8765/mcp",
        "ftp://127.0.0.1",
    ] {
        let error = setup_server_url(refused).unwrap_err().to_string();
        assert!(
            error.starts_with("Client setup needs"),
            "{refused}: {error}"
        );
    }
}
