#![allow(clippy::panic)]

use std::path::{Path, PathBuf};

use super::super::tests::{fixture, owner};
use super::super::{Account, CLAUDE_TOKEN_ENV, PoolChange, SignInFor, SignInStatus};
use super::*;
use crate::{AccountResolver as _, OwnerId, ProviderKind};

/// Accounts beside a user folder of their own, never the one of who runs this.
fn signing_in() -> (tempfile::TempDir, Accounts) {
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/accounts/sign_in/fake_login.py");
    let (dir, mut accounts) = fixture();
    let user = dir.path().join("user");
    std::fs::create_dir_all(user.join(".claude")).unwrap();
    std::fs::write(user.join(".claude/settings.json"), "{}").unwrap();
    accounts.machine.home = Some(user);
    (dir, accounts.with_claude_program(fake))
}

async fn finish(
    accounts: &Accounts,
    jake: &OwnerId,
    wanted: SignInFor,
    code: &str,
) -> Result<Account> {
    let started = accounts.sign_in(jake, wanted).await?;
    assert!(started.needs_code);
    assert!(started.url.starts_with("https://claude.example/oauth/"));
    let code = Some(SecretValue::new(code));
    match accounts
        .finish_sign_in(jake, &started.sign_in_id, code)
        .await?
    {
        SignInStatus::Done { account } => Ok(account),
        SignInStatus::Waiting => panic!("still waiting"),
    }
}

fn named(label: &str) -> SignInFor {
    SignInFor::NewClaudeCode(label.into())
}

fn home(dir: &tempfile::TempDir, account: &Account) -> PathBuf {
    dir.path().join("claude-logins").join(account.id.as_str())
}

fn homes(dir: &tempfile::TempDir) -> usize {
    std::fs::read_dir(dir.path().join("claude-logins")).map_or(0, Iterator::count)
}

#[tokio::test]
async fn claude_code_keeps_the_login_and_shares_the_rest() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let account = finish(&accounts, &jake, named("work"), "good#state")
        .await
        .unwrap();
    assert!(account.claude_code && account.is_default && !account.shared);
    let home = home(&dir, &account);
    assert_eq!(
        std::fs::read_to_string(home.join(LOGIN_FILE)).unwrap(),
        "good#state"
    );
    let user = dir.path().join("user/.claude");
    for name in ["projects", "sessions", "settings.json"] {
        assert_eq!(
            std::fs::read_link(home.join(name)).unwrap(),
            user.join(name)
        );
    }
    let record = accounts.owned(&jake, &account.id).await.unwrap();
    assert!(record.sealed.is_none(), "Labby holds nothing of the login");

    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.env.len(), 1);
    assert_eq!(
        launch.env[CLAUDE_CONFIG_ENV].expose(),
        home.to_str().unwrap()
    );
    assert!(accounts.check(&jake, &account.id).await.unwrap().ready);
    assert_eq!(accounts.usable().await.unwrap().len(), 1);

    std::fs::remove_file(home.join(LOGIN_FILE)).unwrap();
    let health = accounts.check(&jake, &account.id).await.unwrap();
    assert!(
        !health.ready && health.message.contains("sign in to it again"),
        "{health:?}"
    );

    accounts.remove(&jake, &account.id).await.unwrap();
    assert_eq!(homes(&dir), 0);
    assert!(user.join("projects").is_dir() && user.join("settings.json").is_file());
}

#[tokio::test]
async fn a_code_that_is_refused_says_why_and_leaves_nothing() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let started = accounts.sign_in(&jake, named("work")).await.unwrap();
    let say = |code: &str| Some(SecretValue::new(code));
    let half = accounts
        .finish_sign_in(&jake, &started.sign_in_id, say("half"))
        .await;
    let half = half.unwrap_err().to_string();
    assert!(half.contains("including the # in the middle"), "{half}");
    let bad = accounts
        .finish_sign_in(&jake, &started.sign_in_id, say("bad#state"))
        .await;
    let bad = bad.unwrap_err().to_string();
    assert!(bad.contains("That code wasn't accepted"), "{bad}");
    assert_eq!(accounts.list(&jake, None).await.unwrap(), []);
    assert_eq!(homes(&dir), 0);
}

