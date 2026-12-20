use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use labby_auth::upstream::encryption::load_key;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::super::super::codemode_notices::{
    NoticeConsumer, NoticeLevel, NoticeProducer, NoticeRecipient, NoticeStore, PublishNotice,
};
use super::super::EventAuthorityDecision;
use super::super::types::{EventFilter, WebhookSecret};
use super::super::webhook::{DeliveryOutcome, WebhookAttempt, WebhookSender};
use super::*;

struct NoWebhooks;

impl WebhookSender for NoWebhooks {
    fn verify<'a>(
        &'a self,
        _: &'a url::Url,
        _: &'a str,
        _: &'a WebhookSecret,
    ) -> futures::future::BoxFuture<'a, Result<(), EventError>> {
        Box::pin(async { Ok(()) })
    }

    fn send(&self, _: WebhookAttempt) -> futures::future::BoxFuture<'_, DeliveryOutcome> {
        Box::pin(std::future::pending())
    }
}

#[derive(Default)]
struct Recorder {
    sent: Mutex<Vec<(&'static str, Value)>>,
    wake: tokio::sync::Notify,
}

impl EventSink for Recorder {
    async fn send(&self, method: &'static str, params: Value) -> bool {
        self.sent.lock().unwrap().push((method, params));
        self.wake.notify_waiters();
        true
    }
}

impl Recorder {
    fn methods(&self) -> Vec<&'static str> {
        self.sent.lock().unwrap().iter().map(|(m, _)| *m).collect()
    }

    async fn wait_for(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let wake = self.wake.notified();
                if self.sent.lock().unwrap().len() >= count {
                    return;
                }
                wake.await;
            }
        })
        .await
        .expect("stream notifications");
    }
}

fn recipient(actor: &str) -> NoticeRecipient {
    NoticeRecipient {
        actor: Some(actor.into()),
        route: "root".into(),
        consumer: NoticeConsumer::Client {
            id: "client".into(),
            conversation: None,
        },
    }
}

fn events(store: &NoticeStore) -> Arc<AgentEvents> {
    Arc::new(AgentEvents::new(
        store.clone(),
        load_key(&STANDARD.encode([b't'; 32])).unwrap(),
        Arc::new(NoWebhooks),
    ))
}

async fn publish(store: &NoticeStore, inbox: &str, source: &str, key: &str) -> String {
    store
        .publish(
            NoticeProducer {
                actor: "fixture".into(),
                admin: true,
            },
            PublishNotice {
                inbox_id: inbox.into(),
                source: source.into(),
                level: NoticeLevel::Info,
                message: "CI ready.".into(),
                dedupe_key: key.into(),
                ttl_seconds: 3600,
            },
        )
        .await
        .unwrap()
        .id
}

fn request(cursor: Option<String>) -> ReplayRequest {
    ReplayRequest {
        cursor,
        max_age_ms: None,
        max_events: super::super::replay::MAX_EVENTS,
        filter: EventFilter::default(),
    }
}

#[tokio::test]
async fn poll_starts_now_then_replays_from_the_returned_cursor() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let who = recipient("poller");
    let inbox = events.inbox_for(&who, None, false).await.unwrap();
    publish(&store, &inbox, "ci", "before").await;
    let first = events.poll(inbox.clone(), request(None)).await.unwrap();
    assert_eq!(first["resultType"], "complete");
    assert_eq!(first["events"], json!([]));
    assert_eq!(first["truncated"], false);
    let id = publish(&store, &inbox, "ci", "after").await;
    let cursor = first["cursor"].as_str().map(str::to_owned);
    let second = events.poll(inbox.clone(), request(cursor)).await.unwrap();
    assert_eq!(second["events"][0]["eventId"], id, "{second}");
    assert_eq!(second["events"][0]["cursor"], second["cursor"]);
    assert_eq!(second["hasMore"], false);
    // Polling is a read-only view: the same cursor replays the same event.
    let again = events
        .poll(inbox, request(first["cursor"].as_str().map(str::to_owned)))
        .await
        .unwrap();
    assert_eq!(again["events"], second["events"]);
}

#[tokio::test]
async fn stream_replays_backlog_pushes_live_events_and_stops_on_cancel() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let who = recipient("streamer");
    let inbox = events.inbox_for(&who, None, false).await.unwrap();
    let start = events.poll(inbox.clone(), request(None)).await.unwrap();
    let backlog = publish(&store, &inbox, "ci", "backlog").await;
    let sink = Arc::new(Recorder::default());
    let cancel = CancellationToken::new();
    let task = {
        let (events, sink, cancel, inbox) =
            (events.clone(), sink.clone(), cancel.clone(), inbox.clone());
        let cursor = start["cursor"].as_str().map(str::to_owned);
        tokio::spawn(async move {
            events
                .stream(
                    "streamer",
                    inbox,
                    Arc::new(super::super::EventAuthority::StaticBearer),
                    request(cursor),
                    5_000,
                    sink.as_ref(),
                    cancel,
                )
                .await
        })
    };
    sink.wait_for(2).await;
    let live = publish(&store, &inbox, "ci", "live").await;
    sink.wait_for(3).await;
    cancel.cancel();
    assert_eq!(task.await.unwrap(), Ok(StreamEnd::Cancelled));
    let sent = sink.sent.lock().unwrap().clone();
    assert_eq!(sink.methods(), [ACTIVE, EVENT, EVENT]);
    assert_eq!(sent[0].1["cursor"], start["cursor"]);
    assert_eq!(sent[0].1["truncated"], false);
    assert_eq!(sent[0].1["heartbeatMs"], 5_000);
    assert_eq!(sent[1].1["eventId"], backlog);
    assert_eq!(sent[2].1["eventId"], live);
}

