//! What this Labby borrows: the Labby it joined, and that one's shared
//! accounts and pools, kept beside its own so that sessions pick them the
//! same way.
//!
//! A borrowed account has the id it has at home. Its Claude login is asked of
//! the [`Lender`] when an agent starts and is never written down here. A
//! borrowed Codex account has a `CODEX_HOME` of its own here, where its owner
//! signs in once. An account that is not shared any more stays as withdrawn,
//! because chats and a Codex home still belong to it.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, PoisonError};

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use serde::Serialize;

use super::lending::{Catalog, NextAccount, SharedAccount, SharedPool, valid_machine_name};
use super::{Account, AccountHealth, Accounts, MAX_LABEL_CHARS, UsageWindow, codex, pools, store};
use crate::{AccountId, AccountLaunch, AgentHostError, OwnerId, ProviderKind, Result, SecretValue};

/// Created beside the accounts, like [`pools::SCHEMA`].
pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS joined (
    owner TEXT PRIMARY KEY NOT NULL,
    url TEXT NOT NULL,
    labby TEXT NOT NULL,
    labby_name TEXT NOT NULL,
    machine TEXT NOT NULL,
    relay_key BLOB NOT NULL,
    accounts_only INTEGER NOT NULL,
    ended TEXT
);
CREATE TABLE IF NOT EXISTS borrowed_accounts (
    account_id TEXT PRIMARY KEY NOT NULL,
    home TEXT NOT NULL,
    home_name TEXT NOT NULL,
    version TEXT NOT NULL,
    identity TEXT,
    ready INTEGER NOT NULL,
    message TEXT NOT NULL,
    withdrawn INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS borrowed_pools (
    pool_id TEXT PRIMARY KEY NOT NULL,
    home TEXT NOT NULL,
    home_name TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS settings_from (
    only_one INTEGER PRIMARY KEY CHECK (only_one = 1),
    owner TEXT NOT NULL,
    labby TEXT NOT NULL
);
";

/// The Labby this whole installation takes its settings from, while the owner
/// who chose so is joined to it.
const SETTINGS_FROM: &str = "SELECT joined.owner, joined.labby_name FROM settings_from
     JOIN joined ON joined.owner = settings_from.owner AND joined.labby = settings_from.labby
     WHERE joined.ended IS NULL";

/// Where an account is borrowed from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BorrowedFrom {
    /// The installation id of the Labby that holds it.
    pub labby: String,
    /// That Labby's name.
    pub name: String,
    /// Whether it is not shared with this machine any more.
    pub withdrawn: bool,
}

/// What the Labby that holds an account last said of it.
pub(super) struct Mirrored {
    pub(super) from: BorrowedFrom,
    pub(super) version: String,
    pub(super) identity: Option<String>,
    pub(super) ready: bool,
    pub(super) message: String,
}

/// The Labby an owner's machine joined.
#[derive(Debug, Clone)]
pub struct Joined {
    /// Who joined it here.
    pub owner: OwnerId,
    /// Its address.
    pub url: String,
    /// Its installation id.
    pub labby: String,
    /// Its name.
    pub labby_name: String,
    /// What this machine is called there.
    pub machine: String,
    /// This machine's relay key there.
    pub key: SecretValue,
    /// Whether that Labby must not open this machine's chats.
    pub accounts_only: bool,
    /// Why it takes this machine no more, once it said so.
    pub ended: Option<String>,
}

/// A future a [`Lender`] answers with.
pub type Asking<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// What an agent that starts under a borrowed account is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A session.
    Chat,
    /// To say what a new session offers, and stop.
    Look,
}

/// Why an owner cannot choose where this installation's settings come from.
pub fn settings_taken(labby: &str) -> AgentHostError {
    AgentHostError::Conflict(format!(
        "another person here has this Labby take its settings from {labby}; they have to stop that first"
    ))
}

