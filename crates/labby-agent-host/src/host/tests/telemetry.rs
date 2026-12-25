//! OpenTelemetry data over a connection.

use super::*;

const SESSION: &str = "ahp-session:/s1";
const SIGNALS: [&str; 3] = ["ahp-otlp://logs", "ahp-otlp://traces", "ahp-otlp://metrics"];

async fn client(host: &TestHost, owner: &str, id: &str, channels: &[&str]) -> Client {
    let mut client = Client::new(host, owner);
    client.initialize(id).await;
    for channel in channels {
        let answer = client.call("subscribe", json!({"channel": channel})).await;
        assert_eq!(answer["result"]["snapshot"]["state"], json!({}), "{answer}");
    }
    client
}

/// What came on a telemetry channel.
fn exported(client: &Client, channel: &str) -> Vec<Value> {
    let all = client.seen.iter().map(|message| &message["params"]);
    let own = all.filter(|params| params["channel"] == channel);
    own.map(|params| params["payload"].clone()).collect()
}

fn records(client: &Client, channel: &str) -> Vec<Value> {
    exported(client, channel)
        .iter()
        .map(|payload| payload["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].clone())
        .collect()
}

fn bodies(client: &Client, channel: &str) -> Vec<String> {
    let text = |record: &Value| record["body"]["stringValue"].as_str().unwrap().to_owned();
    records(client, channel).iter().map(text).collect()
}

fn attribute(of: &Value, key: &str) -> Value {
    let all = of["attributes"].as_array().unwrap();
    let found = all.iter().find(|attribute| attribute["key"] == key);
    found.map_or(Value::Null, |found| found["value"]["stringValue"].clone())
}

/// A turn with two tool calls that ends with `end`.
fn run(host: &TestHost, chat: &str, id: &str, end: Value) {
    let mut start = turn(id);
    start["message"]["text"] = json!("PRIVATE question");
    let call = |call: &str, name: &str| {
        json!({"type": "chat/toolCallStart", "turnId": id, "toolCallId": call,
            "toolName": name, "displayName": "PRIVATE command",
            "_meta": {"labby": {"unnamed": name == "PRIVATE-command"}}})
    };
    let ready = |call: &str| {
        json!({"type": "chat/toolCallReady", "turnId": id, "toolCallId": call,
            "invocationMessage": "PRIVATE", "confirmed": "not-needed"})
    };
    let done = |call: &str, success: bool| {
        json!({"type": "chat/toolCallComplete", "turnId": id, "toolCallId": call,
            "result": {"success": success, "pastTenseMessage": "PRIVATE result"}})
    };
    for action in [
        start,
        call("a", "Bash"),
        ready("a"),
        done("a", true),
        call("b", "PRIVATE-command"),
        ready("b"),
        done("b", false),
        json!({"type": "chat/usage", "turnId": id,
            "usage": {"inputTokens": 70, "outputTokens": 9, "model": "m1"}}),
        end,
    ] {
        let action = serde_json::from_value(action).unwrap();
        host.dispatcher().dispatch(chat, action).unwrap();
    }
}

fn completed(id: &str) -> Value {
    json!({"type": "chat/turnComplete", "turnId": id, "duration": 1500})
}

#[tokio::test]
async fn an_owner_sees_what_ran_and_no_text_of_it() {
    let (host, ..) = host(Limits::default());
    let mut channels = SIGNALS.to_vec();
    channels.extend(["ahp-otlp://logs?level=info", "ahp-otlp://logs?level=ERROR"]);
    let mut alice = client(&host, "alice", "c1", &channels).await;
    let mut mallory = client(&host, "mallory", "c1", &channels).await;
    let chat = ready_session(&mut alice, SESSION).await;
    run(&host, &chat, "t1", completed("t1"));
    let failed = json!({"type": "chat/error", "turnId": "t2", "duration": 5,
        "part": {"kind": "error", "error": {"errorType": "provider", "message": "PRIVATE"}}});
    run(&host, &chat, "t2", failed);
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    mallory
        .call("ping", json!({"channel": "ahp-root://"}))
        .await;

    let tools = [
        "tool call started",
        "tool call completed",
        "tool call started",
        "tool call failed",
    ];
    let mut all = vec!["session ready", "turn started"];
    all.extend(tools);
    all.extend(["turn completed", "turn started"]);
    all.extend(tools);
    all.push("turn failed");
    assert_eq!(bodies(&alice, SIGNALS[0]), all);
    assert_eq!(
        bodies(&alice, "ahp-otlp://logs?level=info"),
        [
            "session ready",
            "turn started",
            "tool call failed",
            "turn completed",
            "turn started",
            "tool call failed",
            "turn failed"
        ]
    );
    assert_eq!(
        bodies(&alice, "ahp-otlp://logs?level=ERROR"),
        ["tool call failed", "tool call failed", "turn failed"]
    );
    let logs = records(&alice, SIGNALS[0]);
    let (first, second, last) = (&logs[2], &logs[4], &logs[12]);
    assert_eq!(first["severityNumber"], 5);
    assert_eq!(first["severityText"], "DEBUG");
    assert_eq!(attribute(first, "ahp.session.id"), "s1");
    assert_eq!(attribute(first, "ahp.turn.id"), "t1");
    assert_eq!(attribute(first, "ahp.tool_call.id"), "a");
    assert_eq!(attribute(first, "tool.name"), "Bash");
    // Its name is only its title.
    assert_eq!(attribute(second, "tool.name"), Value::Null);
    assert_eq!(last["severityText"], "ERROR");
    assert_eq!(attribute(last, "error.type"), "provider");

    let traces = exported(&alice, SIGNALS[1]);
    assert_eq!(traces.len(), 2);
    let resource = &traces[0]["resourceSpans"][0]["resource"];
    assert_eq!(attribute(resource, "service.name"), "labby-agent-host");
    let span = &traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    let number = |value: &Value| value.as_str().unwrap().parse::<u64>().unwrap();
    let took = number(&span["endTimeUnixNano"]) - number(&span["startTimeUnixNano"]);
    assert_eq!(took, 1_500_000_000);
    assert_eq!(span["traceId"].as_str().unwrap().len(), 32);
    assert_eq!(span["spanId"].as_str().unwrap().len(), 16);
    assert_eq!(span.get("status"), None);
    assert_eq!(attribute(span, "ahp.turn.state"), "complete");
    assert_eq!(attribute(span, "ahp.chat.id"), chat["ahp-chat:/".len()..]);
    assert_eq!(attribute(span, "gen_ai.response.model"), "m1");
    let span = &traces[1]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["status"]["code"], 2);

    let metrics = exported(&alice, SIGNALS[2]);
    assert_eq!(metrics.len(), 2);
    let metrics = &metrics[0]["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
    assert_eq!(metrics[0]["name"], "ahp.turn.duration");
    assert_eq!(metrics[0]["sum"]["dataPoints"][0]["asInt"], "1500");
    let tokens = &metrics[1]["sum"]["dataPoints"];
    assert_eq!(tokens[0]["asInt"], "70");
    assert_eq!(attribute(&tokens[0], "gen_ai.token.type"), "input");
    assert_eq!(tokens[1]["asInt"], "9");
    assert_eq!(attribute(&tokens[1], "ahp.turn.id"), "t1");

    for channel in &channels {
        assert_eq!(exported(&mallory, channel), [Value::Null; 0], "{channel}");
        for payload in exported(&alice, channel) {
            assert!(!payload.to_string().contains("PRIVATE"), "{payload}");
        }
    }
}

#[tokio::test]
async fn telemetry_channels_are_the_ones_the_host_names() {
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice");
    let answer = alice.initialize("c1").await;
    assert_eq!(
        answer["result"]["telemetry"],
        json!({"logs": "ahp-otlp://logs{?level}", "traces": SIGNALS[1], "metrics": SIGNALS[2]})
    );
    for channel in [
        "ahp-otlp://logs?level=loud",
        "ahp-otlp://logs?level=",
        "ahp-otlp://traces?level=info",
        "ahp-otlp://none",
        "ahp-canvas:/c1",
    ] {
        let answer = alice.call("subscribe", json!({"channel": channel})).await;
        assert_eq!(answer["error"]["code"], -32008, "{answer}");
        let why = answer["error"]["message"].as_str().unwrap();
        assert_eq!(why.contains("canvases"), channel.contains("canvas"));
        assert_eq!(why.contains("?level="), channel.contains("otlp"));
    }
    // A new connection that asks for one is refused too: a channel left out
    // would look like one without a snapshot.
    let asks = json!(["ahp-root://", "ahp-otlp://logs?level=loud"]);
    for (method, params) in [
        (
            "initialize",
            json!({"channel": "ahp-root://", "clientId": "c2",
            "protocolVersions": ["1.1.0"], "initialSubscriptions": asks}),
        ),
        (
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c2",
            "lastSeenServerSeq": 0, "subscriptions": asks}),
        ),
    ] {
        let answer = Client::new(&host, "alice").call(method, params).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
        let why = answer["error"]["message"].as_str().unwrap();
        assert!(why.contains("?level="), "{why}");
    }
    // A client cannot send any.
    alice
        .call("subscribe", json!({"channel": SIGNALS[0]}))
        .await;
    alice.dispatch(SIGNALS[0], 1, turn("t1")).await;
    let echo = alice
        .wait(|m| m["params"]["origin"]["clientSeq"] == 1)
        .await;
    assert!(echo["params"]["rejectionReason"].is_string(), "{echo}");
}

