//! What this Labby shares: accounts and pools its owner lets their other
//! machines use, the machines that joined it, and what each has on loan.
//!
//! A machine joins with a one-time code and gets a relay key of its own. Both
//! are kept as hashes only. A Claude account's login goes to a machine that
//! borrows it; a Codex login never leaves, because Codex rewrites it as it
//! goes and two copies would sign each other out. A ChatGPT login that Labby
//! holds is lent as the access token of the hour. See
//! `docs/design/AGENT_HOST_RELAY.md`.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::pools::Elsewhere;
use super::{Accounts, Pool, UsageWindow, codex, machine, pools, store};
use crate::{AccountId, AgentHostError, OwnerId, ProviderKind, Result, SecretValue};

/// How long a join code can be used.
pub const INVITE_LASTS: Duration = Duration::from_mins(10);
/// How long a machine may start agents with a login it borrowed without
/// hearing from this Labby. A loan ends by itself after that, so a machine
/// that crashed or went away holds none for ever.
pub const LOAN_LASTS: Duration = Duration::from_hours(12);

/// How exact it is kept when a machine last called, in seconds.
const SEEN_EVERY: i64 = 30;
const MAX_NAME_CHARS: usize = 64;

/// Created beside the accounts, like [`pools::SCHEMA`]. Times are in seconds
/// since 1970.
pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS shared (id TEXT PRIMARY KEY NOT NULL);
CREATE TABLE IF NOT EXISTS invites (
    code BLOB PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL,
    name TEXT NOT NULL,
    accounts_only INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    issuer TEXT,
    subject TEXT,
    email TEXT,
    used_by TEXT
);
CREATE TABLE IF NOT EXISTS machines (
    id TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL,
    name TEXT NOT NULL,
    installation TEXT NOT NULL,
    relay_key BLOB NOT NULL UNIQUE,
    accounts_only INTEGER NOT NULL,
    joined_at INTEGER NOT NULL,
    seen_at INTEGER NOT NULL,
    issuer TEXT,
    subject TEXT,
    email TEXT,
    UNIQUE (owner, name)
);
CREATE TABLE IF NOT EXISTS loans (
    machine_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    borrowed_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (machine_id, account_id)
);
";

/// The sign-in a join code was made with. The machine's key is good for as long
/// as this person may use agent hosts here, which is for the caller to check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MadeBy {
    /// Who vouched for the person.
    pub issuer: String,
    /// Who they are there.
    pub subject: String,
    /// The address they proved then, which may be what makes them one who may.
    /// Labby forgets it with their sign-in, and signing out withdraws nothing.
    pub email: Option<String>,
}

/// A code for one machine to join with.
#[derive(Debug, Clone)]
pub struct Invite {
    /// The code, shown once.
    pub code: SecretValue,
    /// What the machine will be called here.
    pub machine: String,
    /// When the code stops working.
    pub expires_at: jiff::Timestamp,
}

/// A machine that joined this Labby.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Machine {
    /// Its id here.
    pub id: String,
    /// Whose machine it is: it borrows from and reaches only this person's.
    pub owner: OwnerId,
    /// The owner's name for it, unique among their machines.
    pub name: String,
    /// The id of its Labby installation.
    pub installation: String,
    /// Who made its join code. `None` for the installation's own token.
    #[serde(skip)]
    pub made_by: Option<MadeBy>,
    /// Whether it may only borrow accounts, and open no other machine's chats.
    pub accounts_only: bool,
    /// When it joined.
    pub joined_at: jiff::Timestamp,
    /// When it last called.
    pub seen_at: jiff::Timestamp,
    /// The accounts it has on loan.
    pub loans: Vec<Loan>,
}

/// A machine that was taken in for its code.
#[derive(Debug, Clone)]
pub struct Accepted {
    /// The machine.
    pub machine: Machine,
    /// Its relay key, given once.
    pub key: SecretValue,
    /// The id of the machine it took the name of. That one's key is void.
    pub replaced: Option<String>,
}

/// A limit that refused a turn on a machine that borrows the account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitReport {
    /// The account.
    pub account_id: AccountId,
    /// The [`SharedAccount::version`] the turn ran under.
    pub login: String,
    /// How long ago that was: a machine tells it later when it could not
    /// before.
    pub ago_seconds: u64,
    /// The accounts the machine can start.
    pub usable: Vec<AccountId>,
}