/// The way to the Labbys that accounts are borrowed from.
pub trait Lender: Send + Sync {
    /// The login of a borrowed account that comes with one, for an agent that
    /// starts now: Claude's token, or `super::chatgpt`'s for its hour.
    fn borrow<'a>(
        &'a self,
        owner: &'a OwnerId,
        account: &'a Account,
        purpose: Purpose,
    ) -> Asking<'a, SecretValue>;

    /// An agent borrowed for a [`Purpose::Look`] has stopped, so the login goes
    /// back unless a chat uses it too. Called for any account.
    fn look_over(&self, owner: &OwnerId, account: &AccountId);

    /// Whether the Labby that lends to `owner` answers now.
    fn answers(&self, owner: &OwnerId) -> bool;

    /// An agent starts under a borrowed account that signs in here by itself.
    fn using(&self, owner: &OwnerId, account: &Account);

    /// `account` refused a turn at a limit: the account of its pool to go on
    /// under, out of `usable`. The outer `None` leaves the chat where it is.
    fn at_limit<'a>(
        &'a self,
        owner: &'a OwnerId,
        account: &'a AccountId,
        usable: Vec<AccountId>,
    ) -> Asking<'a, Option<NextAccount>>;
}

/// Set once, when the installation starts its relay.
pub(super) type LenderSlot = Arc<OnceLock<Arc<dyn Lender>>>;

/// What [`Accounts::mirror`] changed, by name for a log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Accounts that are here now, or again.
    pub added: Vec<String>,
    /// Accounts that are not shared any more.
    pub withdrawn: Vec<String>,
    /// Accounts signed in to again there: a login held for one is old.
    pub new_login: Vec<AccountId>,
    /// What could not be taken in, and why.
    pub skipped: Vec<String>,
}

impl Accounts {
    /// Ask `lender` for the logins of borrowed accounts. Only the first counts.
    pub fn set_lender(&self, lender: Arc<dyn Lender>) {
        self.lender.set(lender).ok();
    }

    /// The installation id of the Labby that shares `account` with this one,
    /// or `None` for one of this Labby's own.
    pub async fn home_of(&self, account: &AccountId) -> Result<Option<String>> {
        let id = account.clone();
        let record = self
            .blocking(move |connection| store::get(connection, &id))
            .await?;
        Ok(record
            .and_then(|record| record.mirrored)
            .map(|mirrored| mirrored.from.labby))
    }

