//! One ChatGPT sign-in for a Codex account on every machine.
//!
//! OpenAI's "Sign in with ChatGPT" for open-source, self-hosted apps gives
//! Labby an access token for an hour and a renewal token that works once.
//! Labby keeps both sealed on the machine where the owner signed in, and is
//! the only one that renews them. Machines that borrow the account get the
//! access token alone, so no two of them can sign each other out, as copies of
//! Codex's own `auth.json` would.
//!
//! Codex takes the token through a model provider in the account's
//! `CODEX_HOME`, whose command prints the file that Labby keeps fresh. So an
//! agent that runs for longer than an hour goes on.
//!
//! <https://developers.openai.com/siwc/token-sharing-open-source/sign-in>

use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{Account, Accounts, Purpose, codex, lending, login, store};
use crate::{AccountId, AgentHostError, Result, SecretValue};

const ISSUER: &str = "https://auth.openai.com";
/// What the tokens are for, and where Codex sends its turns.
const RESOURCE: &str = "https://api.openai.com/v1";
/// Asks for a registration of its own; the page hands out the id to use after.
const UNREGISTERED: &str = "dynamic_agent_client";
/// Nothing listens there: the owner brings the address back, because their
/// browser is often on another machine than Labby.
const REDIRECT: &str = "http://127.0.0.1:1455/auth/callback";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// The scope that lets Codex run on the plan.
const USES_PLAN: &str = "chatgpt.tokens.use.direct";
const CALL_LIMIT: Duration = Duration::from_secs(20);

/// The file in the account's `CODEX_HOME` that Codex reads its token from.
const TOKEN_FILE: &str = "access-token";
/// A token is renewed when less than this is left of its hour. Longer than a
/// machine that borrows it goes on without asking again.
const RENEW_BEFORE: Duration = Duration::from_mins(20);
/// Less than this is as good as none.
const TOO_LATE: Duration = Duration::from_mins(1);
/// How often it is looked at while an agent runs. Short, because a machine that
/// slept wakes up with an old one.
const LOOK_EVERY: Duration = Duration::from_mins(1);

/// Starts the version these accounts are shared under, which is how a machine
/// that borrows one tells it from a Codex account it signs in to by itself.
const VERSION_PREFIX: &str = "chatgpt-";

/// Created beside the accounts, like [`super::pools::SCHEMA`]. One row: the
/// name OpenAI knows this Labby by.
pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chatgpt_host (id TEXT PRIMARY KEY NOT NULL);
";

/// Whether `version`, of a borrowed Codex account, is of one that comes with
/// its login.
pub(super) fn is_version(version: &str) -> bool {
    version.starts_with(VERSION_PREFIX)
}

/// The way to OpenAI's sign-in.
#[derive(Clone)]
pub(super) struct ChatGpt {
    issuer: Arc<str>,
    client: Arc<OnceLock<reqwest::Client>>,
    /// Held while a token is renewed: each renewal token works once.
    renewing: Arc<tokio::sync::Mutex<()>>,
}

impl Default for ChatGpt {
    fn default() -> Self {
        Self::at(ISSUER)
    }
}

/// A sign-in as it is sealed in the account's row.
#[derive(Serialize, Deserialize)]
struct Login {
    /// Names this sign-in. It stays while its tokens are renewed.
    id: String,
    /// What OpenAI registered Labby as for this account.
    client_id: String,
    /// Who signed in, by OpenAI's id.
    subject: String,
    email: Option<String>,
    access_token: String,
    expires_at: jiff::Timestamp,
    /// `None` once OpenAI refused it, so that it is not tried again.
    refresh_token: Option<String>,
}

/// An access token, as it also goes to a machine that borrows the account.
#[derive(Serialize, Deserialize)]
pub(super) struct Access {
    access_token: String,
    expires_at: jiff::Timestamp,
}

impl Access {
    /// As the login in a loan. The relay in between only passes it on.
    pub(super) fn to_loan(&self) -> Result<SecretValue> {
        Ok(SecretValue::new(serde_json::to_string(self)?))
    }
}

impl From<&Login> for Access {
    fn from(login: &Login) -> Self {
        Self {
            access_token: login.access_token.clone(),
            expires_at: login.expires_at,
        }
    }
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    /// A renewal may leave it out, and the one that was used then stays good.
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: String,
    expires_in: i64,
    #[serde(default)]
    scope: String,
}

impl Tokens {
    fn expire_at(&self) -> jiff::Timestamp {
        let now = jiff::Timestamp::now().as_second();
        jiff::Timestamp::from_second(now.saturating_add(self.expires_in))
            .unwrap_or(jiff::Timestamp::MAX)
    }
}

