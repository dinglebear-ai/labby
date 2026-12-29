use super::*;

const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn variables(extra: &[(&str, &str)]) -> HashMap<String, String> {
    [
        ("HOME", "/home/someone"),
        ("LABBY_AUTH_MODE", "oauth"),
        ("LABBY_AUTH_ADMIN_EMAIL", "owner@example.com"),
        ("LABBY_TOKEN_ENCRYPTION_KEY", KEY),
        ("LABBY_PUBLIC_URL", "https://labby.example.com"),
        ("LABBY_GOOGLE_CLIENT_ID", "client-id-value"),
        ("LABBY_GOOGLE_CLIENT_SECRET", "client-secret-value"),
    ]
    .iter()
    .chain(extra)
    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
    .collect()
}

fn provider<'a>(answer: &'a SignInProviders, id: &str) -> &'a SignInProvider {
    answer
        .providers
        .iter()
        .find(|provider| provider.id == id)
        .unwrap()
}

#[test]
fn the_provider_in_use_returns_to_the_public_address() {
    let answer = providers(&LabConfig::default(), &variables(&[]));
    assert_eq!(answer.problem, None);
    assert!(answer.browser_sign_in);
    assert!(!answer.token_sign_in);
    assert_eq!(
        answer.public_address.as_deref(),
        Some("https://labby.example.com")
    );
    let google = provider(&answer, "google");
    assert_eq!(google.state, SignInState::InUse);
    assert_eq!(
        google.return_address.as_deref(),
        Some("https://labby.example.com/auth/google/callback")
    );
    assert_eq!(google.return_address_setting, None);
    assert_eq!(google.warning, None);
    assert_eq!(provider(&answer, "oidc").state, SignInState::NotSetUp);
}

#[test]
fn a_return_address_on_another_host_is_a_warning_with_the_way_out() {
    let answer = providers(
        &LabConfig::default(),
        &variables(&[(
            GOOGLE_CALLBACK_URL,
            "https://old.example.com/auth/google/callback",
        )]),
    );
    let google = provider(&answer, "google");
    assert_eq!(
        google.return_address.as_deref(),
        Some("https://old.example.com/auth/google/callback")
    );
    assert_eq!(google.return_address_setting, Some(GOOGLE_CALLBACK_URL));
    let warning = google.warning.as_ref().unwrap();
    assert!(warning.message.contains("https://old.example.com"));
    assert!(warning.message.contains("https://labby.example.com"));
    assert!(warning.steps[0].contains("https://labby.example.com/auth/google/callback"));
}

#[test]
fn a_return_address_on_the_public_host_is_no_warning() {
    let answer = providers(
        &LabConfig::default(),
        &variables(&[(
            GOOGLE_CALLBACK_URL,
            "https://labby.example.com/auth/google/callback",
        )]),
    );
    assert_eq!(provider(&answer, "google").warning, None);
}

#[test]
fn no_client_id_or_secret_is_returned() {
    let answer = providers(&LabConfig::default(), &variables(&[]));
    let text = serde_json::to_string(&answer).unwrap();
    assert!(!text.contains("client-id-value"));
    assert!(!text.contains("client-secret-value"));
    assert!(!text.contains(KEY));
}

#[test]
fn a_provider_with_some_of_its_settings_says_which_are_missing() {
    let answer = providers(
        &LabConfig::default(),
        &variables(&[
            ("LABBY_AUTH_PROVIDER", "google"),
            ("LABBY_OIDC_CLIENT_ID", "labby"),
        ]),
    );
    let oidc = provider(&answer, "oidc");
    assert_eq!(oidc.state, SignInState::Incomplete);
    let missing: Vec<_> = oidc
        .settings
        .iter()
        .filter(|setting| !setting.set)
        .map(|setting| setting.name)
        .collect();
    assert_eq!(missing, ["LABBY_OIDC_ISSUER_URL"]);
}

#[test]
fn a_linear_server_stands_in_for_a_client_id() {
    let answer = providers(
        &LabConfig::default(),
        &variables(&[
            ("LABBY_AUTH_PROVIDER", "google"),
            ("LABBY_LINEAR_WORKSPACE_ID", "workspace"),
            (LINEAR_UPSTREAM, "linear"),
        ]),
    );
    assert_eq!(provider(&answer, "linear").state, SignInState::Ready);
}

#[test]
fn without_browser_sign_in_nothing_is_in_use() {
    let answer = providers(
        &LabConfig::default(),
        &HashMap::from([
            ("HOME".to_owned(), "/home/someone".to_owned()),
            ("LABBY_MCP_HTTP_TOKEN".to_owned(), "token-value".to_owned()),
        ]),
    );
    assert!(!answer.browser_sign_in);
    assert!(answer.token_sign_in);
    assert_eq!(answer.public_address, None);
    assert_eq!(answer.problem, None);
    assert!(answer.providers.iter().all(
        |provider| provider.state == SignInState::NotSetUp && provider.return_address.is_none()
    ));
}

#[test]
fn settings_labby_refuses_are_reported_as_the_problem() {
    let mut settings = variables(&[]);
    settings.remove("LABBY_PUBLIC_URL");
    let answer = providers(&LabConfig::default(), &settings);
    assert!(!answer.browser_sign_in);
    assert!(answer.problem.unwrap().contains("LABBY_PUBLIC_URL"));
}

#[test]
fn invalid_public_and_callback_addresses_are_not_echoed() {
    for name in ["LABBY_PUBLIC_URL", GOOGLE_CALLBACK_URL] {
        let answer = providers(
            &LabConfig::default(),
            &variables(&[(name, "https://hidden@example.org/callback?hidden#hidden")]),
        );
        assert!(!serde_json::to_string(&answer).unwrap().contains("hidden"));
    }
}
