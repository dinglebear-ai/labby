use super::*;
use crate::host::backlog::Backlog;

const CHANNEL: &str = "ahp-terminal:/t1";
const OUTPUT: &str = r#"{"jsonrpc":"2.0","method":"action","params":{"channel":"ahp-terminal:/t1","action":{"type":"terminal/data","data":"Hello\r\n"},"serverSeq":6}}"#;

const fn window(bytes: u64, frame: u64) -> Window {
    Window { bytes, frame }
}

/// A subscription whose `subscribe` result has gone out.
fn opened(window: Window, first: &str) -> Windows {
    let windows = Windows::default();
    windows.open(CHANNEL, window, Some(first.to_owned()), Vec::new());
    open_all(&windows);
    windows
}

fn open_all(windows: &Windows) {
    for out in windows.take_opened() {
        if let Out::Opened(opened) = out {
            windows.opened(opened);
        }
    }
}

fn drain(windows: &Windows) -> Vec<String> {
    std::iter::from_fn(|| windows.next()).collect()
}

fn data_of(frame: &str) -> (String, bool) {
    let frame: Value = serde_json::from_str(frame).unwrap();
    assert_eq!(frame["method"], "channel/frame", "{frame}");
    let data = frame["params"]["data"].as_str().unwrap().to_owned();
    assert_ne!(data, "");
    (data, frame["params"]["final"] == true)
}

