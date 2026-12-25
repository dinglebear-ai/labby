//! What each agent says a new session would offer, before a person has one: a
//! [`Look`] for each account, taken in the background by `server/looks.rs`.
//!
//! This part says whose look is due and what clients are shown of it. A look is
//! its owner's and its account's: plans offer different models, and nobody else
//! is shown it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ahp_types::state::SessionConfigPropertySchema;
use jiff::Timestamp;
use serde_json::Value;

use super::Core;
use crate::{AccountId, KeptLook, Looked, OwnerId, ProviderKind, UsableAccount};

/// How long a look counts. After it, the agent is asked again once its owner is
/// connected: models and plans change without a word to Labby.
const LASTS: Duration = Duration::from_hours(6);
/// The wait after the first failed look. It doubles up to [`LASTS`].
const RETRY: Duration = Duration::from_mins(1);

/// Whose look it is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::host) struct Of {
    pub(in crate::host) owner: OwnerId,
    pub(in crate::host) provider: ProviderKind,
    pub(in crate::host) account: AccountId,
}

/// One that is to be taken now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::host) struct Due {
    pub(in crate::host) of: Of,
    /// The sign-in it is taken with.
    pub(in crate::host) login: String,
    /// Its owner is connected, which proves that they may still use Labby.
    pub(in crate::host) connected: bool,
}

/// What is known of an account's agent.
#[derive(Default)]
struct Look {
    seen: Option<(Looked, Timestamp)>,
    /// The sign-in of the last try. `None` before the first one since Labby
    /// started, which each account gets: its agent may be another version.
    login: Option<String>,
    /// How many tries in a row failed, and when the next one may be.
    failed: u32,
    until: Option<Instant>,
    /// Something changed that a new look would show.
    outdated: bool,
    /// The name and version the agent of the last session had.
    ran: Option<Value>,
    /// How many looks in a row the sign-in changed during.
    changed: u32,
    /// The Labby that lends its login was away when it was last checked.
    away: bool,
}

impl Look {
    fn is_due(&self, login: &str, connected: bool, now: Instant) -> bool {
        if self.login.as_deref() != Some(login) {
            return true;
        }
        if let Some(until) = self.until {
            return now >= until;
        }
        let old = self.seen.as_ref().is_some_and(|(looked, at)| {
            // An agent that says nothing now says no more later.
            looked.offers.is_some()
                && Timestamp::now()
                    .duration_since(*at)
                    .unsigned_abs()
                    .ge(&LASTS)
        });
        self.outdated || (old && connected)
    }
}

#[derive(Default)]
pub(in crate::host) struct Looks {
    all: HashMap<Of, Look>,
}

impl Core {
    /// Show what was kept from before Labby started until it is looked at again.
    pub(in crate::host) fn restore_looks(&mut self, kept: Vec<KeptLook>) {
        for look in kept {
            let of = Of {
                owner: look.owner,
                provider: look.provider,
                account: look.account,
            };
            let entry = self.looks.all.entry(of).or_default();
            if entry.seen.is_none() {
                entry.seen = Some((look.looked, look.at));
            }
        }
    }

    /// The look to take next, if one is due: first for those who are connected,
    /// and first where nothing is known. `usable` are all accounts there are, so
    /// what is known of any other is forgotten, and returned too. Nothing is due
    /// for those in `passed_over`, nor for an account whose login cannot be had
    /// now. One that failed is due at once when it can be had again.
    pub(in crate::host) fn next_look(
        &mut self,
        usable: Vec<UsableAccount>,
        passed_over: &HashSet<OwnerId>,
    ) -> (Option<Due>, Vec<Of>) {
        let now = Instant::now();
        let agents: HashSet<ProviderKind> = (self.root.agents.iter())
            .filter_map(|agent| ProviderKind::from_name(&agent.provider).ok())
            .collect();
        let connected: HashSet<OwnerId> =
            self.conns.values().map(|conn| conn.owner.clone()).collect();
        let mut away = HashSet::new();
        let mut wanted: HashMap<Of, String> = usable
            .into_iter()
            .filter(|one| agents.contains(&one.provider))
            .map(|one| {
                let of = Of {
                    owner: one.owner,
                    provider: one.provider,
                    account: one.account,
                };
                if !one.reachable {
                    away.insert(of.clone());
                }
                (of, one.login)
            })
            .collect();
        // No list says who uses an agent that brings its own login.
        for owner in &connected {
            for provider in agents.iter().filter(|provider| !provider.has_accounts()) {
                if self.need_sign_in(owner, *provider).is_err() {
                    continue;
                }
                let of = Of {
                    owner: owner.clone(),
                    provider: *provider,
                    account: crate::accounts::own_login(*provider),
                };
                wanted.insert(of, self.sign_in_mark(owner, *provider));
            }
        }
        let mut gone = Vec::new();
        self.looks.all.retain(|of, look| {
            let is_back = std::mem::replace(&mut look.away, away.contains(of)) && !look.away;
            // What failed was reaching the Labby that lends it.
            if is_back && look.failed > 0 {
                look.failed = 0;
                look.until = None;
                look.login = None;
            }

            let stays = wanted.contains_key(of)
                || (!of.provider.has_accounts() && agents.contains(&of.provider));
            if !stays {
                gone.push(of.clone());
            }
            stays
        });
        let due = wanted
            .into_iter()
            .filter(|(of, _)| !away.contains(of) && !passed_over.contains(&of.owner))
            .filter(|(of, login)| {
                let connected = connected.contains(&of.owner);
                let look = self.looks.all.get(of);
                look.is_none_or(|look| look.is_due(login, connected, now))
            })
            .min_by_key(|(of, _)| {
                let look = self.looks.all.get(of);
                let known = look.is_some_and(|look| look.seen.is_some());
                let failed = look.map_or(0, |look| look.failed);
                (!connected.contains(&of.owner), failed, known)
            })
            .map(|(of, login)| Due {
                connected: connected.contains(&of.owner),
                of,
                login,
            });
        (due, gone)
    }

