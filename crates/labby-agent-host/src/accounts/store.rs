//! The account table. Secrets are stored only as the sealer's output.

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::borrowed::Mirrored;
use super::{Account, BorrowedFrom, chatgpt, machine};
use crate::{AccountId, AgentHostError, OwnerId, ProviderKind, Result};

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE accounts (
    id TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL,
    provider TEXT NOT NULL CHECK (provider IN ('claude', 'codex')),
    label TEXT NOT NULL,
    sealed BLOB,
    is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    created_at TEXT NOT NULL,
    UNIQUE (owner, provider, label)
);
CREATE UNIQUE INDEX accounts_one_default ON accounts (owner, provider) WHERE is_default = 1;
";

/// The Codex accounts that were removed, whose homes must not come back, and the
/// homes that were there before this file was, whose accounts another file can
/// still have. Rows stay. One of a borrowed account that is shared here again
/// says nothing while it is in `accounts`. Created without a new schema version,
/// for the reason given at [`super::pools::SCHEMA`].
const HOMES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS removed_codex_accounts (
    account_id TEXT PRIMARY KEY NOT NULL
);
CREATE TABLE IF NOT EXISTS found_codex_homes (
    account_id TEXT PRIMARY KEY NOT NULL
);
";

const COLUMNS: &str = "id, owner, provider, label, is_default, created_at, sealed,
    home, home_name, withdrawn, version, identity, ready, message,
    EXISTS (SELECT 1 FROM shared WHERE shared.id = accounts.id)
     OR EXISTS (SELECT 1 FROM pool_members JOIN shared ON shared.id = pool_id
                WHERE pool_members.account_id = accounts.id)";
const TABLES: &str =
    "accounts LEFT JOIN borrowed_accounts ON borrowed_accounts.account_id = accounts.id";

/// A row as written by [`insert`].
pub(super) struct NewAccount {
    pub(super) id: AccountId,
    pub(super) owner: OwnerId,
    pub(super) provider: ProviderKind,
    pub(super) label: String,
    pub(super) sealed: Option<Vec<u8>>,
}

/// A row with its sealed secret, which never leaves this module's callers.
pub(super) struct StoredAccount {
    pub(super) account: Account,
    pub(super) sealed: Option<Vec<u8>>,
    /// What the Labby that shares it last said, for a borrowed one.
    pub(super) mirrored: Option<Mirrored>,
}

/// Bring the file up to date. A new one keeps which Codex homes were `found`.
pub(super) fn migrate(
    connection: &mut Connection,
    found: impl FnOnce() -> Vec<AccountId>,
) -> Result<()> {
    // Read the version under the write lock, so two first opens of one new
    // file cannot both create the schema.
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        0 => {
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        SCHEMA_VERSION => {}
        newer => {
            return Err(AgentHostError::Conflict(format!(
                "account store schema {newer} is newer than this Labby understands"
            )));
        }
    }
    tx.execute_batch(super::pools::SCHEMA)?;
    tx.execute_batch(super::lending::SCHEMA)?;
    tx.execute_batch(super::borrowed::SCHEMA)?;
    tx.execute_batch(HOMES_SCHEMA)?;
    tx.execute_batch(chatgpt::SCHEMA)?;
    if version == 0 {
        for home in found() {
            tx.execute(
                "INSERT OR IGNORE INTO found_codex_homes (account_id) VALUES (?1)",
                [home.as_str()],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Whole-installation relay inventory on the exact current account schema.
pub(super) fn relay_inventory_empty(db: &Connection) -> Result<bool> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let tables: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN
            ('accounts','shared','invites','machines','loans','joined',
             'borrowed_accounts','borrowed_pools','chatgpt_host')",
        [],
        |row| row.get(0),
    )?;
    if version != SCHEMA_VERSION || tables != 9 {
        return Err(AgentHostError::Conflict(
            "account inventory schema unavailable".into(),
        ));
    }
    Ok(db.query_row(
        "SELECT NOT (EXISTS(SELECT 1 FROM shared)
            OR EXISTS(SELECT 1 FROM invites)
            OR EXISTS(SELECT 1 FROM machines)
            OR EXISTS(SELECT 1 FROM loans)
            OR EXISTS(SELECT 1 FROM joined)
            OR EXISTS(SELECT 1 FROM borrowed_accounts)
            OR EXISTS(SELECT 1 FROM borrowed_pools)
            OR EXISTS(SELECT 1 FROM chatgpt_host)
            OR EXISTS(SELECT 1 FROM accounts WHERE provider='codex' AND sealed IS NOT NULL))",
        [],
        |row| row.get(0),
    )?)
}

/// Insert an account. The first account for an owner and provider becomes
/// the default, unless it is the machine's own login: that has to be picked.
pub(super) fn insert(connection: &mut Connection, row: &NewAccount) -> Result<Account> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let account = insert_in(&tx, row)?;
    tx.commit()?;
    Ok(account)
}

