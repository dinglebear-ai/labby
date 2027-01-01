//! Pools: an owner's accounts of one provider under one name. A session that
//! asks for a pool runs under the account its owner picked in it. It stays on
//! that account, unless the pool moves chats on at a limit.

use std::collections::HashSet;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use serde::Serialize;

use super::{Account, AccountUsage, Accounts, machine, store, valid_label};
use crate::{AccountId, AgentHostError, LimitReached, OwnerId, ProviderKind, Result};

/// How long an account is left alone that refused a turn at a limit its usage
/// does not show. Each refusal after such a wait doubles it, up to the longest.
const FIRST_WAIT: Duration = Duration::from_mins(15);
const LONGEST_WAIT: Duration = Duration::from_hours(4);

/// An account that is left alone for a while.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Refused {
    pub(super) until: Timestamp,
    /// How often it refused before, each time after its wait.
    pub(super) again: u32,
}

impl Refused {
    /// `random` spreads the end, so that not all chats come back at once.
    fn after(before: Option<Self>, now: Timestamp, random: u32) -> Self {
        let again = match before {
            // Another chat's turn was refused too.
            Some(before) if now < before.until => return before,
            Some(before) => before.again.saturating_add(1),
            None => 0,
        };
        let wait = LONGEST_WAIT.min(FIRST_WAIT.saturating_mul(1 << again.min(8)));
        Self {
            until: now + wait + wait.mul_f64(0.2 * f64::from(random) / f64::from(u32::MAX)),
            again,
        }
    }
}

/// What another machine says of a chat of its own that a limit refused.
pub(super) struct Elsewhere {
    /// The accounts it can start.
    pub(super) usable: HashSet<AccountId>,
    /// How long ago the turn was refused.
    pub(super) ago: Duration,
    /// Whether the account was signed in to again since it got its login.
    pub(super) old_login: bool,
}

