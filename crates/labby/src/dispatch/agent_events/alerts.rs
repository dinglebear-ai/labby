//! Events about Labby itself: a server went down or came back, a sign-in
//! expired, a long Code Mode run finished.
//!
//! Each is an MCP event type of its own. An alert goes only to inboxes that
//! asked for it, by polling, streaming or subscribing to its type, or by
//! registering a Code Mode inbox, and each one names only the servers that its
//! reader may see. Who asked is kept in memory: a restart forgets it, and a
//! reader that comes back with its cursor is told what it missed meanwhile.
//!
//! `monitor` decides when a server or sign-in is worth an alert; this module
//! words the alerts and delivers them.

pub(super) mod monitor;
mod tracker;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::super::codemode_notices::{
    AlertDetails, NoticeError, NoticeLevel, NoticeStore, PublishNotice, now_ms,
};
use super::types::timestamp;

/// A Code Mode run shorter than this finishes without an alert.
pub(crate) const LONG_RUN: Duration = Duration::from_secs(30);

/// How long after its last poll, stream heartbeat or registration an inbox is
/// still sent alerts, so that a reader which reconnects has missed nothing.
const POLL_LEASE_MS: i64 = 6 * 60 * 60 * 1_000;
const INBOX_LEASE_MS: i64 = 24 * 60 * 60 * 1_000;
/// How long an alert can be read.
const ALERT_TTL_SECONDS: u32 = 6 * 60 * 60;
const ALERT_TTL_MS: i64 = ALERT_TTL_SECONDS as i64 * 1_000;
const MAX_READERS: usize = 2_000;
/// Alerts kept for readers that come back after a restart, and as many
/// finished runs apart from them, so that one person's runs push nothing out.
const MAX_RECENT: usize = 64;
/// Servers one alert lists; its message names fewer.
const MAX_LISTED: usize = 32;
const MAX_NAMED_BYTES: usize = 200;
/// The pauses between attempts on a busy store.
const PUBLISH_BACKOFF_MS: [u64; 3] = [50, 200, 1_000];

/// The types of alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AlertKind {
    ServerDown,
    ServerUp,
    SignInExpired,
    RunFinished,
}

impl AlertKind {
    pub(crate) const ALL: [Self; 4] = [
        Self::ServerDown,
        Self::ServerUp,
        Self::SignInExpired,
        Self::RunFinished,
    ];
    /// What a Code Mode inbox gets without asking for each type. Its own runs
    /// already answer it.
    pub(crate) const FOR_INBOX: [Self; 3] = [Self::ServerDown, Self::ServerUp, Self::SignInExpired];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::ServerDown => "labby.server.down",
            Self::ServerUp => "labby.server.up",
            Self::SignInExpired => "labby.sign_in.expired",
            Self::RunFinished => "labby.run.finished",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    pub(crate) const fn level(self) -> NoticeLevel {
        match self {
            Self::ServerDown | Self::SignInExpired => NoticeLevel::Warning,
            Self::ServerUp | Self::RunFinished => NoticeLevel::Info,
        }
    }

    /// This type's entry in `events/list`.
    pub(super) fn describe(self, delivery: &[&str]) -> Value {
        let servers = |extra: Value| {
            let mut properties = json!({"name": {"type": "string"}});
            let mut required = vec!["name".to_owned()];
            for (name, schema) in extra.as_object().into_iter().flatten() {
                required.push(name.clone());
                properties[name] = schema.clone();
            }
            json!({
                "servers": {"type": "array", "minItems": 1, "maxItems": MAX_LISTED, "items": {
                    "type": "object", "additionalProperties": false,
                    "required": required, "properties": properties,
                }},
                "total": {"type": "integer",
                    "description": "How many servers this is about, if more than are listed."},
            })
        };
        let time = json!({"type": "string", "format": "date-time"});
        let (description, mut properties, mut required) = match self {
            Self::ServerDown => (
                "One or more connected servers have stopped answering for at least a minute, or keep dropping out.",
                servers(json!({
                    "reason": {"type": "string", "description": "A stable error kind, or `unstable` for a server that keeps dropping out."},
                    "since": time,
                })),
                vec!["servers", "total"],
            ),
            Self::ServerUp => (
                "Servers reported down answer again and have stayed up.",
                servers(json!({"down_since": time})),
                vec!["servers", "total"],
            ),
            Self::SignInExpired => (
                "Your sign-in to one or more connected servers no longer works. Sign in again in Labby.",
                servers(json!({})),
                vec!["servers", "total"],
            ),
            Self::RunFinished => (
                "One of your Code Mode runs that took at least 30 seconds has finished.",
                json!({
                    "outcome": {"enum": ["succeeded", "failed", "cancelled"]},
                    "elapsed_ms": {"type": "integer"},
                    "execution_id": {"type": "string"},
                }),
                vec!["outcome", "elapsed_ms"],
            ),
        };
        properties["message"] = json!({"type": "string"});
        required.push("message");
        json!({
            "name": self.name(),
            "description": description,
            "delivery": delivery,
            "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}},
            "payloadSchema": {
                "type": "object", "additionalProperties": false,
                "required": required, "properties": properties,
            },
        })
    }
}

