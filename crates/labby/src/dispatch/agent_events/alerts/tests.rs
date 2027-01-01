use std::sync::Mutex as StdMutex;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use labby_auth::upstream::encryption::load_key;

use super::super::super::codemode_notices::{NoticeConsumer, NoticeProducer, NoticeRecipient};
use super::super::types::{
    EventFilter, EventKind, EventsListParams, EventsPollParams, WebhookSecret,
};
use super::super::webhook::{DeliveryOutcome, WebhookAttempt, WebhookSender};
use super::super::{AgentEvents, DELIVERY_MODES, EventError};
use super::*;

struct NoWebhooks;

impl WebhookSender for NoWebhooks {
    fn verify<'a>(
        &'a self,
        _: &'a url::Url,
        _: &'a str,
        _: &'a WebhookSecret,
    ) -> BoxFuture<'a, Result<(), EventError>> {
        Box::pin(async { Ok(()) })
    }

    fn send(&self, _: WebhookAttempt) -> BoxFuture<'_, DeliveryOutcome> {
        Box::pin(std::future::pending())
    }
}

/// A reader named `name`, who sees `servers`.
pub(super) struct Person {
    pub name: &'static str,
    pub servers: StdMutex<Vec<&'static str>>,
}

impl Person {
    pub fn new(name: &'static str, servers: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            name,
            servers: StdMutex::new(servers.to_vec()),
        })
    }
}

impl AlertReader for Person {
    fn sees<'a>(&'a self, server: &'a str) -> BoxFuture<'a, bool> {
        let sees = self.servers.lock().unwrap().contains(&server);
        Box::pin(async move { sees })
    }

    fn subject(&self) -> Option<&str> {
        Some(self.name)
    }

    fn actor(&self) -> Option<&str> {
        Some(self.name)
    }
}

pub(super) fn events(store: &NoticeStore) -> Arc<AgentEvents> {
    Arc::new(AgentEvents::new(
        store.clone(),
        load_key(&STANDARD.encode([b't'; 32])).unwrap(),
        Arc::new(NoWebhooks),
    ))
}

fn producer() -> NoticeProducer {
    NoticeProducer {
        actor: "ci".into(),
        admin: true,
    }
}

fn notice(inbox: &str, source: &str, key: &str) -> PublishNotice {
    PublishNotice {
        inbox_id: inbox.into(),
        source: source.into(),
        level: NoticeLevel::Info,
        message: "github is down".into(),
        dedupe_key: key.into(),
        ttl_seconds: 60,
    }
}

fn recipient(name: &str) -> NoticeRecipient {
    NoticeRecipient {
        actor: Some(name.into()),
        route: "root".into(),
        consumer: NoticeConsumer::Client {
            id: name.into(),
            conversation: None,
        },
    }
}

pub(super) async fn inbox(events: &AgentEvents, name: &str) -> String {
    events
        .inbox_for(&recipient(name), None, false)
        .await
        .unwrap()
}

/// Poll as the MCP handler does: follow the type, then read.
pub(super) async fn poll(
    events: &AgentEvents,
    inbox: &str,
    who: &Arc<Person>,
    name: &str,
    cursor: Option<&Value>,
) -> (Vec<Value>, Value) {
    let params: EventsPollParams = serde_json::from_value(json!({
        "name": name, "arguments": {}, "cursor": cursor.cloned().unwrap_or_default(),
    }))
    .unwrap();
    let request = params.validate().unwrap();
    if let (EventKind::Alert(kind), resumed) = request.wants() {
        let who: Arc<dyn AlertReader> = who.clone();
        events.follow_alerts(inbox, kind, who, resumed).await;
    }
    let page = events.poll(inbox.to_owned(), request).await.unwrap();
    (
        page["events"].as_array().unwrap().clone(),
        page["cursor"].clone(),
    )
}

fn about(server: &str, subject: Option<&str>) -> AboutServer {
    AboutServer {
        server: server.into(),
        subject: subject.map(str::to_owned),
        fields: json!({"reason": "timeout", "since": when(0)}),
    }
}

const DOWN: &str = "labby.server.down";

