//! Port forwarding over a connection, to real listeners on this machine.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::host::state::Waits;
use crate::host::window::size;
use crate::test_log::TestLog;

const T1: &str = "ahp-tcp:/t1";
const ROOM: (u64, u64) = (256 << 10, 16 << 10);

fn code(answer: &Value) -> i64 {
    answer["error"]["code"].as_i64().unwrap_or_default()
}

fn flow((window, frame): (u64, u64)) -> Value {
    json!({"receive": {"windowBytes": window, "maxFrameBytes": frame}})
}

async fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

async fn create(client: &mut Client, uri: &str, host: &str, port: u16) -> Value {
    let params = json!({"channel": uri, "host": host, "port": port});
    client.call("createTcpConnection", params).await
}

async fn subscribe(client: &mut Client, uri: &str, limits: (u64, u64)) -> Value {
    let params = json!({"channel": uri, "flowControl": flow(limits)});
    client.call("subscribe", params).await
}

/// An open, subscribed channel and the destination's end of it.
async fn forwarded(client: &mut Client, uri: &str, limits: (u64, u64)) -> TcpStream {
    let (listener, port) = listener().await;
    let answer = create(client, uri, "127.0.0.1", port).await;
    assert_eq!(answer["result"], json!({}), "{answer}");
    let (stream, _) = listener.accept().await.unwrap();
    let answer = subscribe(client, uri, limits).await;
    assert_eq!(
        answer["result"]["flowControl"]["clientReceive"]["windowBytes"], limits.0,
        "{answer}"
    );
    stream
}

async fn alice(host: &TestHost) -> Client {
    let mut alice = Client::new(host, "alice");
    let answer = alice.initialize("c1").await;
    assert_eq!(answer["result"]["tcpConnections"], json!({}));
    alice
}

async fn notify(client: &Client, method: &str, params: Value) {
    client
        .send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
        .await;
}

async fn data(client: &Client, uri: &str, bytes: &[u8]) {
    let params = json!({"channel": uri, "data": STANDARD.encode(bytes)});
    notify(client, "tcp/data", params).await;
}

async fn credit(client: &Client, uri: &str, bytes: u64) {
    let params = json!({"channel": uri, "consumedBytes": bytes});
    notify(client, "channel/credit", params).await;
}

/// The next message as it came; `None` when none comes for a while.
async fn raw(client: &mut Client) -> Option<String> {
    let wait = Duration::from_millis(300);
    let text = tokio::time::timeout(wait, client.conn.outbound.recv()).await;
    text.ok().map(|text| text.expect("connection open"))
}

async fn next_for(client: &mut Client, uri: &str) -> Value {
    loop {
        let message = client.next().await;
        if message["params"]["channel"] == uri && message["method"] != "channel/credit" {
            return message;
        }
    }
}

/// How the destination sees the connection end: `Ok` with all that came, or
/// the reset.
async fn rest(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut all = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut all))
        .await
        .expect("the connection ends in time")?;
    Ok(all)
}

fn set_waits(host: &TestHost, waits: Waits) {
    host.dispatcher().lock().tcp_waits = waits;
}

#[tokio::test]
async fn bytes_go_both_ways_and_each_end_closes_by_itself() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    let first = next_for(&mut alice, T1).await;
    assert_eq!(first["method"], "channel/snapshot");
    assert_eq!(first["params"]["snapshot"]["state"], json!({}));
    assert_eq!(first["params"]["snapshot"]["resource"], T1);

    data(&alice, T1, b"GET / ").await;
    data(&alice, T1, b"HTTP\r\n").await;
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    assert_eq!(rest(&mut destination).await.unwrap(), b"GET / HTTP\r\n");

    destination.write_all(b"Hello").await.unwrap();
    let hello = next_for(&mut alice, T1).await;
    assert_eq!(hello["method"], "tcp/data");
    assert_eq!(hello["params"]["data"], "SGVsbG8=");
    drop(destination);
    assert_eq!(next_for(&mut alice, T1).await["method"], "tcp/eof");
    notify(&alice, "unsubscribe", json!({"channel": T1})).await;

    // The URI is free again.
    forwarded(&mut alice, T1, ROOM).await;
}