/// [`insert`] within a transaction the caller began.
pub(super) fn insert_in(tx: &Connection, row: &NewAccount) -> Result<Account> {
    let has_default: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE owner = ?1 AND provider = ?2 AND is_default = 1)",
        params![row.owner.as_str(), row.provider.as_str()],
        |r| r.get(0),
    )?;
    let machine_login = machine::is(&row.id);
    let is_default = !has_default && !machine_login;
    let created_at = jiff::Timestamp::now();
    // Removing an account leaves its rows here. The machine's own login comes
    // back with its old id, but not into a pool by itself.
    tx.execute(
        "DELETE FROM pool_members WHERE account_id = ?1",
        [row.id.as_str()],
    )?;
    tx.execute(
        "UPDATE pools SET active = '' WHERE active = ?1",
        [row.id.as_str()],
    )?;
    let inserted = tx.execute(
        "INSERT INTO accounts (id, owner, provider, label, sealed, is_default, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            row.id.as_str(),
            row.owner.as_str(),
            row.provider.as_str(),
            row.label,
            row.sealed,
            is_default,
            created_at.to_string(),
        ],
    );
    match inserted {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            return Err(AgentHostError::Conflict(format!(
                "a {} account named `{}` already exists; pick another name, or sign in to that one again",
                row.provider.as_str(),
                row.label
            )));
        }
        Err(error) => return Err(error.into()),
    }
    Ok(Account {
        id: row.id.clone(),
        owner: row.owner.clone(),
        provider: row.provider,
        chatgpt: row.provider == ProviderKind::Codex && row.sealed.is_some(),
        label: row.label.clone(),
        is_default,
        machine_login,
        created_at,
        borrowed: None,
        shared: false,
    })
}

pub(super) fn get(connection: &mut Connection, id: &AccountId) -> Result<Option<StoredAccount>> {
    Ok(connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM {TABLES} WHERE id = ?1"),
            [id.as_str()],
            stored,
        )
        .optional()?
        .transpose()?)
}

pub(super) fn list(
    connection: &Connection,
    owner: &OwnerId,
    provider: Option<ProviderKind>,
) -> Result<Vec<Account>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {COLUMNS} FROM {TABLES}
         WHERE owner = ?1 AND (?2 IS NULL OR provider = ?2)
         ORDER BY provider, is_default DESC, label"
    ))?;
    let rows = statement.query_map(
        params![owner.as_str(), provider.map(ProviderKind::as_str)],
        stored,
    )?;
    rows.map(|row| Ok(row??.account)).collect()
}

/// Every owner's accounts, without those a newer Labby wrote.
pub(super) fn all(connection: &mut Connection) -> Result<Vec<StoredAccount>> {
    let mut statement = connection.prepare(&format!("SELECT {COLUMNS} FROM {TABLES}"))?;
    let rows = statement
        .query_map([], stored)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().filter_map(Result::ok).collect())
}