#[tokio::test]
async fn an_alert_reaches_who_asked_and_names_only_what_they_may_see() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let (ana, ben) = (
        Person::new("ana", &["github", "mail"]),
        Person::new("ben", &["mail"]),
    );
    let cyd = Person::new("cyd", &["github"]);
    let (for_ana, for_ben, for_cyd) = (
        inbox(&events, "ana").await,
        inbox(&events, "ben").await,
        inbox(&events, "cyd").await,
    );
    let (_, ana_from) = poll(&events, &for_ana, &ana, DOWN, None).await;
    let (_, ben_from) = poll(&events, &for_ben, &ben, DOWN, None).await;
    // Cyd only reads notices, so gets no alert.
    let (_, cyd_from) = poll(&events, &for_cyd, &cyd, "labby.notification.created", None).await;

    events
        .announce_servers(
            AlertKind::ServerDown,
            vec![about("github", None), about("mail", None)],
        )
        .await;

    let (got, _) = poll(&events, &for_ana, &ana, DOWN, Some(&ana_from)).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["name"], DOWN);
    assert_eq!(
        got[0]["data"],
        json!({
            "message": "2 servers connected to Labby are down: github, mail.",
            "total": 2,
            "servers": [
                {"name": "github", "reason": "timeout", "since": when(0)},
                {"name": "mail", "reason": "timeout", "since": when(0)},
            ],
        })
    );
    let (got, _) = poll(&events, &for_ben, &ben, DOWN, Some(&ben_from)).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["data"]["total"], 1);
    assert!(!got[0].to_string().contains("github"), "{got:?}");
    for name in ["labby.notification.created", DOWN] {
        let (got, _) = poll(&events, &for_cyd, &cyd, name, Some(&cyd_from)).await;
        let expected = usize::from(name == DOWN);
        // Asking for the type later does deliver what was missed, since the
        // cursor says that this reader was there before.
        assert_eq!(got.len(), expected, "{name}: {got:?}");
    }
}

#[tokio::test]
async fn one_persons_connection_or_sign_in_is_told_to_them_alone() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let (ana, ben) = (
        Person::new("ana", &["github"]),
        Person::new("ben", &["github"]),
    );
    let (for_ana, for_ben) = (inbox(&events, "ana").await, inbox(&events, "ben").await);
    let name = AlertKind::SignInExpired.name();
    let (_, ana_from) = poll(&events, &for_ana, &ana, name, None).await;
    let (_, ben_from) = poll(&events, &for_ben, &ben, name, None).await;
    let mut expired = about("github", Some("ana"));
    expired.fields = json!({});
    events
        .announce_servers(AlertKind::SignInExpired, vec![expired])
        .await;
    let (got, _) = poll(&events, &for_ana, &ana, name, Some(&ana_from)).await;
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0]["data"],
        json!({
            "message": "Sign-in expired: github. Sign in again in Labby to keep using it.",
            "servers": [{"name": "github"}], "total": 1,
        })
    );
    assert_eq!(
        poll(&events, &for_ben, &ben, name, Some(&ben_from))
            .await
            .0
            .len(),
        0
    );
}

#[tokio::test]
async fn a_reader_who_lost_sight_of_a_server_is_not_told() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let ana = Person::new("ana", &["github"]);
    let for_ana = inbox(&events, "ana").await;
    let (_, from) = poll(&events, &for_ana, &ana, DOWN, None).await;
    ana.servers.lock().unwrap().clear();
    events
        .announce_servers(AlertKind::ServerDown, vec![about("github", None)])
        .await;
    assert_eq!(
        poll(&events, &for_ana, &ana, DOWN, Some(&from))
            .await
            .0
            .len(),
        0
    );
}