/// Why OpenAI gave no login, in words for the owner.
pub(super) enum Refused {
    /// The same can work the next time.
    Now(String),
    /// Only a new sign-in helps.
    ForGood(String),
}

type Asked<T> = std::result::Result<T, Refused>;

/// One sign-in on ChatGPT's page.
pub(super) struct Attempt {
    pub(super) url: String,
    client_id: String,
    state: String,
    nonce: String,
    verifier: String,
    /// The account's label and who it is of, when it had a login.
    known: Option<(String, String)>,
}

impl ChatGpt {
    pub(super) fn at(issuer: &str) -> Self {
        Self {
            issuer: issuer.into(),
            client: Arc::default(),
            renewing: Arc::default(),
        }
    }

    fn client(&self) -> Asked<&reqwest::Client> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(CALL_LIMIT)
            .build()
            .map_err(|_| Refused::Now("Labby could not set up a connection to ChatGPT".into()))?;
        Ok(self.client.get_or_init(|| client))
    }

    fn attempt(&self, host: &str, earlier: Option<(&Login, &Account)>) -> Result<Attempt> {
        let [state, nonce, verifier] = [(); 3].map(|()| lending::secret().expose().to_owned());
        let client_id = earlier.map_or(UNREGISTERED, |(login, _)| login.client_id.as_str());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let mut query = vec![
            ("client_id", client_id),
            ("ext_agent_host_id", host),
            ("response_type", "code"),
            ("redirect_uri", REDIRECT),
            ("scope", SCOPES),
            ("resource", RESOURCE),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        match earlier {
            None => query.push(("agent_name_hint", "Labby")),
            Some((login, _)) => query.extend(login.email.as_deref().map(|at| ("login_hint", at))),
        }
        let page = format!("{}/api/accounts/authorize", self.issuer);
        let url = Url::parse_with_params(&page, &query)
            .map_err(|_| AgentHostError::Provider("ChatGPT's address is malformed".into()))?;
        Ok(Attempt {
            url: url.into(),
            client_id: client_id.to_owned(),
            known: earlier.map(|(login, of)| (of.label.clone(), login.subject.clone())),
            state,
            nonce,
            verifier,
        })
    }

    /// Trade the address the owner's browser ended on for a login to seal.
    pub(super) async fn finish(&self, attempt: &Attempt, address: &str) -> Asked<SecretValue> {
        let (code, client_id) = attempt.answer(address)?;
        let tokens = self
            .tokens(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client_id),
                ("code", &code),
                ("code_verifier", &attempt.verifier),
                ("redirect_uri", REDIRECT),
                ("resource", RESOURCE),
            ])
            .await?;
        // It came from OpenAI itself over TLS, which OpenID Connect (Core,
        // 3.1.3.7) takes in place of a check of its signature.
        let claims = codex::claims(&tokens.id_token).unwrap_or_default();
        let for_us = match &claims["aud"] {
            Value::Array(all) => all.iter().any(|one| *one == client_id),
            one => *one == client_id,
        };
        let expires = claims["exp"].as_i64().unwrap_or_default();
        let subject = claims["sub"].as_str().unwrap_or_default();
        if claims["iss"] != *self.issuer
            || !for_us
            || claims["nonce"] != attempt.nonce
            || expires <= jiff::Timestamp::now().as_second()
            || subject.is_empty()
        {
            return Err(Refused::ForGood(
                "ChatGPT's answer does not belong to this sign-in; start it again".into(),
            ));
        }
        if let Some((label, _)) = attempt.known.as_ref().filter(|(_, who)| who != subject) {
            return Err(Refused::ForGood(format!(
                "you signed in to another ChatGPT account than the one `{label}` is for; start it again with that one, or add this one as a new account"
            )));
        }
        if !tokens.scope.split_whitespace().any(|one| one == USES_PLAN) {
            return Err(Refused::ForGood(
                "ChatGPT did not let Labby use this account's plan, which its workspace may not allow; pick another workspace, or sign in to Codex on each machine instead".into(),
            ));
        }
        if tokens.refresh_token.is_none() {
            return Err(Refused::ForGood(
                "ChatGPT gave Labby a login that ends within the hour; start it again".into(),
            ));
        }
        let login = Login {
            id: uuid::Uuid::new_v4().simple().to_string(),
            client_id,
            subject: subject.to_owned(),
            email: claims["email"].as_str().map(str::to_owned),
            expires_at: tokens.expire_at(),
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
        };
        serde_json::to_string(&login)
            .map(SecretValue::new)
            .map_err(|_| Refused::ForGood("the login could not be kept; start it again".into()))
    }

    async fn renew(&self, login: &Login) -> Asked<Tokens> {
        let Some(token) = &login.refresh_token else {
            return Err(Refused::ForGood("ChatGPT ended this sign-in".into()));
        };
        self.tokens(&[
            ("grant_type", "refresh_token"),
            ("client_id", &login.client_id),
            ("refresh_token", token),
            ("resource", RESOURCE),
        ])
        .await
    }

    async fn tokens(&self, form: &[(&str, &str)]) -> Asked<Tokens> {
        let answer = self
            .client()?
            .post(format!("{}/api/accounts/oauth/token", self.issuer))
            .form(form)
            .send()
            .await
            .map_err(|error| {
                Refused::Now(if error.is_timeout() {
                    "ChatGPT did not answer Labby in time".into()
                } else {
                    "Labby could not reach ChatGPT".into()
                })
            })?;
        let status = answer.status();
        if status.is_success() {
            // As when the connection broke. A renewal token that was used up
            // by it is refused the next time.
            return answer
                .json()
                .await
                .map_err(|_| Refused::Now("ChatGPT sent a login that Labby cannot read".into()));
        }
        let said: Value = answer.json().await.unwrap_or_default();
        let code = said["error"].as_str().or(said["error"]["code"].as_str());
        let code = code.filter(|code| {
            code.len() <= 64 && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        });
        let why = format!(
            "ChatGPT refused the login ({}, {})",
            status.as_u16(),
            code.unwrap_or("no reason given")
        );
        // A server that is down or busy says nothing of the login, and neither
        // does a page from something in between, which names no error.
        Err(
            if status.is_client_error() && status.as_u16() != 429 && code.is_some() {
                Refused::ForGood(why)
            } else {
                Refused::Now(why)
            },
        )
    }

    /// Tell OpenAI that a login is not used any more.
    async fn revoke(&self, login: &Login) -> std::result::Result<(), String> {
        let Some(token) = &login.refresh_token else {
            return Ok(());
        };
        let failed = |error: reqwest::Error| error.without_url().to_string();
        let client = self.client().map_err(|_| "no connection")?;
        let about = format!("{}/.well-known/openid-configuration", self.issuer);
        let about = client.get(about).send().await.map_err(failed)?;
        let about: Value = about.json().await.map_err(failed)?;
        let own = |at: &&str| {
            let rest = at.strip_prefix(&*self.issuer);
            rest.is_some_and(|rest| rest.starts_with('/'))
        };
        let at = about["revocation_endpoint"].as_str().filter(own);
        let form = [
            ("token", token.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", &login.client_id),
        ];
        let at = at.ok_or("it names no address of its own for that")?;
        let answer = client.post(at).form(&form).send().await.map_err(failed)?;
        answer.error_for_status().map(drop).map_err(failed)
    }
}

