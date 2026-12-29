use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use labby_auth::upstream::encryption::load_key;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Notify;

use crate::dispatch::agent_events::{
    EventAuthority, EventError, EventsSubscribeParams, tests::owner, types::WebhookSecret,
    webhook::WebhookSender,
};
use crate::dispatch::codemode_notices::{NoticeProducer, NoticeStore};

#[derive(Default)]
struct ProbeSender {
    started: Notify,
}

impl WebhookSender for ProbeSender {
    fn verify<'a>(
        &'a self,
        _: &'a url::Url,
        _: &'a str,
        _: &'a WebhookSecret,
    ) -> futures::future::BoxFuture<'a, Result<(), EventError>> {
        Box::pin(async { Ok(()) })
    }

    fn send(&self, _: WebhookAttempt) -> futures::future::BoxFuture<'_, DeliveryOutcome> {
        Box::pin(async move {
            self.started.notify_one();
            std::future::pending().await
        })
    }
}

struct LocalLease {
    active: Arc<AtomicUsize>,
    dropped: Arc<Notify>,
}

impl RuntimeDrainLease for LocalLease {}

impl Drop for LocalLease {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
        self.dropped.notify_one();
    }
}

#[derive(Default)]
struct Admission {
    open: AtomicBool,
    attempted: Notify,
    active: Arc<AtomicUsize>,
    dropped: Arc<Notify>,
}

impl RuntimeDrainSource for Admission {
    fn enter(&self) -> Option<DeliveryLease> {
        self.attempted.notify_one();
        if !self.open.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(LocalLease {
            active: self.active.clone(),
            dropped: self.dropped.clone(),
        }))
    }

    fn mark_accounted(&self) -> bool {
        false
    }

    fn mark_unknown(&self) {}
}

fn fixture() -> (Arc<AgentEvents>, NoticeStore, Arc<ProbeSender>) {
    let store = NoticeStore::memory().unwrap();
    let sender = Arc::new(ProbeSender::default());
    let events = Arc::new(AgentEvents::new(
        store.clone(),
        load_key(&STANDARD.encode([b't'; 32])).unwrap(),
        sender.clone(),
    ));
    (events, store, sender)
}

#[tokio::test]
async fn delivery_claim_waits_for_admission_and_join_settles_the_claim() {
    let (events, store, sender) = fixture();
    let recipient = owner("rolling-worker-fixture").recipient;
    let params: EventsSubscribeParams = serde_json::from_value(serde_json::json!({
        "name": crate::dispatch::agent_events::types::EVENT_NAME,
        "arguments": {"source": "ci"},
        "delivery": {
            "mode": "webhook",
            "url": "https://example.com/fixture",
            "secret": format!("whsec_{}", STANDARD.encode([b'a'; 32]))
        }
    }))
    .unwrap();
    let subscribed = events
        .subscribe(
            recipient.clone(),
            Arc::new(EventAuthority::StaticBearer),
            params,
            None,
        )
        .await
        .unwrap();
    store
        .publish(
            NoticeProducer {
                actor: "fixture".into(),
                admin: true,
            },
            PublishNotice {
                inbox_id: subscribed["_meta"]["ai.dinglebear.labby/inboxId"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                source: "ci".into(),
                level: NoticeLevel::Info,
                message: "Synthetic delivery".into(),
                dedupe_key: "rolling-admission".into(),
                ttl_seconds: 60,
            },
        )
        .await
        .unwrap();

    let source = Arc::new(Admission::default());
    let drain: Arc<dyn RuntimeDrainSource> = source.clone();
    assert!(!store.bind_event_receipts(drain.clone()).await.unwrap().open);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(events.clone().run_with_drain(cancel.clone(), Some(drain)));
    tokio::time::timeout(Duration::from_secs(3), source.attempted.notified())
        .await
        .unwrap();
    assert!(!store.event_receipt_snapshot().await.unwrap().open);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);

    source.open.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), sender.started.notified())
        .await
        .unwrap();
    assert!(source.active.load(Ordering::SeqCst) >= 1);
    let has_claim = store
        .run_event_settled(|db| {
            Ok(db.query_row(
                "SELECT claim_token IS NOT NULL FROM agent_event_deliveries",
                [],
                |row| row.get::<_, bool>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(has_claim);

    // Stop admitting new claims. Existing owned delivery sees cancellation,
    // releases its durable claim and exits through the existing join.
    source.open.store(false, Ordering::SeqCst);
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    let settled = store.event_receipt_snapshot().await.unwrap();
    assert!(!settled.open);
    // Reopen only for the ordinary claim-table read; the closed census above
    // uses the dedicated read-only permit path.
    source.open.store(true, Ordering::SeqCst);
    let still_claimed = store
        .run_event_settled(|db| {
            Ok(db.query_row(
                "SELECT claim_token IS NOT NULL FROM agent_event_deliveries",
                [],
                |row| row.get::<_, bool>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(!still_claimed);
}

#[tokio::test]
async fn cancelled_delivery_store_waiter_retains_lease_until_blocking_work_exits() {
    let (events, _store, _sender) = fixture();
    let source = Arc::new(Admission::default());
    source.open.store(true, Ordering::SeqCst);
    let lease = source.enter().unwrap();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    let waiter = tokio::spawn(async move {
        events
            .run_delivery_store(Some(&lease), move |_| {
                entered.send(()).unwrap();
                held.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), started)
        .await
        .unwrap()
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), source.dropped.notified())
        .await
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}