/// Where a chat goes on that a limit refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextAccount {
    /// The account, or `None` when none has some left.
    pub next: Option<AccountId>,
    /// Without one: the name of the account that is free again first, and when,
    /// if that is known.
    #[serde(default)]
    pub first_free: Option<(String, jiff::Timestamp)>,
}

/// An account a machine uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Loan {
    /// The account.
    pub account_id: AccountId,
    /// Its name here.
    pub label: String,
    /// Since when.
    pub borrowed_at: jiff::Timestamp,
    /// When the loan ends unless the machine renews it.
    pub expires_at: jiff::Timestamp,
}

/// Everything an owner shares, as a machine that joined gets it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    /// The shared accounts, those of shared pools included.
    pub accounts: Vec<SharedAccount>,
    /// The shared pools.
    pub pools: Vec<SharedPool>,
}

/// One shared account, without its login.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedAccount {
    /// The main Labby's choice when a machine has no default of its own.
    #[serde(default)]
    pub is_default: bool,
    /// Its id, the same on every machine.
    pub id: AccountId,
    /// Which agent it signs in to.
    pub provider: ProviderKind,
    /// Its name.
    pub label: String,
    /// Changes when the account is signed in to again.
    pub version: String,
    /// Codex only: a hash that says which login this is, so that a machine
    /// that signs in by itself can tell a different one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// Whether it can be used, as far as this Labby knows.
    pub ready: bool,
    /// What to do when not.
    pub message: String,
    /// What it has used of its plan, for Claude.
    #[serde(default)]
    pub windows: Vec<UsageWindow>,
}

/// One shared pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedPool {
    /// Its id, the same on every machine.
    pub id: AccountId,
    /// Which agent its accounts sign in to.
    pub provider: ProviderKind,
    /// Its name.
    pub label: String,
    /// Its accounts, in order.
    pub accounts: Vec<AccountId>,
    /// The account new sessions run under.
    pub active: Option<AccountId>,
    /// Whether chats move to another account at a limit.
    pub switch_at_limit: bool,
}

/// What a machine gets for an account it borrows.
#[derive(Debug, Clone)]
pub struct Lent {
    /// The login.
    pub token: SecretValue,
    /// Which login of the account it is.
    pub version: String,
    /// When the loan ends unless it is renewed.
    pub expires_at: jiff::Timestamp,
    /// The account's name.
    pub label: String,
}

/// What renewing a machine's loans changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Renewed {
    /// Loans the machine no longer knows, such as after it crashed.
    pub ended: Vec<String>,
    /// Accounts it holds that are not shared any more.
    pub refused: Vec<AccountId>,
}

