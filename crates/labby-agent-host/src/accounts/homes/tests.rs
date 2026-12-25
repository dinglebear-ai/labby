use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::super::tests::{TestSealer, fixture, owner};
use super::super::{Accounts, CODEX_HOME_ENV};
use crate::test_log::TestLog;
use crate::{AccountId, AccountLaunch, AccountResolver as _, SecretValue};

/// A Labby that starts on the accounts in `dir`.
fn start(dir: &Path) -> crate::Result<Accounts> {
    let file = dir.join("accounts.sqlite3");
    Accounts::open(&file, dir.join("codex"), Arc::new(TestSealer))
}

/// A Codex home with a login and a chat.
fn filled(home: &Path) -> PathBuf {
    std::fs::create_dir_all(home.join("sessions/2026")).unwrap();
    std::fs::write(home.join("auth.json"), "{}").unwrap();
    std::fs::write(home.join("sessions/2026/chat.jsonl"), "{}").unwrap();
    home.to_path_buf()
}

fn unknown_home(dir: &Path) -> PathBuf {
    dir.join("codex").join(uuid::Uuid::new_v4().to_string())
}

/// Two accounts, one of them removed, whose agent made its home again.
async fn one_removed(dir: &Path) -> (PathBuf, PathBuf) {
    let accounts = start(dir).unwrap();
    let jake = owner("user-jake");
    let (_, kept) = accounts.add_codex(&jake, "kept").await.unwrap();
    let (gone, login) = accounts.add_codex(&jake, "gone").await.unwrap();
    accounts.remove(&jake, &gone.id).await.unwrap();
    assert!(!login.codex_home.exists());
    (filled(&kept.codex_home), filled(&login.codex_home))
}

#[tokio::test]
async fn a_start_clears_the_homes_of_removed_accounts_only() {
    let dir = tempfile::tempdir().unwrap();
    let (kept, gone) = one_removed(dir.path()).await;
    // Of no account the store knows: only the login goes.
    let unknown = filled(&unknown_home(dir.path()));
    // Not a home of an account at all.
    let other = filled(&dir.path().join("codex/notes"));
    let sign_in = filled(&dir.path().join("codex/.sign-in-now"));

    let log = TestLog::start();
    start(dir.path()).unwrap();
    assert!(!gone.exists());
    assert!(!unknown.join("auth.json").exists());
    assert!(unknown.join("sessions/2026/chat.jsonl").is_file());
    for home in [kept, other, sign_in] {
        assert!(home.join("auth.json").is_file(), "{home:?}");
        assert!(home.join("sessions/2026/chat.jsonl").is_file(), "{home:?}");
    }
    let log = log.text();
    assert_eq!(log.matches("deleted").count(), 2, "{log}");

    // It is still not to come back at the start after that.
    filled(&gone);
    start(dir.path()).unwrap();
    assert!(!gone.exists());
}

#[tokio::test]
async fn a_store_that_cannot_be_read_or_is_new_clears_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (kept, gone) = one_removed(dir.path()).await;
    let unknown = filled(&unknown_home(dir.path()));
    let all_there = || {
        for home in [&kept, &gone, &unknown] {
            assert!(home.join("auth.json").is_file(), "{home:?}");
        }
    };
    let file = dir.path().join("accounts.sqlite3");
    let connection = rusqlite::Connection::open(&file).unwrap();
    connection
        .execute_batch("ALTER TABLE accounts RENAME TO elsewhere")
        .unwrap();
    drop(connection);
    let log = TestLog::start();
    start(dir.path()).unwrap();
    assert!(log.text().contains("no Codex folder was cleared"));
    all_there();

    std::fs::write(&file, "not a database, and long enough to be read as one").unwrap();
    start(dir.path()).unwrap_err();
    all_there();

    std::fs::remove_file(&file).unwrap();
    start(dir.path()).unwrap();
    assert!(log.text().contains("leaves these folders as they are"));
    all_there();
}

#[cfg(unix)]
#[tokio::test]
async fn a_start_follows_no_links() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let (_, gone) = one_removed(dir.path()).await;
    let outside = filled(&dir.path().join("outside"));
    std::fs::remove_dir_all(&gone).unwrap();
    symlink(&outside, &gone).unwrap();
    symlink(&outside, unknown_home(dir.path())).unwrap();
    let linked = unknown_home(dir.path());
    std::fs::create_dir(&linked).unwrap();
    symlink(outside.join("auth.json"), linked.join("auth.json")).unwrap();

    start(dir.path()).unwrap();
    assert!(gone.symlink_metadata().is_err());
    assert!(linked.join("auth.json").symlink_metadata().is_err());
    assert!(outside.join("auth.json").is_file());
    assert!(outside.join("sessions/2026/chat.jsonl").is_file());

    // One that leads nowhere is no reason to stop looking.
    symlink(dir.path().join("nowhere"), &gone).unwrap();
    start(dir.path()).unwrap();
    assert!(gone.symlink_metadata().is_err());
}

