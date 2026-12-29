use super::super::tests::{fixture, on_a_machine, owner};
use super::super::{Account, PoolChange};
use super::*;

const TOKEN: &str = "sk-ant-oat-made-up";

async fn claude(accounts: &Accounts, label: &str) -> Account {
    let token = SecretValue::new(TOKEN);
    accounts
        .add_claude(&owner("jake"), label, token)
        .await
        .unwrap()
}

async fn joined(accounts: &Accounts, name: &str) -> (Machine, SecretValue) {
    let invite = accounts
        .invite(&owner("jake"), name, false, None)
        .await
        .unwrap();
    let taken = accounts.accept(invite.code.expose(), name).await.unwrap();
    (taken.machine, taken.key)
}

/// A limit that a machine tells at once, under the login the account has.
async fn refused(accounts: &Accounts, account: &AccountId, usable: Vec<AccountId>) -> LimitReport {
    let id = account.clone();
    let record = accounts.blocking(move |connection| store::get(connection, &id));
    LimitReport {
        account_id: account.clone(),
        login: accounts.version(&record.await.unwrap().unwrap()),
        ago_seconds: 0,
        usable,
    }
}

fn kind<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
    result.unwrap_err().kind()
}

#[tokio::test]
async fn a_code_lets_one_machine_in_and_its_key_is_kept_as_a_hash() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let invite = accounts.invite(&jake, "laptop", true, None).await.unwrap();
    let code = invite.code.expose().to_owned();
    assert!(!format!("{invite:?}").contains(&code));
    let taken = accounts.accept(&code, "install-1").await.unwrap();
    assert_eq!(taken.replaced, None);
    let (machine, key) = (taken.machine, taken.key);
    assert_eq!(
        (machine.name.as_str(), machine.accounts_only),
        ("laptop", true)
    );
    // Another machine cannot use it, the same one can while it lasts: its
    // first try may have stopped before it kept the key.
    assert_eq!(kind(accounts.accept(&code, "install-2").await), "not_found");
    let taken = accounts.accept(&code, "install-1").await.unwrap();
    assert_eq!(taken.replaced.as_ref(), Some(&machine.id));
    let (again, second) = (taken.machine, taken.key);
    assert_ne!(key, second);
    assert!(
        accounts
            .machine_with_key(key.expose())
            .await
            .unwrap()
            .is_none()
    );
    let found = accounts.machine_with_key(second.expose()).await.unwrap();
    assert_eq!(found.unwrap().id, again.id);
    assert_eq!(accounts.machines(&jake).await.unwrap().len(), 1);

    let stored = accounts
        .blocking(|connection| {
            Ok(
                connection.query_row("SELECT hex(relay_key) FROM machines", [], |row| {
                    row.get::<_, String>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert!(!stored.eq_ignore_ascii_case(second.expose()));
}

#[tokio::test]
async fn a_late_wrong_or_replaced_code_lets_nobody_in() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    assert_eq!(kind(accounts.accept("nope", "install").await), "not_found");
    let first = accounts.invite(&jake, "laptop", false, None).await.unwrap();
    let second = accounts.invite(&jake, "laptop", false, None).await.unwrap();
    assert_eq!(
        kind(accounts.accept(first.code.expose(), "a").await),
        "not_found"
    );
    accounts
        .blocking(|connection| {
            connection.execute("UPDATE invites SET expires_at = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        kind(accounts.accept(second.code.expose(), "a").await),
        "not_found"
    );
    for name in ["", "a/b", "..", "with space", "é"] {
        assert_eq!(
            kind(accounts.invite(&jake, name, false, None).await),
            "invalid_param",
            "{name}"
        );
    }
}

#[tokio::test]
async fn only_what_is_shared_is_seen_and_lent() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let (work, home) = (
        claude(&accounts, "work").await,
        claude(&accounts, "home").await,
    );
    let (machine, _) = joined(&accounts, "laptop").await;
    assert_eq!(accounts.catalog(&jake).await.unwrap(), Catalog::default());
    assert_eq!(kind(accounts.lend(&machine, &work.id).await), "not_found");

    assert_eq!(accounts.share(&jake, &work.id, true).await.unwrap(), "work");
    let catalog = accounts.catalog(&jake).await.unwrap();
    assert_eq!(catalog.accounts.len(), 1);
    assert!(!serde_json::to_string(&catalog).unwrap().contains(TOKEN));
    let lent = accounts.lend(&machine, &work.id).await.unwrap();
    assert_eq!(lent.token.expose(), TOKEN);
    assert_eq!(lent.version, catalog.accounts[0].version);
    assert!(!format!("{lent:?}").contains(TOKEN));
    assert_eq!(kind(accounts.lend(&machine, &home.id).await), "not_found");
    // Asking twice is one loan.
    accounts.lend(&machine, &work.id).await.unwrap();
    assert_eq!(accounts.machines(&jake).await.unwrap()[0].loans.len(), 1);

    // A pool shares its accounts, also those that come later.
    let pool = accounts
        .create_pool(&jake, "all", vec![home.id.clone()])
        .await
        .unwrap();
    accounts.share(&jake, &pool.id, true).await.unwrap();
    accounts.lend(&machine, &home.id).await.unwrap();
    accounts.share(&jake, &pool.id, false).await.unwrap();
    accounts.share(&jake, &work.id, false).await.unwrap();
    assert_eq!(kind(accounts.lend(&machine, &work.id).await), "not_found");
    assert_eq!(accounts.machines(&jake).await.unwrap()[0].loans, []);
}

#[tokio::test]
async fn another_persons_accounts_and_machines_are_out_of_reach() {
    let (_dir, accounts) = fixture();
    let eve = owner("eve");
    let work = claude(&accounts, "work").await;
    accounts
        .share(&owner("jake"), &work.id, true)
        .await
        .unwrap();
    joined(&accounts, "laptop").await;
    let invite = accounts.invite(&eve, "laptop", false, None).await.unwrap();
    let hers = accounts.accept(invite.code.expose(), "x").await.unwrap();
    let hers = hers.machine;
    assert_eq!(kind(accounts.lend(&hers, &work.id).await), "not_found");
    assert_eq!(
        kind(accounts.share(&eve, &work.id, false).await),
        "forbidden"
    );
    assert_eq!(accounts.catalog(&eve).await.unwrap(), Catalog::default());
    accounts.remove_machine(&eve, "laptop").await.unwrap();
    assert_eq!(accounts.machines(&owner("jake")).await.unwrap().len(), 1);
}

#[tokio::test]
async fn loans_follow_what_the_machine_still_holds() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let (one, two) = (
        claude(&accounts, "one").await,
        claude(&accounts, "two").await,
    );
    for id in [&one.id, &two.id] {
        accounts.share(&jake, id, true).await.unwrap();
    }
    let (_, key) = joined(&accounts, "laptop").await;
    let now = || async {
        accounts
            .machine_with_key(key.expose())
            .await
            .unwrap()
            .unwrap()
    };
    accounts.lend(&now().await, &one.id).await.unwrap();
    accounts.lend(&now().await, &two.id).await.unwrap();
    accounts.share(&jake, &two.id, false).await.unwrap();
    // It crashed and knows only of an account that is not shared any more.
    let renewed = accounts
        .renew_loans(&now().await, vec![two.id.clone()])
        .await
        .unwrap();
    assert_eq!(renewed.ended, ["one"]);
    assert_eq!(renewed.refused, [two.id.clone()]);
    assert_eq!(now().await.loans, []);

    // One that is never renewed ends by itself.
    accounts.lend(&now().await, &one.id).await.unwrap();
    accounts
        .blocking(|connection| {
            connection.execute("UPDATE loans SET expires_at = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(now().await.loans, []);
}

#[tokio::test]
async fn a_removed_machine_and_account_leave_nothing_behind() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let work = claude(&accounts, "work").await;
    accounts.share(&jake, &work.id, true).await.unwrap();
    let (machine, key) = joined(&accounts, "laptop").await;
    accounts.lend(&machine, &work.id).await.unwrap();
    accounts.remove_machine(&jake, "laptop").await.unwrap();
    assert!(
        accounts
            .machine_with_key(key.expose())
            .await
            .unwrap()
            .is_none()
    );
    // Its last call can still be on its way.
    assert_eq!(kind(accounts.lend(&machine, &work.id).await), "forbidden");
    accounts.remove(&jake, &work.id).await.unwrap();
    let left = accounts
        .blocking(|connection| {
            Ok(connection.query_row(
                "SELECT (SELECT COUNT(*) FROM loans) + (SELECT COUNT(*) FROM shared)",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_limit_a_machine_reports_moves_a_shared_pool_only() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let (one, two) = (
        claude(&accounts, "one").await,
        claude(&accounts, "two").await,
    );
    let ids = vec![one.id.clone(), two.id.clone()];
    let pool = accounts
        .create_pool(&jake, "all", ids.clone())
        .await
        .unwrap();
    let switch = PoolChange {
        switch_at_limit: Some(true),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, switch).await.unwrap();
    accounts.share(&jake, &one.id, true).await.unwrap();
    let (machine, _) = joined(&accounts, "laptop").await;
    let usable = ids;
    let report = |usable: Vec<AccountId>| {
        let (accounts, machine, one) = (accounts.clone(), machine.clone(), one.id.clone());
        async move {
            let report = refused(&accounts, &one, usable).await;
            let next = accounts.limit_reported(&machine, &report).await;
            next.unwrap().map(|next| next.next)
        }
    };
    // `two` is not shared, so the machine must not hear of it.
    assert_eq!(report(usable.clone()).await, None);
    accounts.share(&jake, &pool.id, true).await.unwrap();
    assert_eq!(report(Vec::new()).await, Some(None));
    assert_eq!(report(usable).await, Some(Some(two.id.clone())));
    let pools = accounts.pools(&jake).await.unwrap();
    assert_eq!(pools[0].active.as_ref(), Some(&two.id));
}

#[tokio::test]
async fn limits_heard_elsewhere_count_for_the_login_they_were_heard_under() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let work = claude(&accounts, "work").await;
    accounts.share(&jake, &work.id, true).await.unwrap();
    let (machine, _) = joined(&accounts, "laptop").await;
    let window = UsageWindow {
        name: "5-hour".into(),
        used_percent: Some(80.0),
        limit_reached: false,
        one_model: false,
        resets_at: Some(in_time(Duration::from_hours(1))),
        read_at: now(),
    };
    accounts
        .heard(&machine, &work.id, "older", vec![window.clone()])
        .await
        .unwrap();
    let usage = accounts.usage(&jake, &work.id).await.unwrap();
    assert_eq!(usage.windows, []);
    let login = accounts.lend(&machine, &work.id).await.unwrap().version;
    accounts
        .heard(&machine, &work.id, &login, vec![window.clone()])
        .await
        .unwrap();
    assert_eq!(
        accounts.usage(&jake, &work.id).await.unwrap().windows,
        [window]
    );
}

/// A machine's report of a limit can come up to an hour late.
#[tokio::test]
async fn a_late_limit_does_not_count_against_a_new_login() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let one = claude(&accounts, "one").await;
    let two = claude(&accounts, "two").await;
    let ids = vec![one.id.clone(), two.id.clone()];
    let pool = accounts
        .create_pool(&jake, "all", ids.clone())
        .await
        .unwrap();
    let switch = PoolChange {
        switch_at_limit: Some(true),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, switch).await.unwrap();
    accounts.share(&jake, &pool.id, true).await.unwrap();
    let (machine, _) = joined(&accounts, "laptop").await;
    // What a new sign-in does, after the refusal and before it is reported.
    accounts.claude_reports.forget(&one.id);
    let mut report = refused(&accounts, &one.id, ids).await;
    report.ago_seconds = 60;
    let next = accounts.limit_reported(&machine, &report).await.unwrap();
    assert_eq!(next.unwrap().next.as_ref(), Some(&one.id));
    let pools = accounts.pools(&jake).await.unwrap();
    assert_eq!(pools[0].active.as_ref(), Some(&one.id));
}

/// Labby may have started again since the new sign-in, or a report may be so
/// late that the account can be tried again.
#[tokio::test]
async fn an_old_logins_limit_and_one_long_over_move_nothing() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let one = claude(&accounts, "one").await;
    let two = claude(&accounts, "two").await;
    let ids = vec![one.id.clone(), two.id.clone()];
    let pool = accounts.create_pool(&jake, "all", ids.clone()).await;
    let pool = pool.unwrap();
    let switch = PoolChange {
        switch_at_limit: Some(true),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, switch).await.unwrap();
    accounts.share(&jake, &pool.id, true).await.unwrap();
    let (machine, _) = joined(&accounts, "laptop").await;
    let now = refused(&accounts, &one.id, ids).await;
    let old = LimitReport {
        login: "older".into(),
        ..now.clone()
    };
    let late = LimitReport {
        ago_seconds: 50 * 60,
        ..now.clone()
    };
    for (report, next) in [(old, &one.id), (late, &one.id), (now, &two.id)] {
        let answer = accounts.limit_reported(&machine, &report).await.unwrap();
        assert_eq!(answer.unwrap().next.as_ref(), Some(next), "{report:?}");
        let pools = accounts.pools(&jake).await.unwrap();
        assert_eq!(pools[0].active.as_ref(), Some(next), "{report:?}");
    }
}

#[tokio::test]
async fn a_machine_is_removed_as_the_one_it_was() {
    let (_dir, accounts) = fixture();
    let jake = owner("jake");
    let (before, _) = joined(&accounts, "laptop").await;
    let (after, key) = joined(&accounts, "laptop").await;
    let open = accounts.invite(&jake, "laptop", true, None).await.unwrap();
    // It joined again, so what still ends the first join ends nothing.
    assert_eq!(accounts.remove_joined(&before.id).await.unwrap(), None);
    assert!(!accounts.is_joined(&before.id).await.unwrap());
    let found = accounts.machine_with_key(key.expose()).await.unwrap();
    assert_eq!(found.unwrap().id, after.id);
    let gone = accounts.remove_joined(&after.id).await.unwrap();
    assert_eq!(gone.unwrap().id, after.id);
    // Its owner made this code to let it in again.
    accounts.accept(open.code.expose(), "laptop").await.unwrap();
}

#[tokio::test]
async fn the_machines_own_login_is_never_shared_or_lent() {
    let (_dir, accounts) = on_a_machine();
    let jake = owner("user-jake");
    let own = accounts
        .add_machine_login(&jake, ProviderKind::Claude, "machine")
        .await
        .unwrap();
    let refused = accounts.share(&jake, &own.id, true).await.unwrap_err();
    assert!(refused.to_string().contains("stays on it"), "{refused}");

    // In a shared pool the others go along without it.
    let token = SecretValue::new(TOKEN);
    let work = accounts.add_claude(&jake, "work", token).await.unwrap();
    let members = vec![own.id.clone(), work.id.clone()];
    let pool = accounts.create_pool(&jake, "all", members).await.unwrap();
    assert_eq!(pool.active.as_ref(), Some(&own.id));
    accounts.share(&jake, &pool.id, true).await.unwrap();
    let catalog = accounts.catalog(&jake).await.unwrap();
    let labels: Vec<_> = catalog.accounts.iter().map(|one| &one.label).collect();
    assert_eq!(labels, ["work"]);
    assert_eq!(catalog.pools[0].accounts, [work.id.clone()]);
    assert_eq!(catalog.pools[0].active.as_ref(), Some(&work.id));
    let list = accounts.list(&jake, None).await.unwrap();
    let shared: Vec<_> = list.iter().filter(|one| one.shared).collect();
    assert_eq!(shared.len(), 1);

    let invite = accounts.invite(&jake, "laptop", false, None).await.unwrap();
    let taken = accounts.accept(invite.code.expose(), "laptop").await;
    let machine = taken.unwrap().machine;
    assert_eq!(kind(accounts.lend(&machine, &own.id).await), "not_found");
    accounts.lend(&machine, &work.id).await.unwrap();
}

/// The owner runs their own chats on the machine's login. A laptop that uses up
/// another account of the shared pool must not take them off it.
#[tokio::test]
async fn a_limit_elsewhere_leaves_the_machines_own_login_active_here() {
    let (_dir, accounts) = on_a_machine();
    let jake = owner("user-jake");
    let own = accounts
        .add_machine_login(&jake, ProviderKind::Claude, "machine")
        .await
        .unwrap();
    let mut members = vec![own.id.clone()];
    for label in ["work", "home"] {
        let token = SecretValue::new(TOKEN);
        members.push(accounts.add_claude(&jake, label, token).await.unwrap().id);
    }
    let pool = accounts
        .create_pool(&jake, "all", members.clone())
        .await
        .unwrap();
    let change = PoolChange {
        switch_at_limit: Some(true),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, change).await.unwrap();
    accounts.share(&jake, &pool.id, true).await.unwrap();
    let invite = accounts.invite(&jake, "laptop", false, None).await.unwrap();
    let taken = accounts.accept(invite.code.expose(), "laptop").await;
    let machine = taken.unwrap().machine;
    let lent = accounts.lend(&machine, &members[1]).await.unwrap();
    let report = LimitReport {
        account_id: members[1].clone(),
        login: lent.version,
        ago_seconds: 0,
        usable: members[1..].to_vec(),
    };
    let next = accounts.limit_reported(&machine, &report).await.unwrap();
    assert_eq!(next.unwrap().next.as_ref(), Some(&members[2]));
    let active = async || accounts.pools(&jake).await.unwrap().remove(0).active;
    let elsewhere = async || {
        let catalog = accounts.catalog(&jake).await.unwrap();
        catalog.pools.into_iter().next().unwrap().active
    };
    assert_eq!(active().await.as_ref(), Some(&own.id));
    assert_eq!(elsewhere().await.as_ref(), Some(&members[2]));

    // Once the owner picks another one it is that for all, and the other
    // machines stay on it when the owner goes back to the machine's login.
    let pick = async |id: &AccountId| {
        let change = PoolChange {
            active: Some(id.clone()),
            ..PoolChange::default()
        };
        accounts.update_pool(&jake, &pool.id, change).await.unwrap();
    };
    pick(&members[1]).await;
    assert_eq!(elsewhere().await.as_ref(), Some(&members[1]));
    pick(&members[2]).await;
    pick(&own.id).await;
    assert_eq!(elsewhere().await.as_ref(), Some(&members[2]));
}
