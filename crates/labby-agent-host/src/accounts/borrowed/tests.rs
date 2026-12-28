use std::sync::Mutex;

use super::super::tests::{fixture, owner};
use super::super::{CLAUDE_TOKEN_ENV, CODEX_HOME_ENV};
use super::*;
use crate::AccountResolver as _;

const HUB: &str = "installation-of-tootie";

/// Answers with what a test puts in.
#[derive(Default)]
struct Fake {
    token: Mutex<Option<&'static str>>,
    next: Mutex<Option<Option<NextAccount>>>,
    asked: Mutex<Vec<String>>,
    answers: Mutex<bool>,
}

fn away() -> AgentHostError {
    AgentHostError::Unavailable("tootie is away".into())
}

impl Lender for Fake {
    fn borrow<'a>(
        &'a self,
        _: &'a OwnerId,
        account: &'a Account,
        purpose: Purpose,
    ) -> Asking<'a, SecretValue> {
        self.asked.lock().unwrap().push(match purpose {
            Purpose::Chat => account.label.clone(),
            Purpose::Look => format!("{} for a look", account.label),
        });
        let token = self.token.lock().unwrap().map(SecretValue::new);
        Box::pin(async move { token.ok_or_else(away) })
    }

    fn using(&self, _: &OwnerId, account: &Account) {
        self.asked
            .lock()
            .unwrap()
            .push(format!("using {}", account.label));
    }

    fn look_over(&self, _: &OwnerId, account: &AccountId) {
        self.asked.lock().unwrap().push(format!("over {account}"));
    }

    fn answers(&self, _: &OwnerId) -> bool {
        *self.answers.lock().unwrap()
    }

    fn at_limit<'a>(
        &'a self,
        _: &'a OwnerId,
        _: &'a AccountId,
        _: Vec<AccountId>,
    ) -> Asking<'a, Option<NextAccount>> {
        let next = self.next.lock().unwrap().clone();
        Box::pin(async move { next.ok_or_else(away) })
    }
}

fn id() -> AccountId {
    AccountId::new(uuid::Uuid::new_v4().to_string())
}

fn account(id: &AccountId, provider: ProviderKind, label: &str) -> SharedAccount {
    SharedAccount {
        is_default: false,
        id: id.clone(),
        provider,
        label: label.into(),
        version: "1".into(),
        identity: None,
        ready: true,
        message: "fine".into(),
        windows: Vec::new(),
    }
}

fn pool(id: &AccountId, provider: ProviderKind, accounts: &[&AccountId]) -> SharedPool {
    SharedPool {
        id: id.clone(),
        provider,
        label: "all".into(),
        accounts: accounts.iter().copied().cloned().collect(),
        active: accounts.first().copied().cloned(),
        switch_at_limit: true,
    }
}

fn link(key: &str) -> Joined {
    Joined {
        owner: owner("jake"),
        url: "https://labby.example".into(),
        labby: HUB.into(),
        labby_name: "tootie".into(),
        machine: "laptop".into(),
        key: SecretValue::new(key),
        accounts_only: false,
        ended: None,
    }
}

async fn joined() -> (tempfile::TempDir, Accounts, Arc<Fake>) {
    let (dir, accounts) = fixture();
    let fake = Arc::new(Fake::default());
    accounts.set_lender(fake.clone());
    accounts.save_joined(&link("made-up-key")).await.unwrap();
    (dir, accounts, fake)
}

async fn mirror(accounts: &Accounts, list: &[SharedAccount], pools: &[SharedPool]) -> Changes {
    let catalog = Catalog {
        accounts: list.to_vec(),
        pools: pools.to_vec(),
    };
    accounts
        .mirror(&link("made-up-key"), catalog)
        .await
        .unwrap()
}

/// What Codex keeps of a login, with made-up ids.
fn sign_in(dir: &tempfile::TempDir, account: &AccountId, user: &str) -> String {
    use base64::Engine as _;
    let home = dir.path().join("codex").join(account.as_str());
    std::fs::create_dir_all(&home).unwrap();
    let claims = serde_json::json!({
        "https://api.openai.com/auth": {"chatgpt_user_id": user, "chatgpt_account_id": "w"}
    });
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    let login = serde_json::json!({"tokens": {"id_token": format!("x.{claims}.x")}});
    std::fs::write(home.join("auth.json"), login.to_string()).unwrap();
    codex::identity(&home).unwrap()
}

