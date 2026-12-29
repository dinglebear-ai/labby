#![allow(clippy::panic)]

use std::sync::{Arc, Mutex};

use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::borrowed::Asking;
use super::super::lending::NextAccount;
use super::super::tests::{fixture, owner};
use super::super::{CODEX_HOME_ENV, Joined, Lender, Machine, PoolChange, SignInFor, SignInStatus};
use super::*;
use crate::{AccountLaunch, AccountResolver as _, OwnerId, ProviderKind};

const TOKENS: &str = "/api/accounts/oauth/token";
const HOUR: i64 = 3600;

async fn setup() -> (tempfile::TempDir, Accounts, MockServer) {
    // Another test may have done it.
    drop(rustls::crypto::ring::default_provider().install_default());
    let openai = MockServer::start().await;
    let (dir, mut accounts) = fixture();
    accounts.chatgpt = ChatGpt::at(&openai.uri());
    (dir, accounts, openai)
}

fn new(label: &str) -> SignInFor {
    SignInFor::New {
        provider: ProviderKind::Codex,
        label: label.into(),
        chatgpt: true,
    }
}

fn param(url: &str, name: &str) -> String {
    let url = Url::parse(url).unwrap();
    let mut pairs = url.query_pairs();
    let found = pairs.find(|(key, _)| key == name);
    found
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// OpenAI's answer number `number` to somebody it knows as `who`.
fn tokens(openai: &MockServer, page: &str, who: &str, number: u8, lasts: i64) -> Value {
    let exp = jiff::Timestamp::now().as_second() + HOUR;
    let claims = json!({
        "iss": openai.uri(),
        "aud": "oaiapp_labby",
        "sub": who,
        "email": "jake@example.com",
        "nonce": param(page, "nonce"),
        "exp": exp,
    });
    json!({
        "access_token": format!("made-up-access-{number}"),
        "refresh_token": format!("made-up-renewal-{number}"),
        "id_token": format!("e30.{}.e30", URL_SAFE_NO_PAD.encode(claims.to_string())),
        "token_type": "Bearer",
        "expires_in": lasts,
        "scope": SCOPES,
    })
}

async fn answer(openai: &MockServer, grant: &str, status: u16, body: Value) {
    Mock::given(method("POST"))
        .and(path(TOKENS))
        .and(body_string_contains(format!("grant_type={grant}")))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .up_to_n_times(1)
        .mount(openai)
        .await;
}

fn landed(page: &str) -> SecretValue {
    let state = param(page, "state");
    SecretValue::new(format!(
        "{REDIRECT}?code=made-up-code&state={state}&client_id=oaiapp_labby"
    ))
}

/// Sign in for `wanted` as `who`, to a login that lasts for `lasts` seconds.
async fn sign_in(
    accounts: &Accounts,
    openai: &MockServer,
    wanted: SignInFor,
    who: &str,
    lasts: i64,
) -> Result<Account> {
    let jake = owner("jake");
    let started = accounts.sign_in(&jake, wanted).await?;
    assert!(started.needs_code);
    let body = tokens(openai, &started.url, who, 1, lasts);
    answer(openai, "authorization_code", 200, body).await;
    let address = Some(landed(&started.url));
    match accounts
        .finish_sign_in(&jake, &started.sign_in_id, address)
        .await?
    {
        SignInStatus::Done { account } => Ok(account),
        SignInStatus::Waiting => panic!("it still waits"),
    }
}

async fn asked(openai: &MockServer, grant: &str) -> usize {
    let all = openai.received_requests().await.unwrap();
    let grant = format!("grant_type={grant}");
    all.iter()
        .filter(|one| String::from_utf8_lossy(&one.body).contains(&grant))
        .count()
}

/// The token an agent started with `launch` reads.
fn token_of(launch: &AccountLaunch) -> String {
    let home = Path::new(launch.env[CODEX_HOME_ENV].expose());
    let settings = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(settings.contains("model_provider = \"chatgpt_plan\""));
    let file = home.join(TOKEN_FILE);
    assert!(settings.contains(&format!("args = [{:?}]", file.to_str().unwrap())));
    use std::os::unix::fs::PermissionsExt as _;
    let mode = file.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    std::fs::read_to_string(file).unwrap()
}

#[tokio::test]
async fn an_owner_signs_in_with_the_address_the_page_ends_on() {
    let (_dir, accounts, openai) = setup().await;
    let jake = owner("jake");
    let started = accounts.sign_in(&jake, new("plan")).await.unwrap();
    assert_eq!(param(&started.url, "client_id"), UNREGISTERED);
    assert_eq!(param(&started.url, "redirect_uri"), REDIRECT);
    assert!(param(&started.url, "ext_agent_host_id").starts_with("urn:uuid:"));

    let finish = |address: String| {
        accounts.finish_sign_in(&jake, &started.sign_in_id, Some(SecretValue::new(address)))
    };
    let code = finish("made-up-code".into()).await.unwrap_err();
    assert!(code.to_string().contains("whole address"), "{code}");
    let other = finish(format!("{REDIRECT}?code=c&state=other")).await;
    let other = other.unwrap_err();
    assert!(other.to_string().contains("another sign-in"), "{other}");
    assert_eq!(asked(&openai, "authorization_code").await, 0);

    let body = tokens(&openai, &started.url, "user-1", 1, HOUR);
    answer(&openai, "authorization_code", 200, body).await;
    // As some browsers copy it.
    let address = landed(&started.url).expose().replace("http://", "");
    let SignInStatus::Done { account } = finish(address).await.unwrap() else {
        panic!("it still waits");
    };
    assert!(account.chatgpt && account.is_default);

    let launch = accounts.resolve(&jake, ProviderKind::Codex, None).await;
    assert_eq!(token_of(&launch.unwrap()), "made-up-access-1");
    assert!(accounts.check(&jake, &account.id).await.unwrap().ready);
    let usage = accounts.usage(&jake, &account.id).await.unwrap();
    assert!(!usage.limit_reached && usage.message.is_some());
    assert!(accounts.codex_login(&jake, &account.id).await.is_err());
}

#[tokio::test]
async fn what_chatgpt_does_not_allow_adds_no_account() {
    let (_dir, accounts, openai) = setup().await;
    let jake = owner("jake");
    let ends = async |change: &dyn Fn(&mut Value), address: &dyn Fn(&str) -> SecretValue| {
        let started = accounts.sign_in(&jake, new("plan")).await.unwrap();
        let mut body = tokens(&openai, &started.url, "user-1", 1, HOUR);
        change(&mut body);
        openai.reset().await;
        answer(&openai, "authorization_code", 200, body).await;
        let address = Some(address(&started.url));
        let ended = accounts
            .finish_sign_in(&jake, &started.sign_in_id, address)
            .await;
        ended.unwrap_err().to_string()
    };
    let declined = ends(&|_| {}, &|page| {
        let state = param(page, "state");
        SecretValue::new(format!("{REDIRECT}?error=access_denied&state={state}"))
    });
    assert!(declined.await.contains("declined"));
    let scope = ends(&|body| body["scope"] = json!("openid email"), &landed);
    assert!(scope.await.contains("plan"));
    let short = ends(&|body| body["refresh_token"] = Value::Null, &landed);
    assert!(short.await.contains("within the hour"));
    // For another app, or an answer to another sign-in.
    let foreign = ends(&|body| body["id_token"] = json!("e30.e30.e30"), &landed);
    assert!(foreign.await.contains("does not belong"));
    assert_eq!(accounts.list(&jake, None).await.unwrap(), []);
}

#[tokio::test]
async fn a_login_is_renewed_once_for_all_who_ask() {
    let (_dir, accounts, openai) = setup().await;
    let account = sign_in(&accounts, &openai, new("plan"), "user-1", 60)
        .await
        .unwrap();
    let again = tokens(&openai, "https://x.example/", "user-1", 2, HOUR);
    answer(&openai, "refresh_token", 200, again).await;
    let usable = accounts.usable().await.unwrap();
    assert_eq!(usable[0].account, account.id);

    let (one, two) = tokio::join!(
        accounts.chatgpt_access(&account.id),
        accounts.chatgpt_access(&account.id)
    );
    assert_eq!(one.unwrap().access_token, "made-up-access-2");
    assert_eq!(two.unwrap().access_token, "made-up-access-2");
    assert_eq!(asked(&openai, "refresh_token").await, 1);
    let sent = openai.received_requests().await.unwrap();
    let sent = String::from_utf8_lossy(&sent.last().unwrap().body).into_owned();
    assert!(sent.contains("refresh_token=made-up-renewal-1"), "{sent}");
    // It is still the same login, so what an agent offers is not asked again.
    assert_eq!(accounts.usable().await.unwrap(), usable);
}

#[tokio::test]
async fn an_answer_that_names_no_error_does_not_end_a_login() {
    let (_dir, accounts, openai) = setup().await;
    let account = sign_in(&accounts, &openai, new("plan"), "user-1", 30)
        .await
        .unwrap();
    // A page from something in between, and an answer that was cut off.
    for (status, body) in [(403, json!("blocked")), (200, json!("{"))] {
        answer(&openai, "refresh_token", status, body).await;
        let none = accounts.chatgpt_access(&account.id).await;
        assert!(matches!(none, Err(AgentHostError::Unavailable(_))));
    }
    // The one that was used stays good when no new one comes.
    for number in [2, 3] {
        let mut body = tokens(&openai, "https://x.example/", "user-1", number, 30);
        body.as_object_mut().unwrap().remove("refresh_token");
        answer(&openai, "refresh_token", 200, body).await;
        let access = accounts.chatgpt_access(&account.id).await.unwrap();
        assert_eq!(access.access_token, format!("made-up-access-{number}"));
    }
    let sent = openai.received_requests().await.unwrap();
    let last = String::from_utf8_lossy(&sent.last().unwrap().body).into_owned();
    assert!(last.contains("refresh_token=made-up-renewal-1"), "{last}");
}

#[tokio::test]
async fn an_agent_that_runs_gets_a_new_token_in_its_file() {
    let (dir, accounts, openai) = setup().await;
    let account = sign_in(&accounts, &openai, new("plan"), "user-1", HOUR)
        .await
        .unwrap();
    let file = dir
        .path()
        .join("codex")
        .join(account.id.as_str())
        .join(TOKEN_FILE);
    let written_after_a_look = async || {
        // The keeper has to be asleep, or it starts its minute later.
        tokio::time::sleep(Duration::from_millis(100)).await;
        tokio::time::pause();
        tokio::time::advance(LOOK_EVERY + Duration::from_secs(1)).await;
        tokio::time::resume();
        for _ in 0..50 {
            if file.is_file() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    };
    let (one, two) = (
        accounts.use_home(&account.id),
        accounts.use_home(&account.id),
    );
    one.end().await;
    assert!(written_after_a_look().await);

    std::fs::remove_file(&file).unwrap();
    two.end().await;
    assert!(!written_after_a_look().await, "no agent runs any more");
}

#[tokio::test]
async fn a_login_that_openai_ended_is_not_tried_again() {
    let (_dir, accounts, openai) = setup().await;
    let jake = owner("jake");
    let account = sign_in(&accounts, &openai, new("plan"), "user-1", 30)
        .await
        .unwrap();
    accounts.share(&jake, &account.id, true).await.unwrap();

    // A server that is down says nothing of the login.
    answer(&openai, "refresh_token", 503, json!({})).await;
    let down = accounts.chatgpt_access(&account.id).await;
    assert!(matches!(down, Err(AgentHostError::Unavailable(_))));
    assert!(accounts.catalog(&jake).await.unwrap().accounts[0].ready);

    let over = json!({ "error": "invalid_grant" });
    answer(&openai, "refresh_token", 400, over).await;
    for _ in 0..2 {
        let health = accounts.check(&jake, &account.id).await.unwrap();
        assert!(!health.ready);
        assert!(
            health.message.contains("sign in to it again"),
            "{}",
            health.message
        );
    }
    assert_eq!(asked(&openai, "refresh_token").await, 2);
    assert!(!accounts.catalog(&jake).await.unwrap().accounts[0].ready);

    // The registration it has is used again, and only for the same person.
    let known = || SignInFor::Existing(account.id.clone());
    let page = accounts.sign_in(&jake, known()).await.unwrap().url;
    assert_eq!(param(&page, "client_id"), "oaiapp_labby");
    assert_eq!(param(&page, "login_hint"), "jake@example.com");
    let other = sign_in(&accounts, &openai, known(), "user-2", HOUR).await;
    assert!(
        other
            .unwrap_err()
            .to_string()
            .contains("another ChatGPT account")
    );
    let before = accounts.catalog(&jake).await.unwrap().accounts[0]
        .version
        .clone();
    sign_in(&accounts, &openai, known(), "user-1", HOUR)
        .await
        .unwrap();
    let shared = accounts.catalog(&jake).await.unwrap().accounts[0].clone();
    assert!(shared.ready && shared.version != before);
}

/// The Labby that holds the account, as a machine that joined reaches it.
struct Main {
    accounts: Accounts,
    machine: Machine,
    asked: Arc<Mutex<Vec<Purpose>>>,
}

impl Lender for Main {
    fn borrow<'a>(
        &'a self,
        _: &'a OwnerId,
        account: &'a Account,
        purpose: Purpose,
    ) -> Asking<'a, SecretValue> {
        self.asked.lock().unwrap().push(purpose);
        Box::pin(async move { Ok(self.accounts.lend(&self.machine, &account.id).await?.token) })
    }

    fn using(&self, _: &OwnerId, _: &Account) {
        panic!("nobody signs in to it here");
    }

    fn look_over(&self, _: &OwnerId, _: &AccountId) {}

    fn answers(&self, _: &OwnerId) -> bool {
        true
    }

    fn at_limit<'a>(
        &'a self,
        _: &'a OwnerId,
        _: &'a AccountId,
        _: Vec<AccountId>,
    ) -> Asking<'a, Option<NextAccount>> {
        Box::pin(async { Ok(None) })
    }
}

