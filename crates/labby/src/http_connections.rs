//! Limits on the connections of the hosted HTTP listeners.
//!
//! Every open connection costs a file descriptor, and clients can hold one
//! without ever sending a request. [`BoundedListener`] caps how many are open,
//! closes the ones that stay idle, and at the cap closes the longest-idle one
//! to admit a new client. A connection with a request in progress, a stream
//! being sent, or an accepted protocol upgrade is not idle.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use axum::serve::{IncomingStream, Listener};
use futures::task::AtomicWaker;
use hyper::body::{Body as HttpBody, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};
use tower::Service;

/// How long to wait for a busy connection to become idle before looking again.
const FULL_RECHECK: Duration = Duration::from_millis(250);
const FULL_WARNING_INTERVAL: Duration = Duration::from_secs(60);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
pub(crate) struct ConnectionLimits {
    /// Connections open at once.
    open: usize,
    /// Time a new connection has to complete its first request head.
    first_request: Duration,
    /// Time a connection may stay open between requests. Reverse proxies keep
    /// idle backend connections for one to two minutes, so this is longer.
    idle: Duration,
    /// Time a client may leave a response unread.
    stalled_write: Duration,
}

impl ConnectionLimits {
    /// Limits for this process: at most half of its file descriptors, so
    /// upstreams, databases and logs keep theirs.
    pub(crate) fn for_process() -> Self {
        #[cfg(unix)]
        let descriptors = rustix::process::getrlimit(rustix::process::Resource::Nofile)
            .current
            .and_then(|limit| usize::try_from(limit).ok())
            .unwrap_or(usize::MAX);
        #[cfg(not(unix))]
        let descriptors = usize::MAX;
        Self {
            open: (descriptors / 2).clamp(16, 4096),
            first_request: Duration::from_secs(15),
            idle: Duration::from_secs(300),
            stalled_write: Duration::from_secs(300),
        }
    }
}

/// A TCP listener that logs why it cannot accept.
pub(crate) struct LoggedTcpListener(pub(crate) tokio::net::TcpListener);

impl Listener for LoggedTcpListener {
    type Io = tokio::net::TcpStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok(accepted) => return accepted,
                // The client gave up; the listener is fine.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    tracing::error!(
                        subsystem = "api_server",
                        phase = "listener.accept.failed",
                        error = %error,
                        "HTTP listener cannot accept connections; retrying"
                    );
                    tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

#[derive(Debug)]
struct Activity {
    requests_in_progress: usize,
    served_a_request: bool,
    upgraded: bool,
    idle_since: Instant,
    /// Set to have an idle connection close itself.
    closing: bool,
}

struct Connection {
    activity: Mutex<Activity>,
    reader: AtomicWaker,
}

impl Connection {
    fn activity(&self) -> MutexGuard<'_, Activity> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin_request(self: &Arc<Self>) -> RequestInProgress {
        let mut activity = self.activity();
        activity.requests_in_progress += 1;
        activity.served_a_request = true;
        // Its request arrived just in time; another one is picked instead.
        activity.closing = false;
        drop(activity);
        RequestInProgress(Arc::clone(self))
    }

    /// When this connection has been idle for too long; `None` while in use.
    fn idle_deadline(&self, limits: &ConnectionLimits) -> Option<Instant> {
        let activity = self.activity();
        if activity.closing {
            return Some(activity.idle_since);
        }
        if activity.upgraded || activity.requests_in_progress > 0 {
            return None;
        }
        let allowed = if activity.served_a_request {
            limits.idle
        } else {
            limits.first_request
        };
        Some(activity.idle_since + allowed)
    }
}

/// Held from the arrival of a request until its response body is done.
struct RequestInProgress(Arc<Connection>);

impl RequestInProgress {
    fn mark_upgraded(&self) {
        self.0.activity().upgraded = true;
    }
}

impl Drop for RequestInProgress {
    fn drop(&mut self) {
        let mut activity = self.0.activity();
        activity.requests_in_progress -= 1;
        activity.idle_since = Instant::now();
    }
}

struct OpenConnections {
    limits: ConnectionLimits,
    permits: Arc<Semaphore>,
    next_id: AtomicU64,
    open: Mutex<HashMap<u64, Arc<Connection>>>,
    warned_at: Mutex<Option<Instant>>,
}

impl OpenConnections {
    async fn admit(&self) -> OwnedSemaphorePermit {
        loop {
            if let Ok(permit) = Arc::clone(&self.permits).try_acquire_owned() {
                return permit;
            }
            self.warn_full();
            self.close_longest_idle();
            tokio::select! {
                permit = Arc::clone(&self.permits).acquire_owned() => {
                    return permit.expect("the connection semaphore is never closed");
                }
                () = tokio::time::sleep(FULL_RECHECK) => {}
            }
        }
    }

    fn close_longest_idle(&self) {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let idle = open
            .values()
            .filter_map(|connection| {
                let activity = connection.activity();
                (!activity.upgraded && !activity.closing && activity.requests_in_progress == 0)
                    // One that never sent a request goes before a used one.
                    .then_some(((activity.served_a_request, activity.idle_since), connection))
            })
            .min_by_key(|(age, _)| *age);
        if let Some((_, connection)) = idle {
            let mut activity = connection.activity();
            if activity.requests_in_progress == 0 {
                activity.closing = true;
                drop(activity);
                connection.reader.wake();
            }
        }
    }

    fn warn_full(&self) {
        let mut warned_at = self
            .warned_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if warned_at.is_none_or(|at| at.elapsed() >= FULL_WARNING_INTERVAL) {
            *warned_at = Some(Instant::now());
            tracing::warn!(
                subsystem = "api_server",
                phase = "listener.full",
                open_connections = self.limits.open,
                "connection limit reached; closing idle connections to admit new clients"
            );
        }
    }
}

