//! The owner's Claude and Codex accounts: logins, health checks and the
//! per-adapter and per-session picker. Implements [`crate::AccountResolver`].
//!
//! The owner signs in through [`Accounts::sign_in`], which runs the agent
//! program's own login here and hands out its link.
//!
//! - **Claude**: the login yields a long-lived token; one from
//!   `claude setup-token` run elsewhere can be pasted instead. It is sealed by the product's [`SecretSealer`] before it is written, and
//!   reaches the adapter only as `CLAUDE_CODE_OAUTH_TOKEN`.
//!   One made with Claude Code's own login (`claude`) has a folder where
//!   Claude Code keeps it, and Labby holds nothing of it.
//! - **Codex**: each account gets its own `CODEX_HOME`, where the login writes
//!   `auth.json`. Codex refreshes it itself, so Labby holds no Codex token.
//!   One made with "Continue with ChatGPT" is held and renewed by Labby
//!   instead (`chatgpt`), so its owner signs in once for all machines.
//! - **The machine's own login** (`machine`): what `claude` or `codex` use
//!   here without Labby, for the owners the configuration names.
//!
//! Each owner has at most one default account per provider. A session that
//! names no account runs under the default, or under the only account when
//! there is just one. Accounts can be grouped in [`Pool`]s, shared with the
//! owner's other machines ([`Catalog`]) and borrowed from one ([`Lender`]).
//! Team accounts are a later phase.

mod borrowed;
pub(crate) mod chatgpt;
mod claude;
pub(crate) mod codex;
mod homes;
mod lending;
mod login;
mod machine;
mod pools;
pub(crate) use codex::LOGIN_FILE;
mod sign_in;
mod store;
mod usage;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use ahp_types::state::SessionConfigPropertySchema;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::{
    AccountId, AccountLaunch, AccountResolver, AgentHostError, LimitReached, OwnerId, ProviderKind,
    Result, SecretValue, UsableAccount,
};

pub use borrowed::{
    Asking, BorrowedFrom, Changes, Joined, Lender, Purpose, settings_taken, valid_home,
};
pub use codex::CodexLogin;
pub use lending::{
    Accepted, Catalog, INVITE_LASTS, Invite, LOAN_LASTS, Lent, LimitReport, Loan, Machine, MadeBy,
    NextAccount, Renewed, SharedAccount, SharedPool, is_relay_key,
};
pub(crate) use login::login_refused;
pub use machine::is as is_machine_login;
pub(crate) use machine::{CLAUDE_CONFIG_ENV, OTHER_LOGIN_ENV};
pub use pools::{Pool, PoolChange};
pub use sign_in::{SignIn, SignInFor, SignInStatus};
pub(crate) use usage::refused_at_limit;
pub use usage::{AccountUsage, UsageWindow};

/// The session config property that carries the account pick.
pub const ACCOUNT_CONFIG_KEY: &str = "account";

/// Environment variable that selects a Claude account in `claude-agent-acp`.
pub const CLAUDE_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Environment variable that selects a Codex account in `codex-acp`.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";

/// What an agent program Labby runs for an account may read from Labby's
/// environment besides what an adapter gets: how to reach the network.
const NETWORK_ENV: &[&str] = &[
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
];

fn network_env() -> impl Iterator<Item = (String, String)> {
    std::env::vars().filter(|(name, _)| NETWORK_ENV.contains(&name.as_str()))
}

/// A program in a process group of its own, killed with all it started when
/// dropped: `codex` can be a script around the real program.
struct Group(tokio::process::Child);

impl Group {
    fn spawn(command: &mut tokio::process::Command) -> std::io::Result<Self> {
        #[cfg(unix)]
        command.process_group(0);
        command.spawn().map(Self)
    }
}

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        let running = self.0.id().and_then(|id| i32::try_from(id).ok());
        if let Some(group) = running.and_then(rustix::process::Pid::from_raw) {
            let signal = rustix::process::Signal::KILL;
            if let Err(error) = rustix::process::kill_process_group(group, signal) {
                tracing::debug!(%error, "an agent program was not stopped");
            }
        }
    }
}

const MAX_LABEL_CHARS: usize = 64;
const MAX_TOKEN_BYTES: usize = 8 * 1024;

/// Seals and opens account secrets with the product's at-rest key. The
/// `aad` binds a sealed value to its account, so a row copied onto another
/// account fails to open.
pub trait SecretSealer: Send + Sync {
    /// Encrypt `secret` for storage.
    fn seal(&self, aad: &[u8], secret: &[u8]) -> Result<Vec<u8>>;

    /// Decrypt a value produced by [`SecretSealer::seal`] with the same `aad`.
    fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<SecretValue>;
}

