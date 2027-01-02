//! Settings together with the services that write or check them.

use super::*;

/// Auth resolution needs an absolute installation root. Supply it explicitly
/// without reading HOME or changing the process environment.
fn with_test_home(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    // Resolution only constructs paths; it never creates or opens this root.
    // Use the platform's absolute temp directory instead of Unix-only syntax.
    let home = std::env::temp_dir().join("labby-config-test-home");
    assert!(
        home.is_absolute(),
        "the OAuth fixture HOME must be absolute"
    );
    let mut env = vec![(
        "HOME".to_string(),
        home.to_str().expect("UTF-8 fixture HOME").to_owned(),
    )];
    env.extend(vars);
    env
}

#[cfg(feature = "gateway")]
fn parse_normalized_config(toml: &str) -> LabConfig {
    let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
    cfg.normalize_protected_mcp_routes().expect("normalize");
    cfg
}

/// A gateway write renders the whole config, so agents by name must render.
#[cfg(feature = "gateway")]
#[test]
fn a_gateway_write_keeps_other_acp_agents() {
    let raw = "[agent_host.codex]\ncommand = \"c\"\n\n[agent_host.zed-1]\ncommand = \"z\"\nargs = [\"a\"]\n[agent_host.zed-1.env]\nTOKEN = \"made-up\"\n\n[agent_host.agents]\ncommand = \"y\"\n";
    let cfg = parse_normalized_config(raw);
    assert_eq!(cfg.agent_host.agents.len(), 2);
    let again: LabConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(again.agent_host.agents.len(), 2);
    assert_eq!(again.agent_host.codex, cfg.agent_host.codex);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, raw).unwrap();
    crate::dispatch::gateway::config_store::write_gateway_config(&path, &cfg).unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("[agent_host.zed-1.env]"), "{after}");
}

#[test]
fn doctor_projection_uses_resolved_file_only_authelia_provider() {
    let cfg = AuthFileConfig {
        mode: Some("oauth".into()),
        public_url: Some("https://lab.example.com".into()),
        provider: Some("authelia".into()),
        authelia_issuer_url: Some("https://auth.example.com/application/o/labby".into()),
        authelia_client_id: Some("labby".into()),
        authelia_client_secret: Some("secret".into()),
        admin_email: Some("admin@example.com".into()),
        ..Default::default()
    };
    let resolved = resolve_auth_with_env(
        Some(&cfg),
        with_test_home([(
            "LABBY_TOKEN_ENCRYPTION_KEY".into(),
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".into(),
        )]),
    )
    .unwrap();
    let findings = crate::dispatch::doctor::run_auth_checks_with_config(Some(&resolved));
    let provider = findings
        .iter()
        .find(|finding| finding.check == "auth:provider")
        .unwrap();
    assert!(matches!(
        provider.severity,
        crate::dispatch::doctor::Severity::Ok
    ));
    assert!(provider.message.contains("authelia"));
    assert!(
        !findings
            .iter()
            .any(|finding| finding.check.starts_with("auth:google-")
                && matches!(finding.severity, crate::dispatch::doctor::Severity::Fail))
    );
}

#[cfg(feature = "gateway")]
#[test]
fn gateway_write_preserves_raw_depot_comments_and_unknown_fields() {
    use labby_gateway::gateway::config_store::GatewayConfigStore as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let depot = "[depot]\n# operator note\npublic_enabled=false\n[depot.future]\nvalue=42\n";
    std::fs::write(&path, depot).unwrap();
    let config: LabConfig = toml::from_str(depot).unwrap();
    let store = crate::dispatch::gateway::config_store::LabConfigStore::new(
        std::sync::Arc::new(std::sync::RwLock::new(config.clone())),
        path.clone(),
    );
    store.persist(&config.to_gateway_config()).unwrap();
    assert!(std::fs::read_to_string(path).unwrap().contains(depot));
}