const CLAUDE: ProviderKind = ProviderKind::Claude;
const CODEX: ProviderKind = ProviderKind::Codex;

#[tokio::test]
async fn shared_defaults_follow_the_main_labby_until_a_local_account_is_chosen() {
    let (_dir, accounts, _) = joined().await;
    let jake = owner("jake");
    let mut list = [account(&id(), CLAUDE, "a"), account(&id(), CLAUDE, "b")];
    list[1].is_default = true;
    mirror(&accounts, &list, &[]).await;
    assert_eq!(accounts.list(&jake, None).await.unwrap()[0].id, list[1].id);
    list[1].is_default = false;
    list[0].is_default = true;
    mirror(&accounts, &list, &[]).await;
    assert_eq!(accounts.list(&jake, None).await.unwrap()[0].id, list[0].id);
    let local = accounts
        .add_claude(&jake, "local", SecretValue::new("example"))
        .await
        .unwrap();
    accounts.set_default(&jake, &local.id).await.unwrap();
    mirror(&accounts, &list, &[]).await;
    assert_eq!(accounts.list(&jake, None).await.unwrap()[0].id, local.id);
}

#[tokio::test]
async fn a_borrowed_claude_account_starts_with_the_login_the_lender_gives() {
    let (_dir, accounts, fake) = joined().await;
    let jake = owner("jake");
    let work = id();
    let changes = mirror(&accounts, &[account(&work, CLAUDE, "work")], &[]).await;
    assert_eq!(changes.added, ["work"]);
    *fake.token.lock().unwrap() = Some("made-up-token");
    let launch = accounts.resolve(&jake, CLAUDE, None).await.unwrap();
    assert_eq!(launch.account_id, work);
    assert_eq!(launch.env[CLAUDE_TOKEN_ENV].expose(), "made-up-token");
    assert_eq!(accounts.home_of(&work).await.unwrap().as_deref(), Some(HUB));
    assert_eq!(accounts.home_of(&id()).await.unwrap(), None);
    // The login is not written down here.
    let sealed = accounts.owned(&jake, &work).await.unwrap().sealed;
    assert!(sealed.is_none());
}

#[tokio::test]
async fn while_the_lender_is_away_only_a_chat_that_named_nothing_uses_the_own_login() {
    let (_dir, accounts, _fake) = joined().await;
    let jake = owner("jake");
    let work = id();
    mirror(&accounts, &[account(&work, CLAUDE, "work")], &[]).await;
    let alone = accounts.resolve(&jake, CLAUDE, None).await.unwrap_err();
    assert_eq!(alone.to_string(), "tootie is away");
    let token = SecretValue::new("own-made-up");
    let own = accounts.add_claude(&jake, "mine", token).await.unwrap();
    assert!(!own.is_default);
    let launch = accounts.resolve(&jake, CLAUDE, None).await.unwrap();
    assert_eq!(launch.account_id, own.id);
    let picked = accounts.resolve(&jake, CLAUDE, Some(&work)).await;
    assert_eq!(picked.unwrap_err().kind(), "service_unavailable");
}

#[tokio::test]
async fn a_catalog_changes_only_what_came_from_there() {
    let (_dir, accounts, _fake) = joined().await;
    let jake = owner("jake");
    let token = || SecretValue::new("own-made-up");
    let own = accounts.add_claude(&jake, "work", token()).await.unwrap();
    let hers = accounts
        .add_claude(&owner("eve"), "hers", token())
        .await
        .unwrap();
    let work = id();
    let bad = AccountId::new("../../etc");
    let list = [
        account(&own.id, CLAUDE, "taken over"),
        account(&hers.id, CLAUDE, "taken over"),
        account(&bad, CODEX, "bad"),
        account(&work, CLAUDE, "work"),
    ];
    let changes = mirror(&accounts, &list, &[pool(&own.id, CLAUDE, &[&own.id])]).await;
    assert_eq!(changes.skipped.len(), 4, "{changes:?}");
    let listed = accounts.list(&jake, None).await.unwrap();
    let labels: Vec<_> = listed.iter().map(|one| one.label.as_str()).collect();
    // The name was taken here, so the borrowed one says where it is from.
    assert_eq!(labels, ["work", "work (tootie)"]);
    assert!(listed[0].borrowed.is_none() && listed[0].is_default);
    let hers = accounts.list(&owner("eve"), None).await.unwrap();
    assert_eq!(hers[0].label, "hers");
    // The same again changes nothing.
    let again = mirror(&accounts, &list[3..], &[]).await;
    assert_eq!(again, Changes::default());
}

