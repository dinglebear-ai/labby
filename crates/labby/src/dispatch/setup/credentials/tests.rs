use labby_auth::sqlite::StoredGoogleSignIn;

use super::*;

const NOW: i64 = 1_000;

fn config() -> LabConfig {
    toml::from_str(
        r#"
        [[upstream]]
        name = "notes"
        url = "https://notes.example.com/mcp"
        [upstream.oauth]
        mode = "authorization_code_pkce"
        registration = { strategy = "dynamic" }

        [[upstream]]
        name = "mail"
        url = "https://mail.example.com/mcp"
        [upstream.oauth]
        mode = "authorization_code_pkce"
        registration = { strategy = "dynamic" }
        credential = { source = "google_provider" }

        [[upstream]]
        name = "code"
        url = "https://code.example.com/mcp"
        bearer_token_env = "CODE_TOKEN"
        "#,
    )
    .unwrap()
}

fn stored(upstream: &str, subject: &str, expires_at: i64, renews: bool) -> StoredUpstreamSignIn {
    StoredUpstreamSignIn {
        upstream: upstream.to_owned(),
        subject: subject.to_owned(),
        scopes: Vec::new(),
        received_at: 500,
        expires_at,
        renews,
    }
}

fn listed(overview: SignInOverview, set: &[&str]) -> Vec<Credential> {
    let secrets = [SecretSetting {
        name: "LABBY_MCP_HTTP_TOKEN".to_owned(),
        description: "Token for clients".to_owned(),
        set: true,
    }];
    let answer = list(
        &config(),
        Ok(overview),
        &secrets,
        &|name| set.contains(&name),
        NOW,
    );
    assert_eq!(answer.problem, None);
    answer.credentials
}

fn find<'a>(credentials: &'a [Credential], id: &str) -> &'a Credential {
    credentials
        .iter()
        .find(|credential| credential.id == id)
        .unwrap_or_else(|| panic!("no {id}"))
}

#[test]
fn a_shared_sign_in_can_be_made_again_and_removed() {
    let found = listed(
        SignInOverview {
            upstream: vec![stored("notes", "gateway", 2_000, true)],
            ..SignInOverview::default()
        },
        &[],
    );
    let notes = find(&found, "sign_in:notes:gateway");
    assert_eq!(notes.state, CredentialState::Ok);
    assert_eq!(notes.owner, "Everyone here");
    assert_eq!(notes.expires_at.as_deref(), Some("1970-01-01T00:33:20Z"));
    assert_eq!(
        notes.sign_in_again.as_ref().unwrap().action,
        "gateway.oauth.start"
    );
    assert_eq!(notes.remove.as_ref().unwrap().action, "gateway.oauth.clear");
}

#[test]
fn a_past_date_is_only_an_end_when_labby_cannot_renew_it() {
    let found = listed(
        SignInOverview {
            upstream: vec![
                stored("notes", "gateway", 900, false),
                stored("notes", "person", 900, true),
            ],
            ..SignInOverview::default()
        },
        &[],
    );
    assert_eq!(
        find(&found, "sign_in:notes:gateway").state,
        CredentialState::Expired
    );
    assert_eq!(
        find(&found, "sign_in:notes:person").state,
        CredentialState::Ok
    );
}

#[test]
fn a_personal_sign_in_is_left_to_its_owner() {
    let found = listed(
        SignInOverview {
            upstream: vec![stored("notes", "person", 2_000, true)],
            ..SignInOverview::default()
        },
        &[],
    );
    let personal = find(&found, "sign_in:notes:person");
    assert_eq!(personal.owner, "One person");
    assert_eq!(personal.sign_in_again, None);
    assert_eq!(personal.remove, None);
    assert!(personal.change.is_some());
}

#[test]
fn a_server_nobody_signed_in_to_is_missing_one() {
    let found = listed(SignInOverview::default(), &[]);
    let notes = find(&found, "sign_in:notes:gateway");
    assert_eq!(notes.state, CredentialState::Missing);
    assert!(notes.sign_in_again.is_some());
    assert!(notes.remove.is_none());
    // It uses the Google account instead.
    assert!(!found.iter().any(|found| found.name == "mail"));
}

#[test]
fn the_sign_in_of_a_removed_server_is_unused() {
    let found = listed(
        SignInOverview {
            upstream: vec![stored("gone", "gateway", 2_000, true)],
            ..SignInOverview::default()
        },
        &[],
    );
    let gone = find(&found, "sign_in:gone:gateway");
    assert_eq!(gone.state, CredentialState::Unused);
    assert_eq!(gone.remove, None);
}

#[test]
fn a_google_account_names_the_servers_that_share_it() {
    let found = listed(
        SignInOverview {
            google: vec![StoredGoogleSignIn {
                subject: "g-1".to_owned(),
                email: Some("owner@example.com".to_owned()),
                scopes: Vec::new(),
                received_at: Some(1),
                expires_at: Some(2),
            }],
            ..SignInOverview::default()
        },
        &[],
    );
    let google = find(&found, "google:g-1");
    assert_eq!(google.owner, "owner@example.com");
    assert_eq!(google.used_by, ["Labby", "mail"]);
    assert_eq!(
        google.remove.as_ref().unwrap().params,
        json!({ "upstream": "mail", "confirm": true })
    );
}

#[test]
fn a_secret_setting_shows_its_users_and_whether_it_is_there() {
    let found = listed(SignInOverview::default(), &[]);
    let code = find(&found, "secret:CODE_TOKEN");
    assert_eq!(code.state, CredentialState::Missing);
    assert_eq!(code.used_by, ["code"]);
    assert_eq!(
        find(&found, "secret:LABBY_MCP_HTTP_TOKEN").used_by,
        ["Labby"]
    );
    let found = listed(SignInOverview::default(), &["CODE_TOKEN"]);
    assert_eq!(find(&found, "secret:CODE_TOKEN").state, CredentialState::Ok);
}

#[test]
fn an_unreadable_store_still_lists_the_settings() {
    let answer = list(&config(), Err("no".to_owned()), &[], &|_| true, NOW);
    assert_eq!(answer.problem.as_deref(), Some("no"));
    assert!(
        answer
            .credentials
            .iter()
            .any(|credential| credential.kind == CredentialKind::Secret)
    );
}