impl Accounts {
    /// Told each time something that can be shared changed here.
    #[must_use]
    pub fn changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// Let the owner's machines that joined use an account or pool, or stop
    /// that. Accounts of a shared pool are shared with it.
    pub async fn share(&self, owner: &OwnerId, id: &AccountId, shared: bool) -> Result<String> {
        let (owner, id) = (owner.clone(), id.clone());
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if shared && machine::is(&id) {
                return Err(AgentHostError::InvalidRequest(
                    "this is the machine's own login, which stays on it; to share an account, add one with a login of its own".into(),
                ));
            }
            let (label, borrowed) = match pools::owned(&tx, &owner, &id) {
                Ok(pool) => (pool.label, pool.borrowed_from),
                Err(AgentHostError::NotFound(_)) => {
                    let account = store::owned(&tx, &owner, &id).map_err(|error| match error {
                        AgentHostError::NotFound(_) => {
                            AgentHostError::NotFound(format!("account or pool {id}"))
                        }
                        error => error,
                    })?;
                    if shared && account.claude_code {
                        return Err(AgentHostError::InvalidRequest(format!(
                            "Claude Code keeps the login of `{}` on this machine, so it cannot be shared; sign in to Claude on the other machine instead",
                            account.label
                        )));
                    }
                    (account.label, account.borrowed.map(|from| from.name))
                }
                Err(error) => return Err(error),
            };
            if let Some(from) = borrowed {
                return Err(AgentHostError::InvalidRequest(format!(
                    "`{label}` belongs to {from}; share it from there. What a machine borrowed it cannot lend on"
                )));
            }
            let change = if shared {
                "INSERT OR IGNORE INTO shared (id) VALUES (?1)"
            } else {
                "DELETE FROM shared WHERE id = ?1"
            };
            tx.execute(change, [id.as_str()])?;
            end_lapsed(&tx)?;
            tx.commit()?;
            Ok(label)
        })
        .await
        .inspect(|_| self.changed.send_replace(()))
    }

    /// Make a code for the machine `name` to join with. One for a machine that
    /// joined already gives it a new key.
    pub async fn invite(
        &self,
        owner: &OwnerId,
        name: &str,
        accounts_only: bool,
        made_by: Option<MadeBy>,
    ) -> Result<Invite> {
        let (owner, name) = (owner.clone(), valid_machine_name(name)?);
        let code = secret();
        let expires_at = in_time(INVITE_LASTS);
        let invite = Invite {
            code: code.clone(),
            machine: name.clone(),
            expires_at,
        };
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // An older code for this name would let a second machine take it.
            tx.execute(
                "DELETE FROM invites WHERE expires_at <= ?1 OR (owner = ?2 AND name = ?3)",
                params![now().as_second(), owner.as_str(), name],
            )?;
            tx.execute(
                "INSERT INTO invites
                 (code, owner, name, accounts_only, expires_at, issuer, subject, email)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    hash(code.expose()),
                    owner.as_str(),
                    name,
                    accounts_only,
                    expires_at.as_second(),
                    made_by.as_ref().map(|by| &by.issuer),
                    made_by.as_ref().map(|by| &by.subject),
                    made_by.as_ref().and_then(|by| by.email.as_ref()),
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        Ok(invite)
    }

    /// Void a code for the machine `name` that is still open.
    pub async fn withdraw_code(&self, owner: &OwnerId, name: &str) -> Result<()> {
        let (owner, name) = (owner.clone(), name.to_owned());
        self.blocking(move |connection| {
            connection.execute(
                "DELETE FROM invites WHERE owner = ?1 AND name = ?2",
                params![owner.as_str(), name],
            )?;
            Ok(())
        })
        .await
    }

    /// Take a machine in for `code` and give it its relay key. The machine
    /// that used the code may use it again while it lasts, because it may have
    /// stopped before it kept the key; it then gets a new one.
    pub async fn accept(&self, code: &str, installation: &str) -> Result<Accepted> {
        let (code, installation) = (hash(code.trim()), installation.trim().to_owned());
        if installation.is_empty() || installation.len() > 128 {
            return Err(AgentHostError::InvalidRequest(
                "the joining Labby did not say which installation it is; update it and try again"
                    .into(),
            ));
        }
        let key = secret();
        self.blocking(move |connection| {
            // Anybody can call this, and a wrong code must not hold up writers.
            let known = "SELECT 1 FROM invites WHERE code = ?1 AND expires_at > ?2";
            if !connection
                .prepare(known)?
                .exists(params![code, now().as_second()])?
            {
                return Err(bad_code());
            }
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let invite = tx
                .query_row(
                    "SELECT owner, name, accounts_only, used_by FROM invites
                     WHERE code = ?1 AND expires_at > ?2",
                    params![code, now().as_second()],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, bool>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?;
            let (owner, name, accounts_only) = match invite {
                Some((owner, name, only, used))
                    if used.as_ref().is_none_or(|by| *by == installation) =>
                {
                    (owner, name, only)
                }
                _ => return Err(bad_code()),
            };
            tx.execute(
                "UPDATE invites SET used_by = ?2 WHERE code = ?1",
                params![code, installation],
            )?;
            let before = tx
                .query_row(
                    "SELECT id FROM machines WHERE owner = ?1 AND name = ?2",
                    params![owner, name],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(before) = &before {
                remove_in(&tx, before)?;
            }
            let id = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO machines
                 (id, owner, name, installation, relay_key, accounts_only, joined_at, seen_at,
                  issuer, subject, email)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, issuer, subject, email
                 FROM invites WHERE code = ?8",
                params![
                    id,
                    owner,
                    name,
                    installation,
                    hash(key.expose()),
                    accounts_only,
                    now().as_second(),
                    code
                ],
            )?;
            let machine = machine(&tx, "id = ?1", params![id])?
                .ok_or_else(|| AgentHostError::NotFound(format!("machine {name}")))?;
            tx.commit()?;
            Ok(Accepted {
                machine,
                key,
                replaced: before,
            })
        })
        .await
    }

    /// The machine whose relay key `key` is.
    pub async fn machine_with_key(&self, key: &str) -> Result<Option<Machine>> {
        let key = hash(key);
        self.blocking(move |connection| {
            let found = machine(connection, "relay_key = ?1", params![key])?;
            // Only a good key writes, and not with every call.
            let now = now();
            if found
                .as_ref()
                .is_some_and(|found| now.as_second() - found.seen_at.as_second() >= SEEN_EVERY)
            {
                connection.execute(
                    "UPDATE machines SET seen_at = ?2 WHERE relay_key = ?1",
                    params![key, now.as_second()],
                )?;
            }
            Ok(found)
        })
        .await
    }

    /// The owner's machines that joined, with their loans.
    pub async fn machines(&self, owner: &OwnerId) -> Result<Vec<Machine>> {
        let owner = owner.clone();
        self.blocking(move |connection| {
            let mut statement =
                connection.prepare("SELECT id FROM machines WHERE owner = ?1 ORDER BY name")?;
            let ids = statement
                .query_map([owner.as_str()], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ids.into_iter()
                .filter_map(|id| machine(connection, "id = ?1", params![id]).transpose())
                .collect()
        })
        .await
    }

    /// Send a machine away: its key stops working and its loans end.
    pub async fn remove_machine(&self, owner: &OwnerId, name: &str) -> Result<Machine> {
        let (owner, name) = (owner.clone(), name.to_owned());
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let gone = machine(
                &tx,
                "owner = ?1 AND name = ?2",
                params![owner.as_str(), name],
            )?
            .ok_or_else(|| AgentHostError::NotFound(format!("a joined machine named `{name}`")))?;
            remove_in(&tx, &gone.id)?;
            // Nor does a code that is still open let it back in.
            tx.execute(
                "DELETE FROM invites WHERE owner = ?1 AND name = ?2",
                params![owner.as_str(), name],
            )?;
            tx.commit()?;
            Ok(gone)
        })
        .await
    }

    /// Send away the machine with this id, which it has for one join only: the
    /// same one that joined again meanwhile, or another by its name, stays.
    /// `None` when it is gone already.
    pub async fn remove_joined(&self, id: &str) -> Result<Option<Machine>> {
        let id = id.to_owned();
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(gone) = machine(&tx, "id = ?1", params![id])? else {
                return Ok(None);
            };
            remove_in(&tx, &gone.id)?;
            // The code it came with. A newer one is for joining again.
            tx.execute(
                "DELETE FROM invites WHERE owner = ?1 AND name = ?2 AND used_by = ?3",
                params![gone.owner.as_str(), gone.name, gone.installation],
            )?;
            tx.commit()?;
            Ok(Some(gone))
        })
        .await
    }

    /// Whether the machine with this id was not removed.
    pub async fn is_joined(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.blocking(move |connection| {
            let mut found = connection.prepare("SELECT 1 FROM machines WHERE id = ?1")?;
            Ok(found.exists([id])?)
        })
        .await
    }

    /// The owner's name for `account`, for a log.
    pub async fn label_of(&self, owner: &OwnerId, account: &AccountId) -> String {
        let id = account.clone();
        let found = self
            .blocking(move |connection| store::get(connection, &id))
            .await;
        match found {
            Ok(Some(found)) if found.account.owner == *owner => found.account.label,
            _ => "an unknown account".into(),
        }
    }

    /// Everything `owner` shares.
    pub async fn catalog(&self, owner: &OwnerId) -> Result<Catalog> {
        let accounts = self.list(owner, None).await?;
        let stays = |id: &AccountId| {
            let found = accounts.iter().find(|account| account.id == *id);
            machine::is(id) || found.is_some_and(|account| account.claude_code)
        };
        let pools = self.pools(owner).await?.into_iter();
        let mut catalog = Catalog {
            pools: pools
                .filter(|pool| pool.shared)
                .map(|pool| shared_pool(pool, stays))
                .collect(),
            ..Catalog::default()
        };
        for account in accounts {
            if !account.shared {
                continue;
            }
            let record = match self.owned(owner, &account.id).await {
                Ok(record) => record,
                // Removed just now.
                Err(AgentHostError::NotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            let (version, identity, ready, message, windows) = match account.provider {
                ProviderKind::Claude => {
                    let ready = self.claude_token(&record).is_ok();
                    let message = if ready {
                        "shared; Claude validates its token at session start"
                    } else {
                        "its token there cannot be opened; sign in to it again there"
                    };
                    let windows = self.claude_reports.read(&account.id).0;
                    (self.version(&record), None, ready, message, windows)
                }
                _ if account.chatgpt => {
                    let (version, ready) = self.chatgpt_version(&record);
                    let message = if ready {
                        "shared with its ChatGPT login, which the Labby that holds it renews"
                    } else {
                        "its ChatGPT login there is over; sign in to it again there"
                    };
                    (version, None, ready, message, Vec::new())
                }
                _ => {
                    let home = codex::home(&self.codex_root, &account.id)?;
                    let identity =
                        tokio::task::spawn_blocking(move || codex::identity(&home)).await;
                    let message = "shared; each machine signs in to a Codex account once";
                    let version = String::new();
                    (version, identity.unwrap_or(None), true, message, Vec::new())
                }
            };
            catalog.accounts.push(SharedAccount {
                is_default: account.is_default,
                id: account.id,
                provider: account.provider,
                label: account.label,
                version,
                identity,
                ready,
                message: message.to_owned(),
                windows,
            });
        }
        Ok(catalog)
    }

    /// Lend an account's login to `machine`, until the loan runs out.
    /// Asking again gives the same loan more time.
    pub async fn lend(&self, machine: &Machine, account: &AccountId) -> Result<Lent> {
        let record = self.shared_with(machine, account).await?;
        if record.account.provider != ProviderKind::Claude && !record.account.chatgpt {
            return Err(AgentHostError::InvalidRequest(format!(
                "`{}` is a Codex account, whose login stays on this Labby; sign in to it on the machine that wants to use it",
                record.account.label
            )));
        }
        let token = if record.account.chatgpt {
            self.chatgpt_access(account).await?.to_loan()?
        } else {
            self.claude_token(&record).map_err(|_| {
                AgentHostError::Conflict(format!(
                    "the token of `{}` cannot be opened on the Labby that holds it; sign in to it again there",
                    record.account.label
                ))
            })?
        };
        let expires_at = in_time(LOAN_LASTS);
        let (machine, account) = (machine.id.clone(), account.clone());
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Both can have changed while the token was opened.
            still_lent(&tx, &machine, &account)?;
            add_loan(&tx, &machine, &account, expires_at)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        Ok(Lent {
            token,
            version: self.version(&record),
            expires_at,
            label: record.account.label,
        })
    }

    /// Set `machine`'s loans to the accounts it says it `held`. What it does
    /// not name it gave back, or forgot when it crashed.
    pub async fn renew_loans(&self, machine: &Machine, held: Vec<AccountId>) -> Result<Renewed> {
        let machine = machine.clone();
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut renewed = Renewed::default();
            for loan in &machine.loans {
                if !held.contains(&loan.account_id) {
                    renewed.ended.push(loan.label.clone());
                    tx.execute(
                        "DELETE FROM loans WHERE machine_id = ?1 AND account_id = ?2",
                        params![machine.id, loan.account_id.as_str()],
                    )?;
                }
            }
            for account in held {
                match still_lent(&tx, &machine.id, &account) {
                    Ok(()) => add_loan(&tx, &machine.id, &account, in_time(LOAN_LASTS))?,
                    Err(AgentHostError::Forbidden) => renewed.refused.push(account),
                    Err(error) => return Err(error),
                }
            }
            end_lapsed(&tx)?;
            tx.commit()?;
            Ok(renewed)
        })
        .await
    }

    /// Take in what `machine` heard of the limits of a login it borrowed.
    pub async fn heard(
        &self,
        machine: &Machine,
        account: &AccountId,
        login: &str,
        windows: Vec<UsageWindow>,
    ) -> Result<()> {
        let record = self.shared_with(machine, account).await?;
        // It is another plan's when the account was signed in to again.
        if !login.is_empty() && self.version(&record) == login {
            self.claude_reports.merge(account, windows);
        }
        Ok(())
    }

    /// The account `machine`'s chat goes on under after its limit in `report`,
    /// which is the pool's new active one. `None` when its shared pool does not
    /// switch.
    pub async fn limit_reported(
        &self,
        machine: &Machine,
        report: &LimitReport,
    ) -> Result<Option<NextAccount>> {
        let account = &report.account_id;
        let record = self.shared_with(machine, account).await?;
        let pools = self.pools(&machine.owner).await?;
        if !pools
            .iter()
            .any(|pool| pool.shared && pool.accounts.contains(account))
        {
            return Ok(None);
        }
        let limit = self
            .next_in_pool(
                &machine.owner,
                account,
                Instant::now(),
                Some(Elsewhere {
                    usable: report.usable.iter().cloned().collect(),
                    ago: Duration::from_secs(report.ago_seconds),
                    old_login: self.version(&record) != report.login,
                }),
            )
            .await?;
        Ok(limit.map(|limit| NextAccount {
            next: limit.next.map(|(id, _)| id),
            first_free: limit.first_free,
        }))
    }

    /// Which login of an account is lent, as a [`SharedAccount`] has it. Empty
    /// for a Codex account whose login stays where it is.
    fn version(&self, record: &store::StoredAccount) -> String {
        match record.account.provider {
            // Sealing the same token twice gives different bytes, so this says
            // nothing of the token.
            ProviderKind::Claude => {
                let sealed = record.sealed.as_deref().unwrap_or_default();
                super::hex(&Sha256::digest(sealed)[..8])
            }
            _ if record.account.chatgpt => self.chatgpt_version(record).0,
            _ => String::new(),
        }
    }

    /// The accounts `owner` shares.
    pub async fn shared_ids(&self, owner: &OwnerId) -> Result<HashSet<AccountId>> {
        let accounts = self.list(owner, None).await?;
        let shared = accounts.into_iter().filter(|account| account.shared);
        Ok(shared.map(|account| account.id).collect())
    }

    /// `account`, if the machine's owner shares it. One they do not share
    /// reads as one that does not exist.
    async fn shared_with(
        &self,
        machine: &Machine,
        account: &AccountId,
    ) -> Result<store::StoredAccount> {
        let id = account.clone();
        self.blocking(move |connection| store::get(connection, &id))
            .await?
            .filter(|record| record.account.owner == machine.owner && record.account.shared)
            .ok_or_else(|| not_shared(account))
    }
}