#[tokio::test]
async fn only_the_last_agent_on_a_removed_account_clears_its_home() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    let home = login.codex_home;
    let (first, second) = (
        accounts.use_home(&account.id),
        accounts.use_home(&account.id),
    );
    accounts.remove(&jake, &account.id).await.unwrap();
    filled(&home);
    first.end().await;
    assert!(home.exists());
    second.end().await;
    assert!(!home.exists());

    // Of an account that is there, nothing goes.
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    accounts.use_home(&account.id).end().await;
    assert!(login.codex_home.is_dir());
}

#[tokio::test]
async fn a_home_made_again_during_the_removal_goes_with_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let accounts = start(dir.path()).unwrap();
    let jake = owner("user-jake");
    let (account, login) = accounts.add_codex(&jake, "work").await.unwrap();
    let home = login.codex_home;
    // Lets the removal read the account, but not delete it yet.
    let other = rusqlite::Connection::open(dir.path().join("accounts.sqlite3")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let removal = tokio::spawn(async move { accounts.remove(&jake, &account.id).await });
    while home.exists() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // By an agent that runs on it.
    filled(&home);
    other.execute_batch("COMMIT").unwrap();
    removal.await.unwrap().unwrap();
    assert!(!home.exists());
}

#[tokio::test]
async fn a_chat_copied_to_an_account_that_was_just_removed_leaves_no_home() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let (from, one) = accounts.add_codex(&jake, "one").await.unwrap();
    let (to, two) = accounts.add_codex(&jake, "two").await.unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let day = one.codex_home.join("sessions/2026/12/25");
    std::fs::create_dir_all(&day).unwrap();
    let rollout = format!("rollout-2026-12-25T00-00-00-{session}.jsonl");
    std::fs::write(day.join(&rollout), "{}\n").unwrap();
    accounts.remove(&jake, &to.id).await.unwrap();
    // As when the removal comes between the look for the folder and the copy.
    std::fs::create_dir(&two.codex_home).unwrap();

    let home = SecretValue::new(one.codex_home.to_string_lossy());
    let launch = AccountLaunch {
        account_id: AccountId::new(from.id.as_str()),
        env: [(CODEX_HOME_ENV.to_owned(), home)].into(),
    };
    accounts
        .copy_session(&launch, &to.id, &session)
        .await
        .unwrap();
    assert!(!two.codex_home.exists());
    assert!(day.join(rollout).is_file());
}

#[tokio::test]
async fn logins_that_a_new_store_found_stay_at_every_start() {
    let dir = tempfile::tempdir().unwrap();
    let (kept, gone) = one_removed(dir.path()).await;
    let file = dir.path().join("accounts.sqlite3");
    let before = dir.path().join("before.sqlite3");
    std::fs::rename(&file, &before).unwrap();
    let accounts = start(dir.path()).unwrap();
    let jake = owner("user-jake");
    let (new, _) = accounts.add_codex(&jake, "new").await.unwrap();
    accounts.remove(&jake, &new.id).await.unwrap();
    drop(accounts);
    let later = filled(&unknown_home(dir.path()));
    for _ in 0..2 {
        start(dir.path()).unwrap();
        assert!(kept.join("auth.json").is_file());
        assert!(gone.join("auth.json").is_file());
        assert!(!later.join("auth.json").exists(), "nobody lost that one");
    }

    // Its owner puts the old store back.
    std::fs::rename(&before, &file).unwrap();
    start(dir.path()).unwrap();
    assert!(kept.join("auth.json").is_file());
    assert!(!gone.exists());
}

/// As when the store of last week is put back.
#[tokio::test]
async fn an_older_store_costs_an_account_it_does_not_have_only_its_login() {
    let dir = tempfile::tempdir().unwrap();
    let jake = owner("user-jake");
    let file = dir.path().join("accounts.sqlite3");
    let backup = dir.path().join("backup.sqlite3");
    let accounts = start(dir.path()).unwrap();
    let (_, old) = accounts.add_codex(&jake, "old").await.unwrap();
    drop(accounts);
    std::fs::copy(&file, &backup).unwrap();
    let (_, new) = start(dir.path())
        .unwrap()
        .add_codex(&jake, "new")
        .await
        .unwrap();
    let (old, new) = (filled(&old.codex_home), filled(&new.codex_home));
    std::fs::rename(&backup, &file).unwrap();

    start(dir.path()).unwrap();
    assert!(old.join("auth.json").is_file());
    assert!(!new.join("auth.json").exists());
    assert!(new.join("sessions/2026/chat.jsonl").is_file());
}