impl Attempt {
    /// The code and Labby's client id in the address the browser ended on.
    fn answer(&self, address: &str) -> Asked<(String, String)> {
        // Some browsers leave the start out when an address is copied.
        let whole = if address.contains("://") {
            address.to_owned()
        } else {
            format!("http://{address}")
        };
        let url = Url::parse(&whole).ok();
        let url = url.filter(|url| url.path() == "/auth/callback");
        let find = |name: &str| {
            let mut pairs = url.as_ref()?.query_pairs();
            let found = pairs.find(|(key, _)| key == name);
            found.map(|(_, value)| value.into_owned())
        };
        let Some(state) = find("state") else {
            return Err(Refused::Now(format!(
                "That is not the address ChatGPT sent your browser to. Copy the whole address of the page that does not open; it starts with {REDIRECT}"
            )));
        };
        if state != self.state {
            return Err(Refused::Now(
                "That address is from another sign-in. Open the ChatGPT page again, and paste the address it ends on now".into(),
            ));
        }
        if let Some(error) = find("error") {
            return Err(Refused::ForGood(if error == "access_denied" {
                "you declined it on ChatGPT's page; start it again to allow it".into()
            } else {
                "ChatGPT ended the sign-in without a login; start it again".into()
            }));
        }
        let client_id = find("client_id").unwrap_or_else(|| self.client_id.clone());
        let expected = self.client_id == UNREGISTERED || self.client_id == client_id;
        match find("code") {
            Some(code) if expected && client_id != UNREGISTERED => Ok((code, client_id)),
            _ => Err(Refused::ForGood(
                "ChatGPT did not register Labby for this account; start it again".into(),
            )),
        }
    }
}

