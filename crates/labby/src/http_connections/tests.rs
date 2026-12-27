use super::*;
use axum::routing::get;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

const LIMITS: ConnectionLimits = ConnectionLimits {
    open: 3,
    first_request: Duration::from_millis(400),
    idle: Duration::from_millis(400),
    stalled_write: Duration::from_millis(400),
};
const LONG: Duration = Duration::from_millis(1200);
const GET: &[u8] = b"GET /peer HTTP/1.1\r\nHost: x\r\n\r\n";

async fn serve(limits: ConnectionLimits) -> SocketAddr {
    let router = Router::new()
        .route(
            "/peer",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
                format!("peer {}", peer.ip())
            }),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(LONG).await;
                "slow done"
            }),
        )
        .route(
            "/stream",
            get(|| async {
                Body::from_stream(futures::stream::once(async {
                    tokio::time::sleep(LONG).await;
                    Ok::<_, Infallible>("stream done")
                }))
            }),
        )
        .route(
            "/endless",
            get(|| async {
                Body::from_stream(futures::stream::repeat_with(|| {
                    Ok::<_, Infallible>(bytes::Bytes::from_static(&[b'x'; 65_536]))
                }))
            }),
        )
        .route(
            "/echo",
            get(|request: Request| async {
                tokio::spawn(async move {
                    let upgraded = hyper::upgrade::on(request).await.unwrap();
                    let mut io = hyper_util::rt::TokioIo::new(upgraded);
                    let mut byte = [0];
                    while io.read_exact(&mut byte).await.is_ok() {
                        io.write_all(&byte).await.unwrap();
                    }
                });
                axum::http::Response::builder()
                    .status(StatusCode::SWITCHING_PROTOCOLS)
                    .header("connection", "upgrade")
                    .header("upgrade", "echo")
                    .body(Body::empty())
                    .unwrap()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let listener = BoundedListener::new(LoggedTcpListener(listener), limits);
    tokio::spawn(async move { axum::serve(listener, bounded_service(router)).await });
    address
}

async fn connect(address: SocketAddr, send: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(send).await.unwrap();
    stream
}

async fn read_until(stream: &mut TcpStream, text: &str) -> String {
    let mut read = Vec::new();
    let mut chunk = [0; 1024];
    while !String::from_utf8_lossy(&read).contains(text) {
        let count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .expect("response in time")
            .unwrap();
        assert_ne!(count, 0, "closed after {}", String::from_utf8_lossy(&read));
        read.extend_from_slice(&chunk[..count]);
    }
    String::from_utf8(read).unwrap()
}

async fn closed(stream: &mut TcpStream) {
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest));
    // A reset also means that the server closed it.
    drop(read.await.expect("the server closes it"));
}

#[tokio::test]
async fn unused_connections_are_closed() {
    let address = serve(LIMITS).await;
    let mut silent = connect(address, b"").await;
    let mut half = connect(address, b"GET /peer HTTP/1.1\r\nHo").await;
    let mut kept_alive = connect(address, GET).await;
    let response = read_until(&mut kept_alive, "peer 127.0.0.1").await;
    assert!(response.contains("content-length: 14"), "{response}");
    // Sent byte by byte, the head still has one deadline.
    half.write_all(b"s").await.unwrap();
    closed(&mut silent).await;
    closed(&mut half).await;
    closed(&mut kept_alive).await;
}

#[tokio::test]
async fn requests_streams_and_upgrades_outlive_the_idle_limits() {
    let address = serve(LIMITS).await;
    let mut slow = connect(address, b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let mut stream = connect(address, b"GET /stream HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let mut echo = connect(
        address,
        b"GET /echo HTTP/1.1\r\nHost: x\r\nConnection: upgrade\r\nUpgrade: echo\r\n\r\n",
    )
    .await;
    read_until(&mut echo, "\r\n\r\n").await;
    read_until(&mut slow, "slow done").await;
    read_until(&mut stream, "stream done").await;
    echo.write_all(b"!").await.unwrap();
    read_until(&mut echo, "!").await;
    // The slow connection is usable again within the idle limit.
    slow.write_all(GET).await.unwrap();
    read_until(&mut slow, "peer 127.0.0.1").await;
}

#[tokio::test]
async fn a_full_listener_closes_idle_connections_and_keeps_busy_ones() {
    let address = serve(ConnectionLimits {
        first_request: Duration::from_secs(60),
        idle: Duration::from_secs(60),
        ..LIMITS
    })
    .await;
    let mut busy = connect(address, b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let mut used = connect(address, GET).await;
    read_until(&mut used, "peer").await;
    let mut silent = connect(address, b"").await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    let mut fourth = connect(address, GET).await;
    read_until(&mut fourth, "peer").await;
    closed(&mut silent).await;
    assert!(started.elapsed() < Duration::from_secs(1));
    used.write_all(GET).await.unwrap();
    read_until(&mut used, "peer").await;
    read_until(&mut busy, "slow done").await;
}

#[tokio::test]
async fn a_client_that_stops_reading_is_disconnected() {
    let address = serve(ConnectionLimits { open: 1, ..LIMITS }).await;
    let _unread = connect(address, b"GET /endless HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let mut next = connect(address, GET).await;
    read_until(&mut next, "peer").await;
}