#[tokio::test]
async fn an_account_not_shared_any_more_stays_as_withdrawn_and_can_come_back() {
    let (_dir, accounts, _fake) = joined().await;
    let jake = owner("jake");
    let work = id();
    let list = [account(&work, CLAUDE, "work")];
    let group = id();
    mirror(&accounts, &list, &[pool(&group, CLAUDE, &[&work])]).await;
    let refused = accounts.remove(&jake, &work).await.unwrap_err();
    assert!(refused.to_string().contains("tootie"), "{refused}");

    assert_eq!(mirror(&accounts, &[], &[]).await.withdrawn, ["work"]);
    assert!(accounts.list(&jake, None).await.unwrap()[0].is_withdrawn());
    assert_eq!(accounts.pools(&jake).await.unwrap(), []);
    assert!(
        accounts
            .session_config_property(&jake, CLAUDE)
            .await
            .unwrap()
            .is_none()
    );
    let error = accounts
        .resolve(&jake, CLAUDE, Some(&work))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("does not share"), "{error}");
    let error = accounts.resolve(&jake, CLAUDE, None).await.unwrap_err();
    assert_eq!(error.kind(), "not_found");
    assert!(accounts.set_default(&jake, &work).await.is_err());

    assert_eq!(mirror(&accounts, &list, &[]).await.added, ["work"]);
    let back = accounts.list(&jake, None).await.unwrap();
    assert!(back[0].is_default && !back[0].is_withdrawn());
    mirror(&accounts, &[], &[]).await;
    accounts.remove(&jake, &work).await.unwrap();
    assert_eq!(accounts.list(&jake, None).await.unwrap(), []);
}

#[tokio::test]
async fn a_borrowed_codex_account_needs_the_same_login_here_once() {
    let (dir, accounts, fake) = joined().await;
    let jake = owner("jake");
    let work = id();
    let mut shared = account(&work, CODEX, "work");
    shared.identity = Some(sign_in(&dir, &work, "jake"));
    mirror(&accounts, &[shared], &[]).await;
    let launch = accounts.resolve(&jake, CODEX, Some(&work)).await.unwrap();
    assert!(launch.env[CODEX_HOME_ENV].expose().ends_with(work.as_str()));
    assert_eq!(*fake.asked.lock().unwrap(), ["using work"]);
    // It cannot be removed while it is shared, and the refusal costs no login.
    assert!(accounts.remove(&jake, &work).await.is_err());
    accounts.resolve(&jake, CODEX, Some(&work)).await.unwrap();

    sign_in(&dir, &work, "somebody-else");
    let error = accounts
        .resolve(&jake, CODEX, Some(&work))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("another ChatGPT account"),
        "{error}"
    );
    std::fs::remove_dir_all(dir.path().join("codex").join(work.as_str())).unwrap();
    let error = accounts
        .resolve(&jake, CODEX, Some(&work))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("sign in to `work` here once"),
        "{error}"
    );
    let health = accounts.check(&jake, &work).await.unwrap();
    assert!(!health.ready && health.message.contains("once"));
}

#[tokio::test]
async fn a_borrowed_codex_pool_uses_an_account_this_machine_is_signed_in_to() {
    let (dir, accounts, _fake) = joined().await;
    let jake = owner("jake");
    let (one, two, group) = (id(), id(), id());
    let list = [account(&one, CODEX, "one"), account(&two, CODEX, "two")];
    mirror(&accounts, &list, &[pool(&group, CODEX, &[&one, &two])]).await;
    let error = accounts
        .resolve(&jake, CODEX, Some(&group))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("`one`"), "{error}");
    sign_in(&dir, &two, "jake");
    let launch = accounts.resolve(&jake, CODEX, Some(&group)).await.unwrap();
    assert_eq!(launch.account_id, two);
}

#[tokio::test]
async fn an_empty_borrowed_pool_says_where_to_add_an_account() {
    let (_dir, accounts, _fake) = joined().await;
    let group = id();
    mirror(&accounts, &[], &[pool(&group, CLAUDE, &[])]).await;
    let refused = accounts.resolve(&owner("jake"), CLAUDE, Some(&group)).await;
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("pick or add one on tootie"), "{refused}");
}

