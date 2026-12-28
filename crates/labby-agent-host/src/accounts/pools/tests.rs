use std::sync::Arc;

use super::super::tests::{TestSealer, fixture, on_a_machine, owner};
use super::super::{CLAUDE_TOKEN_ENV, CODEX_HOME_ENV, codex};
use super::*;
use crate::{AccountResolver as _, SecretValue};

async fn claude(accounts: &Accounts, who: &OwnerId, label: &str) -> AccountId {
    let added = accounts.add_claude(who, label, SecretValue::new(format!("tok-{label}")));
    added.await.unwrap().id
}

async fn runs_under(accounts: &Accounts, who: &OwnerId, asked: &AccountId) -> AccountId {
    let launch = accounts.resolve(who, ProviderKind::Claude, Some(asked));
    launch.await.unwrap().account_id
}

fn active(id: &AccountId) -> PoolChange {
    PoolChange {
        active: Some(id.clone()),
        ..PoolChange::default()
    }
}

fn members(ids: &[&AccountId]) -> PoolChange {
    PoolChange {
        accounts: Some(ids.iter().map(|id| (*id).clone()).collect()),
        ..PoolChange::default()
    }
}

#[tokio::test]
async fn a_session_runs_under_the_pools_active_account_and_stays_there() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let home = claude(&accounts, &jake, "home").await;
    let work = claude(&accounts, &jake, "work").await;
    let pool = accounts
        .create_pool(&jake, " main ", vec![home.clone(), work.clone()])
        .await
        .unwrap();
    assert_eq!(
        (pool.label.as_str(), &pool.active),
        ("main", &Some(home.clone()))
    );
    let launch = accounts
        .resolve(&jake, ProviderKind::Claude, Some(&pool.id))
        .await
        .unwrap();
    assert_eq!(launch.env[CLAUDE_TOKEN_ENV].expose(), "tok-home");

    let pool = accounts
        .update_pool(&jake, &pool.id, active(&work))
        .await
        .unwrap();
    assert_eq!(pool.active, Some(work.clone()));
    assert_eq!(runs_under(&accounts, &jake, &pool.id).await, work);
    // What the first session keeps is its account, not the pool.
    assert_eq!(runs_under(&accounts, &jake, &launch.account_id).await, home);
}

#[tokio::test]
async fn a_pool_whose_accounts_go_uses_what_is_left() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let home = claude(&accounts, &jake, "home").await;
    let work = claude(&accounts, &jake, "work").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![home.clone(), work.clone()])
        .await
        .unwrap();
    accounts.remove(&jake, &home).await.unwrap();
    let left = accounts.pools(&jake).await.unwrap().remove(0);
    assert_eq!(
        (left.accounts, left.active),
        (vec![work.clone()], Some(work.clone()))
    );
    assert_eq!(runs_under(&accounts, &jake, &pool.id).await, work);
    accounts.remove(&jake, &work).await.unwrap();
    let empty = accounts
        .resolve(&jake, ProviderKind::Claude, Some(&pool.id))
        .await;
    assert!(matches!(empty, Err(AgentHostError::NotFound(why)) if why.contains("main")));
    // Dropping the active one by hand does the same.
    let (a, b) = (
        claude(&accounts, &jake, "a").await,
        claude(&accounts, &jake, "b").await,
    );
    let filled = accounts.update_pool(&jake, &pool.id, members(&[&a, &b]));
    assert_eq!(filled.await.unwrap().active, Some(a.clone()));
    let turned = accounts.update_pool(&jake, &pool.id, members(&[&b, &a]));
    assert_eq!(turned.await.unwrap().active, Some(a));
    let changed = accounts.update_pool(&jake, &pool.id, members(&[&b]));
    assert_eq!(changed.await.unwrap().active, Some(b));
}