/// `L` with [`ConnectionLimits`]. Serve it with [`bounded_service`].
pub(crate) struct BoundedListener<L> {
    listener: L,
    connections: Arc<OpenConnections>,
}

impl<L> BoundedListener<L> {
    pub(crate) fn new(listener: L, limits: ConnectionLimits) -> Self {
        Self {
            listener,
            connections: Arc::new(OpenConnections {
                limits,
                permits: Arc::new(Semaphore::new(limits.open)),
                next_id: AtomicU64::new(0),
                open: Mutex::default(),
                warned_at: Mutex::default(),
            }),
        }
    }
}

impl<L: Listener> Listener for BoundedListener<L> {
    type Io = BoundedIo<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, peer) = self.listener.accept().await;
        let permit = self.connections.admit().await;
        let connection = Arc::new(Connection {
            activity: Mutex::new(Activity {
                requests_in_progress: 0,
                served_a_request: false,
                upgraded: false,
                idle_since: Instant::now(),
                closing: false,
            }),
            reader: AtomicWaker::new(),
        });
        let id = self.connections.next_id.fetch_add(1, Ordering::Relaxed);
        self.connections
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, Arc::clone(&connection));
        let first_check = Instant::now() + self.connections.limits.first_request;
        (
            BoundedIo {
                io,
                idle_check: Box::pin(tokio::time::sleep_until(first_check)),
                stalled_write: None,
                slot: Slot {
                    id,
                    connection,
                    connections: Arc::clone(&self.connections),
                    _permit: permit,
                },
            },
            peer,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// One place in [`OpenConnections`], given back on drop.
struct Slot {
    id: u64,
    connection: Arc<Connection>,
    connections: Arc<OpenConnections>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.connections
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

pub(crate) struct BoundedIo<T> {
    io: T,
    /// Always armed, so a connection that becomes idle without being read is
    /// still looked at.
    idle_check: Pin<Box<Sleep>>,
    stalled_write: Option<Pin<Box<Sleep>>>,
    slot: Slot,
}

impl<T> BoundedIo<T> {
    /// Ready once this connection has been idle for too long.
    fn poll_idle(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        let limits = self.slot.connections.limits;
        loop {
            match self.slot.connection.idle_deadline(&limits) {
                Some(deadline) if deadline <= Instant::now() => return Poll::Ready(()),
                Some(deadline) if self.idle_check.deadline() != deadline => {
                    self.idle_check.as_mut().reset(deadline);
                }
                None if self.idle_check.is_elapsed() => {
                    let later = Instant::now() + limits.idle;
                    self.idle_check.as_mut().reset(later);
                }
                _ => {}
            }
            ready!(self.idle_check.as_mut().poll(cx));
        }
    }

    /// `written`, or a timeout once the peer has not read for too long.
    fn poll_stalled(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if written.is_ready() || self.slot.connection.activity().upgraded {
            self.stalled_write = None;
            return written;
        }
        let limit = self.slot.connections.limits.stalled_write;
        let stalled = self
            .stalled_write
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        ready!(stalled.as_mut().poll(cx));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for BoundedIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if let Poll::Ready(read) = Pin::new(&mut this.io).poll_read(cx, buf) {
            return Poll::Ready(read);
        }
        this.slot.connection.reader.register(cx.waker());
        // Reporting the end of the stream has the server close it normally.
        this.poll_idle(cx).map(Ok)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for BoundedIo<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.io).poll_write(cx, buf);
        this.poll_stalled(cx, written)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.io).poll_write_vectored(cx, bufs);
        this.poll_stalled(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// `router` for a [`BoundedListener`]. Handlers see the peer address as
/// `ConnectInfo<L::Addr>`.
pub(crate) fn bounded_service(router: Router) -> BoundedMakeService {
    BoundedMakeService(router)
}

#[derive(Clone)]
pub(crate) struct BoundedMakeService(Router);

impl<L> Service<IncomingStream<'_, BoundedListener<L>>> for BoundedMakeService
where
    L: Listener,
    L::Addr: Clone,
{
    type Response = ConnectionService<L::Addr>;
    type Error = Infallible;
    type Future = std::future::Ready<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, stream: IncomingStream<'_, BoundedListener<L>>) -> Self::Future {
        std::future::ready(Ok(ConnectionService {
            router: self.0.clone(),
            connection: Arc::clone(&stream.io().slot.connection),
            peer: stream.remote_addr().clone(),
        }))
    }
}

/// The router as one connection sees it.
#[derive(Clone)]
pub(crate) struct ConnectionService<A> {
    router: Router,
    connection: Arc<Connection>,
    peer: A,
}

impl<A: Clone + Send + Sync + 'static> Service<Request> for ConnectionService<A> {
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Service::<Request>::poll_ready(&mut self.router, cx)
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        let in_progress = self.connection.begin_request();
        let connect = request.method() == Method::CONNECT;
        request
            .extensions_mut()
            .insert(ConnectInfo(self.peer.clone()));
        let response = self.router.call(request);
        Box::pin(async move {
            let response = response.await?;
            let status = response.status();
            if status == StatusCode::SWITCHING_PROTOCOLS || (connect && status.is_success()) {
                in_progress.mark_upgraded();
            }
            Ok(response.map(|body| {
                Body::new(TrackedBody {
                    body,
                    _in_progress: in_progress,
                })
            }))
        })
    }
}

struct TrackedBody {
    body: Body,
    _in_progress: RequestInProgress,
}

impl HttpBody for TrackedBody {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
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
}
