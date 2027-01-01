use super::*;

#[test]
fn managed_server_taking_over_a_client_env_gets_its_own_token_and_address() {
    for connection in [
        "LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=token-a\n",
        "LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=\n",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let env = root.join(".env");
        std::fs::write(&env, connection).unwrap();
        let token = configure_server_env(&env, &server_plan(root)).unwrap();
        let token = token.expect("bearer token");
        assert_eq!(token.len(), 64);
        assert_eq!(
            read_env(&env, "LABBY_MCP_HTTP_TOKEN").as_deref(),
            Some(token.as_str())
        );
        assert_eq!(
            read_env(&env, "LABBY_SERVER_URL").as_deref(),
            Some("http://127.0.0.1:8765")
        );
        // The next run keeps both.
        let again = configure_server_env(&env, &server_plan(env.parent().unwrap().into()));
        assert_eq!(again.unwrap().as_deref(), Some(token.as_str()));
    }
}

/// The saved address is how the CLI on this computer finds the server.
#[test]
fn the_saved_address_of_this_server_moves_with_its_port() {
    for (saved, expected) in [
        ("http://127.0.0.1:8765", "http://127.0.0.1:9321"),
        ("http://localhost:8765/", "http://127.0.0.1:9321"),
        // Not where this server listened.
        ("http://127.0.0.1:7000", "http://127.0.0.1:7000"),
        ("https://labby.example.com", "https://labby.example.com"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let env = root.join(".env");
        let mut plan = server_plan(root);
        plan.public_url = Some("https://labby.example.com".into());
        configure_server_env(&env, &plan).unwrap();
        merge_env(&env, vec![EnvEntry::new("LABBY_SERVER_URL", saved).force()]).unwrap();
        plan.port = 9321;
        plan.public_url = None;
        configure_server_env(&env, &plan).unwrap();
        assert_eq!(
            read_env(&env, "LABBY_SERVER_URL").as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn a_preserved_oauth_mode_keeps_the_https_rule_for_a_new_public_url() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(root.join(".env"), "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=google\nLABBY_GOOGLE_CLIENT_ID=id\nLABBY_GOOGLE_CLIENT_SECRET=secret\nLABBY_AUTH_ADMIN_EMAIL=admin@example.com\n").unwrap();
    let mut plan = server_plan(root.to_path_buf());
    plan.preserve.auth = true;
    plan.public_url = Some("http://labby.internal:8765".into());
    assert!(resolve_existing_native_defaults(&mut plan, root).is_err());
    plan.oauth = None;
    plan.public_url = Some("https://labby.example.com".into());
    assert!(resolve_existing_native_defaults(&mut plan, root).is_ok());
}

#[test]
fn switching_sign_in_clears_every_other_provider_and_nothing_else() {
    const OTHER_ENV: &str = "LABBY_LINEAR_WEBHOOK_SECRET=webhook-secret\nLINEAR_API_KEY=linear-api-key\nGOOGLE_API_KEY=google-api-key\n";
    let admin_email = || "admin@example.com".to_string();
    for (target, oauth) in [
        (None, None),
        (
            Some("google"),
            Some(OAuthConfig::Google {
                client_id: "google-client-id".into(),
                client_secret: "google-client-secret".into(),
                admin_email: admin_email(),
            }),
        ),
        (
            Some("authelia"),
            Some(OAuthConfig::Authelia {
                issuer_url: "https://auth.example.com".into(),
                client_id: "authelia-client-id".into(),
                client_secret: "authelia-client-secret".into(),
                admin_email: admin_email(),
            }),
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let env = root.join(".env");
        let mut before = format!(
            "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=oidc\nLABBY_AUTH_ADMIN_EMAIL=admin@example.com\nLABBY_PUBLIC_URL=https://labby.example.com\n{OTHER_ENV}"
        );
        for (key, value) in PROVIDER_ENV.iter().flat_map(|(_, settings)| *settings) {
            before.push_str(&format!("{key}={value}\n"));
        }
        std::fs::write(&env, &before).unwrap();

        let mut plan = server_plan(root.clone());
        if oauth.is_some() {
            plan.server_auth = Some(SetupAuthArg::OAuth);
            plan.public_url = Some("https://labby.example.com".into());
        }
        plan.oauth = oauth;
        configure_server_env(&env, &plan).unwrap();

        for (provider, settings) in PROVIDER_ENV {
            for (key, value) in settings {
                let expected = if Some(provider) == target { *value } else { "" };
                assert_eq!(
                    read_env(&env, key).as_deref(),
                    Some(expected),
                    "{key} after switching to {target:?}"
                );
            }
        }
        for (key, value) in [
            ("LABBY_PUBLIC_URL", "https://labby.example.com"),
            ("LABBY_LINEAR_WEBHOOK_SECRET", "webhook-secret"),
            ("LINEAR_API_KEY", "linear-api-key"),
            ("GOOGLE_API_KEY", "google-api-key"),
        ] {
            assert_eq!(
                read_env(&env, key).as_deref(),
                Some(value),
                "{key} belongs to no sign-in provider"
            );
        }
        assert!(
            std::fs::read_dir(&root)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".env.bak."))
                .any(|entry| std::fs::read_to_string(entry.path()).unwrap() == before),
            "the file as it was before the switch stays in a backup"
        );

        // The saved file is a complete configuration of the chosen sign-in alone.
        let saved = std::fs::read_to_string(&env).unwrap();
        let mut variables = dotenvy::from_read_iter(saved.as_bytes())
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        variables.push(("LABBY_HOME".into(), root.to_str().unwrap().into()));
        let resolved = crate::config::resolve_auth_with_env(None, variables).unwrap();
        assert_eq!(
            resolved.inbound_provider.map(|provider| provider.as_str()),
            target
        );
        assert_eq!(
            (
                resolved.google.client_id.is_empty(),
                resolved.authelia.is_none(),
                resolved.linear.is_none(),
                resolved.oidc.is_none(),
            ),
            (
                target != Some("google"),
                target != Some("authelia"),
                true,
                true
            )
        );
    }
}

#[test]
fn switching_sign_in_keeps_a_provider_variable_that_config_toml_names() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let env = root.join(".env");
    std::fs::write(
            &env,
            "LABBY_AUTH_MODE=oauth\nLABBY_AUTH_PROVIDER=google\nLABBY_GOOGLE_CLIENT_ID=google-client-id\nLABBY_GOOGLE_CLIENT_SECRET=google-client-secret\n",
        )
        .unwrap();
    std::fs::write(
        root.join("config.toml"),
        r#"
# LABBY_GOOGLE_CLIENT_ID in a comment names nothing.
[[upstream]]
name = "google-calendar"
url = "https://calendarmcp.googleapis.com/mcp/v1"
[upstream.oauth]
mode = "authorization_code_pkce"
scopes = ["https://www.googleapis.com/auth/calendar.events.readonly"]
[upstream.oauth.credential]
source = "google_provider"
[upstream.oauth.registration]
strategy = "preregistered"
client_id = "google-client-id"
client_secret_env = "LABBY_GOOGLE_CLIENT_SECRET"
"#,
    )
    .unwrap();

    configure_server_env(&env, &server_plan(root.clone())).unwrap();
    assert_eq!(
        read_env(&env, "LABBY_GOOGLE_CLIENT_SECRET").as_deref(),
        Some("google-client-secret"),
        "the upstream still reads this variable"
    );
    assert_eq!(
        read_env(&env, "LABBY_GOOGLE_CLIENT_ID").as_deref(),
        Some("")
    );
}
