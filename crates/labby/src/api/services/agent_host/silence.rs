//! What a socket's other side may be quiet about, and for how long.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::routing::any;
use futures::{SinkExt as _, StreamExt as _};
use labby_agent_host::host::Connection;
use tokio::io::DuplexStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{Message, protocol::Role, protocol::WebSocketConfig};
use tokio_util::sync::CancellationToken;

use super::{peers, pump, relay};
use crate::dispatch::agent_host::pulse::{PING_EVERY, SILENT_FOR};

type Client = WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// More than the system takes off a sender's hands.
const LARGE: usize = 24 << 20;
const HOUR: Duration = Duration::from_hours(1);

/// A client whose socket Labby's side, `serve`, has, and what `serve` gave.
async fn connect<F: Future<Output: Send> + Send + 'static>(
    serve: impl FnOnce(WebSocket) -> F + Send + 'static,
) -> (Client, oneshot::Receiver<F::Output>) {
    let (over, ended) = oneshot::channel();
    let once = Arc::new(Mutex::new(Some((serve, over))));
    let route = any(move |upgrade: WebSocketUpgrade| async move {
        let (serve, over) = once.lock().unwrap().take().unwrap();
        upgrade.on_upgrade(move |socket| async move {
            drop(over.send(serve(socket).await));
        })
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let router = Router::new().route("/", route);
    drop(tokio::spawn(
        async move { axum::serve(listener, router).await },
    ));
    let (client, _) = tokio_tungstenite::connect_async_with_config(url, Some(any_size()), false)
        .await
        .unwrap();
    (client, ended)
}

fn any_size() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None)
}

/// The host's end of a connection.
struct Host {
    said: mpsc::Receiver<String>,
    says: mpsc::Sender<String>,
}

fn host() -> (Connection, Host) {
    let (inbound, said) = mpsc::channel(1);
    let (says, outbound) = mpsc::channel(8);
    let connection = Connection {
        inbound,
        outbound: outbound.into(),
        dropped: Arc::default(),
    };
    (connection, Host { said, says })
}

/// The two ways a client is joined to a host: its own socket, and the relay's.
const WAYS: [&str; 2] = ["host", "joined"];

async fn client(which: &str) -> (Client, Host, oneshot::Receiver<()>) {
    let (connection, host) = host();
    let (client, ended) = if which == "host" {
        connect(move |socket| pump(socket, connection, std::future::pending())).await
    } else {
        let leash = CancellationToken::new();
        connect(move |socket| relay::carry(socket, connection, leash)).await
    };
    (client, host, ended)
}

/// A client relayed to `Peer`, a linked Labby or a device.
async fn linked() -> (
    Client,
    WebSocketStream<DuplexStream>,
    oneshot::Receiver<&'static str>,
) {
    let (near, far) = tokio::io::duplex(1 << 16);
    let near = WebSocketStream::from_raw_socket(near, Role::Client, Some(any_size())).await;
    let peer = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
    let (client, ended) =
        connect(move |socket| peers::relay(socket, near, std::future::pending())).await;
    (client, peer, ended)
}

/// Read all that comes, which also answers pings; gives the texts.
fn listen<S>(socket: WebSocketStream<S>) -> (JoinHandle<()>, mpsc::UnboundedReceiver<Message>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (tell, heard) = mpsc::unbounded_channel();
    let mut socket = socket;
    let task = tokio::spawn(async move {
        while let Some(Ok(message)) = socket.next().await {
            drop(tell.send(message));
        }
    });
    (task, heard)
}

/// Whether a connection outlasts TIME on the paused clock. That clock jumps
/// ahead of bytes still on their way through a real socket, which macOS gives
/// over a moment after they are sent, so it goes in steps that let them arrive.
async fn stays_open<T>(time: Duration, ended: &mut oneshot::Receiver<T>) -> bool {
    let until = Instant::now() + time;
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
        if timeout(PING_EVERY / 4, &mut *ended).await.is_ok() {
            return false;
        }
    }
    true
}

