//! Answer the requests of connections accepted just before a stop.
//!
//! On a graceful stop, hyper closes a connection that it has read nothing from.
//! A client that connected a moment earlier then gets a reset, although its
//! request is on the way. [`StopGate::close`] stops accepting first and waits
//! until each accepted connection has sent something. The server's own
//! graceful stop answers those requests.

use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::middleware::AddExtension;
use axum::serve::{IncomingStream, Listener};
use axum::{Extension, Router};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;
use tower::{Layer as _, Service};

#[derive(Debug)]
struct State {
    stopping: bool,
    /// Whether the listener can still hand out a connection.
    accepting: bool,
    /// Open connections that nothing was read from yet.
    unread: usize,
}

/// Closes the [`GatedListener`] it was made with.
pub(super) struct StopGate(Arc<watch::Sender<State>>);

pub(super) struct GatedListener<L> {
    listener: L,
    state: Arc<watch::Sender<State>>,
}

pub(super) fn gate<L>(listener: L) -> (StopGate, GatedListener<L>) {
    let state = Arc::new(watch::Sender::new(State {
        stopping: false,
        accepting: true,
        unread: 0,
    }));
    (
        StopGate(Arc::clone(&state)),
        GatedListener { listener, state },
    )
}

impl StopGate {
    /// Stop accepting, then wait for the first bytes of each accepted
    /// connection, but not longer than `limit`: a client may open one in
    /// advance and never use it.
    pub(super) async fn close(self, limit: Duration) {
        let mut state = self.0.subscribe();
        self.0.send_modify(|state| state.stopping = true);
        drop(
            tokio::time::timeout(
                limit,
                state.wait_for(|state| !state.accepting && state.unread == 0),
            )
            .await,
        );
    }
}

impl<L: Listener> Listener for GatedListener<L> {
    type Io = GatedIo<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let mut state = self.state.subscribe();
        let stopped = async move { drop(state.wait_for(|state| state.stopping).await) };
        tokio::select! {
            biased;
            () = stopped => {
                self.state.send_modify(|state| state.accepting = false);
                std::future::pending().await
            }
            (io, addr) = self.listener.accept() => {
                self.state.send_modify(|state| state.unread += 1);
                (GatedIo { io, unread: Some(Unread(Arc::clone(&self.state))) }, addr)
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// Counts one connection as unread until it is dropped.
struct Unread(Arc<watch::Sender<State>>);

impl Drop for Unread {
    fn drop(&mut self) {
        self.0.send_modify(|state| state.unread -= 1);
    }
}

pub(super) struct GatedIo<T> {
    io: T,
    unread: Option<Unread>,
}

impl<T: AsyncRead + Unpin> AsyncRead for GatedIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let read = Pin::new(&mut this.io).poll_read(cx, buf);
        // Bytes, the end of the stream or an error: the client decided.
        if read.is_ready() {
            this.unread = None;
        }
        read
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for GatedIo<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write_vectored(cx, bufs)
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

/// `router` for a [`GatedListener`]. Handlers see the peer as
/// `ConnectInfo<L::Addr>`.
#[derive(Clone)]
pub(super) struct GatedService(pub(super) Router);

impl<L> Service<IncomingStream<'_, GatedListener<L>>> for GatedService
where
    L: Listener,
    L::Addr: Clone + Send + Sync,
{
    type Response = AddExtension<Router, ConnectInfo<L::Addr>>;
    type Error = Infallible;
    type Future = std::future::Ready<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, stream: IncomingStream<'_, GatedListener<L>>) -> Self::Future {
        let peer = ConnectInfo(stream.remote_addr().clone());
        std::future::ready(Ok(Extension(peer).layer(self.0.clone())))
    }
}

#[cfg(test)]
#[path = "stop_gate_tests.rs"]
mod tests;