    /// Keep that `joined.owner` joined a Labby, in place of one before.
    pub async fn save_joined(&self, joined: &Joined) -> Result<()> {
        let sealed = self
            .sealer
            .seal(&key_aad(&joined.owner), joined.key.expose().as_bytes())?;
        let joined = joined.clone();
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Another Labby's accounts could not be borrowed through this one.
            withdraw_all(&tx, &joined.owner, Some(&joined.labby))?;
            tx.execute(
                "INSERT OR REPLACE INTO joined
                 (owner, url, labby, labby_name, machine, relay_key, accounts_only, ended)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
                params![
                    joined.owner.as_str(),
                    joined.url,
                    joined.labby,
                    joined.labby_name,
                    joined.machine,
                    sealed,
                    joined.accounts_only,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Every Labby that somebody here joined. One whose key cannot be opened
    /// reads as ended, which says to join again.
    pub async fn joined(&self) -> Result<Vec<Joined>> {
        let rows = self
            .blocking(|connection| {
                let mut statement = connection.prepare(
                    "SELECT owner, url, labby, labby_name, machine, relay_key, accounts_only, ended
                     FROM joined ORDER BY owner",
                )?;
                let rows = statement
                    .query_map([], |row| {
                        let joined = Joined {
                            owner: OwnerId::new(row.get::<_, String>(0)?),
                            url: row.get(1)?,
                            labby: row.get(2)?,
                            labby_name: row.get(3)?,
                            machine: row.get(4)?,
                            key: SecretValue::new(""),
                            accounts_only: row.get(6)?,
                            ended: row.get(7)?,
                        };
                        Ok((joined, row.get::<_, Vec<u8>>(5)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows
            .into_iter()
            .map(|(mut joined, sealed)| {
                match self.sealer.open(&key_aad(&joined.owner), &sealed) {
                    Ok(key) => joined.key = key,
                    Err(_) => {
                        joined.ended = Some(
                            "this machine's relay key cannot be opened with the key file it has now"
                                .into(),
                        );
                    }
                }
                joined
            })
            .collect())
    }

    /// Note that the Labby `owner` joined takes this machine no more: `why`.
    /// Its accounts are withdrawn here.
    pub async fn end_joined(&self, owner: &OwnerId, key: &SecretValue, why: &str) -> Result<bool> {
        let (owner, why) = (owner.clone(), why.to_owned());
        let (sealer, key) = (Arc::clone(&self.sealer), key.clone());
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sealed = tx
                .query_row(
                    "SELECT relay_key FROM joined WHERE owner = ?1",
                    [owner.as_str()],
                    |row| row.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            let opened = sealed.and_then(|sealed| sealer.open(&key_aad(&owner), &sealed).ok());
            // The machine may have joined again meanwhile, with a new key.
            if opened != Some(key) {
                return Ok(false);
            }
            tx.execute(
                "UPDATE joined SET ended = ?2 WHERE owner = ?1",
                params![owner.as_str(), why],
            )?;
            withdraw_all(&tx, &owner, None)?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// Forget the Labby `owner` joined, with its key. What was borrowed there
    /// is withdrawn.
    pub async fn forget_joined(&self, owner: &OwnerId) -> Result<()> {
        let owner = owner.clone();
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM joined WHERE owner = ?1", [owner.as_str()])?;
            tx.execute(
                "DELETE FROM settings_from WHERE owner = ?1",
                [owner.as_str()],
            )?;
            withdraw_all(&tx, &owner, None)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Take this installation's settings from the Labby `owner` joined from now
    /// on, or stop that. They are everybody's here, so only one Labby can give
    /// them, and only who chose it can stop it. Returns that Labby's name.
    pub async fn follow_settings(&self, owner: &OwnerId, follow: bool) -> Result<String> {
        let owner = owner.clone();
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let followed = tx
                .query_row(SETTINGS_FROM, [], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .optional()?;
            if let Some((other, labby)) = followed
                && other != owner.as_str()
            {
                return Err(settings_taken(&labby));
            }
            let joined = tx
                .query_row(
                    "SELECT labby, labby_name FROM joined WHERE owner = ?1 AND ended IS NULL",
                    [owner.as_str()],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let (labby, name) = joined
                .ok_or_else(|| AgentHostError::NotFound("a Labby that this machine joined".into()))?;
            if follow {
                tx.execute(
                    "INSERT OR REPLACE INTO settings_from (only_one, owner, labby) VALUES (1, ?1, ?2)",
                    params![owner.as_str(), labby],
                )?;
            } else {
                tx.execute("DELETE FROM settings_from", [])?;
            }
            tx.commit()?;
            Ok(name)
        })
        .await
    }

    /// The Labby this installation takes its settings from, by name, and who
    /// chose that.
    pub async fn settings_from(&self) -> Result<Option<(OwnerId, String)>> {
        self.blocking(|connection| {
            let found = connection.query_row(SETTINGS_FROM, [], |row| {
                Ok((OwnerId::new(row.get::<_, String>(0)?), row.get(1)?))
            });
            Ok(found.optional()?)
        })
        .await
    }

    /// Make the owner's borrowed accounts and pools what `catalog` says the
    /// Labby they joined shares now.
    pub async fn mirror(&self, joined: &Joined, catalog: Catalog) -> Result<Changes> {
        let windows: Vec<(AccountId, Vec<UsageWindow>)> = catalog
            .accounts
            .iter()
            .map(|account| (account.id.clone(), account.windows.clone()))
            .collect();
        let (joined, taken) = (joined.clone(), catalog);
        let (changes, mine) = self
            .blocking(move |connection| {
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // Left, or joined another, while the answer was on its way.
                let still: Option<String> = tx
                    .query_row(
                        "SELECT labby FROM joined WHERE owner = ?1 AND ended IS NULL",
                        [joined.owner.as_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                if still.as_ref() != Some(&joined.labby) {
                    return Ok((Changes::default(), HashSet::new()));
                }
                let mut changes = Changes::default();
                let mine = mirror_accounts(&tx, &joined, taken.accounts, &mut changes)?;
                mirror_pools(&tx, &joined, &taken.pools, &mine, &mut changes)?;
                tx.commit()?;
                Ok((changes, mine))
            })
            .await?;
        for account in &changes.new_login {
            self.forget_limits(account);
        }
        for (account, windows) in windows {
            if mine.contains(&account) {
                self.claude_reports.merge(&account, windows);
            }
        }
        Ok(changes)
    }

    /// Which login of a borrowed account this Labby knows of, and what its
    /// chats here heard of its limits.
    pub async fn heard_here(
        &self,
        account: &AccountId,
    ) -> Result<Option<(String, Vec<UsageWindow>)>> {
        let id = account.clone();
        let record = self
            .blocking(move |connection| store::get(connection, &id))
            .await?;
        Ok(record
            .and_then(|record| record.mirrored)
            .map(|mirrored| (mirrored.version, self.claude_reports.read(account).0)))
    }

    /// What an earlier login met says nothing of the one the account has now.
    fn forget_limits(&self, account: &AccountId) {
        self.claude_reports.forget(account);
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(account);
    }

    /// `account` was lent with the login `version`. When that is another one
    /// than was known here, agents that run have the old one, and their limits
    /// do not count for it. [`Self::mirror`] often learns of it only later.
    pub async fn borrowed_login(&self, account: &AccountId, version: &str) -> Result<()> {
        let (id, version) = (account.clone(), version.to_owned());
        let changed = self
            .blocking(move |connection| {
                Ok(connection.execute(
                    "UPDATE borrowed_accounts SET version = ?2
                     WHERE account_id = ?1 AND version <> ?2",
                    params![id.as_str(), version],
                )?)
            })
            .await?;
        if changed > 0 {
            self.forget_limits(account);
        }
        Ok(())
    }

    /// The way to the Labby that `account` is borrowed from.
    pub(super) fn lender(&self, account: &Account) -> Result<&Arc<dyn Lender>> {
        self.lender.get().ok_or_else(|| {
            let from = account.borrowed.as_ref().map(|from| from.name.as_str());
            AgentHostError::Unavailable(format!(
                "`{}` is borrowed from {}, and this Labby has not started its connection to it; restart Labby",
                account.label,
                from.unwrap_or("another Labby")
            ))
        })
    }

    /// How to start an agent under a borrowed account.
    pub(super) async fn launch_borrowed(
        &self,
        record: &store::StoredAccount,
        mirrored: &Mirrored,
        purpose: Purpose,
    ) -> Result<AccountLaunch> {
        let account = &record.account;
        if mirrored.from.withdrawn {
            return Err(AgentHostError::Unavailable(withdrawn(
                &account.label,
                &mirrored.from.name,
            )));
        }
        let lender = self.lender(account)?;
        if account.provider == ProviderKind::Claude {
            let token = lender.borrow(&account.owner, account, purpose).await?;
            return Ok(super::claude_launch(account.id.clone(), token));
        }
        let home = codex::home(&self.codex_root, &account.id)?;
        if account.chatgpt {
            self.chatgpt_ready(account, purpose).await?;
            return Ok(super::codex_launch(account.id.clone(), &home));
        }
        if let Some(why) = self.codex_not_ready(account, mirrored).await? {
            return Err(AgentHostError::Unavailable(why));
        }
        // A look needs nothing from the Labby that shares it.
        if purpose == Purpose::Chat {
            lender.using(&account.owner, account);
        }
        Ok(super::codex_launch(account.id.clone(), &home))
    }

    /// Why a borrowed Codex account cannot start here: nobody signed in to it
    /// on this machine, or to another login.
    async fn codex_not_ready(
        &self,
        account: &Account,
        mirrored: &Mirrored,
    ) -> Result<Option<String>> {
        let home = codex::home(&self.codex_root, &account.id)?;
        let (signed_in, here) =
            tokio::task::spawn_blocking(move || (codex::has_login(&home), codex::identity(&home)))
                .await
                .map_err(super::join_error)?;
        let (label, from) = (&account.label, &mirrored.from.name);
        if !signed_in {
            return Ok(Some(format!(
                "nobody signed in to the Codex account `{label}` on this machine yet. A Codex login stays on the machine it was made on, so {from} cannot send it: sign in to `{label}` here once"
            )));
        }
        Ok(match (here, &mirrored.identity) {
            (Some(here), Some(there)) if here != *there => Some(format!(
                "`{label}` is signed in to another ChatGPT account on this machine than on {from}: sign in to `{label}` here again with the same one"
            )),
            _ => None,
        })
    }

    /// [`Accounts::check`] for a borrowed account.
    pub(super) async fn check_borrowed(
        &self,
        record: &store::StoredAccount,
        mirrored: &Mirrored,
    ) -> Result<AccountHealth> {
        let account = &record.account;
        let (ready, message) = if mirrored.from.withdrawn {
            (false, withdrawn(&account.label, &mirrored.from.name))
        } else if account.provider == ProviderKind::Claude || account.chatgpt {
            let message = format!("borrowed from {}: {}", mirrored.from.name, mirrored.message);
            (mirrored.ready, message)
        } else if let Some(why) = self.codex_not_ready(account, mirrored).await? {
            (false, why)
        } else {
            codex::status(
                &self.codex_program,
                &codex::home(&self.codex_root, &account.id)?,
            )
            .await
        };
        Ok(AccountHealth {
            account_id: account.id.clone(),
            ready,
            message,
        })
    }

    /// The accounts of `ids` that can start on this machine: a borrowed Codex
    /// account needs a login here.
    pub(super) async fn usable_here(&self, ids: &[AccountId]) -> Result<Vec<AccountId>> {
        let mut usable = Vec::new();
        for id in ids {
            let wanted = id.clone();
            let Some(record) = self
                .blocking(move |connection| store::get(connection, &wanted))
                .await?
            else {
                continue;
            };
            let missing = match &record.mirrored {
                Some(mirrored) if mirrored.from.withdrawn => true,
                Some(_) if record.account.chatgpt => false,
                Some(mirrored) if record.account.provider == ProviderKind::Codex => self
                    .codex_not_ready(&record.account, mirrored)
                    .await?
                    .is_some(),
                _ => false,
            };
            if !missing {
                usable.push(id.clone());
            }
        }
        Ok(usable)
    }
}

/// What to say of an account that is not shared any more.
pub(super) fn withdrawn(label: &str, from: &str) -> String {
    format!(
        "{from} does not share `{label}` with this machine any more. Share it again there, or pick another account here"
    )
}

/// Refuse to remove an account that is shared with this machine now: it would
/// only come back.
pub(super) fn can_be_removed(account: &Account) -> Result<()> {
    match &account.borrowed {
        Some(from) if !from.withdrawn => Err(AgentHostError::InvalidRequest(format!(
            "`{}` belongs to {}, which shares it with this machine. Stop sharing it there, or leave that Labby with agent_host.relay.leave, and then remove it here",
            account.label, from.name
        ))),
        _ => Ok(()),
    }
}

fn key_aad(owner: &OwnerId) -> Vec<u8> {
    format!("labby-agent-host-relay-key/v1/{owner}").into_bytes()
}

/// Withdraw what `owner` borrowed, except from the Labby `keep`.
fn withdraw_all(connection: &Connection, owner: &OwnerId, keep: Option<&str>) -> Result<()> {
    connection.execute(
        "UPDATE accounts SET is_default = 0 WHERE owner = ?1 AND id IN
         (SELECT account_id FROM borrowed_accounts WHERE ?2 IS NULL OR home <> ?2)",
        params![owner.as_str(), keep],
    )?;
    connection.execute(
        "UPDATE borrowed_accounts SET withdrawn = 1 WHERE (?2 IS NULL OR home <> ?2)
         AND account_id IN (SELECT id FROM accounts WHERE owner = ?1)",
        params![owner.as_str(), keep],
    )?;
    let gone = borrowed_pools(connection, owner, |home| keep != Some(home))?;
    remove_pools(connection, &gone)
}

/// The ids of the owner's borrowed pools whose home is `wanted`.
fn borrowed_pools(
    connection: &Connection,
    owner: &OwnerId,
    wanted: impl Fn(&str) -> bool,
) -> Result<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT pool_id, home FROM borrowed_pools JOIN pools ON pools.id = pool_id
         WHERE owner = ?1",
    )?;
    let rows = statement.query_map([owner.as_str()], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut ids = Vec::new();
    for row in rows {
        let (id, home) = row?;
        if wanted(&home) {
            ids.push(id);
        }
    }
    Ok(ids)
}

fn remove_pools(connection: &Connection, ids: &[String]) -> Result<()> {
    for id in ids {
        connection.execute("DELETE FROM pool_members WHERE pool_id = ?1", [id])?;
        connection.execute("DELETE FROM pools WHERE id = ?1", [id])?;
        connection.execute("DELETE FROM borrowed_pools WHERE pool_id = ?1", [id])?;
    }
    Ok(())
}

/// Take in the shared accounts. Returns the ids that are borrowed now.
fn mirror_accounts(
    tx: &Connection,
    joined: &Joined,
    accounts: Vec<SharedAccount>,
    changes: &mut Changes,
) -> Result<HashSet<AccountId>> {
    let mut mine = HashSet::new();
    let mut defaults = Vec::new();
    for account in accounts {
        let label = plain(&account.label);
        // The id names a folder here, and nothing but an account of this owner
        // that came from there may change.
        if uuid::Uuid::parse_str(account.id.as_str()).is_err() || !account.provider.has_accounts() {
            changes.skipped.push(format!(
                "`{label}`: its id or agent is not one this Labby knows"
            ));
            continue;
        }
        let known = match store::owned(tx, &joined.owner, &account.id) {
            Ok(known) => Some(known),
            Err(AgentHostError::NotFound(_)) => None,
            Err(AgentHostError::Forbidden) => {
                changes
                    .skipped
                    .push(format!("`{label}`: somebody else on this machine has it"));
                continue;
            }
            Err(error) => return Err(error),
        };
        match known {
            Some(known)
                if known.provider != account.provider
                    || known
                        .borrowed
                        .as_ref()
                        .is_none_or(|from| from.labby != joined.labby) =>
            {
                changes
                    .skipped
                    .push(format!("`{label}`: this machine has it from elsewhere"));
                continue;
            }
            Some(known) => {
                let back = known.is_withdrawn();
                if back {
                    changes.added.push(label.clone());
                }
                let label = free_label(
                    tx,
                    "accounts",
                    joined,
                    account.provider,
                    &account.id,
                    &label,
                )?;
                tx.execute(
                    "UPDATE accounts SET label = ?2, is_default = is_default OR (?3 AND NOT EXISTS
                         (SELECT 1 FROM accounts WHERE owner = ?4 AND provider = ?5 AND is_default = 1))
                     WHERE id = ?1",
                    params![
                        account.id.as_str(),
                        label,
                        back,
                        joined.owner.as_str(),
                        account.provider.as_str()
                    ],
                )?;
                let version: String = tx.query_row(
                    "SELECT version FROM borrowed_accounts WHERE account_id = ?1",
                    [account.id.as_str()],
                    |row| row.get(0),
                )?;
                if version != account.version {
                    changes.new_login.push(account.id.clone());
                }
            }
            None => {
                changes.added.push(label.clone());
                let label = free_label(
                    tx,
                    "accounts",
                    joined,
                    account.provider,
                    &account.id,
                    &label,
                )?;
                store::insert_in(
                    tx,
                    &store::NewAccount {
                        id: account.id.clone(),
                        owner: joined.owner.clone(),
                        provider: account.provider,
                        label,
                        sealed: None,
                    },
                )?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO borrowed_accounts
             (account_id, home, home_name, version, identity, ready, message, withdrawn)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
            params![
                account.id.as_str(),
                joined.labby,
                joined.labby_name,
                account.version,
                account.identity,
                account.ready,
                account.message,
            ],
        )?;
        if account.is_default {
            defaults.push((account.provider, account.id.clone()));
        }
        mine.insert(account.id);
    }
    let local = store::list(tx, &joined.owner, None)?;
    for known in &local {
        if known.borrowed.is_some() && !known.is_withdrawn() && !mine.contains(&known.id) {
            tx.execute(
                "UPDATE accounts SET is_default = 0 WHERE id = ?1",
                [known.id.as_str()],
            )?;
            tx.execute(
                "UPDATE borrowed_accounts SET withdrawn = 1 WHERE account_id = ?1",
                [known.id.as_str()],
            )?;
            changes.withdrawn.push(known.label.clone());
        }
    }
    // Follow the main Labby's choice only for accounts accepted above.
    // An existing local default, including a machine login, wins.
    for (provider, id) in defaults {
        let current = local
            .iter()
            .find(|a| a.provider == provider && a.is_default);
        if current.is_none_or(|a| a.borrowed.is_some() && a.id != id) {
            store::set_default_in(tx, &joined.owner, &id)?;
        }
    }
    Ok(mine)
}

fn mirror_pools(
    tx: &Connection,
    joined: &Joined,
    pools: &[SharedPool],
    mine: &HashSet<AccountId>,
    changes: &mut Changes,
) -> Result<()> {
    // All of them first: an account can have moved from one to another.
    let before = borrowed_pools(tx, &joined.owner, |_| true)?;
    remove_pools(tx, &before)?;
    for pool in pools {
        let label = plain(&pool.label);
        let taken: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pools WHERE id = ?1)
                 OR EXISTS (SELECT 1 FROM accounts WHERE id = ?1)",
            [pool.id.as_str()],
            |row| row.get(0),
        )?;
        if taken || uuid::Uuid::parse_str(pool.id.as_str()).is_err() {
            changes
                .skipped
                .push(format!("pool `{label}`: its id is not free here"));
            continue;
        }
        let members: Vec<_> = pool
            .accounts
            .iter()
            .filter(|id| mine.contains(*id))
            .cloned()
            .collect();
        let active = pool.active.as_ref().or(members.first());
        let label = free_label(tx, "pools", joined, pool.provider, &pool.id, &label)?;
        tx.execute(
            "INSERT INTO pools (id, owner, provider, label, active, switch_at_limit, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                pool.id.as_str(),
                joined.owner.as_str(),
                pool.provider.as_str(),
                label,
                active.map_or("", AccountId::as_str),
                pool.switch_at_limit,
                jiff::Timestamp::now().to_string(),
            ],
        )?;
        tx.execute(
            "INSERT INTO borrowed_pools (pool_id, home, home_name) VALUES (?1, ?2, ?3)",
            params![pool.id.as_str(), joined.labby, joined.labby_name],
        )?;
        pools::set_members(tx, &pool.id, &members)?;
    }
    Ok(())
}

/// `label` as another Labby gave it, fit to show.
fn plain(label: &str) -> String {
    let label: String = label
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL_CHARS)
        .collect();
    if label.trim().is_empty() {
        "unnamed".into()
    } else {
        label.trim().to_owned()
    }
}

/// `label`, or with where it is from when this machine uses that name already.
fn free_label(
    tx: &Connection,
    table: &str,
    joined: &Joined,
    provider: ProviderKind,
    id: &AccountId,
    label: &str,
) -> Result<String> {
    let mut wanted = label.to_owned();
    for number in 2.. {
        let used: bool = tx.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {table}
                 WHERE owner = ?1 AND provider = ?2 AND label = ?3 AND id <> ?4)"
            ),
            params![
                joined.owner.as_str(),
                provider.as_str(),
                wanted,
                id.as_str()
            ],
            |row| row.get(0),
        )?;
        if !used {
            break;
        }
        wanted = if number == 2 {
            format!("{label} ({})", joined.labby_name)
        } else {
            format!("{label} ({} {})", joined.labby_name, number - 1)
        };
    }
    Ok(wanted)
}

/// Whether what a Labby says when it takes this machine in can be kept.
pub fn valid_home(labby: &str, name: &str, machine: &str) -> Result<()> {
    if labby.is_empty() || labby.len() > 128 || labby.chars().any(char::is_control) {
        return Err(AgentHostError::InvalidRequest(
            "that Labby did not say which installation it is; update it and try again".into(),
        ));
    }
    valid_machine_name(name)?;
    valid_machine_name(machine)?;
    Ok(())
}

#[cfg(test)]
mod tests;
