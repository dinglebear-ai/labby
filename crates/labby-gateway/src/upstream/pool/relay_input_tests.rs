//! A legacy (`initialize`) upstream's server-to-client requests during a
//! relayed call: bridged to MRTR, forwarded to a legacy session, or refused.

// Sampling and roots are SEP-2577-deprecated; these tests declare them.
#![allow(deprecated)]

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rmcp::ClientHandler;
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ErrorCode, InputRequest};
use rmcp::service::ClientLifecycleMode;
use tokio_util::sync::CancellationToken;

use super::CapabilityCallError;
use super::relay::RelayClientHandler;
use super::relay_input::RELAY_INPUT_STATE_PREFIX;
use super::relay_input_testkit::*;

#[tokio::test]
async fn modern_client_answers_a_legacy_upstream_elicitation_over_two_rounds() {
    let fixture = modern_fixture(Duration::from_secs(60)).await;

    let first = expect_input_required(
        fixture
            .call(
                CallToolRequestParams::new("ask_twice"),
                CancellationToken::new(),
            )
            .await
            .expect("first round"),
    );
    let first_state = first.request_state.clone().expect("Labby requestState");
    assert!(first_state.starts_with(RELAY_INPUT_STATE_PREFIX));
    let (key, request) = only_request(&first);
    assert!(matches!(request, InputRequest::Elicitation(_)));
    assert_eq!(fixture.pool.parked_relay_input_count(), 1);

    let second = expect_input_required(
        fixture
            .call(
                retry("ask_twice", &first_state, &key, "Ada"),
                CancellationToken::new(),
            )
            .await
            .expect("second round"),
    );
    let second_state = second.request_state.clone().expect("second requestState");
    assert_ne!(second_state, first_state, "each round mints a fresh token");
    let (second_key, _) = only_request(&second);

    // A spent token is refused rather than replayed.
    let replay = fixture
        .call(
            retry("ask_twice", &first_state, &key, "Eve"),
            CancellationToken::new(),
        )
        .await
        .expect_err("a used requestState is single use");
    assert_eq!(
        error_reason(&replay).as_deref(),
        Some("relay_input_state_unknown")
    );

    let done = fixture
        .call(
            retry("ask_twice", &second_state, &second_key, "Lin"),
            CancellationToken::new(),
        )
        .await
        .expect("final round");
    assert_eq!(expect_text(done), "accept:ada,accept:lin");
    assert_eq!(fixture.pool.parked_relay_input_count(), 0);
}

#[tokio::test]
async fn unknown_or_mismatched_relay_input_state_is_a_clear_error() {
    let fixture = modern_fixture(Duration::from_secs(60)).await;
    let mut params = CallToolRequestParams::new("ask_twice");
    params.request_state = Some(format!("{RELAY_INPUT_STATE_PREFIX}not-a-real-token"));
    let error = fixture
        .call(params, CancellationToken::new())
        .await
        .expect_err("unknown token");
    assert_eq!(
        error_reason(&error).as_deref(),
        Some("relay_input_state_unknown")
    );

    let first = expect_input_required(
        fixture
            .call(
                CallToolRequestParams::new("ask_twice"),
                CancellationToken::new(),
            )
            .await
            .expect("first round"),
    );
    let state = first.request_state.clone().expect("state");
    let (key, _) = only_request(&first);
    // The token is bound to the tool it was minted for.
    let error = fixture
        .call(
            retry("roots", &state, &key, "Ada"),
            CancellationToken::new(),
        )
        .await
        .expect_err("token bound to another tool");
    assert_eq!(
        error_reason(&error).as_deref(),
        Some("relay_input_state_unknown")
    );
    // Answers must cover the pending requests; the entry survives the mistake.
    let mut missing = CallToolRequestParams::new("ask_twice");
    missing.request_state = Some(state.clone());
    let error = fixture
        .call(missing, CancellationToken::new())
        .await
        .expect_err("no inputResponses");
    assert_eq!(
        error_reason(&error).as_deref(),
        Some("relay_input_responses_invalid")
    );
    assert_eq!(fixture.pool.parked_relay_input_count(), 1);
}