#[tokio::test]
async fn a_pool_belongs_to_its_owner() {
    let (_dir, accounts) = fixture();
    let (jake, eli) = (owner("user-jake"), owner("user-eli"));
    let home = claude(&accounts, &jake, "home").await;
    let theirs = claude(&accounts, &eli, "home").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![home.clone()])
        .await
        .unwrap();
    assert_eq!(accounts.pools(&eli).await.unwrap(), []);
    let forbidden = [
        accounts.update_pool(&eli, &pool.id, active(&home)).await,
        accounts.remove_pool(&eli, &pool.id).await,
        // Nor can anyone pool an account that is not theirs.
        accounts.create_pool(&eli, "mine", vec![home.clone()]).await,
        accounts
            .update_pool(&jake, &pool.id, members(&[&home, &theirs]))
            .await,
    ];
    for refused in forbidden {
        assert!(
            matches!(refused, Err(AgentHostError::Forbidden)),
            "{refused:?}"
        );
    }
    let run = accounts
        .resolve(&eli, ProviderKind::Claude, Some(&pool.id))
        .await;
    assert!(matches!(run, Err(AgentHostError::Forbidden)));
    assert_eq!(accounts.pools(&jake).await.unwrap(), [pool]);
}

#[tokio::test]
async fn a_change_that_cannot_be_made_changes_nothing() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let home = claude(&accounts, &jake, "home").await;
    let work = claude(&accounts, &jake, "work").await;
    let (codex, _) = accounts.add_codex(&jake, "codex").await.unwrap();
    let pool = accounts
        .create_pool(&jake, "main", vec![home.clone()])
        .await
        .unwrap();
    let other = accounts
        .create_pool(&jake, "other", vec![work.clone()])
        .await
        .unwrap();
    let renamed = |change: PoolChange| PoolChange {
        label: Some("renamed".into()),
        ..change
    };
    for (change, kind) in [
        (active(&work), "invalid_param"),
        (members(&[&codex.id]), "invalid_param"),
        (members(&[&home, &codex.id]), "invalid_param"),
        (members(&[]), "invalid_param"),
        (members(&[&home, &work]), "conflict"),
        (members(&[&home, &home]), "conflict"),
        (members(&[&AccountId::new("nope")]), "not_found"),
    ] {
        let refused = accounts.update_pool(&jake, &pool.id, renamed(change.clone()));
        assert_eq!(refused.await.unwrap_err().kind(), kind, "{change:?}");
    }
    let taken = PoolChange {
        label: Some("other".into()),
        ..PoolChange::default()
    };
    let refused = accounts.update_pool(&jake, &pool.id, taken).await;
    assert_eq!(refused.unwrap_err().kind(), "conflict");
    for (label, ids) in [("", vec![codex.id.clone()]), ("empty", vec![])] {
        let refused = accounts.create_pool(&jake, label, ids).await;
        assert_eq!(refused.unwrap_err().kind(), "invalid_param");
    }
    assert_eq!(accounts.pools(&jake).await.unwrap(), [pool, other.clone()]);

    // A pool that goes gives its accounts back.
    accounts.remove_pool(&jake, &other.id).await.unwrap();
    assert!(
        accounts
            .create_pool(&jake, "again", vec![work])
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_codex_pool_runs_in_its_active_accounts_home_and_never_for_claude() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let (codex, login) = accounts.add_codex(&jake, "work").await.unwrap();
    let pool = accounts
        .create_pool(&jake, "main", vec![codex.id])
        .await
        .unwrap();
    let launch = accounts.resolve(&jake, ProviderKind::Codex, Some(&pool.id));
    assert_eq!(
        launch.await.unwrap().env[CODEX_HOME_ENV].expose(),
        login.codex_home.to_string_lossy()
    );
    let wrong = accounts.resolve(&jake, ProviderKind::Claude, Some(&pool.id));
    assert_eq!(wrong.await.unwrap_err().kind(), "invalid_param");
}

