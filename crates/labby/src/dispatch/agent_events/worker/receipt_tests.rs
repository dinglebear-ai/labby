use super::*;
use crate::dispatch::agent_events::tests::{input, owner};
use crate::dispatch::codemode_notices::{NoticeProducer, NoticeStore};

const OWNER_KEYS: &str = r#"["test-process"]"#;

async fn fixture() -> (NoticeStore, i64) {
    let store = NoticeStore::memory().unwrap();
    let who = owner("receipt-fixture");
    let inbox = store.register(who.recipient.clone()).await.unwrap().id;
    let now = now_ms();
    let mut spec = input("ci", 1);
    spec.expires = now + 3_600_000;
    store
        .activate_event_subscription(who, spec, now)
        .await
        .unwrap();
    store
        .publish(
            NoticeProducer {
                actor: "fixture".into(),
                admin: true,
            },
            PublishNotice {
                inbox_id: inbox,
                source: "ci".into(),
                level: NoticeLevel::Info,
                message: "fixture".into(),
                dedupe_key: "delivery-proof".into(),
                ttl_seconds: 60,
            },
        )
        .await
        .unwrap();
    (store, now_ms())
}

fn proof(db: &Connection) -> Result<(bool, bool, i64), NoticeError> {
    Ok(db.query_row(
        "SELECT legacy_unknown,escaped_unknown,(SELECT count(*) FROM agent_event_attempt_receipts)
         FROM agent_event_delivery_proof WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

#[tokio::test]
async fn unoffered_release_and_exact_receiver_ack_settle_only_their_attempts() {
    let (store, now) = fixture().await;
    store
        .run_event_settled(move |db| {
            let first = claim_next(db, OWNER_KEYS, now)?.unwrap();
            assert_eq!(proof(db)?, (false, false, 1));
            let canceled = CancellationToken::new();
            canceled.cancel();
            assert!(!mark_offered(db, &first, now, &canceled)?);
            finish(db, &first, Finish::Release, now)?;
            assert_eq!(proof(db)?, (false, false, 0));
            let second = claim_next(db, OWNER_KEYS, now)?.unwrap();
            assert_ne!(first.token, second.token);
            assert!(begin(db, &second, now)?);
            assert!(mark_offered(db, &second, now, &CancellationToken::new())?);
            finish(db, &second, Finish::Outcome(DeliveryOutcome::Received), now)?;
            assert_eq!(proof(db)?, (false, false, 0));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn offered_non_ack_survives_successful_retry_and_ordinary_gc() {
    let (store, now) = fixture().await;
    store
        .run_event_settled(move |db| {
            let first = claim_next(db, OWNER_KEYS, now)?.unwrap();
            assert!(begin(db, &first, now)?);
            assert!(mark_offered(db, &first, now, &CancellationToken::new())?);
            finish(
                db,
                &first,
                Finish::Outcome(DeliveryOutcome::Retry { after_ms: 0 }),
                now,
            )?;
            assert_eq!(proof(db)?, (false, true, 0));
            let later = now + retry_delay(&first);
            let second = claim_next(db, OWNER_KEYS, later)?.unwrap();
            assert!(begin(db, &second, later)?);
            assert!(mark_offered(db, &second, later, &CancellationToken::new())?);
            finish(
                db,
                &second,
                Finish::Outcome(DeliveryOutcome::Received),
                later,
            )?;
            prune(db, now + 4_000_000)?;
            assert_eq!(proof(db)?, (false, true, 0));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn expired_offered_claim_folds_unknown_before_replacement() {
    let (store, now) = fixture().await;
    store
        .run_event_settled(move |db| {
            let first = claim_next(db, OWNER_KEYS, now)?.unwrap();
            assert!(begin(db, &first, now)?);
            assert!(mark_offered(db, &first, now, &CancellationToken::new())?);
            let later = now + LEASE_MS;
            let second = claim_next(db, OWNER_KEYS, later)?.unwrap();
            assert_ne!(first.token, second.token);
            assert_eq!(proof(db)?, (false, true, 1));
            assert!(begin(db, &second, later)?);
            assert!(mark_offered(db, &second, later, &CancellationToken::new())?);
            // A late receipt for the expired claim must not acknowledge the
            // current claim or clear an already recorded unknown outcome.
            finish(
                db,
                &first,
                Finish::Outcome(DeliveryOutcome::Received),
                later,
            )?;
            assert_eq!(proof(db)?, (false, true, 1));
            finish(db, &second, Finish::Release, later)?;
            assert_eq!(proof(db)?, (false, true, 0));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn absent_exact_receipt_never_commits_offer_witness() {
    let (store, now) = fixture().await;
    store
        .run_event_settled(move |db| {
            let claim = claim_next(db, OWNER_KEYS, now)?.unwrap();
            assert!(begin(db, &claim, now)?);
            db.execute(
                "DELETE FROM agent_event_attempt_receipts WHERE claim_token=?1",
                [&claim.token],
            )?;
            assert!(!mark_offered(db, &claim, now, &CancellationToken::new())?);
            assert!(!db.query_row(
                "SELECT webhook_offered FROM agent_notices WHERE id=?1",
                [&claim.notice],
                |row| row.get::<_, bool>(0),
            )?);
            assert_eq!(proof(db)?, (false, false, 0));
            Ok(())
        })
        .await
        .unwrap();
}
