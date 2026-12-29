//! `/v1/agent-host/peers/{name}`: a linked Labby's agent host, relayed.
//!
//! Labbys link to each other as ordinary MCP upstreams. An AHP client of
//! this Labby (VML, Phoenix) reaches another machine's agent host here: this
//! Labby opens that Labby's `/v1/agent-host` WebSocket as the person asking
//! (`dispatch/agent_host/peers.rs`) and copies text frames both ways. New
//! sessions on linked hosts also get the selected subagents. Device connections
//! over SSH pass through unchanged. The peer checks its own scopes and limits.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use futures::{Sink, SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_tungstenite::{WebSocketStream, tungstenite};

use super::SILENT;
use crate::dispatch::agent_host::pulse::{self, Pulse};

pub(super) use labby_gateway::upstream::agent_host_peer::open_peer;

/// The most a side is waited for to take its close.
const CLOSE_LIMIT: Duration = Duration::from_secs(5);

/// The most a side is waited for to take a message, however small.
const WRITE_LIMIT: Duration = Duration::from_mins(1);
/// The slowest a side can take what it is sent, in bytes a second.
const SLOWEST: usize = 32 << 10;
/// The most time a side gets for what it was sent before, which 16 MiB take.
const MOST_AHEAD: Duration = Duration::from_secs((16 << 20) / SLOWEST as u64);

/// How far a side can be with what it was sent, if it reads as slowly as it may.
///
/// A write is done once the next buffer has the message. The system, a proxy or
/// a relay can still be passing on an earlier, larger one, and takes no more
/// meanwhile.
#[derive(Default)]
pub(super) struct Pace {
    done: Option<Instant>,
}

impl Pace {
    /// Whether a message of this many bytes was written before its side was
    /// waited for too long. One that does not read would otherwise hold it for
    /// ever.
    pub(super) async fn sent<E>(
        &mut self,
        bytes: usize,
        write: impl Future<Output = Result<(), E>>,
    ) -> bool {
        let now = Instant::now();
        let ahead = self
            .done
            .map_or(Duration::ZERO, |done| done.saturating_duration_since(now));
        let micros = (bytes as u64).saturating_mul(1_000_000) / SLOWEST as u64;
        let takes = ahead.min(MOST_AHEAD) + Duration::from_micros(micros);
        self.done = Some(now + takes);
        let limit = WRITE_LIMIT + takes;
        if let Ok(written) = tokio::time::timeout(limit, write).await {
            return written.is_ok();
        }
        tracing::warn!(
            surface = "api",
            service = crate::dispatch::agent_host::SERVICE,
            bytes,
            seconds = limit.as_secs(),
            "closing an agent host connection that does not take a message"
        );
        false
    }
}

