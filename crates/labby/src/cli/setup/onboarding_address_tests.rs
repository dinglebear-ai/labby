use super::*;

#[test]
fn a_local_http_server_is_set_up_with_the_bearer_token() {
    let local = url::Url::parse("http://127.0.0.1:8765").unwrap();
    let remote = url::Url::parse("https://labby.example").unwrap();
    for requested in [None, Some(SetupOauthArg::None)] {
        assert_eq!(
            client_auth_for(&local, requested).unwrap(),
            Some(ClientAuth::Bearer)
        );
    }
    assert!(client_auth_for(&local, Some(SetupOauthArg::Google)).is_err());

    assert_eq!(client_auth_for(&remote, None).unwrap(), None);
    assert_eq!(
        client_auth_for(&remote, Some(SetupOauthArg::Google)).unwrap(),
        Some(ClientAuth::OAuth)
    );
}

#[test]
fn a_listen_address_that_cannot_be_one_is_refused() {
    for host in [
        "127.0.0.1",
        "0.0.0.0",
        "::1",
        "[::1]",
        "labby.local",
        " localhost ",
    ] {
        assert_eq!(validate_host(host).unwrap(), host.trim());
    }
    for host in [
        "",
        "999.1.1.1",
        "8765",
        "127.0.0.1:9000",
        "localhost:9000",
        "two words",
        "http://127.0.0.1",
        "host/path",
    ] {
        assert!(validate_host(host).is_err(), "{host:?}");
    }
}

#[test]
fn the_listener_questions_offer_what_the_server_uses_now() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert_eq!(offered(&root), (DEFAULT_HOST.to_string(), DEFAULT_PORT));

    std::fs::write(
        root.join("config.toml"),
        "[mcp]\nhost = '192.0.2.30'\nport = 9345\n",
    )
    .unwrap();
    std::fs::write(root.join(".env"), "LABBY_MCP_HTTP_PORT=9456\n").unwrap();
    assert_eq!(offered(&root), ("192.0.2.30".to_string(), 9456));

    // Values that setup would refuse are asked for again.
    std::fs::write(
        root.join(".env"),
        "LABBY_MCP_HTTP_HOST=999.1.1.1\nLABBY_MCP_HTTP_PORT=0\n",
    )
    .unwrap();
    assert_eq!(offered(&root), (DEFAULT_HOST.to_string(), DEFAULT_PORT));
}

fn offered(root: &Path) -> (String, u16) {
    read_saved_server(root).unwrap().listener()
}