/// Created beside the accounts without a new schema version: a Labby from
/// before pools refuses a version it does not know, but leaves tables alone.
pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pools (
    id TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL,
    provider TEXT NOT NULL,
    label TEXT NOT NULL,
    active TEXT NOT NULL,
    switch_at_limit INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    UNIQUE (owner, provider, label)
);
CREATE TABLE IF NOT EXISTS pool_members (
    account_id TEXT PRIMARY KEY NOT NULL,
    pool_id TEXT NOT NULL,
    position INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS pools_elsewhere (
    pool_id TEXT PRIMARY KEY NOT NULL,
    account_id TEXT NOT NULL
);
";

/// One pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pool {
    /// Its id, which a session can ask for in an account's place.
    pub id: AccountId,
    /// Which agent its accounts sign in to.
    pub provider: ProviderKind,
    /// The owner's name for it, unique per owner and provider.
    pub label: String,
    /// Its accounts, in the owner's order. An account is in one pool at most.
    pub accounts: Vec<AccountId>,
    /// The account new sessions run under. `None` when that one was removed and
    /// no other is left but perhaps the machine's own login, which its owner
    /// has to pick.
    pub active: Option<AccountId>,
    /// While the active one is this machine's own login: the account that the
    /// owner's other machines use, once that is known.
    #[serde(skip)]
    pub(super) elsewhere: Option<AccountId>,
    /// Whether a chat whose account reaches its limit moves to another account
    /// of the pool, which becomes the active one. Off until its owner turns it
    /// on.
    pub switch_at_limit: bool,
    /// The name of the Labby it is borrowed from, which is where it is changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borrowed_from: Option<String>,
    /// Whether the owner's machines that joined this Labby can use it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

/// What to change in a pool. `None` leaves it as it is.
#[derive(Debug, Clone, Default)]
pub struct PoolChange {
    /// A new name.
    pub label: Option<String>,
    /// All of its accounts, in order.
    pub accounts: Option<Vec<AccountId>>,
    /// The account new sessions run under.
    pub active: Option<AccountId>,
    /// Whether chats move to another account at a limit.
    pub switch_at_limit: Option<bool>,
}

impl Accounts {
    /// The owner's pools.
    pub async fn pools(&self, owner: &OwnerId) -> Result<Vec<Pool>> {
        let owner = owner.clone();
        self.blocking(move |connection| list(connection, &owner))
            .await
    }

    /// Group `accounts` under `label`. The first is the active one.
    pub async fn create_pool(
        &self,
        owner: &OwnerId,
        label: &str,
        accounts: Vec<AccountId>,
    ) -> Result<Pool> {
        let (owner, label) = (owner.clone(), valid_label(label)?);
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let provider = provider_of(&tx, &owner, &accounts)?;
            let id = AccountId::new(uuid::Uuid::new_v4().to_string());
            tx.execute(
                "INSERT INTO pools (id, owner, provider, label, active, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id.as_str(),
                    owner.as_str(),
                    provider.as_str(),
                    label,
                    accounts[0].as_str(),
                    Timestamp::now().to_string(),
                ],
            )
            .map_err(|error| taken(error, &label))?;
            set_members(&tx, &id, &accounts)?;
            let pool = owned(&tx, &owner, &id)?;
            tx.commit()?;
            Ok(pool)
        })
        .await
    }

    /// Change a pool. Sessions that already run stay on their account.
    pub async fn update_pool(
        &self,
        owner: &OwnerId,
        pool: &AccountId,
        change: PoolChange,
    ) -> Result<Pool> {
        let (owner, id) = (owner.clone(), pool.clone());
        let label = change.label.as_deref().map(valid_label).transpose()?;
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let before = own(&tx, &owner, &id)?;
            if let Some(label) = label {
                tx.execute(
                    "UPDATE pools SET label = ?2 WHERE id = ?1",
                    params![id.as_str(), label],
                )
                .map_err(|error| taken(error, &label))?;
            }
            if let Some(switch) = change.switch_at_limit {
                tx.execute(
                    "UPDATE pools SET switch_at_limit = ?2 WHERE id = ?1",
                    params![id.as_str(), switch],
                )?;
            }
            let mut active = change.active;
            if let Some(accounts) = change.accounts {
                if provider_of(&tx, &owner, &accounts)? != before.provider {
                    return Err(AgentHostError::InvalidRequest(format!(
                        "pool `{}` holds {} accounts only",
                        before.label,
                        before.provider.as_str()
                    )));
                }
                set_members(&tx, &id, &accounts)?;
                // Kept as it reads now, so one that left does not take over
                // again when it comes back.
                let kept = before.active.clone();
                active = active.or(kept.filter(|active| accounts.contains(active)));
            }
            if let Some(active) = active {
                if !owned(&tx, &owner, &id)?.accounts.contains(&active) {
                    return Err(AgentHostError::InvalidRequest(format!(
                        "account {active} is not in this pool"
                    )));
                }
                tx.execute(
                    "UPDATE pools SET active = ?2 WHERE id = ?1",
                    params![id.as_str(), active.as_str()],
                )?;
                // Other machines cannot use this one's login, so they stay.
                if let Some(before) = before.active.filter(|id| !machine::is(id))
                    && machine::is(&active)
                {
                    set_elsewhere(&tx, &id, &before)?;
                }
            }
            let pool = owned(&tx, &owner, &id)?;
            tx.commit()?;
            Ok(pool)
        })
        .await
        .inspect(|_| self.changed.send_replace(()))
    }

    /// Remove a pool. Its accounts stay.
    pub async fn remove_pool(&self, owner: &OwnerId, pool: &AccountId) -> Result<Pool> {
        let (owner, id) = (owner.clone(), pool.clone());
        self.blocking(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let pool = own(&tx, &owner, &id)?;
            tx.execute("DELETE FROM shared WHERE id = ?1", [id.as_str()])?;
            tx.execute("DELETE FROM pool_members WHERE pool_id = ?1", [id.as_str()])?;
            tx.execute(
                "DELETE FROM pools_elsewhere WHERE pool_id = ?1",
                [id.as_str()],
            )?;
            tx.execute("DELETE FROM pools WHERE id = ?1", [id.as_str()])?;
            tx.commit()?;
            Ok(pool)
        })
        .await
        .inspect(|_| self.changed.send_replace(()))
    }

    /// Where a chat goes on whose turn was refused at a limit of `account`: the
    /// next account of its pool that has some left, which becomes the active
    /// one. `account` itself when it was signed in to again since the chat's
    /// agent began at `began`. `None` when no pool that switches holds it.
    /// With `from`, for a chat on another machine.
    ///
    /// For a borrowed pool the Labby that holds it picks, so that all machines
    /// move together. While that one is away this Labby picks by itself.
    pub(super) async fn next_in_pool(
        &self,
        owner: &OwnerId,
        account: &AccountId,
        began: Instant,
        from: Option<Elsewhere>,
    ) -> Result<Option<LimitReached>> {
        let pools = self.pools(owner).await?;
        let Some(pool) = pools
            .into_iter()
            .find(|pool| pool.switch_at_limit && pool.accounts.contains(account))
        else {
            return Ok(None);
        };
        let labels = self.list(owner, Some(pool.provider)).await?;
        let label = |id: &AccountId| label_in(&labels, id);
        // Codex keeps a chat with the kind of login it began under.
        let by_labby = |id: &AccountId| labels.iter().any(|one| one.id == *id && one.chatgpt);
        let same_kind = |id: &AccountId| by_labby(id) == by_labby(account);
        let itself = || LimitReached {
            account: label(account),
            next: Some((account.clone(), label(account))),
            pool: pool.label.clone(),
            first_free: None,
        };
        let now = Timestamp::now();
        // When it refused the turn.
        let ago = from.as_ref().map_or(Duration::ZERO, |from| from.ago);
        let ago = ago.min(LONGEST_WAIT);
        let (began, at) = (began.checked_sub(ago).unwrap_or(began), now - ago);
        let usage = self.usage(owner, account).await.ok();
        // After the wait for that, in which it can be signed in to.
        if self.claude_reports.is_old_login(account, began)
            || from.as_ref().is_some_and(|from| from.old_login)
        {
            // Its new login did not refuse anything.
            return Ok(Some(itself()));
        }
        // A limit that its usage shows ends when the provider says.
        let resets = |usage: &AccountUsage| usage.free_from().filter(|at| now < *at);
        let shown = usage.as_ref().and_then(resets);
        let refused = {
            let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
            refused.retain(|_, refused| now < refused.until + LONGEST_WAIT);
            if shown.is_some() {
                refused.remove(account);
            } else {
                let before = refused.get(account).copied();
                let random = uuid::Uuid::new_v4().as_fields().0;
                let wait = Refused::after(before, at, random);
                if wait.until <= now {
                    // Told so late that it can be tried again already.
                    return Ok(Some(itself()));
                }
                refused.insert(account.clone(), wait);
            }
            refused.clone()
        };
        let mut can = pool.accounts.clone();
        can.retain(same_kind);
        if let Some(from) = &from {
            can.retain(|id| from.usable.contains(id));
        }
        if pool.borrowed_from.is_some() {
            can = self.usable_here(&can).await?;
            if let Some(lender) = self.lender.get() {
                match lender.at_limit(owner, account, can.clone()).await {
                    Ok(None) => return Ok(None),
                    Ok(Some(answer)) => {
                        let next = answer.next.filter(|id| can.contains(id));
                        if let Some(id) = &next {
                            self.activate(&pool.id, id).await?;
                        }
                        return Ok(Some(LimitReached {
                            account: label(account),
                            next: next.map(|id| (id.clone(), label(&id))),
                            pool: pool.label,
                            first_free: answer.first_free,
                        }));
                    }
                    Err(error) => tracing::warn!(
                        surface = "agent_host",
                        kind = error.kind(),
                        reason = %error,
                        account = %label(account),
                        pool = %pool.label,
                        "the Labby that holds a pool could not pick its next account; this machine picks"
                    ),
                }
            }
        }
        // It can have refused for one model, whose limit goes on for longer.
        let waits = |id: &AccountId, usage: Option<&AccountUsage>| {
            let until = refused.get(id).map(|refused| refused.until);
            let until = until.filter(|until| now < *until)?;
            let used_up = usage.iter().flat_map(|usage| &usage.windows);
            let used_up = used_up.filter(|window| window.limit_reached);
            used_up
                .filter_map(|window| window.resets_at)
                .chain([until])
                .max()
        };
        let mut free = Vec::new();
        if let Some(at) = shown.or_else(|| waits(account, usage.as_ref())) {
            free.push((at, account));
        }
        let passed = |id: &AccountId, why: &str| {
            tracing::info!(surface = "agent_host", pool = %pool.label, account = %label(id), why, "passed over an account");
        };
        // The machine's own login stays the active one here when another account
        // reaches its limit.
        let stays = pool.active.as_ref();
        // So does one that Claude Code keeps, when it is another machine's limit.
        let kept_here = |id: &AccountId| {
            machine::is(id)
                || (from.is_some() && labels.iter().any(|one| one.id == *id && one.claude_code))
        };
        let stays = stays.is_some_and(|active| kept_here(active) && active != account);
        let current = if stays {
            pool.elsewhere.as_ref()
        } else {
            pool.active.as_ref()
        };
        // The current one first, where another chat may have gone already, then
        // the ones after `account`, round to it.
        let at = pool.accounts.iter().position(|id| id == account);
        let (before, after) = pool.accounts.split_at(at.unwrap_or_default());
        let mut others: Vec<_> = after
            .iter()
            .chain(before)
            .filter(|id| *id != account)
            .filter(|id| can.contains(*id))
            .collect();
        others.sort_by_key(|id| current != Some(*id));
        let mut next = None;
        for id in others {
            // Picked by its owner only: a move would be made for them.
            if machine::is(id) {
                passed(id, "chats do not move to the machine's own login");
                continue;
            }
            if !self.check(owner, id).await.is_ok_and(|health| health.ready) {
                passed(id, "its login cannot be used or checked");
                continue;
            }
            let Ok(usage) = self.usage(owner, id).await else {
                passed(id, "its usage could not be looked up");
                continue;
            };
            if usage.limit_reached {
                passed(id, "it is at its limit");
                let shown = resets(&usage);
                // A provider reset supersedes the earlier estimate, but not a
                // newer refusal recorded while this lookup was in progress.
                if shown.is_some() && refused.contains_key(id) {
                    let mut live = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
                    if live.get(id) == refused.get(id) {
                        live.remove(id);
                    }
                }
                let at = shown.or_else(|| waits(id, Some(&usage)));
                free.extend(at.map(|at| (at, id)));
                continue;
            }
            if let Some(at) = waits(id, Some(&usage)) {
                passed(id, "it refused a turn not long ago");
                free.push((at, id));
                continue;
            }
            let used_up = usage.windows.iter().any(|window| window.limit_reached);
            // A message says what is not known, or that it is from earlier.
            let known = usage.message.is_none();
            if !used_up && known {
                next = Some(id);
                break;
            }
            passed(id, "it is only a last resort");
            // Its use is not known, or used up for one model, so only when no
            // other has some left for sure.
            next = next.or(Some(id));
        }
        if let Some(id) = next.filter(|id| current != Some(*id)) {
            if stays {
                self.move_elsewhere(&pool.id, id).await?;
            } else {
                self.activate(&pool.id, id).await?;
            }
        }
        let first = free.into_iter().min_by_key(|(at, _)| *at);
        tracing::info!(
            surface = "agent_host",
            pool = %pool.label,
            account = %label(account),
            next = next.map(label),
            first_free = first.map(|(at, _)| at.to_string()),
            "an account has reached its limit"
        );
        Ok(Some(LimitReached {
            first_free: first
                .filter(|_| next.is_none())
                .map(|(at, id)| (label(id), at)),
            account: label(account),
            next: next.map(|id| (id.clone(), label(id))),
            pool: pool.label,
        }))
    }

    /// Make `account` the active one of a pool that holds it.
    async fn activate(&self, pool: &AccountId, account: &AccountId) -> Result<()> {
        let (pool, account) = (pool.clone(), account.clone());
        self.blocking(move |connection| {
            connection.execute(
                "UPDATE pools SET active = ?2 WHERE id = ?1 AND EXISTS
                 (SELECT 1 FROM pool_members WHERE pool_id = ?1 AND account_id = ?2)",
                params![pool.as_str(), account.as_str()],
            )?;
            Ok(())
        })
        .await
        .inspect(|_| self.changed.send_replace(()))
    }

    /// Have the owner's other machines go on under `account`, while a pool's
    /// active one here is this machine's own login.
    async fn move_elsewhere(&self, pool: &AccountId, account: &AccountId) -> Result<()> {
        let (pool, account) = (pool.clone(), account.clone());
        self.blocking(move |connection| set_elsewhere(connection, &pool, &account))
            .await
            .inspect(|_| self.changed.send_replace(()))
    }

    /// The account to run under for `requested`: the active one when it is a
    /// pool, else itself. In a borrowed Codex pool, where this machine has to
    /// be signed in too, another one when the active one is not.
    pub(super) async fn picked(&self, owner: &OwnerId, requested: &AccountId) -> Result<AccountId> {
        let (of, id) = (owner.clone(), requested.clone());
        let pool = self
            .blocking(move |connection| match owned(connection, &of, &id) {
                Ok(pool) => Ok(Some(pool)),
                Err(AgentHostError::NotFound(_)) => Ok(None),
                Err(error) => Err(error),
            })
            .await?;
        let Some(pool) = pool else {
            return Ok(requested.clone());
        };
        let active = pool.active.ok_or_else(|| {
            let mut missing = format!(
                "an active account in pool `{}`; pick or add one",
                pool.label
            );
            if let Some(from) = &pool.borrowed_from {
                missing.push_str(&format!(" on {from}, which shares the pool"));
            }
            AgentHostError::NotFound(missing)
        })?;
        if pool.borrowed_from.is_none() {
            return Ok(active);
        }
        let usable = self.usable_here(&pool.accounts).await?;
        if usable.contains(&active) {
            return Ok(active);
        }
        let Some(other) = usable.into_iter().next() else {
            // Its own error says what to do.
            return Ok(active);
        };
        let labels = self.list(owner, Some(pool.provider)).await?;
        tracing::info!(
            surface = "agent_host",
            pool = %pool.label,
            active = %label_in(&labels, &active),
            account = %label_in(&labels, &other),
            "this machine is not signed in to a borrowed pool's active account; another one of it is used"
        );
        Ok(other)
    }
}