#[tokio::test]
async fn a_destination_waits_for_the_client_and_loses_nothing() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut flooded = forwarded(&mut alice, "ahp-tcp:/t2", (1024, 1024)).await;
    let flood = flooded.write_all(&[0; 64 << 20]);
    let stuck = tokio::time::timeout(Duration::from_secs(1), flood).await;
    assert!(stuck.is_err(), "the host held it all");
    notify(&alice, "unsubscribe", json!({"channel": "ahp-tcp:/t2"})).await;
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    let limits = (8192, 2048);
    let mut destination = forwarded(&mut alice, T1, limits).await;
    let sent: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
    let copy = sent.clone();
    let writer = tokio::spawn(async move {
        destination.write_all(&copy).await.unwrap();
    });
    let (mut received, mut consumed, mut got) = (0, 0, Vec::new());
    let mut ended = false;
    while !ended {
        while let Some(text) = raw(&mut alice).await {
            let message: Value = serde_json::from_str(&text).unwrap();
            assert!(received - consumed < limits.0, "sent into a full window");
            assert!(size(&text) <= limits.1, "too large: {}", size(&text));
            received += size(&text);
            match message["method"].as_str().unwrap() {
                "tcp/data" => got.extend(
                    STANDARD
                        .decode(message["params"]["data"].as_str().unwrap())
                        .unwrap(),
                ),
                "tcp/eof" => ended = true,
                "channel/snapshot" => {}
                other => assert_eq!(other, "tcp/data"),
            }
            if received - consumed >= limits.0 || ended {
                break;
            }
        }
        consumed = received;
        credit(&alice, T1, consumed).await;
    }
    writer.await.unwrap();
    assert!(got == sent, "{} of {}", got.len(), sent.len());
}

#[tokio::test]
async fn a_client_waits_for_the_destination() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    let sent = stall(&mut alice, T1).await;
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    let all = rest(&mut destination).await.unwrap();
    assert_eq!(all.len(), sent);
    assert!(all.iter().all(|byte| *byte == 7));
}

#[tokio::test]
async fn a_framed_message_is_written_and_held_back_like_any_other() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    let bytes = vec![9_u8; 600_000];
    let whole = json!({"jsonrpc": "2.0", "method": "tcp/data",
        "params": {"channel": T1, "data": STANDARD.encode(&bytes)}})
    .to_string();
    let reader = tokio::spawn(async move { rest(&mut destination).await.unwrap() });
    let pieces: Vec<&[u8]> = whole.as_bytes().chunks(50_000).collect();
    let (mut sent, mut released) = (0, 0);
    for (at, piece) in pieces.iter().enumerate() {
        let mut params = json!({"channel": T1, "data": std::str::from_utf8(piece).unwrap()});
        if at + 1 == pieces.len() {
            params["final"] = json!(true);
        }
        let frame = json!({"jsonrpc": "2.0", "method": "channel/frame", "params": params});
        while sent - released >= 1 << 20 {
            let credit = alice.wait(|m| m["method"] == "channel/credit").await;
            released = credit["params"]["consumedBytes"].as_u64().unwrap();
            alice.seen.clear();
        }
        sent += size(&frame.to_string());
        alice.send(frame).await;
    }
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    assert_eq!(reader.await.unwrap(), bytes);
}

#[tokio::test]
async fn only_this_machine_can_be_reached() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let (listener, port) = listener().await;
    for host in [
        "0.0.0.0",
        "10.0.0.1",
        "169.254.169.254",
        "192.168.1.1",
        "100.64.0.1",
        "8.8.8.8",
        "::",
        "fe80::1",
        "fd00::1",
        "::ffff:10.0.0.1",
        "167772161",
    ] {
        let answer = create(&mut alice, T1, host, port).await;
        assert_eq!(code(&answer), -32009, "{host}: {answer}");
    }
    for host in ["127.0.0.1", "localhost", "::ffff:127.0.0.1"] {
        let answer = create(&mut alice, T1, host, port).await;
        assert_eq!(answer["result"], json!({}), "{host}: {answer}");
        listener.accept().await.unwrap();
        notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    }
}