#[tokio::test]
async fn a_reader_that_returns_after_a_restart_gets_what_it_missed_once() {
    let store = NoticeStore::memory().unwrap();
    let before = events(&store);
    let ana = Person::new("ana", &["github"]);
    let for_ana = inbox(&before, "ana").await;
    let (_, from) = poll(&before, &for_ana, &ana, DOWN, None).await;
    // The same store under a new process, which knows no readers yet.
    let after = events(&store);
    after
        .announce_servers(AlertKind::ServerDown, vec![about("github", None)])
        .await;
    let (got, next) = poll(&after, &for_ana, &ana, DOWN, Some(&from)).await;
    assert_eq!(got.len(), 1);
    let (got, _) = poll(&after, &for_ana, &ana, DOWN, Some(&next)).await;
    assert_eq!(got.len(), 0);
    // A reader without a cursor starts from now.
    let ben = Person::new("ben", &["github"]);
    let for_ben = inbox(&after, "ben").await;
    let (got, next) = poll(&after, &for_ben, &ben, DOWN, None).await;
    assert_eq!(got.len(), 0);
    assert_eq!(
        poll(&after, &for_ben, &ben, DOWN, Some(&next))
            .await
            .0
            .len(),
        0
    );
}

#[tokio::test]
async fn only_long_runs_are_told_and_only_to_their_owner() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let (ana, ben) = (Person::new("ana", &[]), Person::new("ben", &[]));
    let (for_ana, for_ben) = (inbox(&events, "ana").await, inbox(&events, "ben").await);
    let name = AlertKind::RunFinished.name();
    let (_, ana_from) = poll(&events, &for_ana, &ana, name, None).await;
    let (_, ben_from) = poll(&events, &for_ben, &ben, name, None).await;
    let run = |seconds, outcome| FinishedRun {
        actor: "ana".into(),
        outcome,
        elapsed: Duration::from_secs(seconds),
        execution_id: Some("exec_1".into()),
    };
    events.announce_run(run(29, RunOutcome::Succeeded)).await;
    events.announce_run(run(30, RunOutcome::Succeeded)).await;
    events.announce_run(run(125, RunOutcome::Failed)).await;
    let (got, _) = poll(&events, &for_ana, &ana, name, Some(&ana_from)).await;
    let data: Vec<_> = got.iter().map(|event| event["data"].clone()).collect();
    assert_eq!(
        data,
        [
            json!({"message": "A Code Mode run finished after 30 s. Its execution ID is exec_1.",
                "outcome": "succeeded", "elapsed_ms": 30_000, "execution_id": "exec_1"}),
            json!({"message": "A Code Mode run failed after 2 min 5 s. Its execution ID is exec_1.",
                "outcome": "failed", "elapsed_ms": 125_000, "execution_id": "exec_1"}),
        ]
    );
    assert_eq!(
        poll(&events, &for_ben, &ben, name, Some(&ben_from))
            .await
            .0
            .len(),
        0
    );
}

#[tokio::test]
async fn an_alert_that_comes_late_says_when_it_happened_and_an_old_one_does_not_come() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let ana = Person::new("ana", &["github"]);
    let for_ana = inbox(&events, "ana").await;
    let cursor = poll(&events, &for_ana, &ana, "labby.notification.created", None)
        .await
        .1;
    for _ in 0..2 {
        events
            .announce_servers(AlertKind::ServerDown, vec![about("github", None)])
            .await;
    }
    let hour = 60 * 60 * 1_000;
    let now = now_ms();
    for (alert, hours) in lock(&events.alerts.recent).iter_mut().zip([7, 5]) {
        Arc::get_mut(alert).unwrap().at = now - hours * hour;
    }
    let (got, _) = poll(&events, &for_ana, &ana, DOWN, Some(&cursor)).await;
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["timestamp"], when(now - 5 * hour));
}

#[tokio::test]
async fn only_an_agent_that_registered_finds_alerts_in_its_results() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let ana = Person::new("ana", &["github"]);
    let for_ana = inbox(&events, "ana").await;
    poll(&events, &for_ana, &ana, DOWN, None).await;
    let offered = async || {
        store
            .deliver_for_recipients(recipient("ana"), None, |batch| {
                Some(batch.notifications.len() + batch.notifications_remaining)
            })
            .await
            .unwrap()
    };
    let down = async || {
        events
            .announce_servers(AlertKind::ServerDown, vec![about("github", None)])
            .await;
    };
    down().await;
    assert_eq!(offered().await, None);
    events.follow_alerts_in_inbox(&for_ana, ana.clone()).await;
    down().await;
    assert_eq!(offered().await, Some(1));
    // One that was offered does not come back, though nobody acknowledged it.
    down().await;
    assert_eq!(offered().await, Some(1));
}