/// `pool` for other machines, without the accounts whose login stays here.
fn shared_pool(mut pool: Pool, stays: impl Fn(&AccountId) -> bool) -> SharedPool {
    pool.accounts.retain(|id| !stays(id));
    if pool.active.as_ref().is_some_and(&stays) {
        let first = pool.accounts.first().cloned();
        pool.active = pool.elsewhere.or(first);
    }
    SharedPool {
        id: pool.id,
        provider: pool.provider,
        label: pool.label,
        accounts: pool.accounts,
        active: pool.active,
        switch_at_limit: pool.switch_at_limit,
    }
}

fn bad_code() -> AgentHostError {
    AgentHostError::NotFound(
        "this join code; it is wrong, was used, or is older than 10 minutes. Make a new one on the main Labby with agent_host.relay.invite".into(),
    )
}

fn not_shared(account: &AccountId) -> AgentHostError {
    AgentHostError::NotFound(format!("a shared account {account}"))
}

/// Refuse with `Forbidden` unless the machine is still here and its owner
/// still shares `account`.
fn still_lent(connection: &Connection, machine: &str, account: &AccountId) -> Result<()> {
    let owner = connection
        .query_row(
            "SELECT owner FROM machines WHERE id = ?1",
            [machine],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(AgentHostError::Forbidden)?;
    match store::owned(connection, &OwnerId::new(owner), account) {
        Ok(found) if found.shared => Ok(()),
        Ok(_) | Err(AgentHostError::NotFound(_)) => Err(AgentHostError::Forbidden),
        Err(error) => Err(error),
    }
}

fn add_loan(
    connection: &Connection,
    machine: &str,
    account: &AccountId,
    expires_at: jiff::Timestamp,
) -> Result<()> {
    connection.execute(
        "INSERT INTO loans (machine_id, account_id, borrowed_at, expires_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (machine_id, account_id) DO UPDATE SET expires_at = excluded.expires_at",
        params![
            machine,
            account.as_str(),
            now().as_second(),
            expires_at.as_second()
        ],
    )?;
    Ok(())
}

/// End loans that ran out, or whose account is not shared any more.
fn end_lapsed(connection: &Connection) -> Result<()> {
    connection.execute(
        "DELETE FROM loans WHERE expires_at <= ?1 OR NOT (
             account_id IN (SELECT id FROM shared)
             OR account_id IN (SELECT account_id FROM pool_members
                               JOIN shared ON shared.id = pool_id))",
        [now().as_second()],
    )?;
    Ok(())
}