/// Who looks after Labby can see who reached which port, and nothing of what
/// went through or of the sign-in behind the person's key.
#[tokio::test]
async fn the_log_names_the_person_and_port_of_each_forward() {
    let log = TestLog::start();
    let (host, ..) = host(Limits::default());
    let mut alice = Client::new(&host, "alice@example.com");
    alice.conn = host.connector()(
        OwnerId::new("alice@example.com"),
        Some("key-7".into()),
        crate::host::Rights::Once,
    );
    alice.initialize("c1").await;
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    let port = destination.local_addr().unwrap().port();
    let who = "actor_key=\"key-7\"";
    log.line(&[
        "INFO",
        "tcp.open",
        who,
        "connection=",
        &format!("port={port}"),
    ]);
    data(&alice, T1, b"secret").await;
    destination.read_exact(&mut [0; 6]).await.unwrap();

    let (gone, port) = listener().await;
    drop(gone);
    let of_port = format!("port={port} ");
    create(&mut alice, "ahp-tcp:/t2", "127.0.0.1", port).await;
    log.line(&["WARN", "tcp.open", who, &of_port, "nothing listens on port"]);
    create(&mut alice, "ahp-tcp:/t2", "10.0.0.1", port).await;
    log.line(&[
        "WARN",
        "tcp.open",
        who,
        &of_port,
        "only ports of its own machine",
    ]);
    create(&mut alice, T1, "127.0.0.1", port).await;
    log.line(&["WARN", "tcp.open", who, &of_port, "already in use"]);
    create(&mut alice, "ahp-tcp:/t2", "no.such.host.invalid", port).await;
    log.line(&[
        "WARN",
        "tcp.open",
        who,
        &of_port,
        "could not be looked up: ",
    ]);

    let text = log.text();
    for private in ["secret", &STANDARD.encode("secret"), "alice@example.com"] {
        assert!(!text.contains(private), "{private} is in the log:\n{text}");
    }
}

#[tokio::test]
async fn a_request_that_cannot_work_is_refused_with_the_reason() {
    let (host, ..) = host(Limits::default());
    let mut client = Client::new(&host, "alice");
    let answer = create(&mut client, T1, "localhost", 1).await;
    assert_eq!(code(&answer), -32600, "before initialize: {answer}");

    let mut alice = alice(&host).await;
    let long = format!("ahp-tcp:/{}", "a".repeat(256));
    for (uri, host, port) in [
        (T1, "localhost", 0),
        (T1, "localhost", 65536),
        (T1, "localhost", -1),
        (T1, "", 80),
        ("ahp-tcp:", "localhost", 80),
        ("ahp-session:/s1", "localhost", 80),
        (&long, "localhost", 80),
    ] {
        let params = json!({"channel": uri, "host": host, "port": port});
        let answer = alice.call("createTcpConnection", params).await;
        assert_eq!(code(&answer), -32602, "{uri} {host} {port}: {answer}");
    }
    let (listener, port) = listener().await;
    drop(listener);
    let answer = create(&mut alice, T1, "127.0.0.1", port).await;
    assert_eq!(code(&answer), -32012);
    let told = answer["error"]["message"].as_str().unwrap();
    let why = format!(
        "nothing listens on port {port} of this host; start the server there and try again"
    );
    assert_eq!(told, why);
    let answer = create(&mut alice, T1, "https://localhost", port).await;
    assert_eq!(code(&answer), -32012, "a URL is not a name: {answer}");
}

#[tokio::test]
async fn a_uri_in_use_keeps_its_connection() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    let (_listener, port) = listener().await;
    let answer = create(&mut alice, T1, "127.0.0.1", port).await;
    assert_eq!(code(&answer), -32010, "{answer}");
    data(&alice, T1, b"still").await;
    let mut bytes = [0; 5];
    destination.read_exact(&mut bytes).await.unwrap();
    assert_eq!(&bytes, b"still");
}

#[tokio::test]
async fn only_the_connection_that_made_a_channel_can_use_it() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    // Another connection of the same person, and somebody else.
    for owner in ["alice", "bob"] {
        let mut other = Client::new(&host, owner);
        other.initialize("c2").await;
        let answer = subscribe(&mut other, T1, ROOM).await;
        assert_eq!(code(&answer), -32008, "{owner}: {answer}");
        data(&other, T1, b"in").await;
        notify(&other, "tcp/reset", json!({"channel": T1})).await;
        notify(&other, "unsubscribe", json!({"channel": T1})).await;
        other.call("ping", json!({"channel": "ahp-root://"})).await;
        assert!(raw(&mut other).await.is_none());
    }
    data(&alice, T1, b"mine").await;
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    assert_eq!(rest(&mut destination).await.unwrap(), b"mine");
}