#[tokio::test]
async fn quiet_stream_heartbeats_with_the_current_cursor() {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let inbox = events
        .inbox_for(&recipient("quiet"), None, false)
        .await
        .unwrap();
    let sink = Arc::new(Recorder::default());
    let cancel = CancellationToken::new();
    let task = {
        let (events, sink, cancel, inbox) =
            (events.clone(), sink.clone(), cancel.clone(), inbox.clone());
        tokio::spawn(async move {
            events
                .stream(
                    "quiet",
                    inbox,
                    Arc::new(super::super::EventAuthority::StaticBearer),
                    request(None),
                    200,
                    sink.as_ref(),
                    cancel,
                )
                .await
        })
    };
    sink.wait_for(2).await;
    cancel.cancel();
    task.await.unwrap().unwrap();
    let sent = sink.sent.lock().unwrap().clone();
    assert_eq!(sent[1].0, HEARTBEAT);
    assert_eq!(sent[1].1["cursor"], sent[0].1["cursor"]);
}

#[tokio::test]
async fn streams_are_capped_per_recipient() {
    let slots = StreamSlots::default();
    let held: Vec<_> = (0..MAX_STREAMS_PER_RECIPIENT)
        .map(|_| slots.acquire("one").unwrap())
        .collect();
    assert!(matches!(
        slots.acquire("one"),
        Err(EventError::Exhausted("streams"))
    ));
    assert!(slots.acquire("two").is_ok());
    drop(held);
    assert!(slots.acquire("one").is_ok());
}

#[tokio::test]
async fn a_publish_wakes_only_the_streams_of_its_inbox() {
    use futures::FutureExt as _;
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let first = events
        .inbox_for(&recipient("a"), None, false)
        .await
        .unwrap();
    let second = events
        .inbox_for(&recipient("b"), None, false)
        .await
        .unwrap();
    let first_signal = store.inbox_signal(&first);
    let second_signal = store.inbox_signal(&second);
    let mut first_woken = std::pin::pin!(first_signal.notified());
    first_woken.as_mut().enable();
    let mut second_woken = std::pin::pin!(second_signal.notified());
    second_woken.as_mut().enable();
    // `publish` returns after its commit has signalled, so no wait is needed.
    publish(&store, &first, "ci", "one").await;
    assert!(first_woken.as_mut().now_or_never().is_some());
    assert!(
        second_woken.as_mut().now_or_never().is_none(),
        "a stream on another inbox has nothing to read"
    );
}

/// Answers each authority check from a script, then `Current`.
struct ScriptedAuthority {
    script: Mutex<std::collections::VecDeque<EventAuthorityDecision>>,
    checks: std::sync::atomic::AtomicUsize,
}

impl ScriptedAuthority {
    fn new(script: impl IntoIterator<Item = EventAuthorityDecision>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into_iter().collect()),
            checks: std::sync::atomic::AtomicUsize::new(0),
        })
    }
}

impl EventAuthorizer for ScriptedAuthority {
    fn check(&self) -> futures::future::BoxFuture<'_, EventAuthorityDecision> {
        self.checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let decision = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(EventAuthorityDecision::Current);
        Box::pin(async move { decision })
    }
}

/// Run a stream with a fast heartbeat until it ends on its own.
async fn stream_until_it_ends(authority: Arc<ScriptedAuthority>) -> (StreamEnd, Arc<Recorder>) {
    let store = NoticeStore::memory().unwrap();
    let events = events(&store);
    let inbox = events
        .inbox_for(&recipient("lapsing"), None, false)
        .await
        .unwrap();
    let sink = Arc::new(Recorder::default());
    let end = tokio::time::timeout(
        Duration::from_secs(10),
        events.stream(
            "lapsing",
            inbox,
            authority,
            request(None),
            20,
            sink.as_ref(),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("the stream ends once authority lapses")
    .unwrap();
    (end, sink)
}

#[tokio::test]
async fn stream_terminates_when_the_caller_is_revoked() {
    use EventAuthorityDecision::{Current, Revoked};
    let authority = ScriptedAuthority::new([Current, Revoked]);
    let (end, sink) = stream_until_it_ends(Arc::clone(&authority)).await;
    assert_eq!(end, StreamEnd::Terminated);
    assert_eq!(sink.methods().last(), Some(&TERMINATED));
    assert_eq!(
        authority.checks.load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

#[tokio::test]
async fn stream_terminates_after_consecutive_inconclusive_checks_only() {
    use EventAuthorityDecision::{Current, RefreshRequired, Revoked};
    // Three misses in a row end the stream.
    let authority = ScriptedAuthority::new([RefreshRequired; 3]);
    let (end, sink) = stream_until_it_ends(Arc::clone(&authority)).await;
    assert_eq!(end, StreamEnd::Terminated);
    assert_eq!(sink.methods().last(), Some(&TERMINATED));
    assert_eq!(
        authority.checks.load(std::sync::atomic::Ordering::SeqCst),
        super::super::authority::MAX_AUTHORITY_MISSES as usize
    );
    // A conclusive check resets the count, so two misses either side of it
    // keep the stream open until the revocation.
    let authority = ScriptedAuthority::new([
        RefreshRequired,
        RefreshRequired,
        Current,
        RefreshRequired,
        RefreshRequired,
        Revoked,
    ]);
    let (end, _) = stream_until_it_ends(Arc::clone(&authority)).await;
    assert_eq!(end, StreamEnd::Terminated);
    assert_eq!(
        authority.checks.load(std::sync::atomic::Ordering::SeqCst),
        6
    );
}