#[tokio::test]
async fn looking_for_copies_of_a_codex_session_asks_the_lender_for_nothing() {
    let (dir, accounts, fake) = joined().await;
    let (one, two) = (id(), id());
    let list = [account(&one, CODEX, "one"), account(&two, CODEX, "two")];
    mirror(&accounts, &list, &[]).await;
    sign_in(&dir, &one, "jake");
    let session = "0199b6f0-0000-7000-8000-000000000001";
    let copies = accounts
        .copies(&owner("jake"), CODEX, &one, session, &[])
        .await
        .unwrap();
    assert!(copies.is_empty());
    assert_eq!(*fake.asked.lock().unwrap(), Vec::<String>::new());
}

#[tokio::test]
async fn a_refused_borrowed_claude_login_is_signed_in_to_where_it_belongs() {
    let (_dir, accounts, _fake) = joined().await;
    let work = id();
    mirror(&accounts, &[account(&work, CLAUDE, "work")], &[]).await;
    let list = accounts.list(&owner("jake"), None).await.unwrap();
    let advice = super::super::login::sign_in_again(&list[0]);
    assert!(advice.contains("again on tootie"), "{advice}");
}

#[tokio::test]
async fn a_borrowed_pool_moves_on_as_its_labby_says_or_by_itself() {
    let (_dir, accounts, fake) = joined().await;
    let jake = owner("jake");
    let (one, two, three, group) = (id(), id(), id(), id());
    let list = [
        account(&one, CLAUDE, "one"),
        account(&two, CLAUDE, "two"),
        account(&three, CLAUDE, "three"),
    ];
    let pools = [pool(&group, CLAUDE, &[&one, &two, &three])];
    mirror(&accounts, &list, &pools).await;
    let limit = || async {
        let now = std::time::Instant::now();
        accounts.after_limit(&jake, &one, now).await.unwrap()
    };
    let active = || async { accounts.pools(&jake).await.unwrap()[0].active.clone() };
    *fake.next.lock().unwrap() = Some(Some(NextAccount {
        next: Some(three.clone()),
        first_free: None,
    }));
    assert_eq!(limit().await.unwrap().next.unwrap().0, three);
    assert_eq!(active().await, Some(three.clone()));
    // It has none left, or stopped switching.
    *fake.next.lock().unwrap() = Some(Some(NextAccount {
        next: None,
        first_free: Some(("one".into(), jiff::Timestamp::UNIX_EPOCH)),
    }));
    let none_left = limit().await.unwrap();
    assert!(none_left.next.is_none());
    assert_eq!(none_left.first_free.unwrap().0, "one");
    *fake.next.lock().unwrap() = Some(None);
    assert!(limit().await.is_none());
    // Away: this machine goes on by itself.
    mirror(&accounts, &list, &pools).await;
    *fake.next.lock().unwrap() = None;
    assert_eq!(limit().await.unwrap().next.unwrap().0, two);
    assert_eq!(active().await, Some(two));

    // It is changed where it belongs.
    let error = accounts.remove_pool(&jake, &group).await.unwrap_err();
    assert!(error.to_string().contains("belongs to tootie"), "{error}");
    let error = accounts.create_pool(&jake, "own", vec![one.clone()]).await;
    assert_eq!(error.unwrap_err().kind(), "invalid_param");
    let error = accounts.share(&jake, &one, true).await.unwrap_err();
    assert!(error.to_string().contains("cannot lend on"), "{error}");
}

#[tokio::test]
async fn a_new_login_there_forgets_what_the_old_one_used() {
    let (_dir, accounts, _fake) = joined().await;
    let jake = owner("jake");
    let work = id();
    let mut shared = account(&work, CLAUDE, "work");
    shared.windows = vec![UsageWindow {
        name: "Weekly".into(),
        used_percent: Some(99.0),
        limit_reached: true,
        one_model: false,
        resets_at: Some(jiff::Timestamp::MAX),
        read_at: jiff::Timestamp::now(),
    }];
    mirror(&accounts, &[shared.clone()], &[]).await;
    assert!(accounts.usage(&jake, &work).await.unwrap().limit_reached);
    shared.version = "2".into();
    shared.windows.clear();
    let changes = mirror(&accounts, &[shared], &[]).await;
    assert_eq!(changes.new_login, [work.clone()]);
    assert!(!accounts.usage(&jake, &work).await.unwrap().limit_reached);
}