#[tokio::test]
async fn a_tcp_channel_is_always_windowed() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let (listener, port) = listener().await;
    create(&mut alice, T1, "127.0.0.1", port).await;
    let (_destination, _) = listener.accept().await.unwrap();
    let answer = alice.call("subscribe", json!({"channel": T1})).await;
    assert_eq!(code(&answer), -32602, "{answer}");
    let answer = subscribe(&mut alice, T1, (4096, 1023)).await;
    assert_eq!(code(&answer), -32602, "{answer}");
    // The first snapshot fills the window, so those of later ones wait.
    for _ in 0..5 {
        let answer = subscribe(&mut alice, T1, (1, 1024)).await;
        assert!(answer["result"]["flowControl"].is_object(), "{answer}");
        while raw(&mut alice).await.is_some() {}
    }
    let answer = subscribe(&mut alice, T1, ROOM).await;
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("credit")
    );
}

#[tokio::test]
async fn nothing_comes_before_the_client_subscribes() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let (listener, port) = listener().await;
    create(&mut alice, T1, "127.0.0.1", port).await;
    let (mut destination, _) = listener.accept().await.unwrap();
    destination.write_all(b"banner").await.unwrap();
    drop(destination);
    assert!(raw(&mut alice).await.is_none());
    subscribe(&mut alice, T1, ROOM).await;
    let mut methods = Vec::new();
    for _ in 0..3 {
        methods.push(next_for(&mut alice, T1).await["method"].clone());
    }
    assert_eq!(methods, ["channel/snapshot", "tcp/data", "tcp/eof"]);
}

#[tokio::test]
async fn a_channel_nobody_subscribes_to_is_closed() {
    let (host, ..) = host(Limits::default());
    let subscribe_wait = Duration::from_millis(50);
    set_waits(
        &host,
        Waits {
            subscribe: subscribe_wait,
            ..Waits::default()
        },
    );
    let mut alice = alice(&host).await;
    let (listener, port) = listener().await;
    create(&mut alice, T1, "127.0.0.1", port).await;
    let (mut destination, _) = listener.accept().await.unwrap();
    assert!(rest(&mut destination).await.is_err(), "reset");
    let answer = subscribe(&mut alice, T1, ROOM).await;
    assert_eq!(code(&answer), -32008, "{answer}");
    // One that is subscribed to stays.
    let mut kept = forwarded(&mut alice, T1, ROOM).await;
    tokio::time::sleep(subscribe_wait * 4).await;
    data(&alice, T1, b"x").await;
    assert_eq!(kept.read_u8().await.unwrap(), b'x');
}

#[tokio::test]
async fn unsubscribing_early_aborts_the_connection() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    // Not subscribed yet.
    let (listener, port) = listener().await;
    create(&mut alice, T1, "127.0.0.1", port).await;
    let (mut destination, _) = listener.accept().await.unwrap();
    notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    assert!(rest(&mut destination).await.is_err(), "reset");
    // Only the client's direction ended.
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    assert_eq!(destination.read(&mut [0; 8]).await.unwrap(), 0);
    notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    // The client's end came already, so only a write shows the reset.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut wrote = destination.write_all(b"late").await;
    for _ in 0..20 {
        if wrote.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        wrote = destination.write_all(b"late").await;
    }
    assert!(wrote.is_err());
}

/// Send until the destination, which reads nothing, holds the client back.
/// Returns the bytes sent, and leaves room for a last small message.
async fn stall(client: &mut Client, uri: &str) -> usize {
    let piece = vec![7_u8; 45_000];
    let message = json!({"jsonrpc": "2.0", "method": "tcp/data",
        "params": {"channel": uri, "data": STANDARD.encode(&piece)}});
    let each = size(&message.to_string());
    let (mut count, mut released) = (0, 0);
    loop {
        while (count + 1) * each - released < 1 << 20 {
            client.send(message.clone()).await;
            count += 1;
        }
        assert!(count * each < 64 << 20, "nothing holds the client back");
        let before = released;
        while let Some(text) = raw(client).await {
            let message: Value = serde_json::from_str(&text).unwrap();
            if message["method"] == "channel/credit" {
                released = message["params"]["consumedBytes"].as_u64().unwrap();
            }
        }
        assert!(released <= count * each);
        if released == before {
            return usize::try_from(count).unwrap() * piece.len();
        }
    }
}

/// Like [`forwarded`], to a destination with small socket buffers.
async fn narrow(client: &mut Client, limits: (u64, u64)) -> TcpStream {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(4).unwrap();
    let port = listener.local_addr().unwrap().port();
    create(client, T1, "127.0.0.1", port).await;
    let (stream, _) = listener.accept().await.unwrap();
    subscribe(client, T1, limits).await;
    stream
}

