use super::super::codemode_notices::{NoticeConsumer, NoticeError, NoticeRecipient, NoticeStore};
use super::subscriptions::activate;
use super::*;
use rusqlite::Connection;

pub(super) fn owner(actor: &str) -> EventOwnerBinding {
    EventOwnerBinding {
        recipient: NoticeRecipient {
            actor: Some(actor.into()),
            route: "root".into(),
            consumer: NoticeConsumer::Client {
                id: "client".into(),
                conversation: None,
            },
        },
        authority_key: "test-process".into(),
    }
}

pub(super) fn input(source: &str, endpoint: usize) -> ValidatedSubscription {
    ValidatedSubscription {
        target: SubscriptionTarget::new(
            EVENT_NAME,
            EventFilter {
                source: Some(source.into()),
                session_messages: false,
            },
            "webhook",
            &format!("https://example.com/callback/{endpoint}"),
        )
        .unwrap(),
        replay: replay::ReplayRequest {
            cursor: None,
            max_age_ms: None,
            max_events: replay::MAX_EVENTS,
            filter: EventFilter {
                source: Some(source.into()),
                session_messages: false,
            },
        },
        enrollment: None,
        sealed_key: vec![1],
        key_fingerprint: "test".into(),
        expires: 3_600_001,
    }
}