#[tokio::test]
async fn the_account_pick_offers_pools_that_can_run() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let home = claude(&accounts, &jake, "home").await;
    let work = claude(&accounts, &jake, "work").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![work.clone()])
        .await
        .unwrap();
    let pick = || async {
        let offered = accounts.session_config_property(&jake, ProviderKind::Claude);
        let offered = offered.await.unwrap().unwrap();
        (offered.r#enum.unwrap(), offered.enum_labels.unwrap())
    };
    let ids = |ids: &[&AccountId]| ids.iter().map(|id| id.as_str().into()).collect::<Vec<_>>();
    let (values, labels) = pick().await;
    assert_eq!(values, ids(&[&home, &work, &pool.id]));
    assert_eq!(labels, ["home", "work", "main (pool, now work)"]);
    let codex = accounts.add_codex(&jake, "codex").await.unwrap().0;
    let offered = accounts.session_config_property(&jake, ProviderKind::Codex);
    assert_eq!(
        offered.await.unwrap().unwrap().r#enum,
        Some(ids(&[&codex.id]))
    );
    // An empty one could only fail.
    accounts.remove(&jake, &work).await.unwrap();
    assert_eq!(pick().await.0, ids(&[&home]));
}

/// Only its owner changes which account runs, however the others move.
#[tokio::test]
async fn an_account_that_comes_back_does_not_take_over() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let mut ids = Vec::new();
    for label in ["a", "b", "c"] {
        ids.push(claude(&accounts, &jake, label).await);
    }
    let [a, b, c] = &ids[..] else { unreachable!() };
    let pool = accounts
        .create_pool(&jake, "main", vec![a.clone(), b.clone()])
        .await
        .unwrap();
    for (listed, runs) in [
        (vec![b], b),
        (vec![a, b], b),
        (vec![c, a, b], b),
        (vec![c, a], c),
        (vec![b, a, c], c),
    ] {
        let changed = accounts.update_pool(&jake, &pool.id, members(&listed));
        assert_eq!(changed.await.unwrap().active.as_ref(), Some(runs));
    }
    // The same after the active one was removed and another took its place.
    accounts.remove(&jake, c).await.unwrap();
    assert_eq!(runs_under(&accounts, &jake, &pool.id).await, *b);
    let changed = accounts.update_pool(&jake, &pool.id, members(&[a, b]));
    assert_eq!(changed.await.unwrap().active.as_ref(), Some(b));
}

/// A Labby from before pools must still open the file after a rollback.
#[tokio::test]
async fn pools_leave_the_schema_version_alone() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("accounts.sqlite3");
    let open =
        || Accounts::open(&database, dir.path().join("codex"), Arc::new(TestSealer)).unwrap();
    let jake = owner("user-jake");
    let accounts = open();
    let home = claude(&accounts, &jake, "home").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![home])
        .await
        .unwrap();
    drop(accounts);
    let file = Connection::open(&database).unwrap();
    let version: i64 = file
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 1);
    // A file from before pools gets them.
    assert_eq!(open().pools(&jake).await.unwrap(), [pool]);
    file.execute_batch("DROP TABLE pools; DROP TABLE pool_members;")
        .unwrap();
    assert_eq!(open().pools(&jake).await.unwrap(), []);
}

fn switching() -> PoolChange {
    PoolChange {
        switch_at_limit: Some(true),
        ..PoolChange::default()
    }
}

/// Claude says how much of a window an account has used.
fn used(accounts: &Accounts, account: &AccountId, status: &str) {
    let report = serde_json::json!({"error": {"data": {"rateLimit": {
        "status": status, "rateLimitType": "five_hour", "utilization": 0.5,
        "resetsAt": Timestamp::now().as_second() + 3600,
    }}}});
    accounts.note_update(account, Instant::now(), &report);
}