#[tokio::test]
async fn closing_after_both_ends_still_writes_what_was_accepted() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = narrow(&mut alice, ROOM).await;
    destination.shutdown().await.unwrap();
    alice.wait(|m| m["method"] == "tcp/eof").await;
    let sent = stall(&mut alice, T1).await;
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    assert_eq!(rest(&mut destination).await.unwrap().len(), sent);
}

#[tokio::test]
async fn closing_before_both_ends_are_known_drops_what_was_accepted() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let eof = json!({"channel": T1});
    // Only the client's direction ended.
    let mut destination = narrow(&mut alice, ROOM).await;
    stall(&mut alice, T1).await;
    notify(&alice, "tcp/eof", eof.clone()).await;
    notify(&alice, "unsubscribe", eof.clone()).await;
    assert!(rest(&mut destination).await.is_err(), "reset");
    // Only the destination's did.
    let mut destination = narrow(&mut alice, ROOM).await;
    destination.shutdown().await.unwrap();
    alice.wait(|m| m["method"] == "tcp/eof").await;
    stall(&mut alice, T1).await;
    notify(&alice, "unsubscribe", eof.clone()).await;
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let held = host.dispatcher().lock().tcp_held(&OwnerId::new("alice"));
    assert_eq!(held, 0, "aborted at once");
    assert!(rest(&mut destination).await.is_err(), "reset");
    // Both did, but the snapshot fills the client's window, so the
    // destination's end is still waiting.
    let mut destination = narrow(&mut alice, (1, 1024)).await;
    destination.shutdown().await.unwrap();
    stall(&mut alice, T1).await;
    notify(&alice, "tcp/eof", eof.clone()).await;
    notify(&alice, "unsubscribe", eof).await;
    assert!(rest(&mut destination).await.is_err(), "reset");
}

#[tokio::test]
async fn a_destination_that_does_not_take_the_rest_in_time_is_aborted() {
    let (host, ..) = host(Limits::default());
    set_waits(
        &host,
        Waits {
            drain: Duration::from_millis(50),
            ..Waits::default()
        },
    );
    let mut alice = alice(&host).await;
    let mut destination = narrow(&mut alice, ROOM).await;
    destination.shutdown().await.unwrap();
    alice.wait(|m| m["method"] == "tcp/eof").await;
    stall(&mut alice, T1).await;
    let core = host.dispatcher();
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    assert_eq!(core.lock().tcp_held(&OwnerId::new("alice")), 1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(core.lock().tcp_held(&OwnerId::new("alice")), 0);
    assert!(rest(&mut destination).await.is_err(), "reset");
}

#[tokio::test]
async fn invalid_data_resets_the_connection() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    for bad in ["", "SGVsbG8", "SGVs bG8=", "SGVsbG8=\n", "-_-_", "?"] {
        let mut destination = forwarded(&mut alice, T1, ROOM).await;
        alice.seen.clear();
        notify(&alice, "tcp/data", json!({"channel": T1, "data": bad})).await;
        alice.wait(|m| m["method"] == "tcp/reset").await;
        assert!(rest(&mut destination).await.is_err(), "{bad:?}: reset");
        // It is over: more data does nothing, and nobody can subscribe again.
        data(&alice, T1, b"more").await;
        let answer = subscribe(&mut alice, T1, ROOM).await;
        assert_eq!(code(&answer), -32008, "{answer}");
        notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    }
    for second in ["tcp/data", "tcp/eof"] {
        let _destination = forwarded(&mut alice, T1, ROOM).await;
        alice.seen.clear();
        notify(&alice, "tcp/eof", json!({"channel": T1})).await;
        let params = json!({"channel": T1, "data": "SGVsbG8="});
        notify(&alice, second, params).await;
        alice.wait(|m| m["method"] == "tcp/reset").await;
        notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    }
}

#[tokio::test]
async fn data_before_the_subscription_resets_the_connection() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let (listener, port) = listener().await;
    create(&mut alice, T1, "127.0.0.1", port).await;
    let (mut destination, _) = listener.accept().await.unwrap();
    data(&alice, T1, b"early").await;
    alice.wait(|m| m["method"] == "tcp/reset").await;
    assert!(rest(&mut destination).await.is_err(), "reset");
}

