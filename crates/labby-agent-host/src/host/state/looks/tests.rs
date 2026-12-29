use serde_json::json;

use super::*;
use crate::host::{Limits, default_agents};

fn core() -> Core {
    Core::new(Limits::default(), default_agents())
}

fn usable(owner: &str, account: &str, login: &str) -> UsableAccount {
    UsableAccount {
        owner: OwnerId::new(owner),
        provider: ProviderKind::Codex,
        account: AccountId::new(account),
        login: login.to_owned(),
        reachable: true,
    }
}

fn said() -> Looked {
    Looked {
        offers: Some(json!({})),
        agent: json!({"version": "1"}),
    }
}

fn next(core: &mut Core, all: &[UsableAccount]) -> Option<Due> {
    core.next_look(all.to_vec(), &HashSet::new()).0
}

#[test]
fn a_failed_look_waits_longer_each_time_and_a_new_sign_in_ends_that() {
    let mut core = core();
    let one = [usable("alice", "a", "1")];
    let mut waits = Vec::new();
    for _ in 0..12 {
        let due = next(&mut core, &one).unwrap();
        core.looked(&due, Some("1".into()), Err(()));
        assert_eq!(next(&mut core, &one), None);
        let look = core.looks.all.get_mut(&due.of).unwrap();
        waits.push(look.until.unwrap() - Instant::now());
        look.until = Some(Instant::now());
    }
    assert!(waits[0] <= RETRY && waits[1] > RETRY, "{waits:?}");
    assert!(waits.iter().all(|wait| *wait <= LASTS), "{waits:?}");
    assert!(waits[11] + RETRY > LASTS, "{waits:?}");
    let due = next(&mut core, &one).unwrap();
    core.looked(&due, None, Err(()));
    assert!(next(&mut core, &[usable("alice", "a", "2")]).is_some());
}

#[test]
fn a_sign_in_that_changes_during_a_look_gets_one_more_look() {
    let mut core = core();
    let all = |login: &str| [usable("alice", "a", login)];
    let due = next(&mut core, &all("1")).unwrap();
    core.looked(&due, Some("2".into()), Ok(said()));
    let due = next(&mut core, &all("2")).unwrap();
    // An agent that writes its sign-in at every start is not asked for ever.
    core.looked(&due, Some("3".into()), Ok(said()));
    assert_eq!(next(&mut core, &all("3")), None);
}

#[test]
fn an_old_look_is_renewed_only_for_someone_who_is_there() {
    let mut core = core();
    let one = [usable("alice", "a", "1")];
    let due = next(&mut core, &one).unwrap();
    core.looked(&due, None, Ok(said()));
    let old = Timestamp::now() - jiff::SignedDuration::from_hours(7);
    core.looks.all.get_mut(&due.of).unwrap().seen = Some((said(), old));
    assert_eq!(next(&mut core, &one), None);
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    core.add_conn(
        OwnerId::new("alice"),
        tx,
        Default::default(),
        Default::default(),
    );
    assert_eq!(next(&mut core, &one).unwrap().of, due.of);
    // An agent that says nothing is not asked again and again.
    let nothing = Looked::default();
    core.looks.all.get_mut(&due.of).unwrap().seen = Some((nothing, old));
    assert_eq!(next(&mut core, &one), None);
}

/// It is not tried while the Labby that lends its login is away, and what
/// failed before then does not make it wait after.
#[test]
fn a_borrowed_account_is_looked_at_when_its_labby_is_back() {
    let mut core = core();
    let here = [usable("alice", "a", "1")];
    let mut away = here.clone();
    away[0].reachable = false;
    assert_eq!(next(&mut core, &away), None);
    for _ in 0..8 {
        let due = next(&mut core, &here).unwrap();
        core.looked(&due, None, Err(()));
        core.looks.all.get_mut(&due.of).unwrap().until = Some(Instant::now());
    }
    let due = next(&mut core, &here).unwrap();
    core.looked(&due, None, Err(()));
    assert_eq!(next(&mut core, &here), None);
    assert_eq!(next(&mut core, &away), None);
    let due = next(&mut core, &here).unwrap();
    core.looked(&due, None, Ok(said()));
    // Nothing to make up for.
    assert_eq!(next(&mut core, &away), None);
    assert_eq!(next(&mut core, &here), None);
}

#[test]
fn an_agent_from_before_its_update_is_looked_at_once() {
    let mut core = core();
    let one = [usable("alice", "a", "1")];
    let due = next(&mut core, &one).unwrap();
    core.looked(&due, None, Ok(said()));
    let Of {
        owner,
        provider,
        account,
    } = due.of.clone();
    let mut started = |version: &str| {
        core.agent_started(&owner, provider, &account, &json!({"version": version}))
    };
    assert!(!started("1"));
    assert!(started("0"));
    assert!(!started("0"));
}

#[test]
fn those_who_are_there_come_first() {
    let mut core = core();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    core.add_conn(
        OwnerId::new("bob"),
        tx,
        Default::default(),
        Default::default(),
    );
    let all = [
        usable("alice", "a", "1"),
        usable("bob", "b", "1"),
        usable("carol", "c", "1"),
    ];
    assert_eq!(next(&mut core, &all).unwrap().of.owner.as_str(), "bob");
}

/// Two sign-ins in a row, each during a look: the last look was not taken
/// with the sign-in the account has now, so another has to follow.
#[test]
fn a_second_sign_in_during_the_look_after_the_first_is_looked_at() {
    let mut core = core();
    let all = |login: &str| [usable("alice", "a", login)];
    let due = next(&mut core, &all("1")).unwrap();
    core.looked(&due, Some("2".into()), Ok(said()));
    let due = next(&mut core, &all("2")).unwrap();
    core.looked(&due, Some("3".into()), Ok(said()));
    let look = core.looks.all.get(&due.of).unwrap();
    assert!(
        look.outdated || look.until.is_some(),
        "the options of sign-in 2 stay for sign-in 3 for {LASTS:?}"
    );
}

/// The account failed for long; the person signs in again while Labby tries
/// it, or the first try after that breaks off.
#[test]
fn a_new_sign_in_after_long_failure_is_not_left_for_hours() {
    for during in [true, false] {
        let mut core = core();
        let all = |login: &str| [usable("alice", "a", login)];
        for _ in 0..10 {
            let due = next(&mut core, &all("1")).unwrap();
            core.looked(&due, Some("1".into()), Err(()));
            core.looks.all.get_mut(&due.of).unwrap().until = Some(Instant::now());
        }
        let due = if during {
            next(&mut core, &all("1")).unwrap()
        } else {
            next(&mut core, &all("2")).unwrap()
        };
        core.looked(&due, Some("2".into()), Err(()));
        let look = core.looks.all.get(&due.of).unwrap();
        let wait = look.until.map(|until| until - Instant::now());
        assert!(
            wait.is_none_or(|wait| wait <= RETRY),
            "during {during}: {wait:?}"
        );
    }
}