#[tokio::test]
async fn foreign_subscription_is_not_visible() {
    let store = NoticeStore::memory().unwrap();
    let sub = store
        .activate_event_subscription(owner("alice"), input("CI", 1), 1)
        .await
        .unwrap();
    store
        .remove_event_subscription(owner("bob"), input("CI", 1).target, 2, |_| {})
        .await
        .unwrap();
    assert!(
        store
            .run_event_settled(move |db| Ok(db.query_row(
                "SELECT active=1 AND expires=3600001 FROM agent_event_subscriptions WHERE id=?",
                [sub.id],
                |row| row.get::<_, bool>(0),
            )?))
            .await
            .unwrap()
    );
    store
        .remove_event_subscription(owner("alice"), input("CI", 1).target, 3, |_| {})
        .await
        .unwrap();
    store
        .remove_event_subscription(owner("alice"), input("CI", 1).target, 4, |_| {})
        .await
        .unwrap();
    assert_eq!(
        store
            .run_event_settled(|db| Ok(db.query_row(
                "SELECT count(*) FROM agent_event_subscriptions",
                [],
                |row| row.get::<_, u32>(0)
            )?))
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn quota_is_enforced_per_inbox_and_globally() {
    let store = NoticeStore::memory().unwrap();
    // One DB permit, one blocking task. Each activate still uses the same
    // transaction as a production request.
    store.run_event_settled(|db: &mut Connection| {
        for n in 0..8 {
            activate(db, &owner("actor-0"), &input("ci", n), 1)?;
        }
        let error = activate(db, &owner("actor-0"), &input("ci", 8), 2).unwrap_err();
        assert_eq!(error, NoticeError::Full);
        // Seed unrelated inboxes in bulk, then exercise the production
        // insertion at the global boundary without a test-only timeout.
        let tx = db.transaction()?;
        tx.execute_batch(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<1991)
             INSERT INTO agent_inboxes(id,recipient,scope,expires)
             SELECT 'inbox-'||n,'owner-'||n,'authenticated_client',3600001 FROM seq;
             INSERT INTO agent_event_subscriptions
             (id,recipient,inbox_id,authority_key,callback,secret,secret_fingerprint,expires,generation)
             SELECT 'sub-'||id,recipient,id,'fixture','https://example.com/',X'00','fixture',3600001,1
             FROM agent_inboxes WHERE id LIKE 'inbox-%';",
        )?;
        tx.commit()?;
        activate(db, &owner("last"), &input("ci", 0), 2)?;
        let error = activate(db, &owner("another"), &input("ci", 0), 2).unwrap_err();
        assert_eq!(error, NoticeError::Full);
        Ok(())
    }).await.unwrap();
}

#[test]
fn canonical_subscription_identity_is_recipient_scoped() {
    let owner = owner("alice");
    let target =
        |url| SubscriptionTarget::new(EVENT_NAME, EventFilter::default(), "webhook", url).unwrap();
    assert_eq!(
        target("https://EXAMPLE.COM:443")
            .id(&owner.recipient)
            .unwrap(),
        target("https://example.com/").id(&owner.recipient).unwrap()
    );
    assert_ne!(
        target("https://example.com/").id(&owner.recipient).unwrap(),
        input("ci", 0).target.id(&owner.recipient).unwrap()
    );
}

#[test]
fn subscription_ttl_distinguishes_omitted_null_and_integer() {
    let mut params = subscribe_request("https://example.com/notice");
    let ttl = |params: serde_json::Value| {
        serde_json::from_value::<EventsSubscribeParams>(params)
            .unwrap()
            .validate()
            .unwrap()
            .2
    };
    assert_eq!(ttl(params.clone()), 3_600_000);
    for (requested, expected) in [
        (serde_json::json!(1), 60_000),
        (serde_json::json!(86_400_001), 86_400_000),
        (serde_json::Value::Null, 86_400_000),
    ] {
        params["ttlMs"] = requested;
        assert_eq!(ttl(params.clone()), expected);
    }
    let mut null_filter = params.clone();
    null_filter["arguments"]["source"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<EventsSubscribeParams>(null_filter).is_err());
    params["ttlMs"] = serde_json::json!(-1);
    assert!(serde_json::from_value::<EventsSubscribeParams>(params.clone()).is_err());
    params["ttlMs"] = serde_json::json!(0);
    assert!(
        serde_json::from_value::<EventsSubscribeParams>(params)
            .unwrap()
            .validate()
            .is_err()
    );
}

fn subscribe_request(url: &str) -> serde_json::Value {
    subscribe_request_with_secret(url, &format!("whsec_{}", STANDARD.encode([b'a'; 32])))
}

fn subscribe_request_with_secret(url: &str, secret: &str) -> serde_json::Value {
    serde_json::json!({
        "name": EVENT_NAME,
        "arguments":{"source":"ci"},
        "delivery":{
            "mode":"webhook", "url": url,
            "secret":secret
        },
    })
}

/// True only for the two store outcomes the contention contract makes
/// retryable with the same arguments, as either surface reports them: the
/// HTTP error body (`kind` and `message`) or an MCP JSON-RPC error
/// (`error.data.kind` and `error.message`).
fn is_contended_store_reply(body: &serde_json::Value) -> bool {
    [NoticeError::Busy, NoticeError::Deadline]
        .into_iter()
        .any(|error| {
            let (kind, message) = (error.kind(), error.to_string());
            // A JSON-RPC error is matched by kind alone: the messages tool
            // rewords these errors, and dispatch may not import its wording.
            // `rate_limited` also covers Full, which a retry simply re-reports.
            (body["kind"] == kind && body["message"] == message)
                || body["error"]["data"]["kind"] == kind
        })
}

/// Repeat a request that drew a contended store reply, on the shared
/// contended-store backoff, then make one final attempt. The events worker
/// holds its own store handle, standing in for another process on the same
/// file, so a request that overlaps one of its passes can miss the store's
/// bound on a loaded runner. Publishing carries a dedupe key and
/// unsubscribing is idempotent, so the same arguments are safe to repeat.
async fn retry_contended_store<Fut>(
    mut attempt: impl FnMut() -> Fut,
) -> (axum::http::StatusCode, serde_json::Value)
where
    Fut: Future<Output = (axum::http::StatusCode, serde_json::Value)>,
{
    for delay in super::super::codemode_notices::CONTENDED_BACKOFF_MS {
        let (status, body) = attempt().await;
        if !is_contended_store_reply(&body) {
            return (status, body);
        }
        eprintln!("store call returned {status} {body}, retrying the same arguments");
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    attempt().await
}

async fn publish_error_body(error: NoticeError) -> (axum::http::StatusCode, serde_json::Value) {
    use axum::response::IntoResponse as _;
    // Built exactly as the agent publish route maps a store failure.
    let response = crate::api::error::ApiError::new(crate::api::error::ToolError::Sdk {
        sdk_kind: error.kind().to_owned(),
        message: error.to_string(),
    })
    .with_service_action("notifications", "publish_agent")
    .into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn contended_store_replies_are_recognized_on_both_surfaces() {
    for error in [NoticeError::Busy, NoticeError::Deadline] {
        let (status, body) = publish_error_body(error).await;
        assert!(is_contended_store_reply(&body), "{error:?} {status} {body}");
        let mcp = serde_json::json!({"jsonrpc":"2.0","id":1,"error":{
            "code":-32603,"message":error.to_string(),"data":{"kind":error.kind()}
        }});
        assert!(is_contended_store_reply(&mcp), "{mcp}");
    }
    // Capacity shares Busy's `rate_limited` kind but is not retryable.
    for error in [
        NoticeError::Full,
        NoticeError::Conflict,
        NoticeError::Unavailable,
        NoticeError::Forbidden,
    ] {
        let (status, body) = publish_error_body(error).await;
        assert!(
            !is_contended_store_reply(&body),
            "{error:?} {status} {body}"
        );
    }
}

#[tokio::test]
async fn contended_store_replies_are_repeated_until_they_succeed() {
    let mut replies = Vec::new();
    for error in [
        NoticeError::Deadline,
        NoticeError::Busy,
        NoticeError::Deadline,
        NoticeError::Busy,
        NoticeError::Deadline,
    ] {
        replies.push(publish_error_body(error).await);
    }
    let success = (axum::http::StatusCode::OK, serde_json::json!({"id":"n"}));
    replies.push(success.clone());
    let mut replies = replies.into_iter();
    let mut attempts = 0;
    let reply = retry_contended_store(|| {
        attempts += 1;
        std::future::ready(replies.next().unwrap())
    })
    .await;
    assert_eq!(reply, success);
    assert_eq!(attempts, 6);

    let full = publish_error_body(NoticeError::Full).await;
    let mut attempts = 0;
    let reply = retry_contended_store(|| {
        attempts += 1;
        std::future::ready(full.clone())
    })
    .await;
    assert_eq!(reply, full);
    assert_eq!(attempts, 1);
}

#[tokio::test]
async fn mcp_events_through_http_auth_and_signed_delivery() {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt as _;

    let directory = crate::dispatch::codemode_notices::test_root();
    // Production (`cli::serve`) gives the worker the same store handle the
    // HTTP publish path uses: each publish wakes the worker directly and both
    // write through one connection. A second handle misses that wake-up and
    // contends as another SQLite connection, so on a slow CI disk delivery
    // waited out one-second ticks past the 5 s receive deadline.
    let publishing = NoticeStore::open_at(directory.path()).unwrap();
    let (sender, callback, secret, mut received, https) = webhook::tests::receiver(3).await;
    let encryption = load_key(&STANDARD.encode([b't'; 32])).unwrap();
    let events = Arc::new(AgentEvents::new(
        publishing.clone(),
        encryption,
        Arc::new(sender),
    ));
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            directory.path().join("gateway.toml"),
            Default::default(),
        ),
    );
    let mut state = crate::api::AppState::new().with_gateway_manager(manager);
    state.agent_notifications = publishing.clone();
    let token = ulid::Ulid::new().to_string();
    let make_app = |state| {
        crate::cli::serve::build_http_router(
            state,
            Some(token.clone()),
            None,
            &crate::config::McpPreferences::default(),
            &[],
            crate::mcp::peers::PeerNotifier::default(),
            true,
            false,
        )
        .unwrap()
    };
    let disabled = make_app(state.clone());
    let mut without_webhooks = state.clone();
    without_webhooks.agent_events = Some(Arc::new(
        AgentEvents::new(
            publishing.clone(),
            load_key(&STANDARD.encode([b't'; 32])).unwrap(),
            Arc::new(webhook::tests::receiver(1).await.0),
        )
        .without_webhooks(),
    ));
    let poll_only = make_app(without_webhooks);
    state.agent_events = Some(events.clone());
    let enabled = make_app(state);
    let send = |app: axum::Router,
                path: &'static str,
                method: &'static str,
                params: Value,
                authenticated: bool,
                modern: bool| {
        let token = token.clone();
        async move {
            let mut request = Request::builder()
                .method("POST")
                .uri(path)
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream");
            if authenticated {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            if modern {
                request = request
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", method);
                if method != "events/list"
                    && let Some(name) = params["name"].as_str()
                {
                    request = request.header("mcp-name", name);
                }
            }
            let body = if path == "/mcp" {
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
            } else {
                params
            };
            let response = app
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let init = json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"fixture","version":"1"},"capabilities":{}});
    let (status, legacy) = send(
        enabled.clone(),
        "/mcp",
        "initialize",
        init.clone(),
        true,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(
        legacy["result"]["capabilities"]["events"],
        json!({}),
        "{legacy}"
    );
    let (_, baseline) = send(disabled, "/mcp", "initialize", init, true, false).await;
    assert!(baseline["result"]["capabilities"].get("events").is_none());
    let modern_meta = |conversation: &str| {
        json!({
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"},
            "io.modelcontextprotocol/clientCapabilities":{},
            "openai/session":conversation,
        })
    };
    let (_, discover) = send(
        enabled.clone(),
        "/mcp",
        "server/discover",
        json!({"_meta":modern_meta("c1")}),
        true,
        true,
    )
    .await;
    assert_eq!(
        discover["result"]["capabilities"]["events"],
        json!({}),
        "{discover}"
    );
    let (_, list) = send(
        enabled.clone(),
        "/mcp",
        "events/list",
        json!({"_meta":modern_meta("c1")}),
        true,
        true,
    )
    .await;
    assert_eq!(list["result"]["events"][0]["name"], EVENT_NAME, "{list}");
    assert_eq!(
        list["result"]["events"][0]["delivery"],
        json!(["push", "poll", "webhook"])
    );
    assert_eq!(list["result"]["resultType"], "complete");
    assert_eq!(
        discover["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/events"],
        json!({"listChanged": true}),
        "{discover}"
    );
    let mut subscribe = subscribe_request_with_secret(&callback, &secret);
    subscribe["_meta"] = modern_meta("c1");
    // Without `--mcp-events`, poll and push still work and webhooks do not.
    let (_, poll_only_list) = send(
        poll_only.clone(),
        "/mcp",
        "events/list",
        json!({"_meta":modern_meta("c1")}),
        true,
        true,
    )
    .await;
    assert_eq!(
        poll_only_list["result"]["events"][0]["delivery"],
        json!(["push", "poll"]),
        "{poll_only_list}"
    );
    let (_, poll_only_subscribe) = send(
        poll_only,
        "/mcp",
        "events/subscribe",
        subscribe.clone(),
        true,
        true,
    )
    .await;
    assert_eq!(
        poll_only_subscribe["error"]["code"], -32026,
        "{poll_only_subscribe}"
    );
    assert_eq!(
        poll_only_subscribe["error"]["data"],
        json!({"feature": "deliveryMode", "value": "webhook"}),
        "{poll_only_subscribe}"
    );
    let (status, _) = send(
        enabled.clone(),
        "/mcp",
        "events/subscribe",
        subscribe.clone(),
        false,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let mut foreign_argument = subscribe.clone();
    foreign_argument["arguments"]["inbox_id"] = json!("inbox_forged");
    let (_, denied) = send(
        enabled.clone(),
        "/mcp",
        "events/subscribe",
        foreign_argument,
        true,
        true,
    )
    .await;
    assert_eq!(denied["error"]["code"], -32602, "{denied}");
    let mut private_callback = subscribe.clone();
    private_callback["delivery"]["url"] = json!("https://[::ffff:127.0.0.1]/");
    let (_, denied) = send(
        enabled.clone(),
        "/mcp",
        "events/subscribe",
        private_callback,
        true,
        true,
    )
    .await;
    assert_eq!(denied["error"]["code"], -32602, "{denied}");
    assert_eq!(denied["error"]["data"]["reason"], "destination_blocked");
    assert!(received.try_recv().is_err());
    let (_, accepted) = send(
        enabled.clone(),
        "/mcp",
        "events/subscribe",
        subscribe.clone(),
        true,
        true,
    )
    .await;
    let id = accepted["result"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("subscribe failed: {accepted}"));
    assert_eq!(accepted["result"]["truncated"], false);
    assert_eq!(accepted["result"]["resultType"], "complete");
    assert!(accepted["result"]["cursor"].is_string(), "{accepted}");
    let poll = |cursor: Value| json!({"name":EVENT_NAME,"arguments":{"source":"ci"},"cursor":cursor,"_meta":modern_meta("c1")});
    let (_, polled) = send(
        enabled.clone(),
        "/mcp",
        "events/poll",
        poll(Value::Null),
        true,
        true,
    )
    .await;
    assert_eq!(polled["result"]["events"], json!([]), "{polled}");
    assert_eq!(polled["result"]["hasMore"], false);
    let poll_cursor = polled["result"]["cursor"].clone();
    let mut unknown = poll(Value::Null);
    unknown["name"] = json!("labby.unknown");
    let (_, missing) = send(enabled.clone(), "/mcp", "events/poll", unknown, true, true).await;
    assert_eq!(missing["error"]["code"], -32023, "{missing}");
    assert_eq!(missing["error"]["data"]["kind"], "event");
    let mut push_mode = subscribe.clone();
    push_mode["delivery"]["mode"] = json!("push");
    let (_, unsupported) = send(
        enabled.clone(),
        "/mcp",
        "events/subscribe",
        push_mode,
        true,
        true,
    )
    .await;
    assert_eq!(unsupported["error"]["code"], -32026, "{unsupported}");
    assert_eq!(
        unsupported["error"]["data"],
        json!({"feature":"deliveryMode","value":"push"})
    );
    assert!(
        accepted["result"]["refreshBefore"]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .is_ok()
    );
    let (_, verification) = received.try_recv().unwrap();
    assert_eq!(verification["type"], "verification");
    let (_, refreshed) = send(
        enabled.clone(),
        "/mcp",
        "events/subscribe",
        subscribe.clone(),
        true,
        true,
    )
    .await;
    assert_eq!(refreshed["result"]["id"], id, "{refreshed}");
    assert!(
        received.try_recv().is_err(),
        "same subscription and key reused verification"
    );
    let mut changed_filter = subscribe;
    changed_filter["arguments"]["source"] = json!("security");
    let (_, distinct) = send(
        enabled.clone(),
        "/mcp",
        "events/subscribe",
        changed_filter.clone(),
        true,
        true,
    )
    .await;
    let distinct_id = distinct["result"]["id"]
        .as_str()
        .expect("distinct subscription");
    assert_ne!(distinct_id, id);
    let (_, verification) = received
        .try_recv()
        .expect("new subscription ID was challenged");
    assert_eq!(verification["type"], "verification");
    changed_filter["delivery"]
        .as_object_mut()
        .unwrap()
        .remove("secret");
    let (_, closed_filter) = send(
        enabled.clone(),
        "/mcp",
        "events/unsubscribe",
        changed_filter,
        true,
        true,
    )
    .await;
    assert_eq!(closed_filter["result"], json!({"resultType":"complete"}));
    let mut unsubscribe = json!({
        "name":EVENT_NAME, "arguments":{"source":"ci"}, "delivery":{"mode":"webhook","url":callback},
        "_meta":modern_meta("other-conversation"),
    });
    let (_, foreign) = send(
        enabled.clone(),
        "/mcp",
        "events/unsubscribe",
        unsubscribe.clone(),
        true,
        true,
    )
    .await;
    assert_eq!(foreign["result"], json!({"resultType":"complete"}));
    let inbox = publishing
        .run_event_settled(|db| {
            Ok(db.query_row(
                "SELECT inbox_id FROM agent_event_subscriptions WHERE active=1 AND generation=2",
                [],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        accepted["result"]["_meta"]["ai.dinglebear.labby/inboxId"],
        inbox
    );
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let worker = tokio::spawn(events.run(cancel));
    let publish = |source, key| {
        json!({
            "inbox_id":inbox,"source":source,"level":"info","message":"CI completed.","dedupe_key":key
        })
    };
    let (status, filtered) = retry_contended_store(|| {
        send(
            enabled.clone(),
            "/v1/notifications/agent",
            "",
            publish("logs", "filtered"),
            true,
            false,
        )
    })
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    let (status, published) = retry_contended_store(|| {
        send(
            enabled.clone(),
            "/v1/notifications/agent",
            "",
            publish("ci", "matching"),
            true,
            false,
        )
    })
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let (_, delivered) = tokio::time::timeout(Duration::from_secs(5), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivered["eventId"], published["id"]);
    assert!(delivered["cursor"].is_string(), "{delivered}");
    let (_, replayed) = send(
        enabled.clone(),
        "/mcp",
        "events/poll",
        poll(poll_cursor),
        true,
        true,
    )
    .await;
    assert_eq!(
        replayed["result"]["events"][0]["eventId"], published["id"],
        "{replayed}"
    );
    assert_eq!(replayed["result"]["events"].as_array().unwrap().len(), 1);
    assert_eq!(
        replayed["result"]["events"][0]["cursor"],
        delivered["cursor"]
    );
    assert_eq!(delivered["data"]["source"], "ci");
    assert_eq!(delivered["data"]["message"], "CI completed.");
    https.await.unwrap();
    unsubscribe["_meta"] = modern_meta("c1");
    let (_, removed) = retry_contended_store(|| {
        send(
            enabled.clone(),
            "/mcp",
            "events/unsubscribe",
            unsubscribe.clone(),
            true,
            true,
        )
    })
    .await;
    assert_eq!(
        removed["result"],
        json!({"resultType":"complete"}),
        "{removed}"
    );
    let (status, after) = retry_contended_store(|| {
        send(
            enabled.clone(),
            "/v1/notifications/agent",
            "",
            publish("ci", "after"),
            true,
            false,
        )
    })
    .await;
    assert_eq!(status, StatusCode::OK, "{after}");
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        publishing
            .run_event_settled(|db| Ok(db.query_row(
                "SELECT count(*) FROM agent_event_subscriptions WHERE active=1",
                [],
                |row| row.get::<_, u32>(0),
            )?))
            .await
            .unwrap(),
        0
    );
}

#[derive(Default)]
struct HeldSender {
    started: tokio::sync::Notify,
    dropped: tokio::sync::Notify,
}

impl WebhookSender for HeldSender {
    fn verify<'a>(
        &'a self,
        _: &'a url::Url,
        _: &'a str,
        _: &'a WebhookSecret,
    ) -> futures::future::BoxFuture<'a, Result<(), EventError>> {
        Box::pin(async { Ok(()) })
    }

    fn send(
        &self,
        _: webhook::WebhookAttempt,
    ) -> futures::future::BoxFuture<'_, webhook::DeliveryOutcome> {
        Box::pin(async move {
            struct OnDrop<'a>(&'a tokio::sync::Notify);
            impl Drop for OnDrop<'_> {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _notify = OnDrop(&self.dropped);
            self.started.notify_one();
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn unsubscribe_cancels_in_flight_request_and_joins_worker() {
    let directory = crate::dispatch::codemode_notices::test_root();
    let publisher = NoticeStore::open_at(directory.path()).unwrap();
    let working = NoticeStore::open_at(directory.path()).unwrap();
    let sender = Arc::new(HeldSender::default());
    let events = Arc::new(AgentEvents::new(
        working,
        load_key(&STANDARD.encode([b't'; 32])).unwrap(),
        sender.clone(),
    ));
    let who = owner("cancel-owner");
    let url = "https://example.com/callback";
    // Repeat-safe store calls retry on contention, per the store's contract.
    use super::super::codemode_notices::retry_contended as retry;
    // Retry only store outcomes; any other event error still fails the test.
    let store_only = |result: Result<serde_json::Value, EventError>| match result {
        Err(EventError::Store(error)) => Err(error),
        other => Ok(other),
    };
    retry(|| async {
        store_only(
            events
                .subscribe(
                    who.recipient.clone(),
                    Arc::new(EventAuthority::StaticBearer),
                    serde_json::from_value(subscribe_request(url)).unwrap(),
                    None,
                )
                .await,
        )
    })
    .await
    .unwrap()
    .unwrap();
    let inbox = retry(|| publisher.register(who.recipient.clone()))
        .await
        .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let worker = tokio::spawn(events.clone().run(cancel));
    retry(|| {
        publisher.publish(
            super::super::codemode_notices::NoticeProducer {
                actor: "fixture".into(),
                admin: true,
            },
            super::super::codemode_notices::PublishNotice {
                inbox_id: inbox.id.clone(),
                source: "ci".into(),
                level: super::super::codemode_notices::NoticeLevel::Info,
                message: "CI ready.".into(),
                dedupe_key: "cancel".into(),
                ttl_seconds: 3600,
            },
        )
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), sender.started.notified())
        .await
        .unwrap();
    retry(|| async {
        store_only(
            events
                .unsubscribe(
                    who.recipient.clone(),
                    serde_json::from_value(serde_json::json!({
                        "name":EVENT_NAME, "arguments":{"source":"ci"}, "delivery":{"mode":"webhook","url":url}
                    }))
                    .unwrap(),
                )
                .await,
        )
    })
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), sender.dropped.notified())
        .await
        .unwrap();
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn receiver_can_ack_before_http_response() {
    use super::super::codemode_notices::{NoticeLevel, NoticeProducer, PublishNotice};
    let directory = crate::dispatch::codemode_notices::test_root();
    let publisher = NoticeStore::open_at(directory.path()).unwrap();
    let worker = NoticeStore::open_at(directory.path()).unwrap();
    let recipient = owner("early-ack").recipient;
    let (sender, callback, secret, mut requests, receiver) =
        webhook::tests::receiver_with_offer_check(2, Some((publisher.clone(), recipient.clone())))
            .await;
    let events = Arc::new(AgentEvents::new(
        worker,
        load_key(&STANDARD.encode([b't'; 32])).unwrap(),
        Arc::new(sender),
    ));
    // Repeat-safe store calls retry on contention, per the store's contract.
    // A repeated subscribe reuses the cached verification, so the receiver
    // still sees one challenge.
    use super::super::codemode_notices::retry_contended as retry;
    let store_only = |result: Result<serde_json::Value, EventError>| match result {
        Err(EventError::Store(error)) => Err(error),
        other => Ok(other),
    };
    retry(|| async {
        store_only(
            events
                .subscribe(
                    recipient.clone(),
                    Arc::new(EventAuthority::StaticBearer),
                    serde_json::from_value(subscribe_request_with_secret(&callback, &secret))
                        .unwrap(),
                    None,
                )
                .await,
        )
    })
    .await
    .unwrap()
    .unwrap();
    let (_, verification) = requests.recv().await.unwrap();
    assert_eq!(verification["type"], "verification");
    let inbox = retry(|| publisher.register(recipient.clone()))
        .await
        .unwrap();
    let notice = retry(|| {
        publisher.publish(
            NoticeProducer {
                actor: "fixture".into(),
                admin: true,
            },
            PublishNotice {
                inbox_id: inbox.id.clone(),
                source: "ci".into(),
                level: NoticeLevel::Info,
                message: "Build finished.".into(),
                dedupe_key: "early".into(),
                ttl_seconds: 3600,
            },
        )
    })
    .await
    .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let work = tokio::spawn(events.run(cancel));
    tokio::time::timeout(Duration::from_secs(5), receiver)
        .await
        .unwrap()
        .unwrap();
    let (_, event) = requests.recv().await.unwrap();
    assert_eq!(event["eventId"], notice.id);
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), work)
        .await
        .unwrap()
        .unwrap();
    assert!(
        publisher
            .deliver(recipient, |v| Some(v.notifications.clone()))
            .await
            .unwrap()
            .is_none()
    );
}

mod session_messages;

#[tokio::test]
async fn revocation_between_attempt_and_body_release_blocks_the_offer() {
    use super::super::codemode_notices::{NoticeLevel, NoticeProducer, PublishNotice};
    use super::webhook::{DeliveryOutcome, WebhookAttempt, WebhookSender};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_util::sync::CancellationToken;

    struct Grant(AtomicBool);
    impl EventAuthorizer for Grant {
        fn check(&self) -> futures::future::BoxFuture<'_, EventAuthorityDecision> {
            Box::pin(async {
                if self.0.load(Ordering::Acquire) {
                    EventAuthorityDecision::Current
                } else {
                    EventAuthorityDecision::Revoked
                }
            })
        }
    }
    #[derive(Default)]
    struct BodyGate {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
        settled: tokio::sync::Notify,
        exposed: AtomicBool,
    }
    impl WebhookSender for BodyGate {
        fn verify<'a>(
            &'a self,
            _: &'a url::Url,
            _: &'a str,
            _: &'a WebhookSecret,
        ) -> futures::future::BoxFuture<'a, Result<(), EventError>> {
            Box::pin(async { Ok(()) })
        }

        fn send(
            &self,
            mut attempt: WebhookAttempt,
        ) -> futures::future::BoxFuture<'_, DeliveryOutcome> {
            Box::pin(async move {
                self.started.notify_one();
                self.release.notified().await;
                let authorized = attempt.offer.take().unwrap()(CancellationToken::new())
                    .await
                    .is_ok();
                self.exposed.store(authorized, Ordering::Release);
                self.settled.notify_one();
                DeliveryOutcome::Stop
            })
        }
    }

    let store = NoticeStore::memory().unwrap();
    let gate = Arc::new(BodyGate::default());
    let grant = Arc::new(Grant(AtomicBool::new(true)));
    let events = Arc::new(AgentEvents::new(
        store.clone(),
        load_key(&STANDARD.encode([b't'; 32])).unwrap(),
        gate.clone(),
    ));
    let recipient = owner("revoked-during-connect").recipient;
    let params = serde_json::from_value(subscribe_request("https://example.com/events")).unwrap();
    let enrolled = events
        .subscribe(recipient.clone(), grant.clone(), params, None)
        .await
        .unwrap();
    let notice = store
        .publish(
            NoticeProducer {
                actor: "fixture".into(),
                admin: true,
            },
            PublishNotice {
                inbox_id: enrolled["_meta"]["ai.dinglebear.labby/inboxId"]
                    .as_str()
                    .unwrap()
                    .into(),
                source: "ci".into(),
                level: NoticeLevel::Info,
                message: "Private build notice.".into(),
                dedupe_key: "revoked".into(),
                ttl_seconds: 60,
            },
        )
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let worker = tokio::spawn(events.run(cancel));
    tokio::time::timeout(Duration::from_secs(3), gate.started.notified())
        .await
        .unwrap();
    grant.0.store(false, Ordering::Release);
    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), gate.settled.notified())
        .await
        .unwrap();
    assert!(!gate.exposed.load(Ordering::Acquire));
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap();
    let (_, ack) = store
        .controls(recipient, false, Some(vec![notice.id]))
        .await
        .unwrap();
    assert_eq!(ack, Some(vec![]));
}