#[tokio::test]
async fn a_reset_goes_through_in_both_directions() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = forwarded(&mut alice, T1, ROOM).await;
    notify(&alice, "tcp/reset", json!({"channel": T1})).await;
    assert!(rest(&mut destination).await.is_err(), "reset");
    notify(&alice, "unsubscribe", json!({"channel": T1})).await;

    // A full window does not hold the host's reset back.
    alice.seen.clear();
    let mut destination = forwarded(&mut alice, T1, (1024, 1024)).await;
    destination.write_all(&[5; 100_000]).await.unwrap();
    while raw(&mut alice).await.is_some() {}
    destination.set_zero_linger().unwrap();
    drop(destination);
    credit(&alice, T1, 100).await;
    // The host sees it with a write, but not with one from before it arrived.
    let told = async {
        loop {
            data(&alice, T1, b"x").await;
            if raw(&mut alice)
                .await
                .is_some_and(|m| m.contains("tcp/reset"))
            {
                break;
            }
        }
    };
    let told = tokio::time::timeout(Duration::from_secs(5), told).await;
    told.expect("a reset in time");
    credit(&alice, T1, 1 << 40).await;
    assert!(raw(&mut alice).await.is_none(), "data after a reset");
}

#[tokio::test]
async fn losing_the_ahp_connection_closes_every_forward() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut one = forwarded(&mut alice, T1, ROOM).await;
    let mut two = forwarded(&mut alice, "ahp-tcp:/t2", ROOM).await;
    drop(alice);
    assert!(rest(&mut one).await.is_err(), "reset");
    assert!(rest(&mut two).await.is_err(), "reset");
    assert_eq!(host.dispatcher().lock().tcp_held(&OwnerId::new("alice")), 0);

    // It is never resumed.
    let mut again = Client::new(&host, "alice");
    let answer = again
        .call(
            "reconnect",
            json!({"channel": "ahp-root://", "clientId": "c1", "lastSeenServerSeq": 0,
                "subscriptions": ["ahp-root://", T1],
                "windows": {"items": [{"channel": T1, "flowControl": flow(ROOM)}]}}),
        )
        .await;
    assert_eq!(answer["result"]["missing"], json!([T1]), "{answer}");
    assert_eq!(answer["result"]["windows"]["items"], json!([]));
}

#[tokio::test]
async fn closing_a_channel_that_is_still_opening_answers_the_request() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let (_listener, port) = listener().await;
    for method in ["unsubscribe", "tcp/reset", "tcp/data"] {
        // The host takes both messages before the connection gets a turn.
        let id = method;
        alice
            .send(
                json!({"jsonrpc": "2.0", "id": id, "method": "createTcpConnection",
                "params": {"channel": T1, "host": "127.0.0.1", "port": port}}),
            )
            .await;
        notify(&alice, method, json!({"channel": T1, "data": "eA=="})).await;
        let answer = alice.wait(|m| m["id"] == id).await;
        assert_eq!(code(&answer), -32012, "{answer}");
    }
    let answer = create(&mut alice, T1, "127.0.0.1", port).await;
    assert_eq!(answer["result"], json!({}), "the URI is free: {answer}");
}

#[tokio::test]
async fn an_owner_has_a_share_of_connections() {
    let (host, ..) = host(Limits::default());
    let most = crate::host::state::MOST_FORWARDS;
    let mut alice = alice(&host).await;
    let mut other = Client::new(&host, "alice");
    other.initialize("c2").await;
    let (listener, port) = listener().await;
    let accept = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            open.push(stream);
        }
        open.len()
    });
    for at in 0..most {
        let client = if at % 2 == 0 { &mut alice } else { &mut other };
        let answer = create(client, &format!("ahp-tcp:/{at}"), "127.0.0.1", port).await;
        assert_eq!(answer["result"], json!({}), "{at}: {answer}");
    }
    let answer = create(&mut alice, T1, "127.0.0.1", port).await;
    assert_eq!(code(&answer), -32012, "{answer}");
    let mut bob = Client::new(&host, "bob");
    bob.initialize("c1").await;
    let answer = create(&mut bob, T1, "127.0.0.1", port).await;
    assert_eq!(answer["result"], json!({}), "{answer}");
    notify(&other, "unsubscribe", json!({"channel": "ahp-tcp:/1"})).await;
    other.call("ping", json!({"channel": "ahp-root://"})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answer = create(&mut alice, T1, "127.0.0.1", port).await;
    assert_eq!(answer["result"], json!({}), "{answer}");
    accept.abort();
}