/// What the owner of an inbox may be told.
pub(crate) trait AlertReader: Send + Sync {
    /// Whether this caller may see `server` at all.
    fn sees<'a>(&'a self, server: &'a str) -> BoxFuture<'a, bool>;
    /// The subject this caller's calls use on servers with per-person sign-in.
    fn subject(&self) -> Option<&str>;
    /// The verified person or credential behind this caller's runs.
    fn actor(&self) -> Option<&str>;
}

/// A server, and whose connection or sign-in the alert is about: one
/// subject's, or everyone's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AboutServer {
    pub server: String,
    pub subject: Option<String>,
    /// The type's own fields beside `name`.
    pub fields: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

impl RunOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FinishedRun {
    pub actor: String,
    pub outcome: RunOutcome,
    pub elapsed: Duration,
    pub execution_id: Option<String>,
}

#[derive(Clone, Debug)]
enum About {
    Servers(Vec<AboutServer>),
    Run(FinishedRun),
}

#[derive(Debug)]
struct Alert {
    /// The same for every reader and every retry.
    key: String,
    kind: AlertKind,
    at: i64,
    about: About,
}

struct Reader {
    who: Arc<dyn AlertReader>,
    /// Until when this inbox is sent each type, in Unix milliseconds.
    until: HashMap<AlertKind, i64>,
    /// Until when its Code Mode results carry them too. Only an agent that
    /// registered its inbox asked for that.
    in_results_until: i64,
}