/// The offer commit gates the body bytes, so the delivery owns its outcome. A
/// commit that outlasts the 250 ms request deadline (a loaded runner, or a
/// writer holding the database briefly) must not abort the body while the
/// detached commit may still record the offer.
#[tokio::test]
async fn slow_offer_commit_still_releases_the_body() {
    use super::super::codemode_notices::{NoticeLevel, NoticeProducer, PublishNotice};
    use super::webhook::{DeliveryOutcome, WebhookAttempt, WebhookSender};
    use tokio_util::sync::CancellationToken;

    struct LockedOffer {
        database: std::path::PathBuf,
        exposed: tokio::sync::Mutex<Option<bool>>,
        settled: tokio::sync::Notify,
    }
    impl WebhookSender for LockedOffer {
        fn verify<'a>(
            &'a self,
            _: &'a url::Url,
            _: &'a str,
            _: &'a WebhookSecret,
        ) -> futures::future::BoxFuture<'a, Result<(), EventError>> {
            Box::pin(async { Ok(()) })
        }

        fn send(
            &self,
            mut attempt: WebhookAttempt,
        ) -> futures::future::BoxFuture<'_, DeliveryOutcome> {
            Box::pin(async move {
                // Another writer holds the database for 400 ms while the body
                // waits on the offer.
                let database = self.database.clone();
                let writer = tokio::task::spawn_blocking(move || {
                    let writer = Connection::open(database).unwrap();
                    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                    writer
                })
                .await
                .unwrap();
                let release = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    writer.execute_batch("COMMIT").unwrap();
                });
                let exposed = attempt.offer.take().unwrap()(CancellationToken::new())
                    .await
                    .is_ok();
                release.await.unwrap();
                *self.exposed.lock().await = Some(exposed);
                self.settled.notify_one();
                DeliveryOutcome::Received
            })
        }
    }

    let directory = crate::dispatch::codemode_notices::test_root();
    let store = NoticeStore::open_at(directory.path()).unwrap();
    // The store's 25 ms lock wait would turn the held writer into `Busy`;
    // 2 s lets the offer wait it out, so only the request deadline can fail it.
    store
        .run_event_settled(|db| {
            db.busy_timeout(Duration::from_secs(2))?;
            Ok(())
        })
        .await
        .unwrap();
    let sender = Arc::new(LockedOffer {
        database: directory.path().join("agent-notifications/inbox.sqlite3"),
        exposed: tokio::sync::Mutex::new(None),
        settled: tokio::sync::Notify::new(),
    });
    let events = Arc::new(AgentEvents::new(
        store.clone(),
        load_key(&STANDARD.encode([b't'; 32])).unwrap(),
        sender.clone(),
    ));
    let recipient = owner("slow-offer").recipient;
    let params = serde_json::from_value(subscribe_request("https://example.com/events")).unwrap();
    let enrolled = events
        .subscribe(
            recipient.clone(),
            Arc::new(EventAuthority::StaticBearer),
            params,
            None,
        )
        .await
        .unwrap();
    let notice = store
        .publish(
            NoticeProducer {
                actor: "fixture".into(),
                admin: true,
            },
            PublishNotice {
                inbox_id: enrolled["_meta"]["ai.dinglebear.labby/inboxId"]
                    .as_str()
                    .unwrap()
                    .into(),
                source: "ci".into(),
                level: NoticeLevel::Info,
                message: "Build finished.".into(),
                dedupe_key: "slow-offer".into(),
                ttl_seconds: 60,
            },
        )
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let worker = tokio::spawn(events.run(cancel));
    tokio::time::timeout(Duration::from_secs(5), sender.settled.notified())
        .await
        .unwrap();
    assert_eq!(*sender.exposed.lock().await, Some(true));
    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap();
    let id = notice.id;
    let offered: i64 = store
        .run_event_settled(move |db| {
            Ok(db.query_row(
                "SELECT webhook_offered FROM agent_notices WHERE id=?",
                [id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(offered, 1);
}

/// SEP-3415's `eventsListChanged` listen filter: a modern listener on the
/// root route that opts in is acknowledged for it and hears
/// `notifications/events/list_changed` on its stream when an upstream's event
/// types change; a route without Events acknowledges nothing for it.
#[tokio::test]
async fn events_list_changed_reaches_modern_listeners_that_opt_in() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use futures::StreamExt as _;
    use serde_json::json;
    use tower::ServiceExt as _;

    let directory = crate::dispatch::codemode_notices::test_root();
    let store = NoticeStore::open_at(directory.path()).unwrap();
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            directory.path().join("gateway.toml"),
            Default::default(),
        ),
    );
    let mut state = crate::api::AppState::new().with_gateway_manager(manager);
    state.agent_notifications = store.clone();
    let token = ulid::Ulid::new().to_string();
    let make_app = |state, notifier| {
        crate::cli::serve::build_http_router(
            state,
            Some(token.clone()),
            None,
            &crate::config::McpPreferences::default(),
            &[],
            notifier,
            true,
            false,
        )
        .unwrap()
    };
    let without_events = make_app(state.clone(), crate::mcp::peers::PeerNotifier::default());
    state.agent_events = Some(Arc::new(
        AgentEvents::new(
            store,
            load_key(&STANDARD.encode([b't'; 32])).unwrap(),
            Arc::new(webhook::tests::receiver(1).await.0),
        )
        .without_webhooks(),
    ));
    let notifier = crate::mcp::peers::PeerNotifier::default();
    let peers = Arc::clone(&notifier.peers);
    let with_events = make_app(state, notifier);

    let listen = |app: axum::Router| {
        let token = token.clone();
        async move {
            let response = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/mcp")
                        .header("host", "localhost")
                        .header("authorization", format!("Bearer {token}"))
                        .header("content-type", "application/json")
                        .header("accept", "application/json, text/event-stream")
                        .header("mcp-protocol-version", "2026-07-28")
                        .header("mcp-method", "subscriptions/listen")
                        .body(Body::from(
                            json!({
                                "jsonrpc": "2.0",
                                "id": 7,
                                "method": "subscriptions/listen",
                                "params": {
                                    "_meta": {
                                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                        "io.modelcontextprotocol/clientInfo": {"name": "fixture", "version": "1"},
                                        "io.modelcontextprotocol/clientCapabilities": {},
                                    },
                                    "notifications": {"toolsListChanged": true, "eventsListChanged": true}
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            response.into_body().into_data_stream()
        }
    };
    async fn read_until<S>(stream: &mut S, needle: &str) -> String
    where
        S: futures::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut observed = Vec::new();
        while !String::from_utf8_lossy(&observed).contains(needle) {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, stream.next()).await {
                Ok(Some(chunk)) => observed.extend_from_slice(&chunk.expect("SSE chunk")),
                Ok(None) | Err(_) => break,
            }
        }
        String::from_utf8_lossy(&observed).into_owned()
    }

    let mut plain = listen(without_events).await;
    let acknowledged = read_until(&mut plain, "notifications/subscriptions/acknowledged").await;
    assert!(
        acknowledged.contains("notifications/subscriptions/acknowledged")
            && !acknowledged.contains("eventsListChanged"),
        "a route without Events must not accept eventsListChanged: {acknowledged}"
    );

    let mut stream = listen(with_events).await;
    let acknowledged = read_until(&mut stream, "notifications/subscriptions/acknowledged").await;
    assert!(
        acknowledged.contains("\"eventsListChanged\":true"),
        "the root route with Events accepts eventsListChanged: {acknowledged}"
    );
    // The subscription registers just after its acknowledgement.
    let registered = tokio::time::timeout(Duration::from_secs(5), async {
        while peers.read().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(registered.is_ok(), "the listener registers");

    crate::mcp::agent_events::notify_events_list_changed_peers(&peers, "ci").await;
    let delivered = read_until(&mut stream, "notifications/events/list_changed").await;
    assert!(
        delivered.contains("notifications/events/list_changed")
            && delivered.contains("io.modelcontextprotocol/subscriptionId"),
        "the change reaches the opted-in stream, tagged with its subscription: {delivered}"
    );
    assert_eq!(
        peers.read().await.len(),
        1,
        "a delivered stream stays registered"
    );
}