/// The one of an owner's `accounts` that runs when none is named: the default,
/// or the only one when there is just one. The machine's own login runs only as
/// the default, which somebody made it, and does not count otherwise.
pub(super) fn unnamed(accounts: &[Account]) -> Option<&Account> {
    let mut own = accounts.iter().filter(|account| !account.machine_login);
    let only = own.next().filter(|_| own.next().is_none());
    accounts.iter().find(|account| account.is_default).or(only)
}

/// The owner's account for sessions of `provider` that name none. One that is
/// not shared here any more is no choice.
pub(super) fn default_for(
    connection: &mut Connection,
    owner: &OwnerId,
    provider: ProviderKind,
) -> Result<Option<AccountId>> {
    let mut accounts = list(connection, owner, Some(provider))?;
    accounts.retain(|account| !account.is_withdrawn());
    Ok(unnamed(&accounts).map(|account| account.id.clone()))
}

pub(super) fn set_default(
    connection: &mut Connection,
    owner: &OwnerId,
    id: &AccountId,
) -> Result<Account> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let account = set_default_in(&tx, owner, id)?;
    tx.commit()?;
    Ok(account)
}

pub(super) fn set_default_in(tx: &Connection, owner: &OwnerId, id: &AccountId) -> Result<Account> {
    let mut account = owned(tx, owner, id)?;
    if let Some(borrowed) = account.borrowed.as_ref().filter(|from| from.withdrawn) {
        return Err(AgentHostError::InvalidRequest(super::borrowed::withdrawn(
            &account.label,
            &borrowed.name,
        )));
    }
    tx.execute(
        "UPDATE accounts SET is_default = 0 WHERE owner = ?1 AND provider = ?2",
        params![owner.as_str(), account.provider.as_str()],
    )?;
    tx.execute(
        "UPDATE accounts SET is_default = 1 WHERE id = ?1",
        [id.as_str()],
    )?;
    account.is_default = true;
    Ok(account)
}

/// Replace the sealed secret `before` of an account with its renewed one. One
/// that its owner signed in to again meanwhile keeps that login.
pub(super) fn renew(
    connection: &mut Connection,
    id: &AccountId,
    before: Option<&[u8]>,
    sealed: &[u8],
) -> Result<()> {
    connection.execute(
        "UPDATE accounts SET sealed = ?3 WHERE id = ?1 AND sealed = ?2",
        params![id.as_str(), before, sealed],
    )?;
    Ok(())
}

/// Replace the sealed secret of an account the owner has.
pub(super) fn reseal(
    connection: &mut Connection,
    owner: &OwnerId,
    id: &AccountId,
    sealed: &[u8],
) -> Result<Account> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let account = owned(&tx, owner, id)?;
    tx.execute(
        "UPDATE accounts SET sealed = ?2 WHERE id = ?1",
        params![id.as_str(), sealed],
    )?;
    tx.commit()?;
    Ok(account)
}

pub(super) fn remove(
    connection: &mut Connection,
    owner: &OwnerId,
    id: &AccountId,
) -> Result<Account> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let account = owned(&tx, owner, id)?;
    super::borrowed::can_be_removed(&account)?;
    for table in ["borrowed_accounts", "loans"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE account_id = ?1"),
            [id.as_str()],
        )?;
    }
    tx.execute("DELETE FROM shared WHERE id = ?1", [id.as_str()])?;
    tx.execute("DELETE FROM accounts WHERE id = ?1", [id.as_str()])?;
    if account.provider == ProviderKind::Codex && !account.machine_login {
        tx.execute(
            "INSERT OR IGNORE INTO removed_codex_accounts (account_id) VALUES (?1)",
            [id.as_str()],
        )?;
    }
    tx.commit()?;
    Ok(account)
}

/// Whether `id` was a Codex account with a home of its own, and is gone.
pub(super) fn was_removed(connection: &mut Connection, id: &AccountId) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM removed_codex_accounts WHERE account_id = ?1)
            AND NOT EXISTS (SELECT 1 FROM accounts WHERE id = ?1)",
        [id.as_str()],
        |row| row.get(0),
    )?)
}

