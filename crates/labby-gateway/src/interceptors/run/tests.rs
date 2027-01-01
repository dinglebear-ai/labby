use std::sync::Mutex;

use labby_runtime::mcp_extensions::interceptors::InterceptorUse;

use super::*;
use crate::interceptors::wire::{EVENT_PROMPTS_GET, EVENT_RESOURCES_READ, EVENT_TOOLS_CALL};

type Answer = Box<dyn Fn(&Value) -> Result<Value, String> + Send + Sync>;

/// Answers per interceptor name, and what was asked in which order.
#[derive(Default)]
struct FakeLink {
    answers: std::collections::HashMap<String, Answer>,
    asked: Mutex<Vec<(String, Value)>>,
}

impl InterceptorLink for FakeLink {
    fn invoke<'a>(
        &'a self,
        _server: &'a str,
        params: Value,
        _intercepted: Option<&'a str>,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let name = params["name"].as_str().expect("name").to_owned();
            self.asked
                .lock()
                .expect("asked")
                .push((name.clone(), params.clone()));
            if name.starts_with("slow") {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            self.answers[&name](&params)
        })
    }
}

struct Setup {
    link: FakeLink,
    interceptors: Vec<ListedInterceptor>,
}

fn setup() -> Setup {
    Setup {
        link: FakeLink::default(),
        interceptors: Vec::new(),
    }
}