/// The label of one of the owner's `accounts`, or its id when it is gone.
fn label_in(accounts: &[Account], id: &AccountId) -> String {
    let found = accounts.iter().find(|account| &account.id == id);
    found.map_or_else(|| id.to_string(), |account| account.label.clone())
}

fn set_elsewhere(connection: &Connection, pool: &AccountId, account: &AccountId) -> Result<()> {
    connection.execute(
        "INSERT OR REPLACE INTO pools_elsewhere (pool_id, account_id) VALUES (?1, ?2)",
        params![pool.as_str(), account.as_str()],
    )?;
    Ok(())
}

fn list(connection: &Connection, owner: &OwnerId) -> Result<Vec<Pool>> {
    let mut statement =
        connection.prepare("SELECT id FROM pools WHERE owner = ?1 ORDER BY provider, label")?;
    let ids = statement.query_map([owner.as_str()], |row| row.get::<_, String>(0))?;
    ids.map(|id| owned(connection, owner, &AccountId::new(id?)))
        .collect()
}

/// A pool the owner can change here.
fn own(connection: &Connection, owner: &OwnerId, id: &AccountId) -> Result<Pool> {
    let pool = owned(connection, owner, id)?;
    match &pool.borrowed_from {
        Some(from) => Err(AgentHostError::InvalidRequest(format!(
            "pool `{}` belongs to {from}; change it there",
            pool.label
        ))),
        None => Ok(pool),
    }
}