/// One stored account, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Account {
    /// Account id.
    pub id: AccountId,
    /// Owning principal.
    pub owner: OwnerId,
    /// Which agent it signs in to.
    pub provider: ProviderKind,
    /// The owner's name for it, unique per owner and provider.
    pub label: String,
    /// Whether sessions that name no account use it.
    pub is_default: bool,
    /// Whether it is the login this machine already has, not one of its own.
    pub machine_login: bool,
    /// Whether it is a Codex account whose ChatGPT login the Labby that holds
    /// it renews and lends, so that no other machine signs in to it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub chatgpt: bool,
    /// Whether it is a Claude account whose login Claude Code keeps itself, in a
    /// folder of the account's own on this machine.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub claude_code: bool,
    /// When it was added.
    pub created_at: jiff::Timestamp,
    /// Where it is from, when another of the owner's Labbys holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borrowed: Option<BorrowedFrom>,
    /// Whether the owner's machines that joined this Labby can use it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

impl Account {
    /// Whether it was borrowed and is not shared with this machine any more.
    #[must_use]
    pub fn is_withdrawn(&self) -> bool {
        self.borrowed.as_ref().is_some_and(|from| from.withdrawn)
    }
}

/// Whether an account can start a session now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountHealth {
    /// The account checked.
    pub account_id: AccountId,
    /// `true` when a session can start under it.
    pub ready: bool,
    /// What to do when it is not ready, or what was checked.
    pub message: String,
}

/// The owner's accounts, backed by one SQLite file and, for Codex, one
/// directory per account.
#[derive(Clone)]
pub struct Accounts {
    connection: Arc<Mutex<rusqlite::Connection>>,
    codex_root: PathBuf,
    codex_program: PathBuf,
    claude_program: PathBuf,
    /// Claude Code's folder under the accounts with a stored token, where the
    /// adapter's configuration sets one.
    claude_folder: Option<PathBuf>,
    sealer: Arc<dyn SecretSealer>,
    sign_ins: sign_in::SignIns,
    claude_reports: usage::ClaudeReports,
    machine: machine::Machine,
    /// Accounts that refused a turn at a limit their usage does not show.
    refused: Arc<Mutex<HashMap<AccountId, pools::Refused>>>,
    lender: borrowed::LenderSlot,
    /// Told when something that can be shared changed.
    changed: tokio::sync::watch::Sender<()>,
    in_use: homes::InUse,
    chatgpt: chatgpt::ChatGpt,
}

impl std::fmt::Debug for Accounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Accounts")
            .field("codex_root", &self.codex_root)
            .finish_non_exhaustive()
    }
}

impl Accounts {
    /// Open or create the account file at `database`, keep Codex homes under
    /// `codex_root` and those of Claude Code in `claude-logins` beside it.
    pub fn open(
        database: &Path,
        codex_root: PathBuf,
        sealer: Arc<dyn SecretSealer>,
    ) -> Result<Self> {
        Self::from_connection(rusqlite::Connection::open(database)?, codex_root, sealer)
    }

    /// An in-memory account file, for tests.
    pub fn memory(codex_root: PathBuf, sealer: Arc<dyn SecretSealer>) -> Result<Self> {
        Self::from_connection(rusqlite::Connection::open_in_memory()?, codex_root, sealer)
    }