/// Copy text frames both ways until either side closes, or what the peer was
/// opened with has ENDED, which gives the code and reason; a close on one side closes the other. The peer's own
/// close is passed on; any other tells the client whether to open it again.
/// Each side is also asked whether it is there, since neither can see the other;
/// one that says nothing for too long has ended it.
/// Returns which of them ended it.
pub(super) async fn relay<S: AsyncRead + AsyncWrite + Unpin>(
    client: WebSocket,
    peer: WebSocketStream<S>,
    linked: bool,
    ended: impl Future<Output = (u16, &'static str)>,
) -> &'static str {
    let (client_sink, mut client_source) = client.split();
    let (peer_sink, mut peer_source) = peer.split();
    let (client_sink, peer_sink) = (Mutex::new(client_sink), Mutex::new(peer_sink));
    let (client_pulse, peer_pulse) = (Pulse::default(), Pulse::default());
    let lost = || {
        let why = "the connection to the other machine ended: open it again";
        ("peer", close(close_code::RESTART, why))
    };
    let too_big = |from: &str| {
        let why = "a message was larger than Labby relays";
        tracing::warn!(surface = "api", service = "agent_host", from, "{why}");
        close(close_code::SIZE, why)
    };
    // Each gives who ended it, and the close the client gets.
    let up = async {
        let mut pace = Pace::default();
        loop {
            let Some(said) = client_pulse.hear(client_source.next()).await else {
                return ("client", close(SILENT.0, SILENT.1));
            };
            match said {
                Some(Ok(Message::Text(text))) => {
                    let text = super::outgoing(text.as_str(), linked);
                    peer_pulse.sends(&text);
                    let bytes = text.len();
                    let text = tungstenite::Message::Text(text.into());
                    let write = async { peer_sink.lock().await.send(text).await };
                    if !pace.sent(bytes, write).await {
                        return lost();
                    }
                }
                Some(Ok(Message::Pong(carried))) => client_pulse.pong(&carried),
                Some(Ok(Message::Close(_))) | None => return ("client", None),
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    let error = error.into_inner();
                    let big = matches!(error.downcast_ref(), Some(tungstenite::Error::Capacity(_)));
                    return ("client", if big { too_big("client") } else { None });
                }
            }
        }
    };
    let down = async {
        let mut pace = Pace::default();
        loop {
            let Some(said) = peer_pulse.hear(peer_source.next()).await else {
                return lost();
            };
            match said {
                Some(Ok(tungstenite::Message::Text(text))) => {
                    client_pulse.sends(&text);
                    let bytes = text.len();
                    let text = Message::Text(text.as_str().into());
                    let write = async { client_sink.lock().await.send(text).await };
                    if !pace.sent(bytes, write).await {
                        return ("client", None);
                    }
                }
                Some(Ok(tungstenite::Message::Pong(carried))) => peer_pulse.pong(&carried),
                Some(Ok(tungstenite::Message::Close(said))) => {
                    let said = said.and_then(|said| close(said.code.into(), said.reason.as_str()));
                    return ("peer", said);
                }
                Some(Ok(_)) => {}
                Some(Err(tungstenite::Error::Capacity(_))) => return ("peer", too_big("peer")),
                Some(Err(_)) | None => return lost(),
            }
        }
    };
    // On their own, so that each side hears of Labby while the other is slow.
    let asking = async {
        tokio::join!(
            ask(&client_sink, &client_pulse, Message::Ping),
            ask(&peer_sink, &peer_pulse, tungstenite::Message::Ping),
        );
        std::future::pending().await
    };
    let (ended_by, said) = tokio::select! {
        end = up => end,
        end = down => end,
        end = asking => end,
        (code, reason) = ended => ("revoked", close(code, reason)),
    };
    let (mut client_sink, mut peer_sink) = (client_sink.into_inner(), peer_sink.into_inner());
    let closing = async {
        if said.is_some() {
            drop(client_sink.send(Message::Close(said)).await);
        }
        drop(client_sink.close().await);
        drop(peer_sink.close().await);
    };
    drop(tokio::time::timeout(CLOSE_LIMIT, closing).await);
    ended_by
}

/// Ask the side behind `sink` whether it is there until it takes no more, which
/// whoever reads from it hears as well.
async fn ask<M>(sink: &Mutex<impl Sink<M> + Unpin>, pulse: &Pulse, ping: fn(Bytes) -> M) {
    let mut pings = pulse::pings();
    loop {
        pings.tick().await;
        let mut sink = sink.lock().await;
        if sink.send(ping(pulse.ping().into())).await.is_err() {
            return;
        }
    }
}

fn close(code: u16, reason: &str) -> Option<CloseFrame> {
    Some(CloseFrame {
        code,
        reason: reason.into(),
    })
}

#[cfg(test)]
#[path = "peers"]
mod tests {
    mod regressions;

    use axum::{Router, extract::ws::WebSocketUpgrade, routing::any};
    use tokio::io::DuplexStream;
    use tokio::sync::{mpsc, oneshot};
    use tungstenite::protocol::Role;

    use super::*;

    /// A client, and the peer it is relayed to with messages up to 1 KiB.
    struct Relayed {
        client: WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
        peer: WebSocketStream<DuplexStream>,
        revoke: oneshot::Sender<()>,
        ended_by: mpsc::Receiver<&'static str>,
    }

