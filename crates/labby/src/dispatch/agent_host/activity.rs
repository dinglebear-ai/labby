//! `agent_host.activity.*`: what every session does and did, for observing
//! them all in one place.
//!
//! A person sees their own sessions. `everyone` adds the others' and needs an
//! administrator, who then learns how they went, but not their titles or how
//! another person named an account. `linked` adds the person's sessions on the
//! Labbys and devices they are signed in to, which each answer for themselves.

pub(super) mod linked;
mod terminal;

use std::collections::{HashMap, HashSet};

use jiff::{Timestamp, ToSpan as _};
use labby_agent_host::host::{Dispatcher, Live, LiveSession, SessionPhase};
use labby_agent_host::store::SqliteSessionStore;
use labby_agent_host::usage::{
    Activity, ActivityDimension, ActivityQuery, AgentEvent, Dimension, Recording, SessionActivity,
    SessionReport, Usage,
};
use labby_agent_host::{SessionId, SessionRecord, SessionStore as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use terminal::for_people;

use super::usage::{MAX_VALUE, Names, invalid, span};
use super::{AgentHostDispatchContext, tool_error};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{optional_bool, optional_str, require_str, to_json};

/// What every action here begins with.
pub const PREFIX: &str = "agent_host.activity.";
/// How turns went over a time span.
pub const REPORT: &str = "agent_host.activity.report";
/// Every session, with what it did.
pub const SESSIONS: &str = "agent_host.activity.sessions";
/// The turns of one session.
pub const SESSION: &str = "agent_host.activity.session";
/// What runs now.
pub const NOW: &str = "agent_host.activity.now";

const DEFAULT_PAGE: u64 = 50;
/// Furthest that a list over several Labbys can be paged: each one sends all
/// before that.
const MAX_LINKED: u64 = 2_000;

/// Whether anyone who is signed in may call ACTION, for their own sessions.
pub fn is_open(action: &str) -> bool {
    [REPORT, SESSIONS, SESSION, NOW].contains(&action)
}

/// Where the numbers come from.
struct Sources {
    usage: Usage,
    /// The index of sessions, or why it cannot be read.
    index: Result<SqliteSessionStore, ToolError>,
    /// `None` until somebody used the agent host since Labby started.
    host: Option<Dispatcher>,
}

pub(super) async fn dispatch(
    context: &AgentHostDispatchContext,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let is_admin = context.caller.is_admin;
    let labby = optional_str(params, "labby")?;
    let linked = optional_bool(params, "linked")?.unwrap_or(false);
    if (labby.is_some() || linked) && !is_admin {
        return Err(forbidden(
            "only an administrator can open sessions on a linked Labby; leave `labby` and `linked` out to see your own here",
        ));
    }
    if let Some(labby) = labby {
        return linked::ask(context, labby, action, params).await;
    }
    let sources = Sources {
        usage: super::installation_usage(&context.caller.agents).await?,
        index: super::installation_sessions().await,
        host: super::HOST.get().map(|(host, ..)| host.dispatcher()),
    };
    if linked {
        return linked::add_up(context, &sources, action, params).await;
    }
    here(context, &sources, action, params).await
}

/// The answer of this Labby alone.
async fn here(
    context: &AgentHostDispatchContext,
    sources: &Sources,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let everyone = optional_bool(params, "everyone")?.unwrap_or(false);
    if everyone && !context.caller.is_admin {
        return Err(forbidden(
            "only an administrator can see everyone's sessions; leave `everyone` out to see your own",
        ));
    }
    match action {
        REPORT => report(context, sources, params, everyone).await,
        SESSIONS => to_json(sessions(context, sources, params, everyone).await?),
        SESSION => to_json(session(context, sources, params, everyone).await?),
        NOW => to_json(now(context, sources, everyone).await),
        unknown => Err(super::unknown_action(unknown)),
    }
}

pub(super) fn forbidden(message: &str) -> ToolError {
    ToolError::Forbidden {
        message: message.into(),
        required_scopes: vec!["lab:admin".into()],
    }
}

// ── What is asked ──────────────────────────────────────────────────────

fn query(
    context: &AgentHostDispatchContext,
    params: &Value,
    everyone: bool,
) -> Result<ActivityQuery, ToolError> {
    let (since, until, time_zone) = span(params)?;
    let by = match optional_str(params, "by")? {
        None => ActivityDimension::Agent,
        Some(name) => (ActivityDimension::parse(name))
            .filter(|by| ActivityDimension::SPLITS.contains(by))
            .ok_or_else(|| {
                let known = ActivityDimension::SPLITS.map(ActivityDimension::as_str);
                invalid("by", format!("`{name}` is not one of {}", known.join(", ")))
            })?,
    };
    Ok(ActivityQuery {
        owner: (!everyone).then(|| context.owner.clone()),
        since,
        until,
        by,
        only: only(params)?,
        tool: optional_str(params, "tool")?
            .filter(|tool| tool.len() <= MAX_VALUE)
            .map(str::to_owned),
        time_zone,
    })
}

fn only(params: &Value) -> Result<Vec<(ActivityDimension, Option<String>)>, ToolError> {
    let wanted = match params.get("only") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(wanted)) => wanted,
        Some(_) => {
            return Err(invalid(
                "only",
                "`only` must be an object such as {\"outcome\": \"failed\"}",
            ));
        }
    };
    wanted
        .iter()
        .map(|(name, value)| {
            let by = ActivityDimension::parse(name).ok_or_else(|| {
                let known = ActivityDimension::ALL.map(ActivityDimension::as_str);
                invalid(
                    "only",
                    format!("`{name}` is not one of {}", known.join(", ")),
                )
            })?;
            match value {
                Value::Null => Ok((by, None)),
                Value::String(value) if value.len() <= MAX_VALUE => Ok((by, Some(value.clone()))),
                _ => Err(invalid(
                    "only",
                    format!("`only.{name}` must be a value, or null for turns without one"),
                )),
            }
        })
        .collect()
}