#[tokio::test]
async fn a_pool_that_switches_goes_on_to_the_next_account_with_some_left() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let mut ids = Vec::new();
    for label in ["a", "b", "c", "d"] {
        ids.push(claude(&accounts, &jake, label).await);
    }
    let [a, b, c, d] = &ids[..] else {
        unreachable!()
    };
    let alone = claude(&accounts, &jake, "alone").await;
    let pool = accounts
        .create_pool(&jake, "main", ids.clone())
        .await
        .unwrap();
    let after = async |account: &AccountId| {
        let limit = accounts
            .after_limit(&jake, account, Instant::now())
            .await
            .unwrap()?;
        assert_eq!(limit.pool, "main");
        Some((limit.account, limit.next.map(|(id, _)| id)))
    };
    let runs = async || accounts.pools(&jake).await.unwrap().remove(0).active;

    // Off until its owner turns it on.
    assert!(!pool.switch_at_limit);
    used(&accounts, a, "rejected");
    assert_eq!(after(a).await, None);
    assert_eq!(runs().await.as_ref(), Some(a));
    let on = accounts.update_pool(&jake, &pool.id, switching());
    assert!(on.await.unwrap().switch_at_limit);
    assert_eq!(after(&alone).await, None);

    // Nobody knows how much b has left, and c has some for sure.
    used(&accounts, c, "allowed");
    assert_eq!(after(a).await, Some(("a".into(), Some(c.clone()))));
    assert_eq!(runs().await.as_ref(), Some(c));
    // A manual pick with unknown usage is still a last resort on rollover.
    accounts
        .update_pool(&jake, &pool.id, active(b))
        .await
        .unwrap();
    assert_eq!(after(a).await, Some(("a".into(), Some(c.clone()))));
    // Another chat on a follows, though d has some left too.
    used(&accounts, d, "allowed");
    assert_eq!(after(a).await, Some(("a".into(), Some(c.clone()))));
    used(&accounts, c, "rejected");
    assert_eq!(after(c).await, Some(("c".into(), Some(d.clone()))));
    used(&accounts, d, "rejected");
    assert_eq!(after(d).await, Some(("d".into(), Some(b.clone()))));
    used(&accounts, b, "rejected");
    assert_eq!(after(b).await, Some(("b".into(), None)));
    assert_eq!(runs().await.as_ref(), Some(b));

    // Another change leaves the switch as it is.
    let changed = accounts.update_pool(&jake, &pool.id, active(a)).await;
    assert!(changed.unwrap().switch_at_limit);
}

/// A refusal does not always come with a limit that shows it.
#[tokio::test]
async fn a_chat_does_not_go_back_to_an_account_that_just_refused() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let a = claude(&accounts, &jake, "a").await;
    let b = claude(&accounts, &jake, "b").await;
    let c = claude(&accounts, &jake, "c").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![a.clone(), b.clone(), c.clone()])
        .await
        .unwrap();
    accounts
        .update_pool(&jake, &pool.id, switching())
        .await
        .unwrap();
    // Used up for one model, so b is taken only when no other is left.
    let report = serde_json::json!({"error": {"data": {"rateLimit": {
        "status": "rejected", "rateLimitType": "seven_day_opus", "utilization": 1.0,
        "resetsAt": Timestamp::now().as_second() + 3600,
    }}}});
    accounts.note_update(&b, Instant::now(), &report);
    used(&accounts, &a, "allowed");
    used(&accounts, &c, "allowed");
    // Also when it is the active one.
    accounts
        .update_pool(&jake, &pool.id, active(&b))
        .await
        .unwrap();
    for (from, to) in [(&a, Some(&c)), (&c, Some(&b)), (&b, None), (&a, None)] {
        let limit = accounts
            .after_limit(&jake, from, Instant::now())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(limit.next.as_ref().map(|(id, _)| id), to);
    }
}

#[tokio::test]
async fn chats_at_a_limit_go_where_the_first_one_went() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let mut ids = Vec::new();
    for label in ["a", "b", "c", "d"] {
        ids.push(claude(&accounts, &jake, label).await);
        used(&accounts, &ids[ids.len() - 1], "allowed");
    }
    let pool = accounts
        .create_pool(&jake, "main", ids.clone())
        .await
        .unwrap();
    let change = PoolChange {
        active: Some(ids[2].clone()),
        ..switching()
    };
    accounts.update_pool(&jake, &pool.id, change).await.unwrap();
    let limit = accounts
        .after_limit(&jake, &ids[0], Instant::now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(limit.next.unwrap().0, ids[2]);
    // From there it is the one after it, not the first of all.
    let limit = accounts.after_limit(&jake, &ids[2], Instant::now()).await;
    assert_eq!(limit.unwrap().unwrap().next.unwrap().0, ids[3]);
}

