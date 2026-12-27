use super::*;

fn request(dry_run: bool, token: Option<&str>) -> ProxySetupRequest {
    ProxySetupRequest {
        preferences: ProxyPreferences {
            auth: ProxyAuthMode::Bearer,
            port: ProxyPortPreference::Fixed(9443),
            bearer_token_env: "PROXY_TOKEN".into(),
            ..ProxyPreferences::default()
        },
        bearer_token: token.map(ToOwned::to_owned),
        dry_run,
    }
}

fn change<'a>(outcome: &'a ProxySetupOutcome, setting: &str) -> &'a ProxySetupChange {
    let mut found = outcome.changes.iter().filter(|c| c.setting == setting);
    let change = found
        .next()
        .unwrap_or_else(|| panic!("no {setting} in {:?}", outcome.changes));
    assert_eq!(found.next(), None);
    change
}

#[test]
fn a_dry_run_lists_the_changes_that_the_write_then_makes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let config = root.join("config.toml");
    let env = root.join(".env");
    std::fs::write(&config, "[mcp]\nport = 9876\n[proxy]\nport = 9000\n").unwrap();
    std::fs::write(&env, "PROXY_TOKEN=old-secret\nOTHER=keep\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    let preview = configure_at(&config, &env, request(true, Some("new-secret"))).unwrap();
    assert!(preview.changed);
    let port = change(&preview, "proxy.port");
    assert_eq!(port.file, config);
    assert_eq!(
        (port.before.as_deref(), &*port.after),
        (Some("9000"), "9443")
    );
    assert_eq!(change(&preview, "proxy.auth").before, None);
    let token = change(&preview, "PROXY_TOKEN");
    assert_eq!(token.file, env);
    assert_eq!(
        (token.before.as_deref(), &*token.after),
        (Some(REDACTED), REDACTED)
    );
    assert!(!format!("{preview:?}").contains("secret\""));
    #[cfg(unix)]
    {
        let mut modes = preview
            .changes
            .iter()
            .filter(|c| c.setting == "mode")
            .map(|c| (c.file.clone(), c.before.clone().unwrap(), c.after.clone()))
            .collect::<Vec<_>>();
        modes.sort();
        assert_eq!(
            modes,
            [
                (root.clone(), "0755".to_string(), "0700".to_string()),
                (env.clone(), "0644".to_string(), "0600".to_string()),
                (config.clone(), "0644".to_string(), "0600".to_string()),
            ]
        );
    }
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        "PROXY_TOKEN=old-secret\nOTHER=keep\n"
    );

    let written = configure_at(&config, &env, request(false, Some("new-secret"))).unwrap();
    let sorted = |outcome: &ProxySetupOutcome| {
        let mut changes = outcome
            .changes
            .iter()
            .map(|c| format!("{c:?}"))
            .collect::<Vec<_>>();
        changes.sort();
        changes
    };
    assert_eq!(sorted(&written), sorted(&preview));

    let again = configure_at(&config, &env, request(true, Some("new-secret"))).unwrap();
    assert_eq!(again.changes, Vec::new());
    assert!(!again.changed);
}
