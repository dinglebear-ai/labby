//! Which upstreams run with the installation's own access, and sharing them.
use super::{ConfigError, UpstreamConfig};
use serde_json::{Value, json};

fn upstream(fields: Value) -> UpstreamConfig {
    let mut value = json!({ "name": "service" });
    let object = value.as_object_mut().unwrap();
    object.extend(fields.as_object().unwrap().clone());
    serde_json::from_value(value).unwrap()
}

fn oauth(mode: &str) -> Value {
    json!({
        "mode": mode,
        "registration": { "strategy": "preregistered", "client_id": "client" },
    })
}

/// Everyone who calls gets the one account of the central Google sign-in.
fn google() -> Value {
    let mut google = oauth("authorization_code_pkce");
    google["credential"] = json!({ "source": "google_provider" });
    google["scopes"] = json!(["https://www.googleapis.com/auth/gmail.readonly"]);
    google["registration"]["client_secret_env"] = json!("GOOGLE_CLIENT_SECRET");
    google
}

#[test]
fn only_administrators_use_an_upstream_that_runs_with_the_installations_access() {
    let url = "https://service.example.test/mcp";
    for (case, fields, admin_only) in [
        ("local command", json!({ "command": "service" }), true),
        (
            "Unix socket",
            json!({ "socket_path": "/run/service.sock", "transport": "unix_socket", "url": "http://localhost/mcp" }),
            true,
        ),
        (
            "saved token",
            json!({ "url": url, "bearer_token_env": "SERVICE_TOKEN" }),
            true,
        ),
        (
            "header",
            json!({ "url": url, "headers": { "X-Key": "value" } }),
            true,
        ),
        (
            "header from the environment",
            json!({ "url": url, "headers_env": { "X-Key": "SERVICE_KEY" } }),
            true,
        ),
        (
            "query in the URL",
            json!({ "url": format!("{url}?key=value") }),
            true,
        ),
        ("nothing configured", json!({}), true),
        ("plain URL", json!({ "url": url }), false),
        (
            "own sign-in",
            json!({ "url": url, "oauth": oauth("authorization_code_pkce") }),
            false,
        ),
        (
            "central Google sign-in",
            json!({ "url": url, "oauth": google() }),
            true,
        ),
    ] {
        let mut config = upstream(fields);
        assert!(!config.share_with_members, "{case}: not shared by default");
        assert_eq!(config.is_admin_only(), admin_only, "{case}");
        config.share_with_members = true;
        assert!(!config.is_admin_only(), "{case}: shared");
    }
}

#[test]
fn sharing_is_written_only_when_it_is_on() {
    let mut config = upstream(json!({ "command": "service" }));
    assert!(
        !toml::to_string(&config)
            .unwrap()
            .contains("share_with_members")
    );
    config.share_with_members = true;
    let text = toml::to_string(&config).unwrap();
    assert!(text.contains("share_with_members = true"), "{text}");
    let read: UpstreamConfig = toml::from_str(&text).unwrap();
    assert!(read.share_with_members);
}

#[test]
fn an_upstream_with_a_sign_in_per_person_has_nothing_to_share() {
    let mut config = upstream(json!({
        "url": "https://service.example.test/mcp",
        "oauth": oauth("authorization_code_pkce"),
    }));
    config.validate().unwrap();
    config.share_with_members = true;
    assert!(matches!(
        config.validate(),
        Err(ConfigError::NothingToShare { name }) if name == "service"
    ));

    for fields in [
        json!({ "command": "service" }),
        json!({ "url": "https://service.example.test/mcp", "oauth": google() }),
    ] {
        let mut shared = upstream(fields);
        shared.share_with_members = true;
        shared.validate().unwrap();
    }
}