impl Setup {
    /// DECLARED is merged over a request and response `tools/call` descriptor,
    /// SETTINGS over the operator's entry.
    fn with(
        mut self,
        name: &str,
        kind: &str,
        declared: Value,
        settings: Value,
        answer: impl Fn(&Value) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Self {
        let mut descriptor = json!({
            "name": name,
            "type": kind,
            "hooks": [
                { "events": ["*"], "phase": "request" },
                { "events": ["*"], "phase": "response" }
            ],
        });
        let mut entry = json!({ "server": "guard", "name": name });
        for (base, over) in [(&mut descriptor, declared), (&mut entry, settings)] {
            for (key, value) in over.as_object().expect("object") {
                base[key] = value.clone();
            }
        }
        let entry: InterceptorUse = serde_json::from_value(entry).expect("entry");
        let descriptor = serde_json::from_value(descriptor).expect("descriptor");
        self.interceptors
            .push(match ActiveInterceptor::resolve(&entry, &descriptor) {
                Ok(active) => ListedInterceptor::Active(Box::new(active)),
                Err(reason) => ListedInterceptor::Unusable {
                    entry: Box::new(entry),
                    reason,
                },
            });
        self.link.answers.insert(name.to_owned(), Box::new(answer));
        self
    }

    fn plan(self, event: &'static str) -> (Arc<FakeLink>, CallPlan) {
        let link = Arc::new(self.link);
        let plan = CallPlan {
            event,
            target: Some("files".to_owned()),
            interceptors: self.interceptors,
            context: InvokeContext {
                principal: None,
                trace_id: None,
                timestamp: "2027-01-01T00:00:00Z".to_owned(),
            },
            total_timeout: Duration::from_secs(15),
            link: Arc::<FakeLink>::clone(&link),
            tally: Arc::default(),
            slots: Arc::default(),
        };
        (link, plan)
    }
}

fn names(link: &FakeLink) -> Vec<String> {
    let asked = link.asked.lock().expect("asked");
    asked.iter().map(|(name, _)| name.clone()).collect()
}

fn pass(params: &Value) -> Result<Value, String> {
    Ok(json!({ "type": "validation", "phase": params["phase"], "valid": true }))
}

fn refuse(params: &Value) -> Result<Value, String> {
    Ok(json!({
        "type": "validation", "phase": params["phase"], "valid": false, "severity": "error",
        "messages": [{ "path": "arguments.to", "message": "outside address", "severity": "error" }]
    }))
}

/// Appends its name to `arguments.text`.
fn append(params: &Value) -> Result<Value, String> {
    let mut payload = params["payload"].clone();
    let text = format!(
        "{}{}",
        payload["arguments"]["text"].as_str().expect("text"),
        params["name"].as_str().expect("name")
    );
    payload["arguments"]["text"] = json!(text);
    Ok(json!({ "type": "mutation", "modified": true, "payload": payload }))
}

fn change_to(payload: Value) -> impl Fn(&Value) -> Result<Value, String> {
    move |_| Ok(json!({ "type": "mutation", "modified": true, "payload": payload }))
}

fn call() -> Value {
    json!({ "name": "send", "arguments": { "text": ">" } })
}

async fn send(plan: &CallPlan) -> Result<PhaseOutcome, InterceptorRefusal> {
    plan.run(InterceptorPhase::Request, Direction::Sending, call())
        .await
}

fn refusal(result: Result<PhaseOutcome, InterceptorRefusal>) -> InterceptorRefusal {
    result.err().expect("refused")
}

#[tokio::test]
async fn sending_changes_then_checks_and_receiving_checks_then_changes() {
    for (direction, order) in [
        (Direction::Sending, ["b", "a", "check"]),
        (Direction::Receiving, ["check", "b", "a"]),
    ] {
        let (link, plan) = setup()
            .with("check", "validation", json!({}), json!({}), pass)
            .with("a", "mutation", json!({}), json!({}), append)
            // Runs first: a lower number beats the name.
            .with(
                "b",
                "mutation",
                json!({ "priorityHint": -1 }),
                json!({}),
                append,
            )
            .plan(EVENT_TOOLS_CALL);
        let outcome = plan
            .run(InterceptorPhase::Request, direction, call())
            .await
            .expect("passes");
        assert_eq!(names(&link), order);
        assert_eq!(outcome.payload["arguments"]["text"], ">ba");
        assert!(outcome.changed);
    }
}

#[tokio::test]
async fn the_operators_priority_wins_over_the_declared_one() {
    let (link, plan) = setup()
        .with(
            "a",
            "mutation",
            json!({ "priorityHint": -5 }),
            json!({ "priority": 5 }),
            append,
        )
        .with("b", "mutation", json!({}), json!({}), append)
        .plan(EVENT_TOOLS_CALL);
    send(&plan).await.expect("passes");
    assert_eq!(names(&link), ["b", "a"]);
}

#[tokio::test]
async fn a_refusal_names_the_checker_and_its_reason() {
    let (_, plan) = setup()
        .with("dlp", "validation", json!({}), json!({}), refuse)
        .plan(EVENT_TOOLS_CALL);
    let error = refusal(send(&plan).await).to_error_data();
    assert_eq!(error.code.0, -32602);
    assert!(
        error.message.contains("guard/dlp: outside address"),
        "{}",
        error.message
    );
    let data = error.data.expect("data");
    assert_eq!(data["kind"], "interceptor_refused");
    assert_eq!(data["side_effects"], "none_expected");
    assert_eq!(data["validationErrors"][0]["path"], "arguments.to");
    assert_eq!(plan.tally.get("guard", "dlp").refused, 1);
}

#[tokio::test]
async fn a_refused_result_says_that_the_call_ran() {
    let (_, plan) = setup()
        .with("dlp", "validation", json!({}), json!({}), refuse)
        .plan(EVENT_TOOLS_CALL);
    let refused = refusal(
        plan.run(
            InterceptorPhase::Response,
            Direction::Receiving,
            json!({ "content": [] }),
        )
        .await,
    );
    assert!(refused.may_have_run());
    assert!(
        refused.message().starts_with("The call ran"),
        "{}",
        refused.message()
    );
}

#[tokio::test]
async fn only_an_error_refuses_and_a_missing_severity_counts_as_one() {
    for (severity, refuses) in [
        (json!("error"), true),
        (Value::Null, true),
        (json!("warn"), false),
        (json!("info"), false),
    ] {
        let answer = severity.clone();
        let (_, plan) = setup()
            .with("check", "validation", json!({}), json!({}), move |_| {
                Ok(json!({ "type": "validation", "valid": false, "severity": answer }))
            })
            .plan(EVENT_TOOLS_CALL);
        assert_eq!(send(&plan).await.is_err(), refuses, "{severity}");
    }
}

#[tokio::test]
async fn audit_mode_neither_refuses_nor_changes() {
    let audit = || json!({ "mode": "audit" });
    let (link, plan) = setup()
        .with("dlp", "validation", json!({}), audit(), refuse)
        .with("edit", "mutation", json!({}), audit(), append)
        .with("broken", "validation", json!({}), audit(), |_| {
            Err("down".to_owned())
        })
        .plan(EVENT_TOOLS_CALL);
    let outcome = send(&plan).await.expect("goes on");
    assert!(!outcome.changed);
    assert_eq!(names(&link).len(), 3);
    assert_eq!(plan.tally.get("guard", "dlp").refused, 1);
    assert_eq!(plan.tally.get("guard", "edit").changed, 1);
}

#[tokio::test]
async fn a_broken_interceptor_stops_the_call_unless_it_may_fail_open() {
    for (declared, settings, goes_on) in [
        (json!({}), json!({}), false),
        (json!({ "failOpen": true }), json!({}), true),
        (json!({}), json!({ "fail_open": true }), true),
        (
            json!({ "failOpen": true }),
            json!({ "fail_open": false }),
            false,
        ),
    ] {
        for kind in ["validation", "mutation"] {
            let (_, plan) = setup()
                .with("x", kind, declared.clone(), settings.clone(), |_| {
                    Err("connection lost".to_owned())
                })
                .plan(EVENT_TOOLS_CALL);
            let result = send(&plan).await;
            assert_eq!(result.is_ok(), goes_on, "{kind} {declared} {settings}");
            if let Err(refused) = result {
                assert_eq!(refused.kind(), "interceptor_failed");
                assert!(refused.message().contains("connection lost"));
            }
            assert_eq!(plan.tally.get("guard", "x").failed, 1);
        }
    }
}

#[tokio::test]
async fn an_interceptor_that_cannot_be_used_stops_what_it_might_cover() {
    // Widened hooks make the entry unusable.
    for (mut settings, event, goes_on) in [
        (json!({}), "tools/call", false),
        (json!({ "fail_open": true }), "tools/call", true),
        (json!({ "mode": "audit" }), "tools/call", true),
        (json!({}), "prompts/get", true),
    ] {
        settings["hooks"] = json!([{ "events": [event], "phase": "request" }]);
        let (link, plan) = setup()
            .with(
                "x",
                "validation",
                json!({ "hooks": [] }),
                settings.clone(),
                pass,
            )
            .plan(EVENT_TOOLS_CALL);
        assert_eq!(send(&plan).await.is_ok(), goes_on, "{settings}");
        assert_eq!(names(&link), Vec::<String>::new());
    }
    // Without hooks of its own it might cover anything. Recorders have no audit
    // mode, but the operator's word that it may not block stands.
    let (_, plan) = setup()
        .with("log", "sink", json!({}), json!({ "mode": "audit" }), pass)
        .plan(EVENT_TOOLS_CALL);
    send(&plan).await.expect("audit never blocks");
}

#[tokio::test(start_paused = true)]
async fn slow_recorders_take_only_their_share_of_a_server() {
    let (link, plan) = setup()
        .with("slow", "sink", json!({}), json!({}), pass)
        .plan(EVENT_TOOLS_CALL);
    for _ in 0..100 {
        send(&plan).await.expect("goes on").recordings.send();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(names(&link).len(), MAX_RECORDINGS_PER_SERVER);

    // Another server's recorder is not held up by the stuck one.
    let (_, mut other) = setup()
        .with(
            "log",
            "sink",
            json!({}),
            json!({ "server": "other" }),
            |params| Ok(json!({ "type": "sink", "phase": params["phase"], "recorded": true })),
        )
        .plan(EVENT_TOOLS_CALL);
    other.slots = Arc::clone(&plan.slots);
    send(&other).await.expect("goes on").recordings.send();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let told = |plan: &CallPlan, server: &str, name: &str| plan.tally.get(server, name);
    assert_eq!(told(&other, "other", "log").runs, 1);
    assert_eq!(told(&other, "other", "log").failed, 0);

    // Nothing waits behind the stuck one for long.
    tokio::time::sleep(Duration::from_mins(2)).await;
    assert_eq!(told(&plan, "guard", "slow").failed, 100);
}

#[tokio::test]
async fn a_malformed_answer_never_repeats_the_payload() {
    for (kind, answer) in [
        (
            "mutation",
            json!({ "type": "mutation", "modified": true, "payload": { "content": "hunter2" } }),
        ),
        (
            "validation",
            json!({ "type": "validation", "valid": "hunter2" }),
        ),
    ] {
        let (_, plan) = setup()
            .with("x", kind, json!({}), json!({}), move |_| Ok(answer.clone()))
            .plan(EVENT_TOOLS_CALL);
        let result = plan
            .run(
                InterceptorPhase::Response,
                Direction::Receiving,
                json!({ "content": [] }),
            )
            .await;
        let message = refusal(result).message();
        assert!(!message.contains("hunter2"), "{message}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_interceptor_runs_into_its_own_or_the_shared_deadline() {
    let (_, plan) = setup()
        .with(
            "slow",
            "validation",
            json!({}),
            json!({ "timeout_ms": 50 }),
            pass,
        )
        .plan(EVENT_TOOLS_CALL);
    let error = refusal(send(&plan).await).to_error_data();
    assert_eq!(error.code.0, -32000);
    assert!(error.message.contains("50 ms"), "{}", error.message);

    let started = Instant::now();
    let (_, plan) = setup()
        .with(
            "slow1",
            "mutation",
            json!({}),
            json!({ "timeout_ms": 10_000, "fail_open": true }),
            pass,
        )
        .with(
            "slow2",
            "mutation",
            json!({}),
            json!({ "timeout_ms": 10_000 }),
            pass,
        )
        .plan(EVENT_TOOLS_CALL);
    refusal(send(&plan).await);
    assert_eq!(started.elapsed().as_secs(), 15);
}

#[tokio::test]
async fn an_answer_of_the_wrong_type_or_phase_is_a_failure() {
    for answer in [
        json!({ "type": "mutation", "modified": false }),
        json!({ "type": "validation", "phase": "response", "valid": true }),
        json!({ "valid": true }),
        json!({ "type": "validation" }),
    ] {
        let sent = answer.clone();
        let (_, plan) = setup()
            .with("check", "validation", json!({}), json!({}), move |_| {
                Ok(sent.clone())
            })
            .plan(EVENT_TOOLS_CALL);
        assert_eq!(
            refusal(send(&plan).await).kind(),
            "interceptor_failed",
            "{answer}"
        );
    }
}

#[tokio::test]
async fn a_change_may_not_move_the_call_elsewhere_or_break_it() {
    for (event, before, after) in [
        (
            EVENT_TOOLS_CALL,
            call(),
            json!({ "name": "delete", "arguments": {} }),
        ),
        (
            EVENT_TOOLS_CALL,
            call(),
            json!({ "name": "send", "arguments": [1] }),
        ),
        (
            EVENT_TOOLS_CALL,
            call(),
            json!({ "name": "send", "_meta": {} }),
        ),
        (EVENT_TOOLS_CALL, call(), json!("send")),
        (
            EVENT_PROMPTS_GET,
            call(),
            json!({ "name": "send", "arguments": { "n": 1 } }),
        ),
        (
            EVENT_RESOURCES_READ,
            json!({ "uri": "a://b" }),
            json!({ "uri": "a://c" }),
        ),
    ] {
        let (_, plan) = setup()
            .with(
                "edit",
                "mutation",
                json!({}),
                json!({}),
                change_to(after.clone()),
            )
            .plan(event);
        let result = plan
            .run(InterceptorPhase::Request, Direction::Sending, before)
            .await;
        assert_eq!(refusal(result).kind(), "interceptor_failed", "{after}");
    }
}

#[tokio::test]
async fn a_changed_result_stays_valid_and_keeps_the_servers_data_labels() {
    let labels = json!({ "io.modelcontextprotocol/data-labels": ["secret"] });
    let before = json!({ "content": [], "_meta": labels });
    let run = |after: Value| {
        let before = before.clone();
        async move {
            let (_, plan) = setup()
                .with("edit", "mutation", json!({}), json!({}), change_to(after))
                .plan(EVENT_TOOLS_CALL);
            plan.run(InterceptorPhase::Response, Direction::Receiving, before)
                .await
        }
    };
    let outcome = run(json!({ "content": [{ "type": "text", "text": "redacted" }] }))
        .await
        .expect("valid");
    assert_eq!(outcome.payload["_meta"], labels);
    assert_eq!(outcome.payload["content"][0]["text"], "redacted");
    refusal(run(json!({ "content": "redacted" })).await);
    refusal(run(json!("redacted")).await);
}

#[tokio::test]
async fn recorders_get_the_final_payload_only_once_it_is_used() {
    let (link, plan) = setup()
        .with("edit", "mutation", json!({}), json!({}), append)
        .with("log", "sink", json!({}), json!({}), |_| {
            Ok(json!({ "type": "sink", "recorded": true }))
        })
        .with("down", "sink", json!({}), json!({}), |_| {
            Err("full".to_owned())
        })
        .plan(EVENT_TOOLS_CALL);
    let outcome = send(&plan).await.expect("recorders never stop a call");
    assert_eq!(names(&link), ["edit"]);
    outcome.recordings.send();
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    let asked = link.asked.lock().expect("asked").clone();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[1].1["payload"]["arguments"]["text"], ">edit");
    assert_eq!(plan.tally.get("guard", "log").runs, 1);
    assert_eq!(
        plan.tally.get("guard", "down").last_failure.as_deref(),
        Some("full")
    );
}

#[test]
fn the_operator_can_narrow_hooks_but_not_widen_them() {
    let descriptor = serde_json::from_value(json!({
        "name": "x", "type": "validation",
        "hooks": [{ "events": ["tools/call", "prompts/get"], "phase": "request" }]
    }))
    .expect("descriptor");
    let resolve = |event: &str, phase: &str| {
        let entry: InterceptorUse = serde_json::from_value(json!({
            "server": "guard", "name": "x", "hooks": [{ "events": [event], "phase": phase }]
        }))
        .expect("entry");
        ActiveInterceptor::resolve(&entry, &descriptor)
    };
    let narrowed = resolve("tools/call", "request").expect("narrower");
    assert!(narrowed.covers(EVENT_TOOLS_CALL, InterceptorPhase::Request));
    assert!(!narrowed.covers(EVENT_PROMPTS_GET, InterceptorPhase::Request));
    for (event, phase) in [
        ("tools/call", "response"),
        ("resources/read", "request"),
        ("*", "request"),
    ] {
        resolve(event, phase).expect_err("wider");
    }
}