/// The ids whose Codex homes stay as they are, of all accounts there are and of
/// homes the file found, and those of the Codex accounts that were removed.
pub(super) fn known(connection: &Connection) -> Result<(Vec<String>, Vec<AccountId>)> {
    let ids = |query: &str| -> rusqlite::Result<Vec<String>> {
        let mut statement = connection.prepare(query)?;
        statement.query_map([], |row| row.get(0))?.collect()
    };
    let kept = ids("SELECT id FROM accounts UNION SELECT account_id FROM found_codex_homes")?;
    let removed = ids("SELECT account_id FROM removed_codex_accounts
         WHERE account_id NOT IN (SELECT id FROM accounts)")?;
    Ok((kept, removed.into_iter().map(AccountId::new).collect()))
}

pub(super) fn no_account(id: &AccountId) -> AgentHostError {
    if machine::is(id) {
        return AgentHostError::NotFound(format!(
            "account {id}, this machine's own login, which was removed; add that login again under Settings, Agent accounts, or with `labby auth account add claude|codex NAME --machine-login`, and its chats go on if it is still in the same folder"
        ));
    }
    AgentHostError::NotFound(format!(
        "account {id}; it may have been removed, and `labby auth account list` shows the ones you have"
    ))
}

pub(super) fn owned(connection: &Connection, owner: &OwnerId, id: &AccountId) -> Result<Account> {
    let record = connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM {TABLES} WHERE id = ?1"),
            [id.as_str()],
            stored,
        )
        .optional()?
        .transpose()?
        .ok_or_else(|| no_account(id))?;
    if &record.account.owner != owner {
        return Err(AgentHostError::Forbidden);
    }
    Ok(record.account)
}

fn stored(row: &Row<'_>) -> rusqlite::Result<Result<StoredAccount>> {
    let provider: String = row.get(2)?;
    let created_at: String = row.get(5)?;
    let parsed = (|| {
        let provider = match ProviderKind::from_name(&provider) {
            Ok(provider) if provider.has_accounts() => provider,
            _ => {
                return Err(AgentHostError::Conflict(format!(
                    "stored account has unknown provider `{provider}`"
                )));
            }
        };
        let created_at = created_at.parse().map_err(|_| {
            AgentHostError::Conflict("stored account has an unreadable creation time".into())
        })?;
        Ok((provider, created_at))
    })();
    let id: String = row.get(0)?;
    let owner: String = row.get(1)?;
    let label: String = row.get(3)?;
    let is_default: bool = row.get(4)?;
    let sealed: Option<Vec<u8>> = row.get(6)?;
    let mirrored = match row.get::<_, Option<String>>(7)? {
        None => None,
        Some(home) => Some(Mirrored {
            from: BorrowedFrom {
                labby: home,
                name: row.get(8)?,
                withdrawn: row.get(9)?,
            },
            version: row.get(10)?,
            identity: row.get(11)?,
            ready: row.get(12)?,
            message: row.get(13)?,
        }),
    };
    let machine_login = machine::is(&AccountId::new(id.as_str()));
    // The machine's own login stays there, also when its pool is shared.
    let shared = row.get::<_, bool>(14)? && !machine_login;
    // Codex keeps the login of any other Codex account itself.
    let has_login = match &mirrored {
        Some(mirrored) => chatgpt::is_version(&mirrored.version),
        None => sealed.is_some(),
    };
    Ok(parsed.map(|(provider, created_at)| StoredAccount {
        account: Account {
            machine_login,
            chatgpt: provider == ProviderKind::Codex && has_login,
            id: AccountId::new(id),
            owner: OwnerId::new(owner),
            provider,
            label,
            is_default,
            created_at,
            borrowed: mirrored.as_ref().map(|mirrored| mirrored.from.clone()),
            shared,
        },
        sealed,
        mirrored,
    }))
}
