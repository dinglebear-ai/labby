use super::super::{server_url, setup_server_url};
use super::*;

#[test]
fn each_caller_uses_its_own_address_wording() {
    assert!(CLIENT_SETUP.https.starts_with("Client setup"));
    assert!(CLIENT_SETUP.origin.starts_with("Client setup"));
    assert!(CLIENT_SETUP.guidance.contains("--server-url"));
    assert!(BROWSER_SIGN_IN.https.starts_with("Browser sign-in"));
    assert!(BROWSER_SIGN_IN.origin.starts_with("Browser sign-in"));
    // The shared token has no owner behind it, so it replaces no sign-in.
    assert!(!BROWSER_SIGN_IN.guidance.contains("TOKEN"));
}

#[test]
fn plain_http_is_taken_only_on_this_computer() {
    for local in [
        "http://127.0.0.1:8765",
        "http://127.0.0.2:8765",
        "http://localhost:8765/",
        "http://[::1]:8765",
        "https://labby.example",
    ] {
        assert!(setup_server_url(local).is_ok(), "{local}");
        assert!(server_url(local).is_ok(), "{local}");
    }
    for refused in [
        "http://labby.example",
        // Names that somebody else decides where to send.
        "http://localhost.example:8765",
        "http://localtest.me:8765",
        "http://127.0.0.1.nip.io:8765",
        // Other computers, also in the same home or tailnet.
        "http://192.168.1.10:8765",
        "http://100.100.10.10:8765",
        "http://192.0.2.1:8765",
        "http://0.0.0.0:8765",
        "http://[::ffff:192.0.2.1]:8765",
        "http://user:secret@127.0.0.1:8765",
        "http://127.0.0.1:8765/mcp",
        "http://127.0.0.1:8765/?next=1",
        "ftp://127.0.0.1",
    ] {
        let setup = setup_server_url(refused).unwrap_err().to_string();
        assert!(setup.contains("Client setup needs"), "{refused}: {setup}");
        let login = server_url(refused).unwrap_err().to_string();
        assert!(
            login.contains("Browser sign-in needs"),
            "{refused}: {login}"
        );
        assert!(!login.contains("secret"), "{refused}: {login}");
    }
}

#[tokio::test]
async fn a_labby_with_another_public_address_is_named_by_it() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
    drop(rustls::crypto::ring::default_provider().install_default());
    for (says, named) in [
        ("https://labby.example/mcp", Some("https://labby.example")),
        ("http://labby.example/mcp", None),
        ("https://user:secret@labby.example/mcp", None),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/.well-known/oauth-protected-resource/mcp"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"resource": says})),
            )
            .mount(&server)
            .await;
        let asked = server_url(&server.uri()).unwrap();
        let mismatch = labby_auth::upstream::types::OauthError::ResourceMismatch("other".into());
        let own = super::super::own_address(&asked, &mismatch.into()).await;
        assert_eq!(
            own.as_ref().map(super::super::failure::shown).as_deref(),
            named
        );
        if let Some(own) = own {
            let told = super::super::failure::other_address(&asked, &own).to_string();
            assert!(told.contains("https://labby.example"), "{told}");
        }
    }
}