fn whole(params: &Value, name: &str, default: u64, most: u64) -> Result<u64, ToolError> {
    match params.get(name).filter(|value| !value.is_null()) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|value| *value <= most)
            .ok_or_else(|| {
                invalid(
                    name,
                    format!("`{name}` must be a whole number up to {most}"),
                )
            }),
    }
}

// ── Reports ────────────────────────────────────────────────────────────

async fn report(
    context: &AgentHostDispatchContext,
    sources: &Sources,
    params: &Value,
    everyone: bool,
) -> Result<Value, ToolError> {
    let query = query(context, params, everyone)?;
    let by = query.by;
    let usage = &sources.usage;
    let mut report = usage.activity(query).await.map_err(tool_error)?;
    let labels = Labels::load(context, usage).await;
    for group in &mut report.groups {
        let named = json!({"key": group.key, "provider": group.provider, "owner": null});
        let dimension = match by {
            ActivityDimension::Person => Dimension::Person,
            ActivityDimension::Account => Dimension::Account,
            ActivityDimension::Model => Dimension::Model,
            _ => Dimension::Agent,
        };
        group.label = Some(labels.names.of(dimension, &named).0);
    }
    let titles = titles(context, sources).await;
    for problem in &mut report.problems {
        labels.name(problem);
        problem.title = (problem.session.as_ref()).and_then(|id| titles.get(id).cloned());
    }
    let mut report = to_json(report)?;
    report["everyone"] = everyone.into();
    report["recording"] = to_json(usage.recording())?;
    Ok(report)
}

/// The names of agents, accounts and people.
struct Labels<'a> {
    names: Names<'a>,
}

impl<'a> Labels<'a> {
    async fn load(context: &'a AgentHostDispatchContext, usage: &'a Usage) -> Self {
        Self {
            names: Names::load(context, Dimension::Account, usage.machine()).await,
        }
    }

    fn account(&self, provider: Option<&str>, account: Option<&str>) -> Option<String> {
        let account = account?;
        let named = json!({"key": account, "provider": provider, "owner": null});
        Some(self.names.of(Dimension::Account, &named).0)
    }