    /// How a look went. `login` is the sign-in after it: the agent can have
    /// renewed it, or a person can have signed in meanwhile. Returns what to
    /// keep.
    pub(in crate::host) fn looked(
        &mut self,
        due: &Due,
        login: Option<String>,
        outcome: Result<Looked, ()>,
    ) -> Option<KeptLook> {
        let look = self.looks.all.entry(due.of.clone()).or_default();
        let login = login.unwrap_or_else(|| due.login.clone());
        // Whether it was the agent does not show, so another look follows: at
        // once, and then after longer waits, as an agent could write it at each
        // start.
        if login == due.login {
            look.changed = 0;
        } else {
            look.changed += 1;
            // What failed was the sign-in before, unless it always does this.
            if look.changed == 1 {
                look.failed = 0;
            }
        }
        // So is one that is new since the last try.
        if look.login.as_deref().is_some_and(|last| last != due.login) && look.changed <= 1 {
            look.failed = 0;
        }
        look.outdated = look.changed > 0;
        look.login = Some(login);
        let wait = |tries: u32| RETRY.saturating_mul(1 << tries.min(10)).min(LASTS);
        let Ok(looked) = outcome else {
            let wait = wait(look.failed);
            look.failed += 1;
            look.until = Some(Instant::now() + wait);
            return None;
        };
        look.failed = 0;
        look.until = (look.changed > 1).then(|| Instant::now() + wait(look.changed - 2));
        let at = Timestamp::now();
        look.seen = Some((looked.clone(), at));
        Some(KeptLook {
            owner: due.of.owner.clone(),
            provider: due.of.provider,
            account: due.of.account.clone(),
            looked,
            at,
        })
    }

    /// The agent of a session that started says its name and version. Whether
    /// that is another one than the last look had, which is then due again. Once
    /// for each: an agent that runs since before it was updated stays another
    /// one until it stops.
    pub(in crate::host) fn agent_started(
        &mut self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
        agent: &Value,
    ) -> bool {
        let of = Of {
            owner: owner.clone(),
            provider,
            account: account.clone(),
        };
        let Some(look) = self.looks.all.get_mut(&of) else {
            return false;
        };
        let news = look.ran.as_ref() != Some(agent);
        look.ran = Some(agent.clone());
        let seen = look.seen.as_ref();
        let other = news && seen.is_some_and(|(looked, _)| looked.agent != *agent);
        if other {
            look.outdated = true;
        }
        other
    }

    /// Whether an account's agent has yet to say what it offers.
    pub(in crate::host) fn lacks_look(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
    ) -> bool {
        self.look(owner, provider, account)
            .is_none_or(|look| look.seen.is_none())
    }

    fn look(&self, owner: &OwnerId, provider: ProviderKind, account: &AccountId) -> Option<&Look> {
        self.looks.all.get(&Of {
            owner: owner.clone(),
            provider,
            account: account.clone(),
        })
    }

    /// The settings a new session of `provider` under `account` offers: those
    /// its agent said, or else those of the owner's most recently used session
    /// of that agent, under that account if one is named. Empty when neither is
    /// known.
    pub(in crate::host) fn offered_settings(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: Option<&AccountId>,
    ) -> HashMap<String, SessionConfigPropertySchema> {
        if let Some(offers) = self.said(owner, provider, account) {
            return crate::map::config::session_config(offers)
                .map(|config| config.schema.properties)
                .unwrap_or_default();
        }
        self.last_configured(owner, provider, account)
            .and_then(|entry| entry.state.config.as_ref())
            .map(|config| config.schema.properties.clone())
            .unwrap_or_default()
    }

    /// One of [`Self::offered_settings`] with the choices its schema has no
    /// room for. From a session only if its agent has run since the host
    /// started.
    pub(in crate::host) fn whole_setting(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: Option<&AccountId>,
        key: &str,
    ) -> Option<SessionConfigPropertySchema> {
        if let Some(offers) = self.said(owner, provider, account) {
            return crate::map::config::whole_property(offers, key);
        }
        let entry = self.last_configured(owner, provider, account)?;
        let meta = entry.state.meta.as_ref()?;
        crate::map::config::whole_property(meta.get("acpSession")?, key)
    }

    /// What the last look showed, unless looks fail now and a session has run
    /// since.
    fn said(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: Option<&AccountId>,
    ) -> Option<&Value> {
        let look = self.look(owner, provider, account?)?;
        let (looked, at) = look.seen.as_ref()?;
        let offers = looked.offers.as_ref()?;
        let newer = || {
            let session = self.last_configured(owner, provider, account)?;
            session.modified_at().parse::<Timestamp>().ok()
        };
        let stale = look.failed > 0 && newer().is_some_and(|newer| newer > *at);
        (!stale).then_some(offers)
    }
}

#[cfg(test)]
mod tests {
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
}
