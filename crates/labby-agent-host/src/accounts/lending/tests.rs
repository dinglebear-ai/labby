use super::super::tests::{fixture, owner};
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
    let usable: HashSet<_> = ids.into_iter().collect();
    let report = |usable: HashSet<AccountId>| {
        let (accounts, machine, one) = (accounts.clone(), machine.clone(), one.id.clone());
        async move {
            accounts
                .limit_reported(&machine, &one, &usable)
                .await
                .unwrap()
        }
    };
    // `two` is not shared, so the machine must not hear of it.
    assert_eq!(report(usable.clone()).await, None);
    accounts.share(&jake, &pool.id, true).await.unwrap();
    assert_eq!(report(HashSet::new()).await, Some(None));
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