#[tokio::test]
async fn telemetry_goes_on_after_a_reconnect_without_what_was_missed() {
    let (host, ..) = host(Limits::default());
    let mut alice = client(&host, "alice", "c1", &SIGNALS[..2]).await;
    let chat = ready_session(&mut alice, SESSION).await;
    drop(alice);
    run(&host, &chat, "t1", completed("t1"));
    let mut again = Client::new(&host, "alice");
    let limits = json!({"receive": {"windowBytes": 8192, "maxFrameBytes": 8192}});
    let answer = again
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": 1,
                "subscriptions": SIGNALS[..2],
                "windows": {"items": [{"channel": SIGNALS[1], "flowControl": limits}]}}),
        )
        .await;
    assert_eq!(answer["result"]["missing"], json!([]), "{answer}");
    let kept = &answer["result"]["windows"]["items"];
    assert_eq!(kept[0]["recovery"], "live", "{answer}");
    run(&host, &chat, "t2", completed("t2"));
    again.call("ping", json!({"channel": "ahp-root://"})).await;
    again.wait(|m| m["method"] == "otlp/exportTraces").await;
    assert_eq!(bodies(&again, SIGNALS[0]).len(), 6);
    let traces = exported(&again, SIGNALS[1]);
    assert_eq!(traces.len(), 1);
    let span = &traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(attribute(span, "ahp.turn.id"), "t2");
    // None comes after an unsubscribe.
    for channel in &SIGNALS[..2] {
        again
            .send(
                json!({"jsonrpc": "2.0", "method": "unsubscribe", "params": {"channel": channel}}),
            )
            .await;
    }
    again.call("ping", json!({"channel": "ahp-root://"})).await;
    again.seen.clear();
    run(&host, &chat, "t3", completed("t3"));
    again.call("ping", json!({"channel": "ahp-root://"})).await;
    assert_eq!(exported(&again, SIGNALS[0]), [Value::Null; 0]);
}