/// What Codex says counts, also where no window shows it.
#[cfg(unix)]
#[tokio::test]
async fn a_codex_account_that_cannot_work_is_passed_over() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, accounts) = fixture();
    let fake = dir.path().join("fake-codex");
    let script = r#"#!/bin/sh
[ "$1" = login ] && exec test ! -e "$CODEX_HOME/expired"
read -r line; echo '{"id":1,"result":{}}'
read -r line; read -r line; cat "$CODEX_HOME/answer"
"#;
    std::fs::write(&fake, script).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let accounts = accounts.with_codex_program(&fake);
    let jake = owner("user-jake");
    let left = r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":12}}}}"#;
    let blocked = r#"{"id":2,"result":{"ordinaryUsageAllowed":false,"rateLimits":{"primary":{"usedPercent":12}}}}"#;
    let mut ids = Vec::new();
    for (label, answer) in [
        ("full", blocked),
        ("expired", left),
        ("blocked", blocked),
        ("good", left),
    ] {
        let (account, login) = accounts.add_codex(&jake, label).await.unwrap();
        std::fs::write(login.codex_home.join("auth.json"), "{}").unwrap();
        std::fs::write(login.codex_home.join("answer"), format!("{answer}\n")).unwrap();
        if label == "expired" {
            std::fs::write(login.codex_home.join("expired"), "").unwrap();
        }
        ids.push(account.id);
    }
    let pool = accounts
        .create_pool(&jake, "main", ids.clone())
        .await
        .unwrap();
    accounts
        .update_pool(&jake, &pool.id, switching())
        .await
        .unwrap();
    let limit = accounts
        .after_limit(&jake, &ids[0], Instant::now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(limit.next.unwrap().1, "good");

    // What Codex said before is not "for sure" once it cannot say any more, and
    // nothing says why the first one refused after that.
    let later =
        r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":12,"resetsAt":4102448400}}}}"#;
    let write = |at: usize, answer: &str| {
        let home = codex::home(&accounts.codex_root, &ids[at]).unwrap();
        std::fs::write(home.join("answer"), format!("{answer}\n")).unwrap();
    };
    for at in [0, 2] {
        write(at, later);
        accounts.usage(&jake, &ids[at]).await.unwrap();
    }
    accounts.refused.lock().unwrap().clear();
    write(2, r#"{"id":2,"error":{"code":1}}"#);
    let change = PoolChange {
        active: Some(ids[0].clone()),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, change).await.unwrap();
    let limit = accounts.after_limit(&jake, &ids[0], Instant::now()).await;
    assert_eq!(limit.unwrap().unwrap().next.unwrap().1, "good");
    // A refusal without a time makes Labby wait by itself.
    write(0, blocked);
    accounts.refused.lock().unwrap().clear();
    let limit = accounts.after_limit(&jake, &ids[0], Instant::now()).await;
    limit.unwrap().unwrap();
    assert!(accounts.refused.lock().unwrap().contains_key(&ids[0]));

    // A home that is gone is not made again by a copy.
    let launch = accounts
        .resolve(&jake, ProviderKind::Codex, Some(&ids[0]))
        .await
        .unwrap();
    let id = uuid::Uuid::from_u128(1).to_string();
    let day = std::path::Path::new(launch.env[CODEX_HOME_ENV].expose()).join("sessions");
    std::fs::create_dir(&day).unwrap();
    std::fs::write(day.join(format!("rollout-x-{id}.jsonl")), "{}").unwrap();
    let home = codex::home(&accounts.codex_root, &ids[3]).unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    let copied = accounts.copy_session(&launch, &ids[3], &id).await;
    assert!(matches!(copied, Err(AgentHostError::NotFound(_))));
    assert!(!home.exists());
}

#[tokio::test]
async fn a_refusal_of_an_old_login_does_not_count_for_the_new_one() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let a = claude(&accounts, &jake, "a").await;
    let b = claude(&accounts, &jake, "b").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![a.clone(), b.clone()])
        .await
        .unwrap();
    accounts
        .update_pool(&jake, &pool.id, switching())
        .await
        .unwrap();
    let began = Instant::now();
    accounts.claude_reports.forget(&a);
    let limit = accounts.after_limit(&jake, &a, began).await.unwrap();
    assert_eq!(limit.unwrap().next.unwrap().0, a);
    assert!(accounts.refused.lock().unwrap().is_empty());
    let limit = accounts.after_limit(&jake, &a, Instant::now()).await;
    assert_eq!(limit.unwrap().unwrap().next.unwrap().0, b);
}