    fn from_connection(
        mut connection: rusqlite::Connection,
        codex_root: PathBuf,
        sealer: Arc<dyn SecretSealer>,
    ) -> Result<Self> {
        store::migrate(&mut connection, || homes::found(&codex_root))?;
        codex::remove_left_behind(&codex_root);
        homes::clear_at_start(&connection, &codex_root);
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            codex_root,
            codex_program: PathBuf::from("codex"),
            claude_program: PathBuf::from("claude"),
            claude_folder: None,
            sealer,
            sign_ins: sign_in::SignIns::default(),
            claude_reports: usage::ClaudeReports::default(),
            machine: machine::Machine::default(),
            refused: Arc::default(),
            lender: Arc::new(OnceLock::new()),
            changed: tokio::sync::watch::Sender::new(()),
            in_use: homes::InUse::default(),
            chatgpt: chatgpt::ChatGpt::default(),
        })
    }

    /// Use `program` instead of `codex` from `PATH` for logins and checks.
    #[must_use]
    pub fn with_codex_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.codex_program = program.into();
        self
    }

    /// Use `program` instead of `claude` from `PATH` for sign-ins.
    #[must_use]
    pub fn with_claude_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.claude_program = program.into();
        self
    }

    /// Follow the environment that is configured for Claude's adapter, which
    /// decides where the accounts with a stored token have their chats.
    #[must_use]
    pub fn with_claude_env(mut self, env: &BTreeMap<String, String>) -> Self {
        let set = |name| {
            env.get(name)
                .filter(|value| !value.is_empty())
                .and_then(|value| std::path::absolute(value).ok())
        };
        self.claude_folder =
            set(CLAUDE_CONFIG_ENV).or_else(|| set("HOME").map(|home| home.join(".claude")));
        self
    }

    /// Let `owners`, and nobody else, use the Claude and Codex logins of the
    /// user Labby runs as.
    #[must_use]
    pub fn with_machine_login_for(mut self, owners: Vec<OwnerId>) -> Self {
        self.machine = machine::Machine::of_this_user(owners);
        self
    }

    /// Add the login this machine already has as an account. It is never made
    /// the default by itself. Added again after it was removed, it is the same
    /// account, with the chats it had.
    pub async fn add_machine_login(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        label: &str,
    ) -> Result<Account> {
        self.machine.allow(owner)?;
        let row = store::NewAccount {
            id: self.machine.id(owner, provider)?,
            owner: owner.clone(),
            provider,
            label: valid_label(label)?,
            sealed: None,
        };
        self.blocking(move |connection| {
            let existing = store::list(connection, &row.owner, Some(provider))?;
            if let Some(account) = existing.iter().find(|account| account.machine_login) {
                return Err(AgentHostError::Conflict(format!(
                    "this machine's {} login is already your account `{}`",
                    provider.as_str(),
                    account.label
                )));
            }
            store::insert(connection, &row)
        })
        .await
        .inspect(|account| {
            log(
                account,
                "added this machine's own login as an agent account",
            )
        })
    }

    /// Add a Claude account from a `claude setup-token` token.
    pub async fn add_claude(
        &self,
        owner: &OwnerId,
        label: &str,
        token: SecretValue,
    ) -> Result<Account> {
        let label = valid_label(label)?;
        let id = AccountId::new(uuid::Uuid::new_v4().to_string());
        let sealed = self.sealed(&id, &token)?;
        let row = store::NewAccount {
            id,
            owner: owner.clone(),
            provider: ProviderKind::Claude,
            label,
            sealed: Some(sealed),
        };
        self.blocking(move |connection| store::insert(connection, &row))
            .await
            .inspect(|account| log(account, "added an agent account from a token"))
    }

    /// Add a Codex account: make its `CODEX_HOME` and return how to sign in.
    pub async fn add_codex(&self, owner: &OwnerId, label: &str) -> Result<(Account, CodexLogin)> {
        let label = valid_label(label)?;
        let id = AccountId::new(uuid::Uuid::new_v4().to_string());
        let home = codex::home(&self.codex_root, &id)?;
        let prepared = home.clone();
        tokio::task::spawn_blocking(move || codex::prepare_home(&prepared))
            .await
            .map_err(join_error)??;
        let row = store::NewAccount {
            id,
            owner: owner.clone(),
            provider: ProviderKind::Codex,
            label,
            sealed: None,
        };
        let inserted = self
            .blocking(move |connection| store::insert(connection, &row))
            .await;
        match inserted {
            Ok(account) => {
                log(&account, "added an agent account that is not signed in yet");
                Ok((account, CodexLogin::new(&self.codex_program, home)))
            }
            Err(error) => {
                // Best effort: the row was never written, so nothing points here.
                tokio::fs::remove_dir_all(&home).await.ok();
                Err(error)
            }
        }
    }

    /// The owner's accounts, optionally for one provider, defaults first.
    pub async fn list(
        &self,
        owner: &OwnerId,
        provider: Option<ProviderKind>,
    ) -> Result<Vec<Account>> {
        let owner = owner.clone();
        self.blocking(move |connection| store::list(connection, &owner, provider))
            .await
    }

    /// Make `account` the owner's default for its provider.
    pub async fn set_default(&self, owner: &OwnerId, account: &AccountId) -> Result<Account> {
        let (owner, account) = (owner.clone(), account.clone());
        self.blocking(move |connection| store::set_default(connection, &owner, &account))
            .await
            .inspect(|_| self.changed.send_replace(()))
            .inspect(|account| log(account, "made an agent account the default"))
    }

    /// Remove an account, its sealed token and, for Codex, its home. The
    /// machine's own login only stops being an account: its folder stays.
    /// The Codex home goes first, so a failed cleanup leaves the row in place
    /// and the removal can be retried. Agents that run on it go on until they
    /// stop, and `homes` clears what they leave.
    pub async fn remove(&self, owner: &OwnerId, account: &AccountId) -> Result<Account> {
        let record = self.owned(owner, account).await?;
        // Before its login is deleted.
        borrowed::can_be_removed(&record.account)?;
        self.cancel_sign_in_to(owner, account);
        // A sign-in that is just being stored cannot be stopped, and can turn a
        // Claude account with a token into one with a folder. Held until the
        // account is gone, so that none starts either.
        let _turn = self
            .turn_of(account, || self.cancel_sign_in_to(owner, account))
            .await;
        let home = match record.account.provider {
            _ if record.account.machine_login => None,
            ProviderKind::Codex => Some(codex::home(&self.codex_root, account)?),
            // An id that names no folder has none.
            _ => claude::home(&self.codex_root, account).ok(),
        };
        let has_home = home.is_some();
        if let Some(home) = home {
            if record.account.provider == ProviderKind::Claude {
                self.claude_code_sign_out(account, &home).await;
            }
            crate::remove_tree(&home).await?;
        }
        let (owner, id) = (owner.clone(), account.clone());
        let removed = self
            .blocking(move |connection| store::remove(connection, &owner, &id))
            .await?;
        if !removed.machine_login {
            // That one is the same login when it comes back.
            self.claude_reports.forget(account);
        }
        self.changed.send_replace(());
        if has_home {
            // An agent, or a sign-in that was just being stored, can have made
            // it again.
            self.clear_removed(account).await;
        }
        if removed.chatgpt {
            self.revoke_chatgpt(&record);
        }
        log(&removed, "removed an agent account");
        Ok(removed)
    }

    /// How to sign a Codex account in again, for example after a revoked login.
    pub async fn codex_login(&self, owner: &OwnerId, account: &AccountId) -> Result<CodexLogin> {
        let record = self.owned(owner, account).await?;
        refuse_machine_login(&record.account)?;
        if record.account.provider != ProviderKind::Codex || record.account.chatgpt {
            return Err(AgentHostError::InvalidRequest(format!(
                "`{}` has no login command to run on Labby's host; {}",
                record.account.label,
                login::sign_in_again(&record.account)
            )));
        }
        Ok(CodexLogin::new(
            &self.codex_program,
            codex::home(&self.codex_root, account)?,
        ))
    }

    /// Whether `account` can start a session now. Codex runs
    /// `codex login status` in the account's home; Claude checks that the
    /// sealed token opens, since only Anthropic can say whether it is valid.
    pub async fn check(&self, owner: &OwnerId, account: &AccountId) -> Result<AccountHealth> {
        let record = self.owned(owner, account).await?;
        if let Some(mirrored) = &record.mirrored {
            return self.check_borrowed(&record, mirrored).await;
        }
        let provider = record.account.provider;
        let (ready, message) = match provider {
            _ if record.account.machine_login => {
                let program = match provider {
                    ProviderKind::Codex => &self.codex_program,
                    _ => &self.claude_program,
                };
                match self.machine.status(owner, account, provider, program).await {
                    Ok(status) => status,
                    Err(AgentHostError::InvalidRequest(why)) => (false, why),
                    Err(error) => return Err(error),
                }
            }
            ProviderKind::Claude if record.account.claude_code => {
                self.claude_code_status(&record).await?
            }
            ProviderKind::Claude => match self.claude_token(&record) {
                Ok(_) => (
                    true,
                    "token stored; Claude validates it at session start".into(),
                ),
                Err(AgentHostError::Conflict(why)) => (false, why),
                Err(error) => return Err(error),
            },
            ProviderKind::Codex if record.account.chatgpt => {
                match self.chatgpt_access(account).await {
                    Ok(_) => (
                        true,
                        "signed in with ChatGPT; Labby renews the login for every machine that uses it".into(),
                    ),
                    Err(AgentHostError::Conflict(why) | AgentHostError::Unavailable(why)) => {
                        (false, why)
                    }
                    Err(error) => return Err(error),
                }
            }
            ProviderKind::Codex => {
                codex::status(
                    &self.codex_program,
                    &codex::home(&self.codex_root, account)?,
                )
                .await
            }
            // The store holds no accounts for custom agents.
            ProviderKind::Custom(_) => (false, "custom agents bring their own login".into()),
        };
        // It can name the account's folder, never its login.
        tracing::info!(
            surface = "agent_host",
            provider = provider.as_str(),
            account = %account,
            label = record.account.label,
            ready,
            result = message,
            "checked an agent account"
        );
        Ok(AccountHealth {
            account_id: account.clone(),
            ready,
            message,
        })
    }

    /// How much of its plan `account` has used. Codex is asked now; for Claude
    /// this is what its chats last reported.
    pub async fn usage(&self, owner: &OwnerId, account: &AccountId) -> Result<AccountUsage> {
        let record = self.owned(owner, account).await?;
        let asked = Instant::now();
        let ((windows, message), hidden) = match record.account.provider {
            ProviderKind::Claude => (self.claude_reports.read(account), false),
            // OpenAI tells an app that shares a plan only when it is used up.
            ProviderKind::Codex if record.account.chatgpt => (
                (
                    Vec::new(),
                    Some("not known; ChatGPT shows it under Settings, Usage".into()),
                ),
                false,
            ),
            // Asking starts another Codex, which may refresh the login and is
            // stopped when it takes too long. Stopped between the two, it
            // would sign the machine out.
            ProviderKind::Codex if record.account.machine_login => (
                (
                    Vec::new(),
                    Some("not known; Labby does not ask on this machine's own login, but `/status` in Codex shows it".into()),
                ),
                false,
            ),
            ProviderKind::Codex => {
                let home = codex::home(&self.codex_root, account)?;
                let (accounts, owner, account) = (self.clone(), owner.clone(), account.clone());
                // Goes on when the caller leaves: Codex may be renewing the
                // login, and a stop before it is saved signs the account out.
                tokio::spawn(async move {
                    let reading = usage::codex(&accounts.codex_program, &home, &account).await;
                    let reading = accounts.claude_reports.or_last(&account, asked, reading);
                    if let Err(gone @ AgentHostError::NotFound(_)) =
                        accounts.owned(&owner, &account).await
                    {
                        // Removed meanwhile, so what Codex wrote must not stay.
                        accounts.clear_removed(&account).await;
                        return Err(gone);
                    }
                    Ok(reading)
                })
                .await
                .map_err(join_error)??
            }
            // The store holds no accounts for custom agents.
            ProviderKind::Custom(_) => ((Vec::new(), None), false),
        };
        Ok(AccountUsage {
            account_id: account.clone(),
            limit_reached: hidden
                || windows
                    .iter()
                    .any(|window| window.limit_reached && !window.one_model),
            windows,
            message,
        })
    }

    /// What agents reported of `account`'s limits.
    #[cfg(test)]
    pub(crate) fn reported(&self, account: &AccountId) -> Vec<UsageWindow> {
        self.claude_reports.read(account).0
    }

    /// The account choice for AHP `resolveSessionConfig`, under
    /// [`ACCOUNT_CONFIG_KEY`]. `None` when the owner has no account for the
    /// provider. Fixed after creation: an adapter process runs under one
    /// account.
    pub async fn session_config_property(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> Result<Option<SessionConfigPropertySchema>> {
        // Also the machine's login of an owner who may no longer use it: a pick
        // of it is refused at the start, not swapped for another account.
        let mut accounts = self.list(owner, Some(provider)).await?;
        accounts.retain(|account| !account.is_withdrawn());
        let default = store::unnamed(&accounts).map(|account| account.id.as_str().into());
        if accounts.is_empty() {
            return Ok(None);
        }
        let mut choices: Vec<_> = accounts
            .iter()
            .map(|account| (account.id.as_str().into(), shown_label(account)))
            .collect();
        // What is known without asking anyone.
        let mut abouts: Vec<_> = accounts
            .iter()
            .map(|account| self.claude_reports.used_up(&account.id).unwrap_or_default())
            .collect();
        for pool in self.pools(owner).await? {
            // An empty one could only fail.
            let Some(active) = accounts
                .iter()
                .find(|account| Some(&account.id) == pool.active.as_ref())
            else {
                continue;
            };
            let label = format!("{} (pool, now {})", pool.label, active.label);
            choices.push((pool.id.as_str().into(), label));
            abouts.push(String::new());
        }
        let (values, labels) = choices.into_iter().unzip();
        Ok(Some(SessionConfigPropertySchema {
            r#type: "string".into(),
            title: "Account".into(),
            description: Some(format!(
                "{} login this session runs under",
                provider.as_str()
            )),
            default,
            r#enum: Some(values),
            enum_labels: Some(labels),
            enum_descriptions: abouts
                .iter()
                .any(|about| !about.is_empty())
                .then_some(abouts),
            read_only: None,
            items: None,
            min_items: None,
            max_items: None,
            properties: None,
            required: None,
            additional_properties: None,
            enum_dynamic: None,
            session_mutable: Some(false),
            chat_mutable: Some(false),
        }))
    }

    async fn owned(&self, owner: &OwnerId, account: &AccountId) -> Result<store::StoredAccount> {
        let id = account.clone();
        let record = self
            .blocking(move |connection| store::get(connection, &id))
            .await?
            .ok_or_else(|| store::no_account(account))?;
        if &record.account.owner != owner {
            return Err(AgentHostError::Forbidden);
        }
        Ok(record)
    }

    /// `None` for an account that is not signed in, or that its owner may not
    /// use any more. A borrowed one may turn out not to be ready.
    fn usable_as(&self, record: &store::StoredAccount) -> Option<UsableAccount> {
        let account = &record.account;
        let (owner, provider) = (&account.owner, account.provider);
        if account.is_withdrawn() {
            return None;
        }
        let mut reachable = true;
        let login = if account.machine_login {
            self.machine.expect(owner, provider, &account.id).ok()?;
            // Labby does not look at the login itself.
            self.machine.env(provider).ok()?;
            String::new()
        } else if provider == ProviderKind::Codex && !account.chatgpt {
            let home = codex::home(&self.codex_root, &account.id).ok()?;
            let written = std::fs::metadata(home.join(LOGIN_FILE)).ok()?.modified();
            format!("{:?}", written.ok()?)
        } else if account.claude_code {
            claude::which(&claude::home(&self.codex_root, &account.id).ok()?)?
        } else if let Some(mirrored) = &record.mirrored {
            let lender = self.lender.get();
            reachable = lender.is_some_and(|lender| lender.answers(owner));
            mirrored.version.clone()
        } else if account.chatgpt {
            // Which login it is: a renewal seals it anew.
            let (version, renews) = self.chatgpt_version(record);
            renews.then_some(version)?
        } else {
            // Sealed anew by each sign-in.
            URL_SAFE_NO_PAD.encode(Sha256::digest(record.sealed.as_deref()?))
        };
        Some(UsableAccount {
            owner: owner.clone(),
            provider,
            account: account.id.clone(),
            login,
            reachable,
        })
    }

    /// A Claude token as it is stored for account `id`.
    fn sealed(&self, id: &AccountId, token: &SecretValue) -> Result<Vec<u8>> {
        let token = token.expose().trim();
        if reads_as_reference(token) {
            return Err(AgentHostError::InvalidRequest(
                "that is a link or a 1Password reference and not a token; a reference is written op://vault/item/field, in small letters and without quotes".into(),
            ));
        }
        if token.is_empty() || token.len() > MAX_TOKEN_BYTES || token.contains(char::is_whitespace)
        {
            return Err(AgentHostError::InvalidRequest(
                "token must be the single-line value `claude setup-token` prints".into(),
            ));
        }
        self.sealer.seal(&aad(id), token.as_bytes())
    }

    fn claude_token(&self, record: &store::StoredAccount) -> Result<SecretValue> {
        let sealed = record.sealed.as_deref().ok_or_else(|| {
            AgentHostError::Conflict(format!(
                "the Claude account `{}` has no stored token; {}",
                record.account.label,
                login::sign_in_again(&record.account)
            ))
        })?;
        let token = self
            .sealer
            .open(&aad(&record.account.id), sealed)
            .map_err(|error| {
                tracing::warn!(
                    surface = "agent_host",
                    account = %record.account.id,
                    label = record.account.label,
                    kind = error.kind(),
                    "a stored agent token could not be opened"
                );
                AgentHostError::Conflict(format!(
                    "Labby cannot read the stored token of the Claude account `{}`, as when its encryption key was replaced; {}",
                    record.account.label,
                    login::sign_in_again(&record.account)
                ))
            })?;
        // One stored before these were refused.
        if reads_as_reference(token.expose()) {
            return Err(AgentHostError::Conflict(format!(
                "the Claude account `{}` holds a link or a 1Password reference and not a token; {}",
                record.account.label,
                login::sign_in_again(&record.account)
            )));
        }
        Ok(token)
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut rusqlite::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let connection = Arc::clone(&self.connection);
        tokio::task::spawn_blocking(move || {
            let mut connection = connection
                .lock()
                .map_err(|_| AgentHostError::Conflict("account store lock poisoned".into()))?;
            work(&mut connection)
        })
        .await
        .map_err(join_error)?
    }
}