    fn agent(&self, provider: &str) -> String {
        let named = json!({"key": provider, "owner": null});
        self.names.of(Dimension::Agent, &named).0
    }

    fn person(&self, owner: &str) -> String {
        let named = json!({"key": owner, "owner": owner});
        self.names.of(Dimension::Person, &named).0
    }

    fn name(&self, event: &mut AgentEvent) {
        let provider = event.provider.as_deref();
        event.account_label = self.account(provider, event.account.as_deref());
        event.to_account_label = self.account(provider, event.to_account.as_deref());
    }
}

/// The titles of the caller's own sessions. Another person's are not theirs to
/// read.
async fn titles(context: &AgentHostDispatchContext, sources: &Sources) -> HashMap<String, String> {
    let Ok(index) = &sources.index else {
        return HashMap::new();
    };
    match index.list_sessions(&context.owner).await {
        Ok(listed) => (listed.into_iter())
            .filter_map(|one| Some((one.id.as_str().to_owned(), one.title?)))
            .collect(),
        Err(error) => {
            unread(&error);
            HashMap::new()
        }
    }
}

fn unread(error: &labby_agent_host::AgentHostError) {
    tracing::warn!(
        service = super::SERVICE,
        kind = error.kind(),
        %error,
        "the index of sessions could not be read, so the activity page shows only sessions with recorded turns"
    );
}

// ── Sessions ───────────────────────────────────────────────────────────

/// One line of the list of sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SessionLine {
    session: String,
    /// When true, session is the provider id on this machine and account.
    #[serde(default)]
    outside: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<labby_agent_host::provider::ChatStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<std::path::PathBuf>,
    /// The Labby it is on; `None` for this one.
    #[serde(default)]
    labby: Option<String>,
    /// `None` when it has none, or is another person's.
    title: Option<String>,
    /// Whether it is the caller's own.
    yours: bool,
    /// Whose it is, for another person's.
    person: Option<String>,
    provider: String,
    agent: String,
    account: Option<String>,
    account_label: Option<String>,
    model: Option<String>,
    /// When its last turn started, or it last changed.
    last_active: Timestamp,
    /// What it is at now. `None` when no agent runs in it.
    phase: Option<SessionPhase>,
    /// How its newest turn ended.
    outcome: Option<String>,
    /// Why its newest failed turn failed.
    reason: Option<String>,
    /// Whether any turn of it is on record. Without one, its numbers are not
    /// known.
    recorded: bool,
    #[serde(flatten)]
    activity: Activity,
}