#[test]
fn an_account_that_keeps_refusing_is_left_alone_for_longer() {
    let now = Timestamp::from_second(1_000_000).unwrap();
    let first = Refused::after(None, now, 0);
    assert_eq!(first.until, now + FIRST_WAIT);
    // Another chat on it was refused at the same limit.
    let same = Refused::after(Some(first), now + FIRST_WAIT / 2, 0);
    assert_eq!((same.until, same.again), (first.until, 0));
    let mut last = first;
    let mut waits = Vec::new();
    for _ in 0..70 {
        let next = Refused::after(Some(last), last.until, 0);
        waits.push(next.until.duration_since(last.until).as_secs() / 60);
        last = next;
    }
    assert_eq!(waits[..5], [30, 60, 120, 240, 240]);
    assert_eq!(waits[69], 240);
    // Not all at the same moment.
    let spread = Refused::after(None, now, u32::MAX);
    assert_eq!(spread.until, now + FIRST_WAIT.mul_f64(1.2));
}

#[tokio::test]
async fn a_used_up_pool_says_which_account_is_free_first() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let mut ids = Vec::new();
    for label in ["a", "b", "c"] {
        ids.push(claude(&accounts, &jake, label).await);
    }
    let pool = accounts
        .create_pool(&jake, "main", ids.clone())
        .await
        .unwrap();
    let on = accounts.update_pool(&jake, &pool.id, switching()).await;
    on.unwrap();
    let now = Timestamp::now().as_second();
    let resets = |id: &AccountId, at: i64| {
        let report = serde_json::json!({"error": {"data": {"rateLimit": {
            "status": "rejected", "rateLimitType": "five_hour", "utilization": 1.0, "resetsAt": at,
        }}}});
        accounts.note_update(id, Instant::now(), &report);
    };
    let first = async |from: &AccountId| {
        let limit = accounts.after_limit(&jake, from, Instant::now()).await;
        let limit = limit.unwrap().unwrap();
        assert_eq!(limit.next, None);
        let (name, at) = limit.first_free.unwrap();
        (name, at.as_second())
    };
    resets(&ids[0], now + 900);
    resets(&ids[1], now + 600);
    resets(&ids[2], now + 1200);
    assert_eq!(first(&ids[0]).await, ("b".into(), now + 600));
    // Also when it is the one that refused.
    assert_eq!(first(&ids[1]).await, ("b".into(), now + 600));
    // The provider said when, so Labby adds no wait of its own.
    assert!(accounts.refused.lock().unwrap().is_empty());

    // Nothing shows why this one refused: Labby waits by itself.
    accounts.claude_reports.forget(&ids[2]);
    resets(&ids[0], now + 9000);
    resets(&ids[1], now + 9000);
    let (name, at) = first(&ids[2]).await;
    assert_eq!(name, "c");
    assert!((now + 900..now + 1090).contains(&at), "{}", at - now);
    // Once that wait is over, it can be the next one again.
    let mut before = accounts.refused.lock().unwrap()[&ids[2]];
    before.until = Timestamp::now();
    let set = |refused| {
        accounts
            .refused
            .lock()
            .unwrap()
            .insert(ids[2].clone(), refused)
    };
    set(before);
    let limit = accounts.after_limit(&jake, &ids[0], Instant::now()).await;
    let limit = limit.unwrap().unwrap();
    assert_eq!(limit.next.unwrap().0, ids[2]);
    assert_eq!(limit.first_free, None);
    // It refuses again, so the wait is longer.
    let (_, at) = first(&ids[2]).await;
    assert!(at >= now + 1800, "{}", at - now);
    // One from long ago does not count.
    before.until = Timestamp::now() - LONGEST_WAIT;
    set(before);
    let (_, at) = first(&ids[2]).await;
    assert!(at < now + 1100, "{}", at - now);
}