fn remove_in(connection: &Connection, machine: &str) -> Result<()> {
    connection.execute("DELETE FROM loans WHERE machine_id = ?1", [machine])?;
    connection.execute("DELETE FROM machines WHERE id = ?1", [machine])?;
    Ok(())
}

fn machine(
    connection: &Connection,
    which: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Option<Machine>> {
    let found = connection
        .query_row(
            &format!(
                "SELECT id, owner, name, installation, accounts_only, joined_at, seen_at,
                        issuer, subject, email
                 FROM machines WHERE {which}"
            ),
            params,
            |row| {
                let email = row.get(9)?;
                Ok(Machine {
                    id: row.get(0)?,
                    owner: OwnerId::new(row.get::<_, String>(1)?),
                    name: row.get(2)?,
                    installation: row.get(3)?,
                    accounts_only: row.get(4)?,
                    joined_at: time(row, 5)?,
                    seen_at: time(row, 6)?,
                    made_by: row
                        .get::<_, Option<String>>(7)?
                        .zip(row.get::<_, Option<String>>(8)?)
                        .map(|(issuer, subject)| MadeBy {
                            issuer,
                            subject,
                            email,
                        }),
                    loans: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut found) = found else {
        return Ok(None);
    };
    let mut statement = connection.prepare(
        "SELECT account_id, label, borrowed_at, expires_at
         FROM loans JOIN accounts ON accounts.id = account_id
         WHERE machine_id = ?1 AND expires_at > ?2 ORDER BY label",
    )?;
    found.loans = statement
        .query_map(params![found.id, now().as_second()], |row| {
            Ok(Loan {
                account_id: AccountId::new(row.get::<_, String>(0)?),
                label: row.get(1)?,
                borrowed_at: time(row, 2)?,
                expires_at: time(row, 3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(found))
}

fn time(row: &Row<'_>, column: usize) -> rusqlite::Result<jiff::Timestamp> {
    Ok(jiff::Timestamp::from_second(row.get(column)?).unwrap_or(jiff::Timestamp::MIN))
}

/// 244 random bits, as text that goes into a header or a command line.
pub(super) fn secret() -> SecretValue {
    let half = || uuid::Uuid::new_v4().simple().to_string();
    SecretValue::new(half() + &half())
}

/// Whether `text` can be a relay key at all.
pub fn is_relay_key(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What is kept of a code or key. Both are random, so one round is enough.
fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret).to_vec()
}

fn now() -> jiff::Timestamp {
    jiff::Timestamp::now()
}

fn in_time(lasts: Duration) -> jiff::Timestamp {
    let lasts = i64::try_from(lasts.as_secs()).unwrap_or_default();
    jiff::Timestamp::from_second(now().as_second() + lasts).unwrap_or(jiff::Timestamp::MAX)
}

/// A machine's name goes into an address, so only letters, digits, `.`, `-`
/// and `_`.
pub(super) fn valid_machine_name(name: &str) -> Result<String> {
    let name = name.trim();
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty()
        || name.len() > MAX_NAME_CHARS
        || !name.chars().all(plain)
        || name.starts_with('.')
    {
        return Err(AgentHostError::InvalidRequest(format!(
            "a machine's name must be 1 to {MAX_NAME_CHARS} letters, digits, dots, dashes or underscores, and not start with a dot"
        )));
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests;