#[tokio::test]
async fn an_account_with_a_token_stays_until_claude_code_has_its_login() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let old = accounts
        .add_claude(&jake, "work", SecretValue::new("old-token"))
        .await
        .unwrap();
    accounts.share(&jake, &old.id, true).await.unwrap();
    let to = || SignInFor::ToClaudeCode(old.id.clone());
    finish(&accounts, &jake, to(), "bad#state")
        .await
        .unwrap_err();
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert_eq!(launch.env[CLAUDE_TOKEN_ENV].expose(), "old-token");
    assert_eq!(homes(&dir), 0);

    let now = finish(&accounts, &jake, to(), "good#state").await.unwrap();
    assert_eq!(now.id, old.id);
    assert!(now.claude_code && now.is_default && !now.shared);
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, None)
        .await
        .unwrap();
    assert!(!launch.env.contains_key(CLAUDE_TOKEN_ENV));

    // Signed in again, it stays of that kind, and a failure keeps the login.
    let again = || SignInFor::Existing(old.id.clone());
    finish(&accounts, &jake, again(), "bad#state")
        .await
        .unwrap_err();
    assert!(accounts.check(&jake, &old.id).await.unwrap().ready);
    assert!(
        finish(&accounts, &jake, again(), "new#state")
            .await
            .unwrap()
            .claude_code
    );
}

#[tokio::test]
async fn chats_move_in_a_pool_but_the_login_is_not_shared() {
    let (_dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let one = finish(&accounts, &jake, named("one"), "a#b").await.unwrap();
    let two = finish(&accounts, &jake, named("two"), "a#b").await.unwrap();
    let three = accounts
        .add_claude(&jake, "three", SecretValue::new("token"))
        .await
        .unwrap();
    let ids = vec![one.id.clone(), two.id.clone(), three.id.clone()];
    let pool = accounts.create_pool(&jake, "all", ids).await.unwrap();
    let change = PoolChange {
        switch_at_limit: Some(true),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, change).await.unwrap();
    let limit = accounts
        .after_limit(&jake, &one.id, std::time::Instant::now())
        .await;
    let next = limit.unwrap().unwrap().next.unwrap();
    assert!(next.0 == two.id || next.0 == three.id);
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, Some(&one.id))
        .await
        .unwrap();
    accounts.copy_session(&launch, &two.id, "s").await.unwrap();

    let refused = accounts
        .share(&jake, &one.id, true)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("cannot be shared"), "{refused}");
    accounts.share(&jake, &pool.id, true).await.unwrap();
    let catalog = accounts.catalog(&jake).await.unwrap();
    assert_eq!(catalog.accounts.len(), 1);
    assert_eq!(catalog.pools[0].accounts, [three.id.clone()]);
    assert_eq!(catalog.pools[0].active, Some(three.id));
}

/// The one it replaces has the same folder, and deletes it when it stops.
#[tokio::test]
async fn a_sign_in_started_again_keeps_its_folder() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let old = accounts
        .add_claude(&jake, "work", SecretValue::new("old-token"))
        .await
        .unwrap();
    let to = || SignInFor::ToClaudeCode(old.id.clone());
    for _ in 0..5 {
        accounts.sign_in(&jake, to()).await.unwrap();
    }
    // Two at once: one of them is stopped, and neither waits for the other.
    let both = async { tokio::join!(accounts.sign_in(&jake, to()), accounts.sign_in(&jake, to())) };
    let (one, two) = tokio::time::timeout(std::time::Duration::from_secs(20), both)
        .await
        .unwrap();
    assert!(one.is_ok() || two.is_ok());
    let now = finish(&accounts, &jake, to(), "good#state").await.unwrap();
    assert!(now.claude_code);
    assert!(home(&dir, &now).join("projects").is_dir());

    // One that starts when the account is of this kind already keeps the login.
    accounts.sign_in(&jake, to()).await.unwrap();
    let last = accounts.sign_in(&jake, to()).await.unwrap();
    accounts.cancel_sign_in(&jake, &last.sign_in_id);
    drop(accounts.sign_ins.turn(&old.id).lock_owned().await);
    assert!(accounts.check(&jake, &old.id).await.unwrap().ready);
}