impl Accounts {
    /// Begin a sign-in on ChatGPT's page, for `account` or for a new one.
    pub(super) async fn chatgpt_attempt(&self, account: Option<&Account>) -> Result<Attempt> {
        let id = account.map(|account| account.id.clone());
        let (host, record) = self
            .blocking(move |connection| {
                let host = host_id(connection)?;
                let record = id.map(|id| store::get(connection, &id)).transpose()?;
                Ok((host, record.flatten()))
            })
            .await?;
        // One that cannot be opened any more is signed in to like a new one.
        let earlier = record.and_then(|record| self.chatgpt_login(&record).ok());
        self.chatgpt.attempt(&host, earlier.as_ref().zip(account))
    }

    fn chatgpt_login(&self, record: &store::StoredAccount) -> Result<Login> {
        let sealed = record.sealed.as_deref().unwrap_or_default();
        let opened = self.sealer.open(&super::aad(&record.account.id), sealed);
        let login = opened
            .ok()
            .and_then(|login| serde_json::from_str(login.expose()).ok());
        login.ok_or_else(|| {
            AgentHostError::Conflict(format!(
                "Labby cannot read the ChatGPT login of `{}`, as when its encryption key was replaced; {}",
                record.account.label,
                login::sign_in_again(&record.account)
            ))
        })
    }

    /// Which login a ChatGPT account has, and whether it can still be renewed.
    pub(super) fn chatgpt_version(&self, record: &store::StoredAccount) -> (String, bool) {
        match self.chatgpt_login(record) {
            Ok(login) => (
                format!("{VERSION_PREFIX}{}", login.id),
                login.refresh_token.is_some(),
            ),
            Err(_) => (VERSION_PREFIX.to_owned(), false),
        }
    }

    /// An access token of this Labby's own `account`, with some of its hour left.
    pub(super) async fn chatgpt_access(&self, account: &AccountId) -> Result<Access> {
        let (accounts, account) = (self.clone(), account.clone());
        // Goes on when the caller leaves: the old renewal token is void once
        // OpenAI answered, so the new one must be kept.
        tokio::spawn(async move { accounts.renewed(&account).await })
            .await
            .map_err(super::join_error)?
    }

    async fn renewed(&self, account: &AccountId) -> Result<Access> {
        let _one_at_a_time = self.chatgpt.renewing.lock().await;
        let id = account.clone();
        let record = self
            .blocking(move |connection| store::get(connection, &id))
            .await?
            .ok_or_else(|| store::no_account(account))?;
        let mut login = self.chatgpt_login(&record)?;
        if lasts(login.expires_at, RENEW_BEFORE) {
            return Ok(Access::from(&login));
        }
        let label = &record.account.label;
        let mut over = None;
        match self.chatgpt.renew(&login).await {
            Ok(tokens) => {
                login.expires_at = tokens.expire_at();
                login.access_token = tokens.access_token;
                login.refresh_token = tokens.refresh_token.or(login.refresh_token);
            }
            Err(Refused::Now(why)) => {
                tracing::warn!(surface = "agent_host", %account, label, why, "a ChatGPT login could not be renewed yet");
                return if lasts(login.expires_at, TOO_LATE) {
                    Ok(Access::from(&login))
                } else {
                    Err(AgentHostError::Unavailable(format!(
                        "the login of `{label}` cannot be renewed now: {why}. Try again in a moment"
                    )))
                };
            }
            Err(Refused::ForGood(why)) => over = Some(why),
        }
        if over.is_none() || login.refresh_token.is_some() {
            if let Some(why) = &over {
                tracing::warn!(surface = "agent_host", %account, label, why, "a ChatGPT login is over");
                login.refresh_token = None;
            }
            let text = SecretValue::new(serde_json::to_string(&login)?);
            let sealed = self
                .sealer
                .seal(&super::aad(account), text.expose().as_bytes())?;
            let (id, before) = (account.clone(), record.sealed);
            self.blocking(move |connection| {
                store::renew(connection, &id, before.as_deref(), &sealed)
            })
            .await?;
            if over.is_some() {
                self.changed.send_replace(());
            }
        }
        match over {
            Some(why) if !lasts(login.expires_at, TOO_LATE) => {
                Err(AgentHostError::Conflict(format!(
                    "{why}. To use `{label}` again, {}",
                    login::sign_in_again(&record.account)
                )))
            }
            _ => Ok(Access::from(&login)),
        }
    }

