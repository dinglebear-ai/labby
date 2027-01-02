use super::*;

#[test]
fn default_preferences_are_zero_flag_safe() {
    let cfg = ProxyPreferences::default();
    assert_eq!(cfg.exposure, ProxyExposure::Tailscale);
    assert_eq!(cfg.auth, ProxyAuthMode::Tailnet);
    assert_eq!(cfg.path, "/mcp");
    assert_eq!(cfg.port.fixed(), None);
    assert_eq!(cfg.port_range_start, 49_152);
    assert_eq!(cfg.port_range_end, 65_535);
    assert_eq!(cfg.bearer_token_env, "LABBY_PROXY_BEARER_TOKEN");
    cfg.validate().expect("default proxy preferences validate");
}

#[test]
fn toml_accepts_random_and_fixed_ports() {
    let random: ProxyPreferences = toml::from_str(r#"port = "random""#).unwrap();
    assert_eq!(random.port.fixed(), None);
    let fixed: ProxyPreferences = toml::from_str("port = 52177").unwrap();
    assert_eq!(fixed.port.fixed(), Some(52_177));
}

#[test]
fn local_tailnet_combination_is_rejected() {
    let cfg = ProxyPreferences {
        exposure: ProxyExposure::Local,
        ..ProxyPreferences::default()
    };
    assert_eq!(
        cfg.validate(),
        Err(ProxyConfigError::TailnetAuthRequiresTailscale)
    );
}

#[test]
fn public_funnel_requires_oauth_and_supported_port() {
    let mut cfg = ProxyPreferences {
        exposure: ProxyExposure::Funnel,
        ..ProxyPreferences::default()
    };
    assert_eq!(cfg.validate(), Err(ProxyConfigError::FunnelRequiresOauth));
    cfg.auth = ProxyAuthMode::Oauth;
    cfg.validate().unwrap();
    cfg.port = ProxyPortPreference::Fixed(9000);
    assert_eq!(
        cfg.validate(),
        Err(ProxyConfigError::InvalidFunnelPort { port: 9000 })
    );
    cfg.port = ProxyPortPreference::Fixed(8443);
    cfg.validate().unwrap();
}

#[test]
fn invalid_paths_are_rejected() {
    for path in ["", "/", "mcp", "/mcp?x=1", "/mcp#x", "/a/../b"] {
        let cfg = ProxyPreferences {
            path: path.to_string(),
            ..ProxyPreferences::default()
        };
        assert!(matches!(
            cfg.validate(),
            Err(ProxyConfigError::InvalidPath { .. })
        ));
    }
}

#[test]
fn invalid_environment_names_are_rejected() {
    let cfg = ProxyPreferences {
        inherit_env: vec!["GOOD_NAME".into(), "bad-name".into()],
        ..ProxyPreferences::default()
    };
    assert_eq!(
        cfg.validate(),
        Err(ProxyConfigError::InvalidEnvName {
            name: "bad-name".into()
        })
    );
}