#[tokio::test]
async fn a_client_that_went_silent_is_let_go() {
    for which in WAYS {
        let (client, mut host, ended) = client(which).await;
        tokio::time::pause();
        let since = Instant::now();
        let ended = timeout(HOUR, ended).await;
        assert!(ended.is_ok(), "{which}: still open after an hour");
        // It opened a moment before the clock stopped.
        assert!(since.elapsed() > PING_EVERY * 2, "{which}");
        assert!(since.elapsed() <= SILENT_FOR * 2, "{which}");
        assert_eq!(host.said.recv().await, None, "{which}");
        drop(client);
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_quiet_client_that_answers_stays() {
    for which in WAYS {
        let (client, host, mut ended) = client(which).await;
        tokio::time::pause();
        let (_client, mut heard) = listen(client);
        assert!(stays_open(HOUR, &mut ended).await, "{which}: closed");
        host.says.send("hello".into()).await.unwrap();
        let mut pings = 0;
        loop {
            match heard.recv().await.unwrap() {
                Message::Ping(_) => pings += 1,
                other => break assert_eq!(other, Message::Text("hello".into()), "{which}"),
            }
        }
        assert!(pings >= 100, "{which}: {pings} pings in an hour");
        tokio::time::resume();
    }
}

/// It never reads, so no ping is answered.
#[tokio::test]
async fn a_client_that_only_talks_stays() {
    for which in WAYS {
        let (mut client, mut host, mut ended) = client(which).await;
        tokio::time::pause();
        for _ in 0..20 {
            sleep(SILENT_FOR / 2).await;
            client.send(Message::Text("here".into())).await.unwrap();
            assert_eq!(host.said.recv().await.unwrap(), "here", "{which}");
        }
        assert!(ended.try_recv().is_err(), "{which}: closed");
        tokio::time::resume();
    }
}

/// What is asked behind a large message is answered after it.
#[tokio::test]
async fn a_client_still_taking_a_large_message_is_waited_for() {
    for which in WAYS {
        let (client, host, mut ended) = client(which).await;
        tokio::time::pause();
        host.says.send("x".repeat(LARGE)).await.unwrap();
        host.says.send("after".into()).await.unwrap();
        let slow = stays_open(SILENT_FOR * 10, &mut ended).await;
        assert!(slow, "{which}: closed while it takes a message");
        let (_client, mut heard) = listen(client);
        let mut texts = Vec::new();
        while texts.len() < 2 {
            if let Message::Text(text) = heard.recv().await.expect(which) {
                texts.push(text.len());
            }
        }
        assert_eq!(texts, [LARGE, "after".len()], "{which}");
        assert!(stays_open(HOUR, &mut ended).await, "{which}: closed");
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_client_that_left_during_a_large_message_is_let_go() {
    for which in WAYS {
        let (_client, host, ended) = client(which).await;
        tokio::time::pause();
        host.says.send("x".repeat(LARGE)).await.unwrap();
        assert!(timeout(HOUR * 2, ended).await.is_ok(), "{which}: open");
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_busy_host_does_not_cost_a_client_its_connection() {
    for which in WAYS {
        let (mut client, mut host, mut ended) = client(which).await;
        tokio::time::pause();
        for text in ["one", "two", "three"] {
            client.send(Message::Text(text.into())).await.unwrap();
        }
        let (_client, _heard) = listen(client);
        let busy = stays_open(SILENT_FOR * 10, &mut ended).await;
        assert!(busy, "{which}: closed while the host is busy");
        for text in ["one", "two", "three"] {
            assert_eq!(host.said.recv().await.unwrap(), text, "{which}");
        }
        assert!(stays_open(HOUR, &mut ended).await, "{which}: closed");
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_relayed_client_that_went_silent_is_let_go() {
    let (_client, peer, ended) = linked().await;
    tokio::time::pause();
    let (_peer, mut heard) = listen(peer);
    let ended = timeout(HOUR, ended).await;
    assert_eq!(ended.expect("still open after an hour"), Ok("client"));
    // The other connection ends as well, so the client loses its place there.
    let over = async { while heard.recv().await.is_some() {} };
    assert!(timeout(PING_EVERY, over).await.is_ok(), "still open there");
}

#[tokio::test]
async fn a_client_hears_that_the_other_machine_went_silent() {
    let (client, _peer, ended) = linked().await;
    tokio::time::pause();
    let (_client, mut heard) = listen(client);
    let ended = timeout(HOUR, ended).await;
    assert_eq!(ended.expect("still open after an hour"), Ok("peer"));
    let said = loop {
        match heard.recv().await.expect("no close") {
            Message::Close(said) => break said.expect("no reason"),
            other => assert!(matches!(other, Message::Ping(_)), "{other:?}"),
        }
    };
    assert_eq!(u16::from(said.code), 1012);
}

#[tokio::test]
async fn a_quiet_relay_whose_sides_answer_stays() {
    let (client, peer, mut ended) = linked().await;
    tokio::time::pause();
    let (_client, _heard) = listen(client);
    let (_peer, _said) = listen(peer);
    assert!(stays_open(HOUR, &mut ended).await, "closed");
}

/// The other Labby cannot tell a relay that waits for its client from one
/// that is gone, unless it hears of it meanwhile.
#[tokio::test]
async fn a_relay_that_waits_for_a_slow_client_still_speaks_to_the_other_machine() {
    let (client, mut peer, mut ended) = linked().await;
    tokio::time::pause();
    peer.send(Message::Text("x".repeat(LARGE).into()))
        .await
        .unwrap();
    let (_peer, mut said) = listen(peer);
    for _ in 0..30 {
        let said = timeout(PING_EVERY * 2, said.recv()).await;
        assert!(matches!(said, Ok(Some(Message::Ping(_)))), "{said:?}");
    }
    assert!(ended.try_recv().is_err(), "closed");
    let (_client, mut heard) = listen(client);
    loop {
        if let Message::Text(text) = heard.recv().await.unwrap() {
            break assert_eq!(text.len(), LARGE);
        }
    }
    assert!(stays_open(HOUR, &mut ended).await, "closed");
}