    /// Put a token with some time left where the agents of `account` read it,
    /// one of this Labby's own or a borrowed one. Returns until when it lasts.
    pub(super) async fn chatgpt_ready(
        &self,
        account: &Account,
        purpose: Purpose,
    ) -> Result<jiff::Timestamp> {
        let access = match &account.borrowed {
            None => self.chatgpt_access(&account.id).await?,
            Some(from) => {
                let loan = self
                    .lender(account)?
                    .borrow(&account.owner, account, purpose)
                    .await?;
                serde_json::from_str::<Access>(loan.expose())
                    .ok()
                    .filter(|access| lasts(access.expires_at, TOO_LATE))
                    .ok_or_else(|| {
                        AgentHostError::Unavailable(format!(
                            "`{}` is borrowed from {}, which gave no login that still works; try again in a moment",
                            account.label, from.name
                        ))
                    })?
            }
        };
        let home = codex::home(&self.codex_root, &account.id)?;
        let until = access.expires_at;
        tokio::task::spawn_blocking(move || hand_over(&home, &access.access_token))
            .await
            .map_err(super::join_error)??;
        Ok(until)
    }

    /// Keep the token of `account` fresh, for as long as agents run on it.
    pub(super) async fn keep_chatgpt_fresh(self, account: AccountId) {
        let id = account.clone();
        let record = self
            .blocking(move |connection| store::get(connection, &id))
            .await;
        let Ok(Some(store::StoredAccount { account, .. })) = record else {
            return;
        };
        if !account.chatgpt {
            return;
        }
        let mut until = jiff::Timestamp::MIN;
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            if lasts(until, RENEW_BEFORE) {
                continue;
            }
            match self.chatgpt_ready(&account, Purpose::Chat).await {
                Ok(good) => until = good,
                Err(error) => tracing::warn!(
                    surface = "agent_host",
                    account = %account.id,
                    label = account.label,
                    kind = error.kind(),
                    %error,
                    "agents that run may lose their ChatGPT login"
                ),
            }
        }
    }

    /// End a removed account's login at OpenAI too, without a wait for it.
    pub(super) fn revoke_chatgpt(&self, record: &store::StoredAccount) {
        let Ok(login) = self.chatgpt_login(record) else {
            return;
        };
        let (chatgpt, account) = (self.chatgpt.clone(), record.account.id.clone());
        tokio::spawn(async move {
            if let Err(why) = chatgpt.revoke(&login).await {
                tracing::warn!(
                    surface = "agent_host",
                    %account,
                    why,
                    "a removed account's login was not ended at OpenAI; its owner can do that in ChatGPT's settings"
                );
            }
        });
    }
}

fn lasts(until: jiff::Timestamp, at_least: Duration) -> bool {
    let left = until.as_second() - jiff::Timestamp::now().as_second();
    left > i64::try_from(at_least.as_secs()).unwrap_or(i64::MAX)
}

/// What OpenAI knows this Labby as. Made once.
fn host_id(connection: &Connection) -> Result<String> {
    connection.execute(
        "INSERT INTO chatgpt_host (id) SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM chatgpt_host)",
        [format!("urn:uuid:{}", uuid::Uuid::new_v4())],
    )?;
    Ok(connection.query_row("SELECT id FROM chatgpt_host", [], |row| row.get(0))?)
}

/// Whether `home` is one of an account whose login Labby renews. Codex notes in
/// a chat which kind of login it runs on, and goes on only with that kind.
pub(crate) fn is_home(home: &Path) -> bool {
    home.join(TOKEN_FILE).is_file()
}

/// Write the token in `home`, with settings that have Codex read it there.
fn hand_over(home: &Path, token: &str) -> Result<()> {
    if !home.is_dir() {
        codex::prepare_home(home)?;
    }
    // A path in JSON's quotes is also one in TOML's.
    let file = serde_json::to_string(&std::path::absolute(home.join(TOKEN_FILE))?)?;
    let settings = format!(
        r#"{}model_provider = "chatgpt_plan"

[model_providers.chatgpt_plan]
name = "ChatGPT plan"
base_url = "{RESOURCE}"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false

# Labby renews what is in this file while an agent runs.
[model_providers.chatgpt_plan.auth]
command = "cat"
args = [{file}]
refresh_interval_ms = 60000
"#,
        codex::CONFIG_TOML
    );
    replace(home, "config.toml", &settings)?;
    replace(home, TOKEN_FILE, token)
}

/// Write a file for Labby's user alone, in one go for whoever reads it.
fn replace(home: &Path, name: &str, text: &str) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(home)?;
    file.write_all(text.as_bytes())?;
    file.persist(home.join(name)).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests;