/// Its other models still work, so it is tried again, but not told as free.
#[tokio::test]
async fn a_limit_of_one_model_is_told_with_its_own_time() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let a = claude(&accounts, &jake, "a").await;
    let pool = accounts.create_pool(&jake, "main", vec![a.clone()]).await;
    let on = accounts
        .update_pool(&jake, &pool.unwrap().id, switching())
        .await;
    on.unwrap();
    let resets = Timestamp::now().as_second() + 200_000;
    let report = serde_json::json!({"error": {"data": {"rateLimit": {
        "status": "rejected", "rateLimitType": "seven_day_opus", "utilization": 1.0,
        "resetsAt": resets,
    }}}});
    accounts.note_update(&a, Instant::now(), &report);
    let limit = accounts.after_limit(&jake, &a, Instant::now()).await;
    let (_, at) = limit.unwrap().unwrap().first_free.unwrap();
    assert_eq!(at.as_second(), resets);
    assert!(accounts.refused.lock().unwrap()[&a].until.as_second() < resets);
}

/// The time its provider gives counts, not the wait from before that was known.
#[tokio::test]
async fn a_limit_shown_later_ends_when_the_provider_says() {
    let (_dir, accounts) = fixture();
    let jake = owner("user-jake");
    let a = claude(&accounts, &jake, "a").await;
    let b = claude(&accounts, &jake, "b").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![a.clone(), b.clone()])
        .await;
    let on = accounts
        .update_pool(&jake, &pool.unwrap().id, switching())
        .await;
    on.unwrap();
    let limit = accounts.after_limit(&jake, &a, Instant::now()).await;
    assert_eq!(limit.unwrap().unwrap().next.unwrap().0, b);
    // Nothing is known of either yet, so the first wait to end is told.
    let mut first = accounts.refused.lock().unwrap()[&a];
    first.until = Timestamp::now() + Duration::from_mins(14);
    accounts.refused.lock().unwrap().insert(a.clone(), first);
    let limit = accounts.after_limit(&jake, &b, Instant::now()).await;
    let told = limit.unwrap().unwrap().first_free;
    assert_eq!(told, Some(("a".into(), first.until)));
    let now = Timestamp::now().as_second();
    for (id, at) in [(&a, now + 300), (&b, now + 7_000)] {
        let report = serde_json::json!({"error": {"data": {"rateLimit": {
            "status": "rejected", "rateLimitType": "five_hour", "utilization": 1.0, "resetsAt": at,
        }}}});
        accounts.note_update(id, Instant::now(), &report);
    }
    let limit = accounts.after_limit(&jake, &b, Instant::now()).await;
    let (name, at) = limit.unwrap().unwrap().first_free.unwrap();
    assert_eq!((name.as_str(), at.as_second()), ("a", now + 300));
    // The next window has opened. The original wait must not block it.
    used(&accounts, &a, "allowed");
    let limit = accounts.after_limit(&jake, &b, Instant::now()).await;
    assert_eq!(limit.unwrap().unwrap().next.map(|(id, _)| id), Some(a));
}