#[tokio::test]
async fn channels_that_were_reset_count_until_the_client_closes_them() {
    let (host, ..) = host(Limits::default());
    let most = crate::host::state::MOST_FORWARDS;
    let mut alice = alice(&host).await;
    let (_listener, port) = listener().await;
    for at in 0..most {
        let uri = format!("ahp-tcp:/{at}");
        let answer = create(&mut alice, &uri, "127.0.0.1", port).await;
        assert_eq!(answer["result"], json!({}), "{at}: {answer}");
        notify(&alice, "tcp/reset", json!({"channel": uri})).await;
    }
    let answer = create(&mut alice, T1, "127.0.0.1", port).await;
    assert_eq!(code(&answer), -32012, "{answer}");
    notify(&alice, "unsubscribe", json!({"channel": "ahp-tcp:/0"})).await;
    let answer = create(&mut alice, T1, "127.0.0.1", port).await;
    assert_eq!(answer["result"], json!({}), "{answer}");
}

#[tokio::test]
async fn a_snapshot_never_follows_a_reset() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let _destination = forwarded(&mut alice, T1, (1, 1024)).await;
    while raw(&mut alice).await.is_some() {}
    // The snapshot of this one waits for credit.
    subscribe(&mut alice, T1, (1, 1024)).await;
    data(&alice, T1, b"").await;
    alice.wait(|m| m["method"] == "tcp/reset").await;
    credit(&alice, T1, 1 << 40).await;
    assert_eq!(raw(&mut alice).await, None);
}

#[tokio::test]
async fn subscribing_again_does_not_cost_what_was_accepted() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let mut destination = narrow(&mut alice, ROOM).await;
    destination.shutdown().await.unwrap();
    alice.wait(|m| m["method"] == "tcp/eof").await;
    let sent = stall(&mut alice, T1).await;
    notify(&alice, "tcp/eof", json!({"channel": T1})).await;
    // Its snapshot waits when the channel closes.
    subscribe(&mut alice, T1, (1, 1024)).await;
    notify(&alice, "unsubscribe", json!({"channel": T1})).await;
    alice.call("ping", json!({"channel": "ahp-root://"})).await;
    assert_eq!(rest(&mut destination).await.unwrap().len(), sent);
}

/// The task and the connection run at the same time here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_early_never_looks_like_a_clean_end() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    for at in 0..600 {
        let uri = format!("ahp-tcp:/{at}");
        let mut destination = forwarded(&mut alice, &uri, ROOM).await;
        destination.shutdown().await.unwrap();
        alice
            .wait(|m| m["method"] == "tcp/eof" && m["params"]["channel"] == uri.as_str())
            .await;
        alice.seen.clear();
        data(&alice, &uri, b"x").await;
        if at % 2 == 0 {
            notify(&alice, "tcp/reset", json!({"channel": uri})).await;
        }
        notify(&alice, "unsubscribe", json!({"channel": uri})).await;
        assert!(rest(&mut destination).await.is_err(), "{at}: no reset");
    }
}

/// A lookup cannot be stopped, so it has to count while it goes on.
#[tokio::test]
async fn a_lookup_nobody_waits_for_still_counts() {
    let (host, ..) = host(Limits::default());
    let mut alice = alice(&host).await;
    let most = crate::host::state::MOST_FORWARDS;
    // Every thread for blocking work is busy, so no lookup can begin.
    let (release, busy) = std::sync::mpsc::channel::<()>();
    let busy = Arc::new(Mutex::new(busy));
    for _ in 0..512 {
        let busy = Arc::clone(&busy);
        tokio::task::spawn_blocking(move || drop(busy.lock().map(|busy| busy.recv())));
    }
    for at in 0..most {
        let uri = format!("ahp-tcp:/{at}");
        let params = json!({"channel": uri, "host": "localhost", "port": 9});
        alice
            .send(
                json!({"jsonrpc": "2.0", "id": uri, "method": "createTcpConnection",
                "params": params}),
            )
            .await;
        // The connection's task has to get as far as the lookup.
        alice.call("ping", json!({"channel": "ahp-root://"})).await;
        notify(&alice, "unsubscribe", json!({"channel": uri})).await;
        alice.wait(|m| m["id"] == uri.as_str()).await;
    }
    let refused = create(&mut alice, T1, "localhost", 9).await;
    drop(release);
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(why.contains("too many connections"), "{refused}");
}