#[test]
fn sizes_are_the_specifications() {
    assert_eq!(size(OUTPUT), 284);
    assert_eq!(size("A"), 2);
    assert_eq!(size("é"), 2);
    assert_eq!(size("😀"), 4);
    // The two frames the specification cuts this message into.
    let at = OUTPUT.find(r#""action":{"#).unwrap();
    assert_eq!(size(&frame_text(CHANNEL, &OUTPUT[..at], false)), 360);
    assert_eq!(size(&frame_text(CHANNEL, &OUTPUT[at..], true)), 374);
}

#[test]
fn an_offer_is_lowered_and_never_raised() {
    let offer = |window_bytes, max_frame_bytes| {
        Window::accept(
            CHANNEL,
            &ChannelReceiveLimits {
                window_bytes,
                max_frame_bytes,
            },
        )
    };
    assert_eq!(offer(512, 1024), Ok(Some(window(512, 1024))));
    assert_eq!(offer(i64::MAX, i64::MAX), Ok(Some(MOST_CLIENT_RECEIVE)));
    assert!(offer(0, 1024).is_err());
    assert!(offer(-1, 1024).is_err());
    assert!(offer(512, 1023).is_err());
    // A frame of this channel has no room left for its data.
    let long = format!("ahp-terminal:/{}", "x".repeat(500));
    let small = ChannelReceiveLimits {
        window_bytes: 512,
        max_frame_bytes: 1024,
    };
    assert_eq!(Window::accept(&long, &small), Ok(None));
}

#[test]
fn frames_keep_to_the_limits_and_join_to_the_message() {
    let text = json!({"text": "a\"b\\c\n é 😀 \u{1}".repeat(400)}).to_string();
    for frame in [1024, 1026, 1500, 4096] {
        let limits = window(3000, frame);
        let windows = opened(limits, &text);
        let (mut joined, mut sent, mut consumed) = (String::new(), 0, 0);
        loop {
            let out = drain(&windows);
            assert!(!out.is_empty(), "stuck after {sent} bytes");
            let mut last = false;
            for message in out {
                assert!(sent - consumed < limits.bytes, "sent into a full window");
                assert!(size(&message) <= frame);
                sent += size(&message);
                let (data, done) = data_of(&message);
                joined.push_str(&data);
                last = done;
            }
            if last {
                break;
            }
            assert!(sent - consumed >= limits.bytes, "stopped with room left");
            consumed = sent;
            assert!(windows.credit(CHANNEL, consumed));
        }
        assert_eq!(joined, text);
        assert_eq!(drain(&windows).len(), 0);
    }
}

#[test]
fn a_message_that_fits_a_frame_goes_whole_past_the_window() {
    let windows = opened(window(512, 1024), &"s".repeat(260));
    assert_eq!(drain(&windows), vec!["s".repeat(260)]);
    assert_eq!(windows.push(CHANNEL, OUTPUT, None, 1 << 20), Pushed::Waits);
    assert_eq!(drain(&windows).len(), 0);
    // Part of the credit is enough: 500 of 512 bytes are outstanding.
    assert!(windows.credit(CHANNEL, 20));
    assert_eq!(drain(&windows), vec![OUTPUT.to_owned()]);
}

#[test]
fn credit_only_goes_up_and_never_past_what_was_sent() {
    let windows = opened(window(512, 1024), &"s".repeat(300));
    assert_eq!(drain(&windows).len(), 1);
    assert!(windows.credit(CHANNEL, 600));
    assert!(windows.credit(CHANNEL, 10));
    windows.push(CHANNEL, &"a".repeat(300), None, 1 << 20);
    assert_eq!(drain(&windows).len(), 1);
    // 1200 bytes were sent. More than that earns no extra room.
    assert!(!windows.credit(CHANNEL, 1_000_000));
    windows.push(CHANNEL, &"b".repeat(300), None, 1 << 20);
    windows.push(CHANNEL, &"c".repeat(300), None, 1 << 20);
    assert_eq!(drain(&windows), vec!["b".repeat(300)]);
}

#[test]
fn subscriptions_take_turns() {
    let windows = Windows::default();
    let big = "x".repeat(4000);
    for channel in ["a", "b"] {
        windows.open(
            channel,
            window(1 << 20, 1024),
            Some(big.clone()),
            Vec::new(),
        );
    }
    open_all(&windows);
    let order: Vec<String> = drain(&windows)
        .iter()
        .map(|frame| {
            let frame: Value = serde_json::from_str(frame).unwrap();
            frame["params"]["channel"].as_str().unwrap().to_owned()
        })
        .collect();
    assert!(order.len() > 10);
    assert!(order.windows(2).all(|pair| pair[0] != pair[1]), "{order:?}");
}

fn delta(seq: u64, part: &str, content: &str) -> Value {
    json!({
        "channel": "ahp-chat:/c",
        "action": {"type": "chat/delta", "turnId": "t", "partId": part, "content": content},
        "serverSeq": seq,
    })
}

#[test]
fn text_that_waits_becomes_one_message() {
    let windows = opened(window(10, 1024), "snapshot");
    assert_eq!(drain(&windows).len(), 1);
    let push = |envelope: &Value| {
        let text = super::super::state::notification("action", envelope.clone());
        windows.push(CHANNEL, &text, Some(envelope), 1 << 20)
    };
    push(&delta(5, "p", "one "));
    push(&delta(7, "p", "\"two\""));
    // Another part, more than text, and an answer to a client stay apart.
    push(&delta(8, "q", "three"));
    let mut meta = delta(9, "q", "four");
    meta["action"]["_meta"] = json!({"from": "x"});
    push(&meta);
    let mut origin = delta(10, "q", "five");
    origin["origin"] = json!({"clientId": "c", "clientSeq": 1});
    push(&origin);
    push(&delta(11, "q", "six"));
    let mut got = Vec::new();
    let mut total = size("snapshot");
    while got.len() < 5 {
        windows.credit(CHANNEL, total);
        let message = windows.next().unwrap();
        total += size(&message);
        let message: Value = serde_json::from_str(&message).unwrap();
        got.push((
            message["params"]["serverSeq"].as_u64().unwrap(),
            message["params"]["action"]["content"]
                .as_str()
                .unwrap()
                .to_owned(),
        ));
    }
    let want = [
        (7, "one \"two\""),
        (8, "three"),
        (9, "four"),
        (10, "five"),
        (11, "six"),
    ];
    assert_eq!(got, want.map(|(seq, text)| (seq, text.to_owned())));
    windows.credit(CHANNEL, total);
    assert!(windows.next().is_none());
}

#[test]
fn what_waits_is_bounded_over_all_subscriptions() {
    let windows = Windows::default();
    for channel in ["a", "b"] {
        windows.open(channel, window(1, 1024), Some("s".into()), Vec::new());
    }
    open_all(&windows);
    assert_eq!(drain(&windows).len(), 2);
    let text = "x".repeat(100);
    assert_eq!(windows.push("a", &text, None, 250), Pushed::Waits);
    assert_eq!(windows.push("b", &text, None, 250), Pushed::Waits);
    assert_eq!(windows.push("a", &text, None, 250), Pushed::Overflow);
    // A subscription that ends no longer counts.
    windows.close("a");
    assert_eq!(windows.push("a", &text, None, 250), Pushed::Ordinary);
    assert_eq!(windows.push("b", &text, None, 250), Pushed::Waits);
    // Neither does what was sent.
    windows.credit("b", 2);
    assert_eq!(windows.next().as_deref(), Some(text.as_str()));
    assert_eq!(windows.push("b", &text, None, 250), Pushed::Waits);
    assert_eq!(windows.push("b", &text, None, 250), Pushed::Overflow);
}

#[test]
fn joined_text_counts_as_it_waits() {
    let windows = opened(window(1, 1024), "s");
    drain(&windows);
    let part = delta(1, "p", &"\"".repeat(100));
    let text = super::super::state::notification("action", part.clone());
    let pushes = (0..100)
        .take_while(|_| windows.push(CHANNEL, &text, Some(&part), 2000) == Pushed::Waits)
        .count();
    // Each quote is two bytes in the message.
    assert!((5..=9).contains(&pushes), "{pushes}");
    windows.credit(CHANNEL, u64::MAX);
    assert_eq!(windows.lock().subs[CHANNEL].queue.len(), 1);
    while windows.next().is_some() {
        windows.credit(CHANNEL, 1 << 40);
    }
    assert_eq!(windows.waiting(), 0);
}

#[test]
fn a_changed_subscription_goes_on_counting() {
    let windows = opened(window(600, 1024), &"s".repeat(300));
    assert_eq!(drain(&windows).len(), 1);
    windows.push(CHANNEL, "old", None, 1 << 20);
    windows.open(CHANNEL, window(2000, 1024), Some("new".into()), Vec::new());
    // The new limits and snapshot wait for the result.
    assert_eq!(drain(&windows).len(), 0);
    open_all(&windows);
    assert_eq!(drain(&windows), vec!["old", "new"]);
    let left = 2000 - 600 - size("oldnew");
    windows.push(
        CHANNEL,
        &"x".repeat(usize::try_from(left / 2).unwrap()),
        None,
        1 << 20,
    );
    windows.push(CHANNEL, "over", None, 1 << 20);
    let text = drain(&windows);
    assert!(!text.contains(&"over".to_owned()), "{text:?}");
}

#[test]
fn a_late_result_does_not_open_a_later_subscription() {
    let windows = Windows::default();
    windows.open(CHANNEL, window(512, 1024), Some("first".into()), Vec::new());
    let first = windows.take_opened();
    windows.close(CHANNEL);
    windows.open(
        CHANNEL,
        window(512, 1024),
        Some("second".into()),
        Vec::new(),
    );
    for out in first {
        if let Out::Opened(opened) = out {
            windows.opened(opened);
        }
    }
    assert!(windows.next().is_none());
    open_all(&windows);
    assert_eq!(windows.next().as_deref(), Some("second"));
}

#[tokio::test]
async fn the_socket_gets_the_result_first_and_no_window_overtakes_it() {
    let (tx, rx) = mpsc::channel(16);
    let windows = Arc::new(Windows::default());
    let mut outbound = Outbound::new(rx, Arc::clone(&windows));
    windows.open(
        CHANNEL,
        window(1 << 20, 1024),
        Some("w1".into()),
        Vec::new(),
    );
    windows.push(CHANNEL, "w2", None, 1 << 20);
    windows.push(CHANNEL, "w3", None, 1 << 20);
    for text in ["before", "result"] {
        tx.try_send(Out::Text(Backlog::default().answer(Arc::new(text.into()))))
            .unwrap();
    }
    for out in windows.take_opened() {
        tx.try_send(out).unwrap();
    }
    for text in ["o1", "o2"] {
        tx.try_send(Out::Text(Backlog::default().answer(Arc::new(text.into()))))
            .unwrap();
    }
    let mut got = Vec::new();
    while got.len() < 7 {
        got.push(outbound.recv().await.unwrap());
    }
    assert_eq!(got[..2], ["before", "result"]);
    assert_eq!(got[2..], ["o1", "o2", "w1", "w2", "w3"]);
    // A push and a credit each wake a socket that waits.
    let waiting = tokio::spawn(async move {
        let text = outbound.recv().await;
        (text, outbound)
    });
    tokio::task::yield_now().await;
    windows.push(CHANNEL, "w4", None, 1 << 20);
    let (text, mut outbound) = waiting.await.unwrap();
    assert_eq!(text.as_deref(), Some("w4"));
    windows.push(CHANNEL, "never", None, 1 << 20);
    windows.clear();
    drop(tx);
    assert_eq!(outbound.recv().await, None);
}

#[tokio::test]
async fn a_dropped_receive_loses_nothing() {
    let (tx, rx) = mpsc::channel(16);
    let windows = Arc::new(Windows::default());
    let mut outbound = Outbound::new(rx, Arc::clone(&windows));
    let short = std::time::Duration::from_millis(5);
    assert!(tokio::time::timeout(short, outbound.recv()).await.is_err());
    windows.open(CHANNEL, window(512, 1024), Some("w".into()), Vec::new());
    for out in windows.take_opened() {
        tx.try_send(out).unwrap();
    }
    assert_eq!(outbound.recv().await.as_deref(), Some("w"));
}

fn frame(data: &str, last: bool) -> Value {
    json!({"channel": CHANNEL, "data": data, "final": last})
}

#[test]
fn frames_from_a_client_join_once_they_are_all_here() {
    let mut incoming = Incoming::default();
    let (first, last) = OUTPUT.split_at(50);
    assert_eq!(
        incoming.receive("channel/frame", &frame(first, false), 10, 1 << 20),
        Ok(Received::Part)
    );
    assert_eq!(incoming.held(), 100);
    assert_eq!(
        incoming.receive("channel/frame", &frame(last, true), 10, 1 << 20),
        Ok(Received::Joined(serde_json::from_str(OUTPUT).unwrap()))
    );
    assert_eq!(incoming.held(), 0);
    assert_eq!(
        incoming.receive("dispatchAction", &json!({}), 10, 1 << 20),
        Ok(Received::Whole)
    );
}

#[test]
fn a_client_that_breaks_the_rules_is_refused() {
    let refused = |method: &str, params: &Value, bytes: u64, room: usize| {
        let mut incoming = Incoming::default();
        incoming.receive(method, params, bytes, room).unwrap_err()
    };
    let room = 1 << 20;
    let whole = |text: &str| refused("channel/frame", &frame(text, true), 1, room);
    assert!(refused("dispatchAction", &json!({}), HOST_RECEIVE.frame + 1, room).contains("larger"));
    assert!(whole("").contains("no data"));
    assert!(refused("channel/frame", &frame("abcdef", false), 1, 11).contains("too large"));
    assert!(whole("{").contains("not JSON"));
    for inner in [
        json!({"id": 1, "method": "ping", "params": {"channel": CHANNEL}}),
        json!({"method": "channel/credit", "params": {"channel": CHANNEL}}),
        json!({"method": "unsubscribe", "params": {"channel": CHANNEL}}),
        json!({"method": "channel/frame", "params": {"channel": CHANNEL}}),
        json!([]),
    ] {
        assert!(
            whole(&inner.to_string()).contains("not a data message"),
            "{inner}"
        );
    }
    let other = json!({"method": "dispatchAction", "params": {"channel": "ahp-chat:/x"}});
    assert!(whole(&other.to_string()).contains("another channel"));

    let mut incoming = Incoming::default();
    incoming
        .receive("channel/frame", &frame("{", false), 1, room)
        .unwrap();
    assert!(
        incoming
            .receive("dispatchAction", &json!({}), 1, room)
            .unwrap_err()
            .contains("between the frames")
    );
}

#[test]
fn a_client_never_waits_for_credit_the_host_keeps() {
    let mut incoming = Incoming::default();
    let (mut sent, mut consumed) = (0, 0);
    for _ in 0..10_000 {
        assert!(sent - consumed < HOST_RECEIVE.bytes, "the client is stuck");
        let bytes = 7_001;
        sent += bytes;
        incoming
            .receive("dispatchAction", &json!({}), bytes, 0)
            .unwrap();
        if let Some(total) = incoming.release(bytes) {
            assert!(total > consumed && total <= sent);
            consumed = total;
        }
    }
    // Without a release, the window fills and then nothing more may come.
    let mut incoming = Incoming::default();
    let full = (0..1000)
        .take_while(|_| {
            incoming
                .receive("dispatchAction", &json!({}), HOST_RECEIVE.frame, 0)
                .is_ok()
        })
        .count();
    assert_eq!(full as u64, HOST_RECEIVE.bytes / HOST_RECEIVE.frame);
}

#[test]
fn what_was_discarded_no_longer_counts_as_waiting() {
    let windows = Windows::default();
    windows.open(CHANNEL, window(1024, 1024), None, Vec::new());
    for _ in 0..3 {
        assert_eq!(windows.push(CHANNEL, OUTPUT, None, 200), Pushed::Waits);
        windows.discard(CHANNEL);
    }
    open_all(&windows);
    assert_eq!(windows.next(), None);
}

#[test]
fn finish_keeps_the_promised_snapshot_and_obeys_credit_until_clear() {
    let channel = "ahp-changeset:/fixture";
    let snapshot = r#"{"method":"channel/snapshot","params":{"state":{}}}"#;
    let stale = "an unsent change";
    let clear = r#"{"method":"action","params":{"action":{"type":"changeset/cleared"}}}"#;
    let windows = Windows::default();
    assert_eq!(windows.finish(channel, clear, 4096), Pushed::Ordinary);
    windows.open(channel, window(1, 1024), Some(snapshot.into()), vec![]);
    assert_eq!(windows.push(channel, stale, None, 4096), Pushed::Waits);
    assert_eq!(windows.finish(channel, clear, 4096), Pushed::Waits);
    assert_eq!(windows.push(channel, stale, None, 4096), Pushed::Waits);
    assert_eq!(windows.waiting(), snapshot.len() + clear.len());
    assert_eq!(
        windows.next(),
        None,
        "the subscribe result has not gone out"
    );
    open_all(&windows);
    assert_eq!(windows.next().as_deref(), Some(snapshot));
    assert_eq!(windows.waiting(), clear.len());
    assert_eq!(windows.next(), None, "no credit, no clear");
    assert!(windows.credit(channel, size(snapshot)));
    assert_eq!(windows.next().as_deref(), Some(clear));
    assert_eq!(windows.next(), None);
    assert_eq!(windows.waiting(), 0);
    assert!(!windows.lock().subs.contains_key(channel));
}

#[test]
fn finish_completes_only_the_frame_already_in_flight_before_clear() {
    let channel = "ahp-changeset:/fixture";
    let first = json!({"text": "a".repeat(1500)}).to_string();
    let stale = "a wholly unsent change";
    let clear = r#"{"method":"action","params":{"action":{"type":"changeset/cleared"}}}"#;
    let windows = Windows::default();
    windows.open(channel, window(1, 1024), None, vec![]);
    open_all(&windows);
    assert_eq!(windows.push(channel, &first, None, 4096), Pushed::Waits);
    assert_eq!(windows.push(channel, stale, None, 4096), Pushed::Waits);
    let frame = windows.next().unwrap();
    let (mut joined, done) = data_of(&frame);
    assert!(!done);
    let mut sent = size(&frame);
    assert_eq!(windows.finish(channel, clear, 4096), Pushed::Waits);
    assert_eq!(windows.next(), None, "credit has not arrived");
    for _ in 0..8 {
        assert!(windows.credit(channel, sent));
        let frame = windows.next().expect("a bounded next frame");
        assert!(size(&frame) <= 1024);
        let (piece, final_frame) = data_of(&frame);
        joined.push_str(&piece);
        sent += size(&frame);
        if final_frame {
            break;
        }
    }
    assert_eq!(joined, first);
    assert_eq!(
        windows.next(),
        None,
        "the clear must wait for its own credit"
    );
    assert!(windows.credit(channel, sent));
    assert_eq!(windows.next().as_deref(), Some(clear));
    assert_eq!(windows.next(), None);
    assert_eq!(windows.waiting(), 0);
    assert!(!windows.lock().subs.contains_key(channel));
}

#[test]
fn explicit_unsubscribe_or_connection_close_drops_a_waiting_clear() {
    let channel = "ahp-changeset:/fixture";
    let clear = "terminal clear";
    for disconnect in [false, true] {
        let windows = Windows::default();
        windows.open(channel, window(1, 1024), Some("snapshot".into()), vec![]);
        open_all(&windows);
        assert_eq!(windows.next().as_deref(), Some("snapshot"));
        assert_eq!(windows.finish(channel, clear, 100), Pushed::Waits);
        assert_eq!(windows.next(), None);
        if disconnect {
            windows.clear();
        } else {
            windows.cancel_finish(channel);
        }
        assert_eq!(windows.waiting(), 0);
        assert!(windows.credit(channel, size("snapshot")));
        assert_eq!(windows.next(), None);
        assert!(!windows.lock().subs.contains_key(channel));
    }
}

#[test]
fn finishing_snapshots_count_against_the_existing_waiting_limit() {
    let channel = "ahp-changeset:/fixture";
    let windows = Windows::default();
    windows.open(channel, window(1, 1024), Some("snapshot".into()), vec![]);
    assert_eq!(windows.waiting(), 0);
    // A tiny artificial connection budget demonstrates accounting without any load.
    assert_eq!(windows.finish(channel, "clear", 12), Pushed::Overflow);
    assert_eq!(windows.waiting(), 13);
    windows.clear();
    assert_eq!(windows.waiting(), 0);
}