impl SessionLine {
    fn matches(&self, search: &str) -> bool {
        self.title
            .as_ref()
            .is_some_and(|title| title.to_lowercase().contains(search))
            || self.session.to_lowercase().starts_with(search)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionList {
    items: Vec<SessionLine>,
    /// All that match, on every page.
    total: u64,
    /// Those of them with turns on record.
    recorded: u64,
    offset: u64,
    recording: Recording,
    /// Why sessions without turns on record are missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index_problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sort {
    Recent,
    Turns,
    Failures,
    Time,
    Waited,
    Tools,
}

impl Sort {
    const ALL: [(Self, &'static str); 6] = [
        (Self::Recent, "recent"),
        (Self::Turns, "turns"),
        (Self::Failures, "failures"),
        (Self::Time, "time"),
        (Self::Waited, "waited"),
        (Self::Tools, "tools"),
    ];

    fn of(params: &Value) -> Result<Self, ToolError> {
        let Some(name) = optional_str(params, "sort")? else {
            return Ok(Self::Recent);
        };
        let found = Self::ALL.into_iter().find(|(_, known)| *known == name);
        found.map(|(sort, _)| sort).ok_or_else(|| {
            let known = Self::ALL.map(|(_, name)| name).join(", ");
            invalid("sort", format!("`{name}` is not one of {known}"))
        })
    }

    /// The most first, then the newest.
    fn apply(self, lines: &mut [SessionLine]) {
        let size = |line: &SessionLine| match self {
            Self::Recent => 0,
            Self::Turns => line.activity.turns,
            Self::Failures => (line.activity.failed).saturating_add(line.activity.interrupted),
            Self::Time => line.activity.ran_ms.unwrap_or(0),
            Self::Waited => line.activity.waited_ms.unwrap_or(0),
            Self::Tools => line.activity.tools,
        };
        lines.sort_by(|a, b| {
            (size(b).cmp(&size(a)))
                .then_with(|| b.last_active.cmp(&a.last_active))
                .then_with(|| a.session.cmp(&b.session))
        });
    }
}

fn count(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}

fn page(params: &Value) -> Result<(u64, u64), ToolError> {
    let limit = whole(params, "limit", DEFAULT_PAGE, MAX_LINKED)?;
    if limit == 0 {
        return Err(invalid("limit", "`limit` must be at least 1"));
    }
    Ok((limit, whole(params, "offset", 0, u64::from(u32::MAX))?))
}

async fn sessions(
    context: &AgentHostDispatchContext,
    sources: &Sources,
    params: &Value,
    everyone: bool,
) -> Result<SessionList, ToolError> {
    let sort = Sort::of(params)?;
    let (limit, offset) = page(params)?;
    let search = optional_str(params, "search")?.map(str::trim);
    let search = search.filter(|search| !search.is_empty());
    let search = search.map(str::to_lowercase);
    let given = optional_str(params, "since")?.is_some();
    let outside = optional_bool(params, "outside")?.unwrap_or(false);
    if outside && !context.caller.is_admin {
        return Err(forbidden(
            "only administrators can list chats from machine logins",
        ));
    }
    let only_recorded = optional_bool(params, "recorded")?.unwrap_or(false);
    let mut query = query(context, params, everyone)?;
    if !given {
        // All that is on record.
        let from = query.until.to_zoned(query.time_zone.clone());
        let from = from.checked_sub(399.days());
        query.since = from
            .map_err(|_| invalid("until", "`until` is too early"))?
            .timestamp();
    }
    let (since, until) = (query.since, query.until);
    // A session that was never recorded can only be told by who runs it.
    let whose = |by: ActivityDimension| {
        (query.only.iter())
            .find(|(one, _)| *one == by)
            .map(|(_, value)| value.clone())
    };
    let by_index = query.tool.is_none()
        && query.only.iter().all(|(by, _)| {
            use ActivityDimension::{Account, Agent, Person, Session};
            [Account, Agent, Person, Session].contains(by)
        });
    let (agent, account) = (
        whose(ActivityDimension::Agent),
        whose(ActivityDimension::Account),
    );
    let (person, only_session) = (
        whose(ActivityDimension::Person),
        whose(ActivityDimension::Session),
    );
    let usage = &sources.usage;
    let mut recorded = usage.session_activity(query).await.map_err(tool_error)?;
    let (index, mut index_problem) = index(context, sources, everyone).await;
    let mut runs = HashMap::new();
    let further = sources.host.as_ref().map(|host| {
        let owner = (!everyone).then_some(&context.owner);
        let live = host.live(owner).sessions.into_iter();
        runs.extend(live.map(|one| (one.session, one.phase)));
        host.further_chats(owner)
    });
    let mut further: HashSet<String> = further.unwrap_or_default();
    // The host knows only those of people who used it since it started.
    further.extend(usage.further_sessions().await.map_err(tool_error)?);
    let labels = Labels::load(context, usage).await;
    let is = |wanted: &Option<Option<String>>, value: Option<&str>| {
        (wanted.as_ref()).is_none_or(|wanted| wanted.as_deref() == value)
    };
    let mut lines = Vec::new();
    for record in index {
        let id = record.id.as_str();
        if further.contains(id) {
            continue;
        }
        let did = recorded.remove(id);
        // One that changed in this time without a turn is there for its
        // change, as is every imported one.
        let changed = !given || (since..until).contains(&record.updated_at);
        let matches = by_index
            && !only_recorded
            && changed
            && is(&agent, Some(record.provider.as_str()))
            && is(&account, record.account.as_ref().map(|one| one.as_str()))
            && is(&person, Some(record.owner.as_str()))
            && is(&only_session, Some(id));
        if did.is_some() || matches {
            let folder = record.working_directories.first().cloned();
            let mut item = line(context, Some(record), did, None);
            if outside && item.yours {
                item.folder = folder;
            }
            lines.push(item);
        }
    }
    // Sessions that were deleted, or whose index row could not be read.
    for (id, did) in recorded {
        lines.push(line(context, None, Some(did), Some(id)));
    }
    if outside && by_index && !only_recorded && is(&person, Some(context.owner.as_str())) {
        let host = context
            .host
            .as_ref()
            .ok_or_else(|| super::host_failed("it does not run here"))?;
        let accounts = context
            .accounts
            .list(&context.owner, None)
            .await
            .map_err(tool_error)?;
        for login in accounts.into_iter().filter(|a| {
            a.machine_login
                && is(&agent, Some(a.provider.as_str()))
                && is(&account, Some(a.id.as_str()))
        }) {
            // Fetch enough from each independently sorted Codex list to
            // merge by activity, even if the newest chat is archived.
            let mut seen = HashSet::new();
            let codex = login.provider == labby_agent_host::ProviderKind::Codex;
            for archived in [false, true].into_iter().take(if codex { 2 } else { 1 }) {
                let mut cursor = None;
                let mut found = 0;
                while found <= offset + limit {
                    let take =
                        usize::try_from((offset + limit + 1 - found).min(200)).unwrap_or(200);
                    let page = host
                        .outside_chats(
                            &context.owner,
                            login.provider,
                            &login.id,
                            cursor.as_deref(),
                            take,
                            archived,
                        )
                        .await;
                    let page = match page {
                        Ok(page) => page,
                        Err(error) => {
                            index_problem.get_or_insert_with(|| error.with_advice());
                            break;
                        }
                    };
                    for chat in page.chats {
                        let at = chat.updated_at.unwrap_or(Timestamp::UNIX_EPOCH);
                        if (given && !(since..until).contains(&at))
                            || !is(&only_session, Some(&chat.id))
                            || !seen.insert(chat.id.clone())
                        {
                            continue;
                        }
                        let mut item = line(context, None, None, Some(chat.id));
                        item.outside = true;
                        item.status = Some(chat.status);
                        item.yours = true;
                        item.folder = Some(chat.folder);
                        item.title = chat.title;
                        item.last_active = at;
                        item.provider = login.provider.as_str().to_owned();
                        item.account = Some(login.id.as_str().to_owned());
                        if search.as_ref().is_none_or(|s| item.matches(s)) {
                            lines.push(item);
                            found += 1;
                        }
                    }
                    if page.next_cursor.is_none() || page.next_cursor == cursor {
                        break;
                    }
                    cursor = page.next_cursor;
                }
            }
        }
    }
    if let Some(search) = &search {
        lines.retain(|line| line.matches(search));
    }
    let total = count(lines.len());
    let known = count(lines.iter().filter(|line| line.recorded).count());
    sort.apply(&mut lines);
    let (skip, take) = (
        usize::try_from(offset).unwrap_or(usize::MAX),
        usize::try_from(limit).unwrap_or(usize::MAX),
    );
    let mut items: Vec<_> = lines.into_iter().skip(skip).take(take).collect();
    for line in &mut items {
        line.agent = labels.agent(&line.provider);
        line.account_label = labels.account(Some(&line.provider), line.account.as_deref());
        line.person = (line.person.take()).map(|owner| labels.person(&owner));
        if !line.outside {
            line.phase = runs.get(&line.session).copied();
        }
    }
    Ok(SessionList {
        items,
        total,
        recorded: known,
        offset,
        recording: usage.recording(),
        index_problem,
    })
}

/// The sessions on record, or why they could not be read.
async fn index(
    context: &AgentHostDispatchContext,
    sources: &Sources,
    everyone: bool,
) -> (Vec<SessionRecord>, Option<String>) {
    let store = match &sources.index {
        Ok(store) => store,
        Err(error) => return (Vec::new(), Some(error.user_message().to_owned())),
    };
    let listed = if everyone {
        store.list_everyones().await
    } else {
        store.list_sessions(&context.owner).await
    };
    match listed {
        Ok(listed) => (listed, None),
        Err(error) => {
            unread(&error);
            (Vec::new(), Some(error.with_advice()))
        }
    }
}

/// A line without the names, which only those that are shown get.
fn line(
    context: &AgentHostDispatchContext,
    record: Option<SessionRecord>,
    did: Option<SessionActivity>,
    id: Option<String>,
) -> SessionLine {
    let owner = (record.as_ref().map(|one| one.owner.as_str()))
        .or_else(|| did.as_ref().map(|did| did.owner.as_str()));
    let yours = owner == Some(context.owner.as_str());
    let person = owner.filter(|_| !yours).map(str::to_owned);
    let provider = (did.as_ref().map(|did| did.provider.as_str()))
        .or_else(|| record.as_ref().map(|one| one.provider.as_str()));
    let last_turn = did.as_ref().map(|did| did.last_turn);
    let changed = record.as_ref().map(|one| one.updated_at);
    let account = |record: &SessionRecord| Some(record.account.as_ref()?.as_str().to_owned());
    SessionLine {
        outside: false,
        status: None,
        folder: None,
        session: (record.as_ref().map(|one| one.id.as_str().to_owned()))
            .or(id)
            .unwrap_or_default(),
        labby: None,
        yours,
        person,
        provider: provider.unwrap_or_default().to_owned(),
        agent: String::new(),
        account: (record.as_ref().and_then(account))
            .or_else(|| did.as_ref().and_then(|did| did.account.clone())),
        account_label: None,
        model: did.as_ref().and_then(|did| did.model.clone()),
        last_active: last_turn.or(changed).unwrap_or(Timestamp::UNIX_EPOCH),
        phase: None,
        outcome: did.as_ref().map(|did| did.outcome.as_str().to_owned()),
        reason: (did.as_ref().and_then(|did| did.reason)).map(|why| why.as_str().to_owned()),
        recorded: did.is_some(),
        activity: did.map(|did| did.activity).unwrap_or_default(),
        title: (record.and_then(|one| one.title)).filter(|title| yours && !title.is_empty()),
    }
}

// ── One session ────────────────────────────────────────────────────────

/// The turns of one session, with the names of things.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionPage {
    #[serde(flatten)]
    report: SessionReport,
    session: String,
    /// `None` when it has none, or is another person's.
    title: Option<String>,
    yours: bool,
    /// Whose it is, for another person's.
    person: Option<String>,
    agent: Option<String>,
    account_label: Option<String>,
    created: Option<Timestamp>,
    changed: Option<Timestamp>,
    phase: Option<SessionPhase>,
    /// Whether it was not deleted since. `None` when the index of sessions
    /// could not be read, and so not its title and dates either.
    kept: Option<bool>,
}

async fn session(
    context: &AgentHostDispatchContext,
    sources: &Sources,
    params: &Value,
    everyone: bool,
) -> Result<SessionPage, ToolError> {
    let id = SessionId::new(require_str(params, "session")?);
    let asked = (!everyone).then(|| context.owner.clone());
    let usage = &sources.usage;
    let found = match &sources.index {
        Ok(store) => (store.get_session(&id).await)
            .inspect_err(unread)
            .map_err(tool_error),
        Err(error) => Err(error.clone()),
    };
    // One of somebody else reads as one that is not there.
    let theirs = |record: &SessionRecord| asked.as_ref().is_none_or(|own| *own == record.owner);
    let found = found.map(|record| record.filter(theirs));
    let read = usage.activity_of(asked.clone(), &id).await;
    let mut report = read.map_err(tool_error)?;
    if report.turns.is_empty() && report.events.is_empty() && !matches!(found, Ok(Some(_))) {
        // Without the index nobody can say that it is not there.
        found?;
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: "no session with this id is yours on this Labby".into(),
        });
    }
    let kept = found.as_ref().ok().map(Option::is_some);
    let record = found.ok().flatten();
    let labels = Labels::load(context, usage).await;
    for turn in &mut report.turns {
        turn.account_label = labels.account(Some(&turn.provider), turn.account.as_deref());
    }
    for event in &mut report.events {
        labels.name(event);
    }
    let live = sources.host.as_ref().and_then(|host| {
        let sessions = host.live(asked.as_ref()).sessions;
        sessions.into_iter().find(|one| one.session == id.as_str())
    });
    let owner = (record.as_ref().map(|one| one.owner.as_str())).or(report.owner.as_deref());
    let yours = owner == Some(context.owner.as_str());
    let person = owner.filter(|_| !yours).map(|owner| labels.person(owner));
    let newest = report.turns.first();
    let provider = (record.as_ref().map(|one| one.provider.as_str()))
        .or_else(|| newest.map(|turn| turn.provider.as_str()));
    let account = match &record {
        Some(record) => record.account.as_ref().map(|one| one.as_str()),
        None => newest.and_then(|turn| turn.account.as_deref()),
    };
    Ok(SessionPage {
        session: id.as_str().to_owned(),
        yours,
        person,
        agent: provider.map(|provider| labels.agent(provider)),
        account_label: labels.account(provider, account),
        created: record.as_ref().map(|one| one.created_at),
        changed: record.as_ref().map(|one| one.updated_at),
        // Its title is below, for the one who may read it.
        phase: live.map(|live| live.phase),
        kept,
        title: record.filter(|_| yours).and_then(|one| one.title),
        report,
    })
}