    impl Relayed {
        async fn new() -> Self {
            let (near, far) = tokio::io::duplex(1 << 16);
            let limits =
                tungstenite::protocol::WebSocketConfig::default().max_message_size(Some(1024));
            let near = WebSocketStream::from_raw_socket(near, Role::Client, Some(limits)).await;
            let peer = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
            let (revoke, revoked) = oneshot::channel::<()>();
            let (say, ended_by) = mpsc::channel(1);
            let once = std::sync::Arc::new(std::sync::Mutex::new(Some((near, revoked))));
            let route = any(move |upgrade: WebSocketUpgrade| async move {
                let (near, revoked) = once.lock().unwrap().take().unwrap();
                upgrade
                    .max_message_size(1024)
                    .on_upgrade(move |socket| async move {
                        let revoked = async {
                            if revoked.await.is_err() {
                                std::future::pending::<()>().await;
                            }
                            (close_code::POLICY, "revoked")
                        };
                        say.send(relay(socket, near, true, revoked).await)
                            .await
                            .unwrap();
                    })
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/", listener.local_addr().unwrap());
            drop(tokio::spawn(async move {
                axum::serve(listener, Router::new().route("/", route)).await
            }));
            let (client, _) = tokio_tungstenite::connect_async(url).await.unwrap();
            Self {
                client,
                peer,
                revoke,
                ended_by,
            }
        }

        /// The code the client is closed with, and who ended it.
        async fn end(mut self) -> (Option<u16>, &'static str) {
            let ended_by = self.ended_by.recv().await.unwrap();
            match self.client.next().await {
                Some(Ok(tungstenite::Message::Close(said))) => {
                    (said.map(|said| said.code.into()), ended_by)
                }
                other => panic!("no close: {other:?}"),
            }
        }
    }

    fn text(text: &str) -> tungstenite::Message {
        tungstenite::Message::Text(text.into())
    }

    #[tokio::test]
    async fn the_client_is_told_whether_to_open_it_again() {
        let mut relayed = Relayed::new().await;
        relayed.client.send(text("up")).await.unwrap();
        assert_eq!(relayed.peer.next().await.unwrap().unwrap(), text("up"));
        relayed.peer.send(text("down")).await.unwrap();
        assert_eq!(relayed.client.next().await.unwrap().unwrap(), text("down"));
        drop(std::mem::replace(
            &mut relayed.peer,
            WebSocketStream::from_raw_socket(tokio::io::duplex(1).0, Role::Server, None).await,
        ));
        assert_eq!(relayed.end().await, (Some(1012), "peer"));

        let mut relayed = Relayed::new().await;
        let (revoke, _) = oneshot::channel();
        let revoke = std::mem::replace(&mut relayed.revoke, revoke);
        revoke.send(()).unwrap();
        assert_eq!(relayed.end().await, (Some(1008), "revoked"));

        // What the peer says itself is passed on.
        let mut relayed = Relayed::new().await;
        relayed.peer.close(None).await.unwrap();
        assert_eq!(relayed.end().await, (None, "peer"));
        let mut relayed = Relayed::new().await;
        let said = tungstenite::protocol::CloseFrame {
            code: 4001.into(),
            reason: "why".into(),
        };
        relayed.peer.close(Some(said)).await.unwrap();
        assert_eq!(relayed.end().await, (Some(4001), "peer"));
    }

    #[tokio::test]
    async fn a_message_too_large_is_not_a_lost_connection() {
        let mut relayed = Relayed::new().await;
        relayed.peer.send(text(&"x".repeat(2048))).await.unwrap();
        assert_eq!(relayed.end().await, (Some(1009), "peer"));
        let mut relayed = Relayed::new().await;
        relayed.client.send(text(&"x".repeat(2048))).await.unwrap();
        assert_eq!(relayed.end().await, (Some(1009), "client"));
    }

    #[tokio::test]
    async fn a_client_that_closes_gets_its_close_back() {
        let mut relayed = Relayed::new().await;
        relayed.client.close(None).await.unwrap();
        assert!(matches!(
            relayed.peer.next().await,
            Some(Ok(tungstenite::Message::Close(_)))
        ));
        assert_eq!(relayed.end().await, (None, "client"));
    }
}