#[tokio::test]
async fn chats_are_shared_with_the_folder_the_token_accounts_use() {
    let (dir, mut accounts) = signing_in();
    // Labby's own variable does not reach the adapters.
    accounts.machine.claude_config = Some(dir.path().join("labbys"));
    let usual = dir.path().join("user/.claude");
    assert_eq!(accounts.shared_claude_folder().unwrap(), usual);

    let set = |name: &str, folder: &str| {
        let folder = dir.path().join(folder).to_string_lossy().into_owned();
        BTreeMap::from([(name.to_owned(), folder)])
    };
    let accounts = accounts.with_claude_env(&set("HOME", "other"));
    let other = dir.path().join("other/.claude");
    assert_eq!(accounts.shared_claude_folder().unwrap(), other);

    let accounts = accounts.with_claude_env(&set(CLAUDE_CONFIG_ENV, "configured"));
    let jake = owner("user-jake");
    let account = finish(&accounts, &jake, named("work"), "a#b")
        .await
        .unwrap();
    let projects = std::fs::read_link(home(&dir, &account).join("projects")).unwrap();
    assert_eq!(projects, dir.path().join("configured/projects"));
}

#[tokio::test]
async fn a_start_deletes_what_is_left_of_a_removed_account() {
    let (dir, accounts) = signing_in();
    let file = dir.path().join("accounts.sqlite3");
    let start = || {
        let sealer = std::sync::Arc::new(super::super::tests::TestSealer);
        Accounts::open(&file, dir.path().join("codex"), sealer).unwrap()
    };
    let mut kept = start().with_claude_program(accounts.claude_program.clone());
    kept.machine.home = accounts.machine.home.clone();
    let jake = owner("user-jake");
    let stays = finish(&kept, &jake, named("stays"), "a#b").await.unwrap();
    let gone = finish(&kept, &jake, named("gone"), "a#b").await.unwrap();
    kept.remove(&jake, &gone.id).await.unwrap();
    std::fs::create_dir_all(home(&dir, &gone)).unwrap();
    drop(kept);
    start();
    assert!(!home(&dir, &gone).exists());
    assert!(home(&dir, &stays).join(LOGIN_FILE).is_file());
}

/// As under Labby's own Linux service, which keeps `~/.claude` from itself.
#[tokio::test]
async fn accounts_share_a_folder_of_their_own_where_the_users_is_closed() {
    let (dir, mut accounts) = signing_in();
    let closed = dir.path().join("closed");
    std::fs::create_dir(&closed).unwrap();
    // A file, as the tests can run as root, whom no permission stops.
    std::fs::write(closed.join(".claude"), "").unwrap();
    accounts.machine.home = Some(closed);
    let jake = owner("user-jake");
    let one = finish(&accounts, &jake, named("one"), "a#b").await.unwrap();
    let two = finish(&accounts, &jake, named("two"), "a#b").await.unwrap();
    let shared = dir.path().join("claude-logins/shared/projects");
    for account in [&one, &two] {
        let projects = std::fs::read_link(home(&dir, account).join("projects")).unwrap();
        assert_eq!(projects, shared);
        assert!(accounts.check(&jake, &account.id).await.unwrap().ready);
    }
    accounts.remove(&jake, &one.id).await.unwrap();
    assert!(shared.is_dir());
}

#[tokio::test]
async fn an_account_removed_while_its_sign_in_is_stored_leaves_no_login() {
    let (dir, accounts) = signing_in();
    let jake = owner("user-jake");
    let account = accounts
        .add_claude(&jake, "work", SecretValue::new("old-token"))
        .await
        .unwrap();
    // The sign-in has its login and is past the point where it can be stopped.
    let storing = accounts.sign_ins.turn(&account.id).lock_owned().await;
    let (removing, by, id) = (accounts.clone(), jake.clone(), account.id.clone());
    let removed = tokio::spawn(async move { removing.remove(&by, &id).await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let home = home(&dir, &account);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(LOGIN_FILE), "live").unwrap();
    signed_in(&home).unwrap();
    assert!(!removed.is_finished());
    drop(storing);
    removed.await.unwrap().unwrap();
    assert!(!home.exists());
    assert_eq!(accounts.list(&jake, None).await.unwrap(), []);
}