#[tokio::test]
async fn a_machine_that_borrows_it_gets_the_token_of_the_hour_and_no_more() {
    let (_dir, main, openai) = setup().await;
    let jake = owner("jake");
    let account = sign_in(&main, &openai, new("plan"), "user-1", HOUR)
        .await
        .unwrap();
    main.share(&jake, &account.id, true).await.unwrap();
    let code = main.invite(&jake, "laptop", true, None).await.unwrap().code;
    let accepted = main.accept(code.expose(), "installation-2").await.unwrap();
    let loan = main.lend(&accepted.machine, &account.id).await.unwrap();
    assert!(!loan.token.expose().contains("renewal"));

    let (_dir, laptop) = fixture();
    let joined = Joined {
        owner: jake.clone(),
        url: "https://main.example".into(),
        labby: "installation-1".into(),
        labby_name: "main".into(),
        machine: "laptop".into(),
        key: accepted.key,
        accounts_only: true,
        ended: None,
    };
    laptop.save_joined(&joined).await.unwrap();
    let catalog = main.catalog(&jake).await.unwrap();
    laptop.mirror(&joined, catalog.clone()).await.unwrap();
    let asked = Arc::<Mutex<Vec<Purpose>>>::default();
    laptop.set_lender(Arc::new(Main {
        accounts: main.clone(),
        machine: accepted.machine,
        asked: asked.clone(),
    }));

    let here = laptop.list(&jake, None).await.unwrap().remove(0);
    assert!(here.chatgpt && here.is_default);
    let launch = laptop.resolve(&jake, ProviderKind::Codex, None).await;
    assert_eq!(token_of(&launch.unwrap()), "made-up-access-1");
    // Its settings show before the first session too, on a loan for that only.
    let usable = laptop.usable().await.unwrap();
    assert!(usable[0].account == here.id && usable[0].reachable);
    let look = laptop
        .resolve_to_look(&jake, ProviderKind::Codex, &here.id)
        .await;
    assert_eq!(token_of(&look.unwrap()), "made-up-access-1");
    assert_eq!(*asked.lock().unwrap(), [Purpose::Chat, Purpose::Look]);
    assert!(laptop.check(&jake, &here.id).await.unwrap().ready);
    assert_eq!(
        laptop.usable_here(&[here.id.clone()]).await.unwrap().len(),
        1
    );
    let there = laptop.sign_in(&jake, SignInFor::Existing(here.id)).await;
    assert!(
        there
            .unwrap_err()
            .to_string()
            .contains("sign in to it there")
    );

    // A renewal is no new login: limits it met still count.
    let mut renewed = catalog;
    renewed.accounts[0].message = "renewed".into();
    let changes = laptop.mirror(&joined, renewed).await.unwrap();
    assert_eq!(changes.new_login, []);
}