#[tokio::test]
async fn unread_alerts_do_not_fill_an_inbox() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let ana = Person::new("ana", &["github"]);
    let for_ana = inbox(&events, "ana").await;
    let (_, from) = poll(&events, &for_ana, &ana, DOWN, None).await;
    for _ in 0..40 {
        events
            .announce_servers(AlertKind::ServerDown, vec![about("github", None)])
            .await;
    }
    // Older ones no longer count as unread, but a cursor still finds many.
    let (got, _) = poll(&events, &for_ana, &ana, DOWN, Some(&from)).await;
    assert_eq!(got.len(), 32);
    let db = store.clone();
    let unread: i64 = db
        .run(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM agent_notices WHERE acknowledged=0",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(unread <= 8, "{unread}");
    // Other producers still have all the room there is.
    for number in 0..32 {
        store
            .publish(producer(), notice(&for_ana, "ci", &format!("ci-{number}")))
            .await
            .unwrap();
    }
    events
        .announce_servers(AlertKind::ServerDown, vec![about("github", None)])
        .await;
    let (got, _) = poll(&events, &for_ana, &ana, DOWN, Some(&from)).await;
    assert_eq!(got.len(), 32);
}

#[tokio::test]
async fn nobody_else_can_publish_under_an_alerts_name() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let for_ana = inbox(&events, "ana").await;
    for kind in AlertKind::ALL {
        let refused = store
            .publish(producer(), notice(&for_ana, kind.name(), kind.name()))
            .await;
        assert!(matches!(refused, Err(NoticeError::Invalid)), "{refused:?}");
        let filter = EventFilter {
            source: Some(kind.name().into()),
            ..EventFilter::default()
        };
        assert!(filter.validate().is_err());
    }
}

#[test]
fn every_type_is_listed_after_the_first_and_its_data_fits_its_schema() {
    let params: EventsListParams = serde_json::from_value(json!({})).unwrap();
    let list = params.list(false, &DELIVERY_MODES).unwrap();
    let names: Vec<_> = list["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "labby.notification.created",
            "labby.server.down",
            "labby.server.up",
            "labby.sign_in.expired",
            "labby.run.finished",
        ]
    );
}

#[test]
fn alerts_take_no_arguments_and_unknown_types_are_refused() {
    let parse = |body: Value| {
        serde_json::from_value::<EventsPollParams>(body)
            .unwrap()
            .validate()
            .map(|_| ())
    };
    assert!(parse(json!({"name": DOWN, "arguments": {}, "cursor": null})).is_ok());
    assert!(parse(json!({"name": DOWN, "arguments": {"source": "ci"}, "cursor": null})).is_err());
    assert!(parse(json!({"name": "labby.server.gone", "arguments": {}, "cursor": null})).is_err());
}

#[test]
fn a_long_list_is_cut_short_in_the_message() {
    let names: Vec<String> = (0..100).map(|n| format!("server-number-{n}")).collect();
    let text = listed(names.iter().map(String::as_str));
    assert!(text.len() < 240, "{text}");
    assert!(text.ends_with(" more"), "{text}");
    assert_eq!(listed(["a\nb", "c"].into_iter()), "ab, c");
}

/// For tests of what announces runs.
pub(crate) struct RunReader {
    events: Arc<AgentEvents>,
    inbox: String,
    who: Arc<Person>,
    from: Value,
}

pub(crate) async fn following_runs(name: &'static str) -> (Arc<AgentEvents>, RunReader) {
    let events = events(&NoticeStore::memory().unwrap());
    let who = Person::new(name, &[]);
    let inbox = inbox(&events, name).await;
    let kind = AlertKind::RunFinished.name();
    let (_, from) = poll(&events, &inbox, &who, kind, None).await;
    let reader = RunReader {
        events: Arc::clone(&events),
        inbox,
        who,
        from,
    };
    (events, reader)
}

impl RunReader {
    /// Every run told of so far, once there are `count`.
    pub(crate) async fn wait_for(&self, count: usize) -> Vec<Value> {
        let kind = AlertKind::RunFinished.name();
        for _ in 0..500 {
            let (got, _) = poll(&self.events, &self.inbox, &self.who, kind, Some(&self.from)).await;
            if got.len() >= count {
                return got;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no alert about the run");
    }
}