/// Who wants alerts, and the alerts of the last few hours.
#[derive(Default)]
pub(super) struct Alerts {
    readers: Mutex<HashMap<String, Reader>>,
    recent: Mutex<VecDeque<Arc<Alert>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Alerts {
    /// Send `inbox` alerts of `kind` until `until`. With `missed`, the reader
    /// had asked before: whatever this process announced before it came back is
    /// delivered now. The inbox drops what it already holds.
    async fn follow(
        &self,
        store: &NoticeStore,
        inbox: &str,
        kind: AlertKind,
        who: Arc<dyn AlertReader>,
        until: i64,
        missed: bool,
    ) {
        let now = now_ms();
        let (new, recent) = {
            let mut readers = lock(&self.readers);
            readers.retain(|_, reader| {
                reader.until.retain(|_, until| *until > now);
                !reader.until.is_empty()
            });
            if readers.len() >= MAX_READERS && !readers.contains_key(inbox) {
                tracing::warn!(
                    subsystem = "agent_events",
                    "too many readers of alerts; one is not sent any"
                );
                return;
            }
            let reader = readers.entry(inbox.to_owned()).or_insert_with(|| Reader {
                who: Arc::clone(&who),
                until: HashMap::new(),
                in_results_until: 0,
            });
            reader.who = Arc::clone(&who);
            let lease = reader.until.entry(kind).or_insert(0);
            let new = *lease == 0;
            *lease = until.max(*lease);
            // Taken under the same lock as `announce` reads the readers, so no
            // alert falls between the two or comes twice.
            (new, lock(&self.recent).clone())
        };
        if !(new && missed) {
            return;
        }
        for alert in recent
            .iter()
            .filter(|alert| alert.kind == kind && alert.at > now - ALERT_TTL_MS)
        {
            send(store, inbox, who.as_ref(), alert, false).await;
        }
    }

    /// Keep sending alerts to an inbox whose stream is still open.
    fn renew(&self, inbox: &str, kind: AlertKind) {
        if let Some(until) = lock(&self.readers)
            .get_mut(inbox)
            .and_then(|reader| reader.until.get_mut(&kind))
        {
            *until = (*until).max(now_ms().saturating_add(POLL_LEASE_MS));
        }
    }

    /// Whether anyone waits for news of servers.
    fn servers_followed(&self) -> bool {
        let now = now_ms();
        lock(&self.readers).values().any(|reader| {
            [AlertKind::ServerDown, AlertKind::ServerUp]
                .iter()
                .any(|kind| reader.until.get(kind).is_some_and(|until| *until > now))
        })
    }

    /// Offer this inbox's alerts on its Code Mode results as well.
    fn offer_in_results(&self, inbox: &str, until: i64) {
        if let Some(reader) = lock(&self.readers).get_mut(inbox) {
            reader.in_results_until = until;
        }
    }

    async fn announce(&self, store: &NoticeStore, kind: AlertKind, about: About) {
        let now = now_ms();
        let alert = Arc::new(Alert {
            key: format!("alert:{}", ulid::Ulid::new()),
            kind,
            at: now,
            about,
        });
        let readers: Vec<_> = {
            let readers = lock(&self.readers);
            let mut recent = lock(&self.recent);
            recent.retain(|old| old.at > now - ALERT_TTL_MS);
            let run = |alert: &Alert| alert.kind == AlertKind::RunFinished;
            if recent.iter().filter(|old| run(old) == run(&alert)).count() >= MAX_RECENT
                && let Some(oldest) = recent.iter().position(|old| run(old) == run(&alert))
            {
                recent.remove(oldest);
            }
            recent.push_back(Arc::clone(&alert));
            readers
                .iter()
                .filter(|(_, reader)| reader.until.get(&kind).is_some_and(|until| *until > now))
                .map(|(inbox, reader)| {
                    let offered =
                        reader.in_results_until > now && AlertKind::FOR_INBOX.contains(&kind);
                    (inbox.clone(), Arc::clone(&reader.who), offered)
                })
                .collect()
        };
        for (inbox, who, offered) in readers {
            send(store, &inbox, who.as_ref(), &alert, offered).await;
        }
    }
}

/// Put `alert` into one inbox, cut down to what its reader may see. Best
/// effort: a full inbox or a failing store costs that reader this alert.
async fn send(
    store: &NoticeStore,
    inbox: &str,
    who: &dyn AlertReader,
    alert: &Alert,
    offered: bool,
) {
    let Some((message, data)) = worded(alert, who).await else {
        return;
    };
    let notice = PublishNotice {
        inbox_id: inbox.to_owned(),
        source: alert.kind.name().to_owned(),
        level: alert.kind.level(),
        message,
        dedupe_key: alert.key.clone(),
        ttl_seconds: ALERT_TTL_SECONDS,
    };
    let details = AlertDetails {
        data,
        at: alert.at,
        offered,
    };
    let mut pauses = PUBLISH_BACKOFF_MS.into_iter();
    loop {
        match store.publish_alert(notice.clone(), details.clone()).await {
            Ok(_) => return,
            Err(NoticeError::Busy | NoticeError::Deadline) => {
                if let Some(pause) = pauses.next() {
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                    continue;
                }
                tracing::warn!(
                    subsystem = "agent_events",
                    event = alert.kind.name(),
                    kind = NoticeError::Busy.kind(),
                    "an alert was not delivered to one inbox"
                );
                return;
            }
            Err(error) => {
                tracing::debug!(
                    subsystem = "agent_events",
                    event = alert.kind.name(),
                    kind = error.kind(),
                    "an alert was not delivered to one inbox"
                );
                return;
            }
        }
    }
}

/// The message and the data of `alert` for this reader, if any of it is theirs.
async fn worded(alert: &Alert, who: &dyn AlertReader) -> Option<(String, Value)> {
    let servers = match &alert.about {
        About::Run(run) => {
            return (who.actor() == Some(run.actor.as_str())).then(|| run_words(run));
        }
        About::Servers(servers) => servers,
    };
    let mut theirs: Vec<&AboutServer> = Vec::new();
    for about in servers {
        let concerns = about.subject.is_none() || about.subject.as_deref() == who.subject();
        if concerns
            && theirs.iter().all(|other| other.server != about.server)
            && who.sees(&about.server).await
        {
            theirs.push(about);
        }
    }
    if theirs.is_empty() {
        return None;
    }
    let names = listed(theirs.iter().map(|about| about.server.as_str()));
    let one = theirs.len() == 1;
    let message = match alert.kind {
        AlertKind::ServerDown if one && theirs[0].fields["reason"] == tracker::UNSTABLE => {
            format!("A server connected to Labby keeps dropping out: {names}.")
        }
        AlertKind::ServerDown if one && theirs[0].fields["reason"] == "auth_failed" => {
            format!("A server connected to Labby refuses Labby's credentials: {names}.")
        }
        AlertKind::ServerDown if one => format!("A server connected to Labby is down: {names}."),
        AlertKind::ServerDown => format!(
            "{} servers connected to Labby are down: {names}.",
            theirs.len()
        ),
        AlertKind::ServerUp if one => format!("A server connected to Labby is back: {names}."),
        AlertKind::ServerUp => format!(
            "{} servers connected to Labby are back: {names}.",
            theirs.len()
        ),
        AlertKind::SignInExpired | AlertKind::RunFinished => {
            format!("Sign-in expired: {names}. Sign in again in Labby to keep using it.")
        }
    };
    let list: Vec<Value> = theirs
        .iter()
        .take(MAX_LISTED)
        .map(|about| {
            let mut entry = about.fields.clone();
            entry["name"] = about.server.as_str().into();
            entry
        })
        .collect();
    Some((message, json!({"servers": list, "total": theirs.len()})))
}

/// Names for a message, as many as fit, then how many more there are.
fn listed<'a>(names: impl ExactSizeIterator<Item = &'a str>) -> String {
    let total = names.len();
    let mut text = String::new();
    for (shown, name) in names.enumerate() {
        let name: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
        if shown > 0 && text.len() + name.len() > MAX_NAMED_BYTES {
            text.push_str(&format!(" and {} more", total - shown));
            break;
        }
        if shown > 0 {
            text.push_str(", ");
        }
        text.push_str(&name);
    }
    text
}

