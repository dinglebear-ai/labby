use std::future::IntoFuture as _;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ConnectInfo;
use axum::routing::get;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::gate;
use crate::http_connections::{BoundedListener, ConnectionLimits, bounded_service};

struct Server {
    address: SocketAddr,
    accepted: std::sync::Arc<tokio::sync::watch::Sender<super::State>>,
    stop: tokio::sync::oneshot::Sender<()>,
    running: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn serve(limit: Duration) -> Server {
    let router = Router::new().route(
        "/peer",
        get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (gate, listener) = gate(listener);
    let accepted = std::sync::Arc::clone(&gate.0);
    let listener = BoundedListener::new(listener, ConnectionLimits::for_process());
    let server = axum::serve(
        listener,
        bounded_service(router, crate::in_place::door::Door::open()),
    )
    .with_graceful_shutdown(async move {
        let _ = stopped.await;
        gate.close(limit).await;
    })
    .into_future();
    Server {
        address,
        accepted,
        stop,
        running: tokio::spawn(server),
    }
}

/// Connect, and return once the server has accepted the connection.
async fn accepted_connection(server: &Server) -> TcpStream {
    let client = TcpStream::connect(server.address).await.unwrap();
    let mut state = server.accepted.subscribe();
    drop(state.wait_for(|state| state.unread == 1).await.unwrap());
    client
}

#[tokio::test]
async fn a_request_on_a_connection_accepted_before_the_stop_is_answered() {
    let server = serve(Duration::from_secs(10)).await;
    let mut client = accepted_connection(&server).await;
    let peer = client.local_addr().unwrap();
    server.stop.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    client
        .write_all(b"GET /peer HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.ends_with(&peer.to_string()), "{response}");
    server.running.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_connection_that_stays_silent_holds_the_stop_only_until_the_limit() {
    let server = serve(Duration::from_millis(200)).await;
    let _client = accepted_connection(&server).await;
    let started = Instant::now();
    server.stop.send(()).unwrap();
    server.running.await.unwrap().unwrap();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_stop_without_open_connections_does_not_wait() {
    let server = serve(Duration::from_secs(60)).await;
    let started = Instant::now();
    server.stop.send(()).unwrap();
    server.running.await.unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
}