/// Apply raw actions to a chat.
fn apply(host: &TestHost, chat: &str, actions: &[Value]) {
    for action in actions {
        let action = serde_json::from_value(action.clone()).unwrap();
        host.dispatcher().dispatch(chat, action).unwrap();
    }
}

fn spans(client: &Client) -> Vec<Value> {
    exported(client, SIGNALS[1])
        .iter()
        .map(|payload| payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0].clone())
        .collect()
}

fn tokens(client: &Client) -> Vec<String> {
    exported(client, SIGNALS[2])
        .iter()
        .flat_map(|payload| {
            let all = &payload["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
            let points = all[1]["sum"]["dataPoints"].as_array().cloned();
            points.unwrap_or_default()
        })
        .map(|point| point["asInt"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_resumed_turn_adds_only_what_is_new() {
    let (host, ..) = host(Limits::default());
    let mut alice = client(&host, "alice", "c1", &SIGNALS).await;
    let chat = ready_session(&mut alice, SESSION).await;
    let usage = |input: i64, output: i64| {
        json!({"type": "chat/usage", "turnId": "t1",
            "usage": {"inputTokens": input, "outputTokens": output}})
    };
    let mut start = turn("t1");
    start["startedAt"] = json!("2026-12-19T00:00:00Z");
    let failed = json!({"type": "chat/error", "turnId": "t1", "duration": 600_000, "part":
        {"kind": "error", "resumable": true, "error": {"errorType": "gone", "message": ""}}});
    apply(
        &host,
        &chat,
        &[
            start,
            usage(1000, 100),
            failed,
            json!({"type": "chat/turnResume", "turnId": "t1"}),
            usage(1005, 101),
            completed("t1"),
        ],
    );
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    let said = [
        "turn started",
        "turn failed",
        "turn resumed",
        "turn completed",
    ];
    assert_eq!(bodies(&alice, SIGNALS[0])[1..], said);
    assert_eq!(tokens(&alice), ["1000", "100", "5", "1"]);
    let spans = spans(&alice);
    let number = |value: &Value| value.as_str().unwrap().parse::<u64>().unwrap();
    assert!(number(&spans[1]["startTimeUnixNano"]) >= number(&spans[0]["endTimeUnixNano"]));
}

#[tokio::test]
async fn a_turn_is_told_once_and_always_ends() {
    let (host, ..) = host(Limits::default());
    let mut alice = client(&host, "alice", "c1", &SIGNALS).await;
    let chat = ready_session(&mut alice, SESSION).await;
    // As when the agent refuses to go back: the open turn is opened again.
    let cut = json!({"type": "chat/truncated"});
    let loaded = json!({"type": "chat/turnsLoaded", "turns": []});
    apply(&host, &chat, &[turn("t1"), cut, loaded, turn("t1")]);
    // Times OTLP has no number for give no span, and a notice is no turn.
    apply(&host, &chat, &[completed("t1")]);
    for (id, at) in [
        ("t2", "1960-01-01T00:00:00Z"),
        ("t3", "2600-01-01T00:00:00Z"),
    ] {
        let mut start = turn(id);
        start["startedAt"] = json!(at);
        apply(&host, &chat, &[start, completed(id)]);
    }
    apply(&host, &chat, &[turn("notice-1"), completed("notice-1")]);
    // Names that are no names are left out.
    apply(&host, &chat, &[turn("rm -rf /private")]);
    alice
        .call("disposeSession", json!({"channel": SESSION}))
        .await;
    let pair = ["turn started", "turn completed"];
    let mut expected = [pair, pair, pair].concat();
    expected.extend(["turn started", "turn cancelled"]);
    assert_eq!(bodies(&alice, SIGNALS[0])[1..], expected);
    let logs = records(&alice, SIGNALS[0]);
    assert_eq!(attribute(&logs[7], "ahp.turn.id"), Value::Null);
    let spans = spans(&alice);
    assert_eq!(spans.len(), 2);
    assert_eq!(attribute(&spans[1], "ahp.turn.state"), "cancelled");
}

#[tokio::test]
async fn telemetry_nobody_takes_is_dropped_and_forces_no_snapshot() {
    let limits = Limits {
        replay_bytes: 40_000,
        ..Limits::default()
    };
    let (host, ..) = host(limits);
    let mut alice = client(&host, "alice", "c1", &[]).await;
    let chat = ready_session(&mut alice, SESSION).await;
    let offer = json!({"receive": {"windowBytes": 1024, "maxFrameBytes": 1024}});
    let params = json!({"channel": SIGNALS[0], "flowControl": offer});
    alice.call("subscribe", params).await;
    for n in 0..40 {
        let id = format!("t{n}");
        apply(&host, &chat, &[turn(&id), completed(&id)]);
    }
    let pong = alice.call("ping", json!({"channel": "ahp-root://"})).await;
    assert!(pong.get("error").is_none(), "{pong}");
    let waiting = host.dispatcher().lock().waiting_on_windows();
    assert!(waiting > 0 && waiting <= 20_000, "{waiting}");
    let snapshot = alice.call("subscribe", json!({"channel": SESSION})).await;
    let seen = snapshot["result"]["snapshot"]["fromSeq"].clone();
    drop(alice);
    let mut again = Client::new(&host, "alice");
    let back = json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": seen,
        "subscriptions": [SESSION, SIGNALS[0], SIGNALS[1]]});
    let answer = again.call("reconnect", back).await;
    assert_eq!(answer["result"]["type"], "replay", "{answer}");
    apply(&host, &chat, &[turn("last"), completed("last")]);
    again.call("ping", json!({"channel": "ahp-root://"})).await;
    assert_eq!(
        bodies(&again, SIGNALS[0]),
        ["turn started", "turn completed"]
    );
    assert_eq!(spans(&again).len(), 1);
}
