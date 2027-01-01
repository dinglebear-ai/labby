use super::*;

#[test]
fn browser_url_follows_the_login_callback() {
    let url = |text: &str| Some(Url::parse(text).unwrap());
    let mut config = AuthConfig {
        public_url: url("https://gateway.example/labby/"),
        ..AuthConfig::default()
    };
    config.google.callback_path = GOOGLE_CALLBACK_PATH.into();
    let login = |config: &AuthConfig| config.browser_url("/auth/login");
    assert_eq!(
        login(&config),
        url("https://gateway.example/labby/auth/login")
    );
    assert!(!config.browser_uses_another_address());

    config.google.callback_url = url("https://web.example/ui/auth/google/callback");
    assert_eq!(login(&config), url("https://web.example/ui/auth/login"));
    assert!(config.browser_uses_another_address());

    config.google.callback_url = url("https://gateway.example/labby/auth/google/callback");
    assert_eq!(
        login(&config),
        url("https://gateway.example/labby/auth/login")
    );
    assert!(!config.browser_uses_another_address());

    // The Google callback says nothing about another provider's logins.
    config.google.callback_url = url("https://web.example/auth/google/callback");
    config.inbound_provider = Some(InboundProviderKind::Oidc);
    assert_eq!(
        login(&config),
        url("https://gateway.example/labby/auth/login")
    );

    config.public_url = None;
    assert_eq!(login(&config), None);
}
