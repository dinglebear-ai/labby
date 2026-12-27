use super::*;

const A: &str = "https://a.example";
const B: &str = "https://b.example";

fn saved(body: &str) -> SavedToken {
    let directory = tempfile::tempdir().unwrap();
    let env = directory.path().join(".env");
    std::fs::write(&env, body).unwrap();
    SavedToken::read(&env).unwrap()
}

#[test]
fn a_connection_token_is_bound_to_its_saved_server() {
    let client = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n");
    for same in [A, "https://A.example/", "https://a.example:443/mcp"] {
        assert_eq!(client.token_for(same), Some("t"), "{same}");
    }
    for other in [
        B,
        "https://a.example:8443",
        "https://a.example.b.example",
        "http://127.0.0.1:8765",
        "not a url",
    ] {
        assert_eq!(client.token_for(other), None, "{other}");
    }
}

#[test]
fn a_servers_token_is_bound_to_that_servers_addresses() {
    let server = saved(
        "LABBY_AUTH_MODE=bearer\nLABBY_MCP_HTTP_PORT=9000\nLABBY_PUBLIC_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n",
    );
    assert_eq!(server.token_for(A), Some("t"));
    assert_eq!(server.token_for("http://localhost:9000"), Some("t"));
    assert_eq!(server.token_for("http://[::1]:9000"), Some("t"));
    assert_eq!(server.token_for("http://127.0.0.1:8765"), None);
    assert_eq!(server.token_for(B), None);
    // A token with nothing to say whose it is belongs to no destination.
    let unbound = saved("LABBY_MCP_HTTP_TOKEN=t\n");
    assert_eq!(unbound.token_for(A), None);
    assert_eq!(unbound.token_for("http://127.0.0.1:8765"), None);
}

#[test]
fn the_first_assignment_and_blank_values_follow_dotenv_loading() {
    let twice = saved(
        "LABBY_SERVER_URL=https://a.example\nLABBY_SERVER_URL=https://b.example\nexport LABBY_MCP_HTTP_TOKEN='t'\n",
    );
    assert_eq!(twice.token_for(A), Some("t"));
    assert_eq!(twice.token_for(B), None);
    assert_eq!(saved("LABBY_MCP_HTTP_TOKEN=\"  \"\n").token(), None);
    assert_eq!(saved("").token(), None);
}

#[test]
fn unreadable_settings_are_an_error_and_a_missing_file_is_empty() {
    let directory = tempfile::tempdir().unwrap();
    let env = directory.path().join(".env");
    assert!(SavedToken::read(&env).unwrap().token().is_none());
    std::fs::write(&env, "LABBY_MCP_HTTP_TOKEN='secret-value").unwrap();
    let Err(error) = SavedToken::read(&env) else {
        unreachable!("an invalid file must not read as empty")
    };
    assert!(!error.to_string().contains("secret-value"));
}

#[test]
fn a_client_connection_replaces_only_its_own_credential() {
    let client = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n");
    assert!(client.ensure_client_token_replaceable("").is_ok());
    assert!(client.ensure_client_token_replaceable("new").is_ok());
    for server in [
        "LABBY_AUTH_MODE=bearer\nLABBY_MCP_HTTP_TOKEN=t\n",
        "LABBY_MCP_HTTP_TOKEN=t\n",
    ] {
        let server = saved(server);
        assert!(server.ensure_client_token_replaceable("").is_err());
        assert!(server.ensure_client_token_replaceable("new").is_err());
        assert!(server.ensure_client_token_replaceable("t").is_ok());
    }
    // An OAuth server without a static token must not gain a gateway's one.
    let oauth = saved("LABBY_AUTH_MODE=oauth\nLABBY_MCP_HTTP_TOKEN=\n");
    assert!(oauth.ensure_client_token_replaceable("").is_ok());
    assert!(oauth.ensure_client_token_replaceable("new").is_err());
}

#[test]
fn a_local_server_never_takes_over_a_foreign_connection() {
    let own = ServerAddress {
        host: Some("127.0.0.1".into()),
        port: Some(8765),
        public_url: None,
    };
    let bearer = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n");
    assert_eq!(bearer.other_server(&own, true), Some(A));
    assert_eq!(bearer.other_server(&own, false), Some(A));
    let oauth = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=\n");
    assert_eq!(oauth.other_server(&own, true), Some(A));
    assert_eq!(oauth.other_server(&own, false), None);

    // The local server's own address, by listener or by public URL.
    let local = saved("LABBY_SERVER_URL=http://127.0.0.1:8765\n");
    assert_eq!(local.other_server(&own, true), None);
    let public = ServerAddress {
        public_url: Some("https://a.example/".into()),
        ..own.clone()
    };
    assert_eq!(oauth.other_server(&public, true), None);

    // A server that already uses the saved token keeps it.
    let both = saved(
        "LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\nLABBY_AUTH_MODE=bearer\n",
    );
    assert_eq!(both.other_server(&own, true), None);
}
