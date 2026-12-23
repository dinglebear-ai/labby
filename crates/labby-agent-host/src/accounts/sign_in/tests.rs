use std::path::Path;

use super::super::tests::{fixture, owner};
use super::super::{CLAUDE_TOKEN_ENV, CODEX_HOME_ENV};
use super::*;
use crate::AccountResolver as _;

fn signing_in() -> (tempfile::TempDir, Accounts) {
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/accounts/sign_in/fake_login.py");
    let (dir, accounts) = fixture();
    (
        dir,
        accounts
            .with_claude_program(&fake)
            .with_codex_program(&fake),
    )
}

fn new(provider: ProviderKind, label: &str) -> SignInFor {
    SignInFor::New {
        provider,
        label: label.into(),
    }
}

fn code(value: &str) -> Option<SecretValue> {
    Some(SecretValue::new(value))
}

fn made_up_token() -> String {
    format!("sk-ant-oat01-{}", "made-up_".repeat(12))
}

/// Homes a sign-in left in `dir`.
fn homes(dir: &tempfile::TempDir) -> usize {
    std::fs::read_dir(dir.path().join("codex")).map_or(0, Iterator::count)
}

#[tokio::test]
async fn claude_signs_in_with_the_code_from_its_page() {
    let (_dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let started = accounts
        .sign_in(&jake, new(ProviderKind::Claude, "work"))
        .await
        .unwrap();
    assert!(started.needs_code);
    assert_eq!(started.user_code, None);
    let link = "https://claude.example/oauth/authorize?code=true&state=";
    assert_eq!(started.url, format!("{link}{}", "s".repeat(300)));

    // A code cut short is turned down, and the same sign-in takes the next.
    let short = accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("short"))
        .await
        .unwrap_err();
    assert!(
        short.to_string().contains("including the # in the middle"),
        "{short}"
    );
    let SignInStatus::Done { account } = accounts
        .finish_sign_in(&jake, &started.sign_in_id, code(" good#state\n"))
        .await
        .unwrap()
    else {
        panic!("not signed in");
    };
    assert_eq!(account.label, "work");
    assert!(account.is_default);
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.env[CLAUDE_TOKEN_ENV].expose(), made_up_token());
}

#[tokio::test]
async fn a_failed_claude_sign_in_says_why_without_the_token() {
    let (_dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let started = accounts
        .sign_in(&jake, new(ProviderKind::Claude, "work"))
        .await
        .unwrap();
    let error = accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("bad#state"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("OAuth error: Invalid code [hidden]"),
        "{error}"
    );
    assert!(accounts.list(&jake, None).await.unwrap().is_empty());
    let over = accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("good#state"))
        .await
        .unwrap_err();
    assert!(matches!(over, AgentHostError::NotFound(_)));
}

#[tokio::test]
async fn codex_is_added_once_its_owner_approves() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let started = accounts
        .sign_in(&jake, new(ProviderKind::Codex, "work"))
        .await
        .unwrap();
    assert!(!started.needs_code);
    assert_eq!(started.url, "https://auth.example/codex/device");
    assert_eq!(started.user_code.as_deref(), Some("ABCD-12345"));
    assert!(accounts.list(&jake, None).await.unwrap().is_empty());

    let codex = dir.path().join("codex");
    let home = std::fs::read_dir(&codex)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(home.join("approve"), "").unwrap();
    let SignInStatus::Done { account } = accounts
        .finish_sign_in(&jake, &started.sign_in_id, None)
        .await
        .unwrap()
    else {
        panic!("not signed in");
    };
    let launch = accounts
        .resolve(&jake, ProviderKind::Codex, Some(&account.id))
        .await
        .unwrap();
    assert_eq!(launch.env[CODEX_HOME_ENV].expose(), home.to_str().unwrap());

    // Signing the same account in again keeps its home, also when cancelled.
    let again = accounts
        .sign_in(&jake, SignInFor::Existing(account.id.clone()))
        .await;
    if let Ok(again) = again {
        accounts.cancel_sign_in(&jake, &again.sign_in_id);
    }
    assert!(home.join("auth.json").is_file());
}

#[tokio::test]
async fn a_cancelled_or_refused_codex_sign_in_leaves_nothing() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let started = accounts
        .sign_in(&jake, new(ProviderKind::Codex, "work"))
        .await
        .unwrap();
    assert_eq!(homes(&dir), 1);
    accounts.cancel_sign_in(&jake, &started.sign_in_id);
    for _ in 0..100 {
        if homes(&dir) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(homes(&dir), 0);

    std::fs::write(dir.path().join("refuse"), "").unwrap();
    let error = accounts
        .sign_in(&jake, new(ProviderKind::Codex, "work"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("device code request failed with status 403"),
        "{error}"
    );
    assert_eq!(homes(&dir), 0);
}

#[tokio::test]
async fn a_sign_in_belongs_to_its_owner_and_a_new_one_replaces_it() {
    let (_dir, accounts) = signing_in();
    let (jake, ada) = (owner("user-jake"), owner("user-ada"));
    let first = accounts
        .sign_in(&jake, new(ProviderKind::Claude, "work"))
        .await
        .unwrap();
    accounts.cancel_sign_in(&ada, &first.sign_in_id);
    let foreign = accounts
        .finish_sign_in(&ada, &first.sign_in_id, code("good#state"))
        .await
        .unwrap_err();
    assert!(matches!(foreign, AgentHostError::NotFound(_)));

    let second = accounts
        .sign_in(&jake, new(ProviderKind::Claude, "work"))
        .await
        .unwrap();
    let replaced = accounts
        .finish_sign_in(&jake, &first.sign_in_id, code("good#state"))
        .await
        .unwrap_err();
    assert!(matches!(replaced, AgentHostError::NotFound(_)));
    accounts
        .finish_sign_in(&jake, &second.sign_in_id, code("good#state"))
        .await
        .unwrap();
    let taken = accounts
        .sign_in(&jake, new(ProviderKind::Claude, "work"))
        .await
        .unwrap_err();
    assert!(matches!(taken, AgentHostError::Conflict(_)));
}

#[tokio::test]
async fn signing_in_again_replaces_a_claude_token() {
    let (_dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let old = accounts
        .add_claude(&jake, "work", SecretValue::new("old-token"))
        .await
        .unwrap();
    let started = accounts
        .sign_in(&jake, SignInFor::Existing(old.id.clone()))
        .await
        .unwrap();
    accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("good#state"))
        .await
        .unwrap();
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.account_id, old.id);
    assert_eq!(launch.env[CLAUDE_TOKEN_ENV].expose(), made_up_token());
}

#[tokio::test]
async fn a_missing_program_is_named() {
    let (dir, accounts) = fixture();
    let accounts = accounts.with_codex_program("labby-no-such-codex");
    let error = accounts
        .sign_in(&owner("user-jake"), new(ProviderKind::Codex, "work"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("`labby-no-such-codex` is not installed"),
        "{error}"
    );
    assert_eq!(homes(&dir), 0);
}