#[tokio::test]
async fn a_chat_moves_only_to_an_account_with_its_kind_of_login() {
    let (_dir, accounts, openai) = setup().await;
    let jake = owner("jake");
    let plan = sign_in(&accounts, &openai, new("plan"), "user-1", HOUR)
        .await
        .unwrap();
    openai.reset().await;
    let second = sign_in(&accounts, &openai, new("second"), "user-2", HOUR)
        .await
        .unwrap();
    let (own, _) = accounts.add_codex(&jake, "own").await.unwrap();
    let members = vec![plan.id.clone(), own.id, second.id.clone()];
    let pool = accounts.create_pool(&jake, "codex", members).await.unwrap();
    let change = PoolChange {
        switch_at_limit: Some(true),
        ..PoolChange::default()
    };
    accounts.update_pool(&jake, &pool.id, change).await.unwrap();

    let now = std::time::Instant::now();
    let limit = accounts
        .after_limit(&jake, &plan.id, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(limit.next.unwrap().0, second.id);
    let limit = accounts
        .after_limit(&jake, &second.id, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(limit.next, None);
}

#[tokio::test]
async fn a_removed_account_is_ended_at_openai() {
    let (dir, accounts, openai) = setup().await;
    let account = sign_in(&accounts, &openai, new("plan"), "user-1", HOUR)
        .await
        .unwrap();
    let about = json!({ "revocation_endpoint": format!("{}/revoke", openai.uri()) });
    Mock::given(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(about))
        .mount(&openai)
        .await;
    Mock::given(path("/revoke"))
        .and(body_string_contains("token=made-up-renewal-1"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&openai)
        .await;
    accounts.remove(&owner("jake"), &account.id).await.unwrap();
    assert!(!dir.path().join("codex").join(account.id.as_str()).exists());
    let revoked = async || {
        let all = openai.received_requests().await.unwrap();
        all.iter().any(|one| one.url.path() == "/revoke")
    };
    for _ in 0..200 {
        if revoked().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("OpenAI was not told");
}