#[tokio::test]
async fn an_ended_link_withdraws_all_unless_the_machine_joined_again() {
    let (_dir, accounts, _fake) = joined().await;
    let jake = owner("jake");
    let work = id();
    mirror(&accounts, &[account(&work, CLAUDE, "work")], &[]).await;
    accounts.save_joined(&link("second-key")).await.unwrap();
    let old = SecretValue::new("made-up-key");
    assert!(!accounts.end_joined(&jake, &old, "removed").await.unwrap());
    assert!(accounts.joined().await.unwrap()[0].ended.is_none());
    let current = SecretValue::new("second-key");
    assert!(
        accounts
            .end_joined(&jake, &current, "removed")
            .await
            .unwrap()
    );
    assert_eq!(
        accounts.joined().await.unwrap()[0].ended.as_deref(),
        Some("removed")
    );
    assert!(accounts.list(&jake, None).await.unwrap()[0].is_withdrawn());
    // A late answer does not bring them back.
    let late = mirror(&accounts, &[account(&work, CLAUDE, "work")], &[]).await;
    assert_eq!(late, Changes::default());
    accounts.forget_joined(&jake).await.unwrap();
    assert!(accounts.joined().await.unwrap().is_empty());
}

/// A machine that only borrows sends the use of accounts it knows are lent.
#[tokio::test]
async fn use_recorded_while_the_accounts_cannot_be_read_still_names_their_lender() {
    use crate::usage::{Ending, Place, Usage};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("accounts.sqlite3");
    let sealer = Arc::new(super::super::tests::TestSealer);
    let accounts = Accounts::open(&file, dir.path().join("codex"), sealer).unwrap();
    accounts.save_joined(&link("made-up-key")).await.unwrap();
    let (work, jake) = (id(), owner("jake"));
    mirror(&accounts, &[account(&work, CLAUDE, "work")], &[]).await;
    let accounts = Arc::new(accounts);
    let rename = |from: &str, to: &str| {
        let sql = format!("ALTER TABLE {from} RENAME TO {to}");
        Connection::open(&file)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
    };
    let start = || Usage::start(dir.path(), "laptop", Some(accounts.clone()));
    let turn = |usage: &Usage, turn: &str| {
        let at = Place {
            owner: &jake,
            provider: CLAUDE,
            account: Some(&work),
            session: "s1",
            chat: "ahp-chat:/s1",
            subagent: false,
            turn: Some(turn),
            model: None,
        };
        usage.started(&at);
        let used = serde_json::json!({"usage": {"inputTokens": 1, "outputTokens": 1}});
        usage.answered(&at, &used, false);
        usage.ended(&at, Ending::Complete);
    };
    let lenders = |rows: &[crate::usage::UsageRow]| {
        let homes = rows.iter().map(|row| row.account_home.clone());
        homes.collect::<Vec<_>>()
    };
    let hub = || Some(HUB.to_owned());

    rename("accounts", "away");
    let usage = start().await;
    turn(&usage, "t1");
    usage.flush().await;
    // Not sent as a turn of the machine's own, which it would keep to itself.
    let error = usage.not_copied(HUB, &jake, 9).await.unwrap_err();
    assert_eq!(error.kind(), "service_unavailable");
    rename("away", "accounts");
    let unsent = usage.not_copied(HUB, &jake, 9).await.unwrap();
    assert_eq!(lenders(&unsent.rows), [hub()]);
    // The turn does not change again, and its row learns it all the same.
    for tries in 0.. {
        let saved = usage.rows_since(&jake, 0, 9).await.unwrap().rows;
        if lenders(&saved) == [hub()] {
            break;
        }
        assert!(tries < 400, "it was not looked up again");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Labby stops before the next look.
    rename("accounts", "away");
    turn(&usage, "t2");
    usage.flush().await;
    drop(usage);
    rename("away", "accounts");
    let unsent = start().await.not_copied(HUB, &jake, 9).await.unwrap();
    assert_eq!(lenders(&unsent.rows), [hub(), hub()]);
}

/// What a start of this Labby clears.
fn start_again(dir: &tempfile::TempDir, accounts: &Accounts) {
    let connection = accounts.connection.lock().unwrap();
    super::super::homes::clear_at_start(&connection, &dir.path().join("codex"));
}

#[tokio::test]
async fn a_start_keeps_the_codex_homes_of_borrowed_and_shared_accounts() {
    let (dir, accounts, _) = joined().await;
    let (borrowed, withdrawn) = (id(), id());
    let list = [borrowed.clone(), withdrawn.clone()];
    let list = list.map(|id| account(&id, CODEX, id.as_str()));
    mirror(&accounts, &list, &[]).await;
    mirror(&accounts, &list[..1], &[]).await;
    let jake = owner("jake");
    let (own, _) = accounts.add_codex(&jake, "own").await.unwrap();
    accounts.share(&jake, &own.id, true).await.unwrap();
    for id in [&borrowed, &withdrawn, &own.id] {
        sign_in(&dir, id, "me");
    }

    start_again(&dir, &accounts);
    // Also once this machine has left the Labby that shared them.
    accounts.forget_joined(&jake).await.unwrap();
    start_again(&dir, &accounts);
    for id in [&borrowed, &withdrawn, &own.id] {
        let home = dir.path().join("codex").join(id.as_str());
        assert!(home.join("auth.json").is_file(), "{id}");
    }
}

#[tokio::test]
async fn an_account_shared_again_after_it_was_removed_keeps_its_new_login() {
    let (dir, accounts, _) = joined().await;
    let (jake, work) = (owner("jake"), id());
    let list = [account(&work, CODEX, "work")];
    let home = dir.path().join("codex").join(work.as_str());
    mirror(&accounts, &list, &[]).await;
    sign_in(&dir, &work, "me");
    let agent = accounts.use_home(&work);
    mirror(&accounts, &[], &[]).await;
    accounts.remove(&jake, &work).await.unwrap();
    assert!(!home.exists());

    // The same account, with the id it had.
    mirror(&accounts, &list, &[]).await;
    sign_in(&dir, &work, "me");
    agent.end().await;
    start_again(&dir, &accounts);
    assert!(home.join("auth.json").is_file());

    mirror(&accounts, &[], &[]).await;
    accounts.remove(&jake, &work).await.unwrap();
    sign_in(&dir, &work, "me");
    start_again(&dir, &accounts);
    assert!(!home.exists());
}

/// Its agent is asked what it offers like that of an account of this machine.
#[tokio::test]
async fn a_borrowed_account_is_usable_until_it_is_withdrawn() {
    let (dir, accounts, _) = joined().await;
    let (claude, codex) = (id(), id());
    let mut both = [
        account(&claude, CLAUDE, "work"),
        account(&codex, CODEX, "plus"),
    ];
    mirror(&accounts, &both, &[]).await;
    let usable = async || {
        let all = accounts.usable().await.unwrap().into_iter();
        all.map(|one| (one.account, one.login)).collect::<Vec<_>>()
    };
    // Nobody signed in to the Codex one here.
    let first = usable().await;
    assert_eq!(first.len(), 1, "{first:?}");
    sign_in(&dir, &codex, "u");
    assert_eq!(usable().await.len(), 2);

    // Signed in to again at its own Labby.
    both[0].version = "2".into();
    mirror(&accounts, &both[..1], &[]).await;
    let now = usable().await;
    assert_eq!(now.len(), 1, "{now:?}");
    assert_eq!(now[0].0, claude);
    assert_ne!(now, first);

    mirror(&accounts, &[], &[]).await;
    assert_eq!(usable().await, []);
    let jake = owner("jake");
    assert_eq!(accounts.runs_under(&jake, CLAUDE, None).await, None);
}

/// Asking an agent what it offers is no use of the account that others see.
#[tokio::test]
async fn a_look_borrows_a_login_for_itself_and_none_that_is_here() {
    let (dir, accounts, fake) = joined().await;
    let jake = owner("jake");
    let (claude, codex) = (id(), id());
    let both = [
        account(&claude, CLAUDE, "work"),
        account(&codex, CODEX, "plus"),
    ];
    mirror(&accounts, &both, &[]).await;
    sign_in(&dir, &codex, "u");
    *fake.token.lock().unwrap() = Some("made-up-token");
    for (provider, account) in [(CLAUDE, &claude), (CODEX, &codex)] {
        let look = accounts.resolve_to_look(&jake, provider, account).await;
        assert_eq!(look.unwrap().account_id, *account);
    }
    accounts.look_over(&jake, &claude);
    let asked = std::mem::take(&mut *fake.asked.lock().unwrap());
    assert_eq!(asked, ["work for a look", &format!("over {claude}")]);

    // Only what is lent anew each time needs its Labby.
    for answers in [false, true] {
        *fake.answers.lock().unwrap() = answers;
        for one in accounts.usable().await.unwrap() {
            assert_eq!(one.reachable, answers || one.provider == CODEX, "{one:?}");
        }
    }
}