/// `on_a_machine` gives `user-jake` the machine's logins.
#[tokio::test]
async fn the_machines_login_runs_for_a_pool_only_when_its_owner_picks_it() {
    let (_dir, mut accounts) = on_a_machine();
    let jake = owner("user-jake");
    let machine = accounts
        .add_machine_login(&jake, ProviderKind::Claude, "machine")
        .await
        .unwrap()
        .id;
    let own = claude(&accounts, &jake, "own").await;
    let pool = accounts
        .create_pool(&jake, "main", vec![own.clone(), machine.clone()])
        .await
        .unwrap();
    let pool = accounts
        .update_pool(&jake, &pool.id, switching())
        .await
        .unwrap();

    // Not at a limit, although nothing else is left.
    used(&accounts, &own, "rejected");
    let limit = accounts.after_limit(&jake, &own, Instant::now()).await;
    let limit = limit.unwrap().unwrap();
    assert_eq!(limit.next, None);
    // Also at its own limit, it is not named as the one to go to.
    used(&accounts, &machine, "rejected");
    let limit = accounts.after_limit(&jake, &own, Instant::now()).await;
    let first = limit.unwrap().unwrap().first_free;
    assert!(first.is_none_or(|(name, _)| name == "own"));
    // Nor when the picked one is gone.
    accounts.remove(&jake, &own).await.unwrap();
    assert_eq!(accounts.pools(&jake).await.unwrap()[0].active, None);
    let nobodys = accounts.resolve(&jake, ProviderKind::Claude, Some(&pool.id));
    assert!(matches!(nobodys.await, Err(AgentHostError::NotFound(_))));

    accounts
        .update_pool(&jake, &pool.id, active(&machine))
        .await
        .unwrap();
    assert_eq!(runs_under(&accounts, &jake, &pool.id).await, machine);
    // An owner who is no longer listed is refused, also through the pool.
    accounts.machine.owners.clear();
    let delisted = accounts.resolve(&jake, ProviderKind::Claude, Some(&pool.id));
    assert!(matches!(
        delisted.await,
        Err(AgentHostError::InvalidRequest(why)) if why.contains("machine_login_owners")
    ));
}

#[tokio::test]
async fn a_chat_that_leaves_the_machines_codex_login_changes_nothing_there() {
    let (dir, accounts) = on_a_machine();
    let jake = owner("user-jake");
    let machine = accounts
        .add_machine_login(&jake, ProviderKind::Codex, "machine")
        .await
        .unwrap()
        .id;
    let (own, login) = accounts.add_codex(&jake, "own").await.unwrap();
    let id = uuid::Uuid::from_u128(1).to_string();
    let name = format!("sessions/rollout-x-{id}.jsonl");
    let home = dir.path().join("home/.codex");
    std::fs::create_dir(home.join("sessions")).unwrap();
    std::fs::write(home.join(&name), "{}").unwrap();
    let from = accounts
        .resolve(&jake, ProviderKind::Codex, Some(&machine))
        .await
        .unwrap();
    accounts.copy_session(&from, &own.id, &id).await.unwrap();
    assert_eq!(std::fs::read(login.codex_home.join(&name)).unwrap(), b"{}");
    assert!(!login.codex_home.join("auth.json").exists());
    assert_eq!(std::fs::read(home.join(&name)).unwrap(), b"{}");
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 2);
}

#[tokio::test]
async fn a_chat_leaves_the_machines_claude_login_only_with_its_history() {
    let (dir, mut accounts) = on_a_machine();
    let jake = owner("user-jake");
    let own = claude(&accounts, &jake, "own").await;
    for elsewhere in [None, Some(dir.path().join("claude"))] {
        accounts.machine.claude_config = elsewhere.clone();
        let machine = accounts.add_machine_login(&jake, ProviderKind::Claude, "machine");
        let machine = machine.await.unwrap().id;
        let from = accounts
            .resolve(&jake, ProviderKind::Claude, Some(&machine))
            .await
            .unwrap();
        let moved = accounts.copy_session(&from, &own, "chat").await;
        assert_eq!(moved.is_ok(), elsewhere.is_none());
        accounts.remove(&jake, &machine).await.unwrap();
    }
}