pub(super) fn owned(connection: &Connection, owner: &OwnerId, id: &AccountId) -> Result<Pool> {
    let (of, provider, label, active, switch_at_limit, borrowed_from, shared, elsewhere) =
        connection
            .query_row(
                "SELECT owner, provider, label, active, switch_at_limit, home_name,
                    EXISTS (SELECT 1 FROM shared WHERE shared.id = pools.id),
                    (SELECT account_id FROM pools_elsewhere
                     WHERE pools_elsewhere.pool_id = pools.id)
             FROM pools LEFT JOIN borrowed_pools ON pool_id = pools.id WHERE pools.id = ?1",
                [id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, bool>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, bool>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| AgentHostError::NotFound(format!("pool {id}")))?;
    if of != owner.as_str() {
        return Err(AgentHostError::Forbidden);
    }
    // Removing an account leaves its row here, so only accounts that exist count.
    let mut statement = connection.prepare(
        "SELECT account_id FROM pool_members JOIN accounts ON accounts.id = account_id
         WHERE pool_id = ?1 ORDER BY position",
    )?;
    let accounts = statement
        .query_map([id.as_str()], |row| {
            row.get::<_, String>(0).map(AccountId::new)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let active = accounts
        .iter()
        .find(|account| account.as_str() == active)
        // The machine's own login takes over only when its owner picks it.
        .or(accounts.iter().find(|account| !machine::is(account)))
        .cloned();
    let elsewhere = accounts
        .iter()
        .find(|account| Some(account.as_str()) == elsewhere.as_deref())
        .cloned();
    Ok(Pool {
        id: id.clone(),
        provider: ProviderKind::from_name(&provider)?,
        label,
        accounts,
        active,
        elsewhere,
        switch_at_limit,
        borrowed_from,
        shared,
    })
}

/// The one provider of `accounts`, which must all be the owner's.
fn provider_of(
    connection: &Connection,
    owner: &OwnerId,
    accounts: &[AccountId],
) -> Result<ProviderKind> {
    let mut provider = None;
    for id in accounts {
        let account = store::owned(connection, owner, id)?;
        if let Some(from) = &account.borrowed {
            return Err(AgentHostError::InvalidRequest(format!(
                "`{}` belongs to {}; put it in a pool there and share that pool",
                account.label, from.name
            )));
        }
        if *provider.get_or_insert(account.provider) != account.provider {
            return Err(AgentHostError::InvalidRequest(
                "a pool holds accounts of one provider only".into(),
            ));
        }
    }
    provider.ok_or_else(|| AgentHostError::InvalidRequest("a pool needs an account".into()))
}

pub(super) fn set_members(
    connection: &Connection,
    pool: &AccountId,
    accounts: &[AccountId],
) -> Result<()> {
    connection.execute(
        "DELETE FROM pool_members WHERE pool_id = ?1",
        [pool.as_str()],
    )?;
    for (position, account) in (0_i64..).zip(accounts) {
        connection
            .execute(
                "INSERT INTO pool_members (account_id, pool_id, position) VALUES (?1, ?2, ?3)",
                params![account.as_str(), pool.as_str(), position],
            )
            .map_err(|error| {
                conflict(error, || {
                    format!("account {account} is given twice or is in another pool")
                })
            })?;
    }
    Ok(())
}

fn taken(error: rusqlite::Error, label: &str) -> AgentHostError {
    conflict(error, || format!("a pool named `{label}` already exists"))
}

fn conflict(error: rusqlite::Error, why: impl FnOnce() -> String) -> AgentHostError {
    match error {
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            AgentHostError::Conflict(why())
        }
        error => error.into(),
    }
}

#[cfg(test)]
mod tests;