#[tokio::test]
async fn an_unanswered_parked_call_expires_after_the_relay_timeout() {
    let fixture = modern_fixture(Duration::from_millis(300)).await;
    let first = expect_input_required(
        fixture
            .call(
                CallToolRequestParams::new("ask_then_wait"),
                CancellationToken::new(),
            )
            .await
            .expect("first round"),
    );
    assert_eq!(fixture.pool.parked_relay_input_count(), 1);
    // A refused retry leaves the entry where its expiry finds it.
    let mut missing = CallToolRequestParams::new("ask_then_wait");
    missing.request_state = first.request_state.clone();
    fixture
        .call(missing, CancellationToken::new())
        .await
        .expect_err("no inputResponses");
    tokio::time::timeout(WAIT, async {
        while fixture.pool.parked_relay_input_count() > 0
            || fixture.upstream.cancelled.load(Ordering::SeqCst) == 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the pending entry expires and the upstream is told to stop");
    let state = first.request_state.clone().expect("state");
    let (key, _) = only_request(&first);
    let error = fixture
        .call(
            retry("ask_then_wait", &state, &key, "Ada"),
            CancellationToken::new(),
        )
        .await
        .expect_err("expired token");
    assert_eq!(
        error_reason(&error).as_deref(),
        Some("relay_input_state_unknown")
    );
}

#[tokio::test]
async fn cancelling_the_retry_cancels_the_upstream_call_and_drops_the_entry() {
    let fixture = modern_fixture(Duration::from_secs(60)).await;
    let first = expect_input_required(
        fixture
            .call(
                CallToolRequestParams::new("ask_then_wait"),
                CancellationToken::new(),
            )
            .await
            .expect("first round"),
    );
    let state = first.request_state.clone().expect("state");
    let (key, _) = only_request(&first);

    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        })
    };
    let error = fixture
        .call(retry("ask_then_wait", &state, &key, "Ada"), cancel)
        .await
        .expect_err("cancelled retry");
    canceller.await.expect("canceller");
    assert!(
        matches!(error, CapabilityCallError::Cancelled { .. }),
        "{error:?}"
    );
    assert_eq!(fixture.pool.parked_relay_input_count(), 0);
    tokio::time::timeout(WAIT, async {
        while fixture.upstream.cancelled.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the upstream sees notifications/cancelled");
}

#[tokio::test]
async fn a_legacy_session_receives_the_upstream_elicitation_directly() {
    let agent = LegacyAgent {
        capabilities: elicitation_capabilities(),
        ..LegacyAgent::default()
    };
    let elicitations = Arc::clone(&agent.elicitations);
    let fixture = legacy_relay_fixture(
        agent,
        ClientLifecycleMode::Initialize,
        elicitation_capabilities(),
        Duration::from_secs(60),
    )
    .await;
    let done = fixture
        .call(
            CallToolRequestParams::new("ask_twice"),
            CancellationToken::new(),
        )
        .await
        .expect("forwarded elicitation completes the call");
    assert_eq!(expect_text(done), "accept:legacy-1,accept:legacy-2");
    assert_eq!(elicitations.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.pool.parked_relay_input_count(), 0);
}

#[tokio::test]
async fn undeclared_roots_are_not_advertised_and_the_upstream_gets_method_not_found() {
    // The client declares elicitation only; roots/list must not be answered
    // with a fabricated empty list.
    let fixture = modern_fixture(Duration::from_secs(60)).await;
    let done = fixture
        .call(
            CallToolRequestParams::new("roots"),
            CancellationToken::new(),
        )
        .await
        .expect("tool completes");
    assert_eq!(
        expect_text(done),
        format!("roots-error:{}", ErrorCode::METHOD_NOT_FOUND.0)
    );

    let downstream = fixture.downstream.peer().clone();
    let advertised = RelayClientHandler::new(
        downstream,
        Arc::from("up"),
        ClientCapabilities::builder()
            .enable_elicitation()
            .enable_roots()
            .enable_sampling()
            .build(),
    )
    .get_info()
    .capabilities;
    assert!(
        advertised.roots.is_some() && advertised.sampling.is_some(),
        "an MRTR session serves what its request declared"
    );
}

#[tokio::test]
async fn a_legacy_session_only_advertises_what_it_declared_at_initialize() {
    // The request meta claims roots and sampling, but the legacy session
    // declared elicitation only at initialize, so only that is advertised.
    let fixture = legacy_relay_fixture(
        LegacyAgent {
            capabilities: elicitation_capabilities(),
            ..LegacyAgent::default()
        },
        ClientLifecycleMode::Initialize,
        elicitation_capabilities(),
        Duration::from_secs(60),
    )
    .await;
    let advertised = RelayClientHandler::new(
        fixture.downstream.peer().clone(),
        Arc::from("up"),
        ClientCapabilities::builder()
            .enable_elicitation()
            .enable_roots()
            .enable_sampling()
            .build(),
    )
    .get_info()
    .capabilities;
    assert!(advertised.elicitation.is_some());
    assert!(advertised.roots.is_none());
    assert!(advertised.sampling.is_none());

    // A legacy session with no input capability (stateless HTTP) gets none.
    let bare = legacy_relay_fixture(
        LegacyAgent::default(),
        ClientLifecycleMode::Initialize,
        ClientCapabilities::default(),
        Duration::from_secs(60),
    )
    .await;
    let advertised = RelayClientHandler::new(
        bare.downstream.peer().clone(),
        Arc::from("up"),
        elicitation_capabilities(),
    )
    .get_info()
    .capabilities;
    assert!(advertised.elicitation.is_none());
}