fn run_words(run: &FinishedRun) -> (String, Value) {
    let seconds = run.elapsed.as_secs();
    let took = if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    };
    let mut message = match run.outcome {
        RunOutcome::Succeeded => format!("A Code Mode run finished after {took}."),
        RunOutcome::Failed => format!("A Code Mode run failed after {took}."),
        RunOutcome::Cancelled => format!("A Code Mode run was stopped after {took}."),
    };
    let mut data = json!({
        "outcome": run.outcome.as_str(),
        "elapsed_ms": u64::try_from(run.elapsed.as_millis()).unwrap_or(u64::MAX),
    });
    if let Some(id) = &run.execution_id {
        message.push_str(&format!(" Its execution ID is {id}."));
        data["execution_id"] = id.as_str().into();
    }
    (message, data)
}

impl super::AgentEvents {
    /// A poll or an open stream asks for `kind`. `resumed` says that the
    /// reader brought a cursor, and so had been reading before.
    pub(crate) async fn follow_alerts(
        &self,
        inbox: &str,
        kind: AlertKind,
        who: Arc<dyn AlertReader>,
        resumed: bool,
    ) {
        let until = now_ms().saturating_add(POLL_LEASE_MS);
        self.alerts
            .follow(&self.store, inbox, kind, who, until, resumed)
            .await;
    }

    /// A webhook asks for `kind` until its subscription ends.
    pub(super) async fn follow_alerts_until(
        &self,
        inbox: &str,
        kind: AlertKind,
        who: Arc<dyn AlertReader>,
        until: i64,
        refreshed: bool,
    ) {
        self.alerts
            .follow(&self.store, inbox, kind, who, until, refreshed)
            .await;
    }

    /// A registered Code Mode inbox hears about servers and sign-ins for a
    /// day, or until Labby restarts. Registering again renews it.
    pub(crate) async fn follow_alerts_in_inbox(&self, inbox: &str, who: Arc<dyn AlertReader>) {
        let until = now_ms().saturating_add(INBOX_LEASE_MS);
        for kind in AlertKind::FOR_INBOX {
            self.alerts
                .follow(&self.store, inbox, kind, Arc::clone(&who), until, false)
                .await;
        }
        self.alerts.offer_in_results(inbox, until);
    }

    pub(super) fn renew_alerts(&self, inbox: &str, kind: AlertKind) {
        self.alerts.renew(inbox, kind);
    }

    pub(super) async fn announce_servers(&self, kind: AlertKind, servers: Vec<AboutServer>) {
        if !servers.is_empty() {
            self.alerts
                .announce(&self.store, kind, About::Servers(servers))
                .await;
        }
    }

    /// Tell the person whose run it was, in whichever app they follow runs.
    pub(crate) async fn announce_run(&self, run: FinishedRun) {
        if run.elapsed >= LONG_RUN {
            self.alerts
                .announce(&self.store, AlertKind::RunFinished, About::Run(run))
                .await;
        }
    }
}

/// An RFC 3339 time for an alert's data.
fn when(ms: i64) -> Value {
    timestamp(ms).map_or(Value::Null, Value::String)
}

#[cfg(test)]
pub(crate) mod tests;
