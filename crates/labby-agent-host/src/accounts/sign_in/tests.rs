#![allow(clippy::panic)]

use std::path::Path;

use super::super::tests::{fixture, owner};
use super::super::{CLAUDE_TOKEN_ENV, CODEX_HOME_ENV, pools};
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
        chatgpt: false,
    }
}

fn code(value: &str) -> Option<SecretValue> {
    Some(SecretValue::new(value))
}

fn made_up_token() -> String {
    format!("sk-ant-oat01-{}", "made-up_".repeat(12))
}

/// The home of the Codex sign-in under way in `dir`.
fn signing_in_home(dir: &tempfile::TempDir) -> std::path::PathBuf {
    std::fs::read_dir(dir.path().join("codex"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("/.sign-in-"))
        .unwrap()
}

/// Codex homes in `dir`, of accounts and of sign-ins.
fn homes(dir: &tempfile::TempDir) -> usize {
    std::fs::read_dir(dir.path().join("codex")).map_or(0, Iterator::count)
}

/// Agents can write in the shared temporary folder, also from a sandbox.
#[tokio::test]
async fn a_sign_in_keeps_its_settings_in_labbys_private_folder() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let started = accounts.sign_in(&jake, new(provider, "work")).await;
        let folder = signing_in_home(&dir);
        for private in [folder.as_path(), folder.parent().unwrap()] {
            let mode = private.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{}", private.display());
        }
        accounts.cancel_sign_in(&jake, &started.unwrap().sign_in_id);
        for _ in 0..200 {
            if homes(&dir) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(homes(&dir), 0, "the folder stayed");
    }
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

    let address = accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("https://claude.example/x"))
        .await
        .unwrap_err();
    assert!(
        address.to_string().contains("a page's address"),
        "{address}"
    );
    // Claude's own words come back, and the same sign-in takes the next code.
    let digits = accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("123456"))
        .await
        .unwrap_err();
    assert!(
        digits
            .to_string()
            .contains("looks like a verification code"),
        "{digits}"
    );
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

    // A lost answer can be asked for again.
    let again = accounts
        .finish_sign_in(&jake, &started.sign_in_id, None)
        .await
        .unwrap();
    assert_eq!(again, SignInStatus::Done { account });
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
    assert!(
        error.ends_with("start it again and paste the new code"),
        "{error}"
    );
    assert_eq!(accounts.list(&jake, None).await.unwrap(), []);
    let over = accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("good#state"))
        .await
        .unwrap_err();
    assert!(over.to_string().contains("OAuth error"), "{over}");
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
    assert_eq!(accounts.list(&jake, None).await.unwrap(), []);

    std::fs::write(signing_in_home(&dir).join("approve"), "").unwrap();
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
    let home = dir.path().join("codex").join(account.id.as_str());
    assert_eq!(launch.env[CODEX_HOME_ENV].expose(), home.to_str().unwrap());

    // Until the owner approves again, the account keeps the login it has.
    let login = home.join("auth.json");
    std::fs::write(&login, "old").unwrap();
    let again = accounts
        .sign_in(&jake, SignInFor::Existing(account.id.clone()))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&login).unwrap(), "old");
    accounts.cancel_sign_in(&jake, &again.sign_in_id);
    gone(&dir, 1).await;
    let again = accounts
        .sign_in(&jake, SignInFor::Existing(account.id.clone()))
        .await
        .unwrap();
    std::fs::write(signing_in_home(&dir).join("approve"), "").unwrap();
    accounts
        .finish_sign_in(&jake, &again.sign_in_id, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&login).unwrap(), "{}");
}

/// Wait until only `left` Codex homes are in `dir`.
async fn gone(dir: &tempfile::TempDir, left: usize) {
    for _ in 0..100 {
        if homes(dir) == left {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} Codex homes, not {left}", homes(dir));
}

#[tokio::test]
async fn removing_an_account_stops_its_sign_in() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let (account, _) = accounts.add_codex(&jake, "work").await.unwrap();
    let started = accounts
        .sign_in(&jake, SignInFor::Existing(account.id.clone()))
        .await
        .unwrap();
    accounts.remove(&jake, &account.id).await.unwrap();
    let over = accounts
        .finish_sign_in(&jake, &started.sign_in_id, None)
        .await
        .unwrap_err();
    assert!(matches!(over, AgentHostError::NotFound(_)));
    gone(&dir, 0).await;
}

#[tokio::test]
async fn only_old_sign_in_folders_are_cleared_at_the_start() {
    let (dir, accounts) = signing_in();
    let (account, _) = accounts
        .add_codex(&owner("user-jake"), "work")
        .await
        .unwrap();
    let root = dir.path().join("codex");
    let old = std::time::SystemTime::now() - Duration::from_hours(2);
    for name in [".sign-in-new", ".sign-in-old", account.id.as_str()] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        if name != ".sign-in-new" {
            let folder = std::fs::File::open(root.join(name)).unwrap();
            folder.set_modified(old).unwrap();
        }
    }
    codex::remove_left_behind(&root);
    assert!(root.join(".sign-in-new").is_dir());
    assert!(!root.join(".sign-in-old").exists());
    assert!(root.join(account.id.as_str()).is_dir());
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
    gone(&dir, 0).await;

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
    assert!(error.contains("ChatGPT's security settings"), "{error}");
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
async fn after_signing_in_again_the_old_logins_use_is_not_shown() {
    let (_dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let added = accounts.add_claude(&jake, "work", SecretValue::new("old-token"));
    let id = added.await.unwrap().id;
    let report = serde_json::json!({ "update": { "_meta": { "_claude/rateLimit": {
        "status": "allowed", "rateLimitType": "five_hour", "utilization": 0.4,
        "resetsAt": jiff::Timestamp::now().as_second() + 3600,
    }}}});
    let old_chat = std::time::Instant::now();
    accounts.note_update(&id, old_chat, &report);
    assert_eq!(accounts.usage(&jake, &id).await.unwrap().windows.len(), 1);
    let refused = || accounts.refused.lock().unwrap().contains_key(&id);
    let left_alone = pools::Refused {
        until: jiff::Timestamp::now() + Duration::from_hours(1),
        again: 0,
    };
    accounts
        .refused
        .lock()
        .unwrap()
        .insert(id.clone(), left_alone);
    let started = accounts
        .sign_in(&jake, SignInFor::Existing(id.clone()))
        .await
        .unwrap();
    accounts
        .finish_sign_in(&jake, &started.sign_in_id, code("good#state"))
        .await
        .unwrap();
    assert!(!refused());
    // The chat goes on under the old login, and says so again.
    accounts.note_update(&id, old_chat, &report);
    assert_eq!(accounts.usage(&jake, &id).await.unwrap().windows, []);
    accounts.note_update(&id, std::time::Instant::now(), &report);
    assert_eq!(accounts.usage(&jake, &id).await.unwrap().windows.len(), 1);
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