impl AccountResolver for Accounts {
    async fn searchable_history_home(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
    ) -> Option<PathBuf> {
        let id = account.as_str().to_owned();
        let who = owner.as_str().to_owned();
        let kind = provider.as_str().to_owned();
        // Project booleans only; never select the sealed credential.
        let no_secret = self
            .blocking(move |db| {
                use rusqlite::OptionalExtension as _;
                db.query_row(
                    "SELECT sealed IS NULL FROM accounts WHERE id=?1 AND owner=?2 AND provider=?3
                 AND NOT EXISTS (SELECT 1 FROM borrowed_accounts WHERE account_id=accounts.id)",
                    rusqlite::params![id, who, kind],
                    |row| row.get::<_, bool>(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
            .ok()??;
        if machine::is(account) {
            // A shared OS login does not provide a reliable transcript boundary.
            if self.machine.owners.as_slice() != [owner.clone()] {
                return None;
            }
            self.machine.expect(owner, provider, account).ok()?;
            return match provider {
                ProviderKind::Claude => self.machine.claude_folder().ok(),
                ProviderKind::Codex => self.machine.codex_home.clone(),
                _ => None,
            };
        }
        match provider {
            ProviderKind::Codex => codex::home(&self.codex_root, account).ok(),
            ProviderKind::Claude if no_secret => claude::home(&self.codex_root, account).ok(),
            _ => None,
        }
    }

    async fn session_config(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> Result<Option<SessionConfigPropertySchema>> {
        self.session_config_property(owner, provider).await
    }

    async fn runs_under(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Option<AccountId> {
        if !provider.has_accounts() {
            return Some(own_login(provider));
        }
        let Some(requested) = requested else {
            let of = owner.clone();
            let default = move |connection: &mut _| store::default_for(connection, &of, provider);
            return self.blocking(default).await.ok()?;
        };
        let picked = self.picked(owner, requested).await.ok()?;
        let account = self.owned(owner, &picked).await.ok()?.account;
        (account.provider == provider).then_some(account.id)
    }

    async fn resolve_to_look(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
    ) -> Result<AccountLaunch> {
        if !provider.has_accounts() {
            return self.resolve(owner, provider, Some(account)).await;
        }
        self.launch(owner, provider, account, Purpose::Look).await
    }

    fn look_over(&self, owner: &OwnerId, account: &AccountId) {
        if let Some(lender) = self.lender.get() {
            lender.look_over(owner, account);
        }
    }

    async fn usable(&self) -> Result<Vec<UsableAccount>> {
        let this = self.clone();
        self.blocking(move |connection| {
            let stored = store::all(connection)?;
            Ok(stored
                .iter()
                .filter_map(|record| this.usable_as(record))
                .collect())
        })
        .await
    }

    async fn after_limit(
        &self,
        owner: &OwnerId,
        account: &AccountId,
        began: Instant,
    ) -> Result<Option<LimitReached>> {
        self.next_in_pool(owner, account, began, None).await
    }

    async fn copy_session(
        &self,
        from: &AccountLaunch,
        to: &AccountId,
        session: &str,
    ) -> Result<()> {
        // The others that Claude Code signs in share theirs by links.
        if machine::is(&from.account_id) && from.env.contains_key(CLAUDE_CONFIG_ENV) {
            return Err(AgentHostError::InvalidRequest(
                "this machine's own Claude login keeps its chats in a folder of its own, so this chat cannot go on under another account".into(),
            ));
        }
        // Claude keeps its sessions in one place for all other accounts.
        let Some(home) = from.env.get(CODEX_HOME_ENV) else {
            return Ok(());
        };
        let from = PathBuf::from(home.expose());
        let account = to;
        let to = codex::home(&self.codex_root, to)?;
        if !to.is_dir() {
            return Err(AgentHostError::NotFound(
                "the next account's Codex home".into(),
            ));
        }
        let session = session.to_owned();
        let copy = move || codex::copy_session(&from, &to, &session);
        let copied = tokio::task::spawn_blocking(copy)
            .await
            .map_err(join_error)?;
        // The next account can have been removed meanwhile.
        self.clear_removed(account).await;
        copied
    }

    async fn label_of(&self, owner: &OwnerId, account: &AccountId) -> Option<String> {
        let account = self.owned(owner, account).await.ok()?.account;
        Some(shown_label(&account))
    }

    async fn login_refused(
        &self,
        owner: &OwnerId,
        account: &AccountId,
        why: &str,
    ) -> Option<String> {
        let account = self.owned(owner, account).await.ok()?.account;
        tracing::warn!(
            surface = "agent_host",
            provider = account.provider.as_str(),
            account = %account.id,
            label = account.label,
            "the provider did not accept an account's login"
        );
        Some(login::refused(&account, why))
    }

    async fn copies(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        session: &str,
        going: &[String],
    ) -> Result<Vec<AccountLaunch>> {
        let mut copies = Vec::new();
        if provider != ProviderKind::Codex {
            return Ok(copies);
        }
        for other in self.list(owner, Some(provider)).await? {
            let found = async {
                // The Labby that lends one is not asked: only its folder here counts.
                let launch = if other.borrowed.is_some() {
                    codex_launch(other.id.clone(), &codex::home(&self.codex_root, &other.id)?)
                } else {
                    self.resolve(owner, provider, Some(&other.id)).await?
                };
                let Some(home) = launch.env.get(CODEX_HOME_ENV) else {
                    return Ok((launch, codex::Kept::Missing));
                };
                let (home, session) = (PathBuf::from(home.expose()), session.to_owned());
                let going = going.to_vec();
                let copy = move || codex::copy_in(&home, &session, &going);
                let copy = tokio::task::spawn_blocking(copy)
                    .await
                    .map_err(join_error)??;
                Ok::<_, AgentHostError>((launch, copy))
            };
            match found.await {
                // Before anything is deleted. A fork that moved here may not
                // have run yet, so Codex may not know of it.
                Ok((_, codex::Kept::Needed)) if other.id == *account => {
                    return Err(AgentHostError::Conflict(
                        "a fork of this chat still needs it; delete the fork first".into(),
                    ));
                }
                Ok(_) if other.id == *account => {}
                Ok((_, codex::Kept::Missing)) => {}
                Ok((launch, codex::Kept::Free)) => copies.push(launch),
                Ok((_, copy)) => tracing::info!(
                    surface = "agent_host",
                    account = %other.id,
                    agent_session = session,
                    why = if copy == codex::Kept::Needed {
                        "a fork there needs it"
                    } else {
                        "a later session there cannot be read, and may be a fork of it"
                    },
                    "kept a copy of a chat that goes with an account"
                ),
                // Such as the machine's own login, which its owner may not use
                // any more. That must not keep every other chat from going.
                Err(error) => tracing::warn!(
                    surface = "agent_host",
                    account = %other.id,
                    kind = error.kind(),
                    %error,
                    "could not look for a copy of a chat that goes with an account"
                ),
            }
        }
        Ok(copies)
    }

    fn note_update(&self, account: &AccountId, began: Instant, params: &serde_json::Value) {
        self.claude_reports.note(account, began, params);
    }

    async fn resolve(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> Result<AccountLaunch> {
        // A custom agent brings its own login: it runs under no Labby account.
        if !provider.has_accounts() {
            let own = own_login(provider);
            if let Some(requested) = requested.filter(|requested| **requested != own) {
                return Err(AgentHostError::InvalidRequest(format!(
                    "{} brings its own login, so it cannot run under account {requested}",
                    provider.as_str()
                )));
            }
            return Ok(AccountLaunch {
                account_id: own,
                env: BTreeMap::new(),
            });
        }
        if let Some(requested) = requested {
            let picked = self.picked(owner, requested).await?;
            return self.launch(owner, provider, &picked, Purpose::Chat).await;
        }
        let of = owner.clone();
        let default = self
            .blocking(move |connection| store::default_for(connection, &of, provider))
            .await?
            .ok_or_else(|| {
                AgentHostError::NotFound(format!(
                    "no default {} account for {owner}; pick an account for this chat, or add one under Settings, Agent accounts, or with `labby auth account add {} NAME`",
                    provider.as_str(),
                    provider.as_str()
                ))
            })?;
        let failed = match self.launch(owner, provider, &default, Purpose::Chat).await {
            Ok(launch) => return Ok(launch),
            Err(error) => error,
        };
        // Nobody asked for the borrowed one by name, so a new chat need not
        // wait for the Labby that holds it.
        let accounts = self.list(owner, Some(provider)).await?;
        let borrowed = |id: &AccountId| {
            let found = accounts.iter().find(|account| account.id == *id);
            found.is_some_and(|account| account.borrowed.is_some())
        };
        // The machine's own login runs only when somebody picked it.
        let own = accounts
            .iter()
            .find(|account| account.borrowed.is_none() && !account.machine_login);
        match own.filter(|_| borrowed(&default)) {
            Some(own) => {
                let launch = self.launch(owner, provider, &own.id, Purpose::Chat).await?;
                tracing::warn!(
                    surface = "agent_host",
                    kind = failed.kind(),
                    reason = %failed,
                    account = %own.label,
                    "a borrowed default account cannot start a chat now; this machine's own is used"
                );
                Ok(launch)
            }
            None => Err(failed),
        }
    }
}

impl Accounts {
    /// How to start an agent under `account`.
    async fn launch(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        purpose: Purpose,
    ) -> Result<AccountLaunch> {
        let record = self.owned(owner, account).await?;
        if record.account.provider != provider {
            return Err(AgentHostError::InvalidRequest(format!(
                "account `{}` is a {} account, not {}; pick another",
                record.account.label,
                record.account.provider.as_str(),
                provider.as_str()
            )));
        }
        if let Some(mirrored) = &record.mirrored {
            return self.launch_borrowed(&record, mirrored, purpose).await;
        }
        if record.account.machine_login {
            // Asked every time, so taking a name off the list counts.
            self.machine.expect(owner, provider, &record.account.id)?;
            return Ok(AccountLaunch {
                account_id: record.account.id,
                env: self.machine.env(provider)?,
            });
        }
        if record.account.claude_code {
            return self.claude_code_launch(&record).await;
        }
        if provider == ProviderKind::Claude {
            let token = self.claude_token(&record)?;
            return Ok(claude_launch(record.account.id, token));
        }
        if record.account.chatgpt {
            self.chatgpt_ready(&record.account, purpose).await?;
        }
        let home = codex::home(&self.codex_root, &record.account.id)?;
        Ok(codex_launch(record.account.id, &home))
    }
}

/// The owner's name for `account`, with where it is from.
fn shown_label(account: &Account) -> String {
    match &account.borrowed {
        Some(from) => format!("{}, shared by {}", account.label, from.name),
        None => account.label.clone(),
    }
}

/// What a custom agent runs under: it brings its own login.
pub(crate) fn own_login(provider: ProviderKind) -> AccountId {
    AccountId::new(format!("{}:own-login", provider.as_str()))
}

fn claude_launch(account_id: AccountId, token: SecretValue) -> AccountLaunch {
    AccountLaunch {
        account_id,
        env: BTreeMap::from([(CLAUDE_TOKEN_ENV.to_owned(), token)]),
    }
}

fn codex_launch(account_id: AccountId, home: &Path) -> AccountLaunch {
    let home = SecretValue::new(home.to_string_lossy().into_owned());
    AccountLaunch {
        account_id,
        env: BTreeMap::from([(CODEX_HOME_ENV.to_owned(), home)]),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Writing to a string cannot fail.
        write!(text, "{byte:02x}").ok();
        text
    })
}

fn aad(id: &AccountId) -> Vec<u8> {
    format!("labby-agent-host-account/v1/{id}").into_bytes()
}

/// Log what happened to `account`. Its label is the owner's own name for it.
fn log(account: &Account, what: &str) {
    tracing::info!(
        surface = "agent_host",
        provider = account.provider.as_str(),
        account = %account.id,
        label = account.label,
        machine_login = account.machine_login,
        "{what}"
    );
}

/// Labby must not replace the login the machine's other programs use.
fn refuse_machine_login(account: &Account) -> Result<()> {
    if account.machine_login {
        return Err(AgentHostError::InvalidRequest(format!(
            "`{}` is this machine's own login; sign in to it there, with `claude auth login` or `codex login` as the user Labby runs as",
            account.label
        )));
    }
    Ok(())
}

/// Whether `token` is a link or a 1Password reference, also a mistyped or
/// quoted one. No token has these shapes.
fn reads_as_reference(token: &str) -> bool {
    let text = token.trim_start_matches(['"', '\'', '`']);
    let after_op = text
        .get(..2)
        .filter(|scheme| scheme.eq_ignore_ascii_case("op"))
        .map(|_| &text[2..]);
    text.contains("://")
        || after_op.is_some_and(|rest| rest.starts_with(':') || rest.starts_with("//"))
}

fn valid_label(label: &str) -> Result<String> {
    let label = label.trim();
    if label.is_empty()
        || label.chars().count() > MAX_LABEL_CHARS
        || label.chars().any(char::is_control)
    {
        return Err(AgentHostError::InvalidRequest(format!(
            "label must be 1 to {MAX_LABEL_CHARS} printable characters"
        )));
    }
    // It is shown and logged as it is.
    if label.starts_with("sk-ant-") {
        return Err(AgentHostError::InvalidRequest(
            "that is a token, not a name; give the account a name".into(),
        ));
    }
    Ok(label.to_owned())
}

fn join_error(error: tokio::task::JoinError) -> AgentHostError {
    // Without what a bug says of itself: that can quote a value.
    tracing::error!(
        panicked = error.is_panic(),
        "work on the accounts broke off"
    );
    AgentHostError::Io(std::io::Error::other(
        "Labby broke off the work on the accounts",
    ))
}

#[cfg(test)]
pub(crate) mod tests;