// ── Now ────────────────────────────────────────────────────────────────

/// A session that runs now, with the names of things.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LiveLine {
    #[serde(flatten)]
    live: LiveSession,
    #[serde(default)]
    labby: Option<String>,
    yours: bool,
    person: Option<String>,
    agent: String,
    account_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AloneLine {
    #[serde(default)]
    labby: Option<String>,
    agent: String,
    account_label: Option<String>,
    until: Timestamp,
    reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Now {
    /// Those a person has to look at first.
    sessions: Vec<LiveLine>,
    /// Agents that run, everyone's included.
    agents_running: u64,
    agents_limit: u64,
    /// Agents that Labby does not start for a while.
    left_alone: Vec<AloneLine>,
    recording: Recording,
}

async fn now(context: &AgentHostDispatchContext, sources: &Sources, everyone: bool) -> Now {
    let labels = Labels::load(context, &sources.usage).await;
    let owner = (!everyone).then_some(&context.owner);
    let live = sources.host.as_ref().map(|host| host.live(owner));
    let live = live.unwrap_or_else(|| Live {
        sessions: Vec::new(),
        agents_running: 0,
        agents_limit: count(context.caller.agents.limits().max_running_sessions),
        left_alone: Vec::new(),
    });
    let sessions = live.sessions.into_iter().map(|mut live| {
        let yours = live.owner == context.owner.as_str();
        if !yours {
            live.title = None;
        }
        LiveLine {
            yours,
            person: (!yours).then(|| labels.person(&live.owner)),
            agent: labels.agent(&live.provider),
            account_label: labels.account(Some(&live.provider), live.account.as_deref()),
            labby: None,
            live,
        }
    });
    let left_alone = live.left_alone.into_iter().map(|one| AloneLine {
        labby: None,
        agent: labels.agent(&one.provider),
        account_label: labels.account(Some(&one.provider), one.account.as_deref()),
        until: one.until,
        reason: one.reason,
    });
    Now {
        sessions: sessions.collect(),
        agents_running: live.agents_running,
        agents_limit: live.agents_limit,
        left_alone: left_alone.collect(),
        recording: sources.usage.recording(),
    }
}

#[cfg(test)]
mod tests;
