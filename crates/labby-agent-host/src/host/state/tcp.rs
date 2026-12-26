//! Port forwarding: AHP's `ahp-tcp:` channels.
//!
//! Each connection the host opens for a client is one task in its AHP
//! connection's `JoinSet`, so losing the AHP connection ends it. Only
//! programs on the host's own machine can be reached, as the agents a client
//! can start there already do. One of them that passes connections on, such as
//! a proxy, does so for a client too.

use std::io;
use std::net::{SocketAddr, ToSocketAddrs as _};
use std::sync::Arc;
use std::time::Duration;

use ahp_types::commands::{CreateTcpConnectionParams, SubscribeParams};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::timeout;

use super::windows::{flow_control, snapshot_message};
use super::{ConnId, Core, RpcError, ahp_codes, notification, rpc_codes, rpc_error};
#[cfg(test)]
use crate::OwnerId;
use crate::host::server::{Dispatcher, params, reply};
use crate::host::window::{Window, Windows, size};
use serde_json::{Value, json};

const SCHEME: &str = "ahp-tcp:";
/// The longest channel URI, so that a small frame still has room for data.
const MOST_URI: usize = 256;
/// The longest DNS name.
const MOST_HOST: usize = 253;
/// Connections one owner can have open, over all their AHP connections.
pub(in crate::host) const MOST_OPEN: usize = 64;
/// Bytes read from a destination at once.
const MOST_READ: usize = 48 << 10;

/// How long each step of a connection may take.
#[derive(Debug, Clone, Copy)]
pub(in crate::host) struct Waits {
    /// To resolve the name and connect.
    pub(in crate::host) open: Duration,
    /// For the client to subscribe.
    pub(in crate::host) subscribe: Duration,
    /// To write what the client sent before it closed the channel.
    pub(in crate::host) drain: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            open: Duration::from_secs(10),
            subscribe: Duration::from_secs(30),
            drain: Duration::from_secs(10),
        }
    }
}

/// One TCP channel of an AHP connection.
#[derive(Debug)]
pub(super) struct Tunnel {
    /// Tells this channel from a later one with the same URI.
    id: u64,
    phase: Phase,
    task: AbortHandle,
}

#[derive(Debug)]
enum Phase {
    /// The answer to the `createTcpConnection` with this id is still due.
    Opening {
        request: Value,
    },
    /// Open, and closed again when the client does not subscribe.
    Waiting(oneshot::Sender<mpsc::UnboundedReceiver<Upload>>),
    Running(Running),
    /// Reset. The channel stays until the client unsubscribes.
    Over,
}

#[derive(Debug)]
struct Running {
    /// What the client sent, for the task to write. The client's window
    /// bounds it, but for the last message: its frames may have been released
    /// before it was complete.
    uploads: mpsc::UnboundedSender<Upload>,
    /// Messages in `uploads` that the task is not done with.
    unwritten: usize,
    /// Frames of an unfinished message, released once nothing is unwritten.
    withheld: u64,
    client_ended: bool,
    host_ended: bool,
}

/// What the client sent, and its size in the window.
#[derive(Debug)]
pub(super) enum Upload {
    Data(Vec<u8>, u64),
    End(u64),
}

/// The connection to a destination. Dropping it before it is
/// [`done`](Self::done) resets the destination.
struct Destination {
    stream: TcpStream,
    done: bool,
}

impl Drop for Destination {
    fn drop(&mut self) {
        if !self.done {
            // It fails only for a socket that is already closed.
            drop(self.stream.set_zero_linger());
        }
    }
}

fn open_failed(why: &str) -> RpcError {
    rpc_error(ahp_codes::TCP_CONNECTION_OPEN_FAILED, why)
}

/// The addresses of this machine among those a name resolved to, in their
/// plain form: without IPv6, a socket cannot connect to `::ffff:127.0.0.1`.
fn own_addresses(found: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    found
        .map(|address| SocketAddr::new(address.ip().to_canonical(), address.port()))
        .filter(|address| address.ip().is_loopback())
        .collect()
}

/// Connect to `host`, which must resolve to this machine.
async fn open(
    host: String,
    port: u16,
    permit: Arc<OwnedSemaphorePermit>,
) -> Result<Destination, RpcError> {
    // Nothing can stop a lookup, so it counts as an open connection until it
    // ends, even when nobody waits for it any more.
    let found = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        (host.as_str(), port).to_socket_addrs()
    });
    let found = found.await.map_err(io::Error::other).flatten();
    // `connect` gets the addresses that were checked, never the name.
    let own = own_addresses(found.map_err(|error| {
        open_failed(&format!(
            "the host name could not be looked up: {error}; use localhost or 127.0.0.1"
        ))
    })?);
    if own.is_empty() {
        return Err(rpc_error(
            ahp_codes::PERMISSION_DENIED,
            "this host forwards only ports of its own machine; use localhost or 127.0.0.1",
        ));
    }
    let stream = TcpStream::connect(own.as_slice()).await.map_err(|error| {
        let why = if error.kind() == io::ErrorKind::ConnectionRefused {
            format!(
                "nothing listens on port {port} of this host; start the server there and try again"
            )
        } else {
            format!("could not connect to port {port} of this host: {error}")
        };
        open_failed(&why)
    })?;
    // The two ends decide how to group bytes, not the relay.
    drop(stream.set_nodelay(true));
    Ok(Destination {
        stream,
        done: false,
    })
}

/// Whom a line in the log is about. AHP does not say for which session a client
/// forwards a port, so there is none to name.
#[derive(Debug, Clone)]
struct About {
    conn: ConnId,
    actor: Option<Arc<str>>,
    port: i64,
}

impl About {
    fn refused(&self, error: &RpcError) {
        tracing::warn!(
            surface = "agent_host",
            action = "tcp.open",
            connection = self.conn,
            actor_key = self.actor.as_deref(),
            port = self.port,
            code = error.code,
            // It can quote what a client sent in the wrong place.
            error = format!("{:.300}", error.message),
            "a port was not forwarded"
        );
    }
}

/// A connection's task: open, wait for the subscription, then copy.
struct Job {
    dispatcher: Dispatcher,
    conn: ConnId,
    uri: String,
    id: u64,
    waits: Waits,
    windows: Arc<Windows>,
    permit: Arc<OwnedSemaphorePermit>,
    about: About,
}

impl Job {
    async fn run(self, host: String, port: u16) {
        let opened = timeout(self.waits.open, open(host, port, Arc::clone(&self.permit)))
            .await
            .unwrap_or_else(|_| Err(open_failed("the destination did not answer in time; check that its server runs, then try again")));
        let (uploads, subscribed) = oneshot::channel();
        let About { conn, actor, port } = &self.about;
        let (destination, answer) = match opened {
            Ok(destination) => {
                tracing::info!(
                    surface = "agent_host",
                    action = "tcp.open",
                    connection = conn,
                    actor_key = actor.as_deref(),
                    port,
                    "forwarding a port"
                );
                (Some(destination), Ok(uploads))
            }
            Err(error) => {
                self.about.refused(&error);
                (None, Err(error))
            }
        };
        self.dispatcher
            .lock()
            .tcp_opened(self.conn, &self.uri, self.id, answer);
        let Some(mut destination) = destination else {
            return;
        };
        let Ok(Ok(uploads)) = timeout(self.waits.subscribe, subscribed).await else {
            return self
                .dispatcher
                .lock()
                .tcp_expired(self.conn, &self.uri, self.id);
        };
        let (read, write) = destination.stream.split();
        let copied = tokio::try_join!(self.upload(uploads, write), self.download(read));
        match copied {
            Ok(_) => destination.done = true,
            Err(error) => {
                tracing::info!(
                    surface = "agent_host",
                    action = "tcp.copy",
                    connection = conn,
                    actor_key = actor.as_deref(),
                    port,
                    %error,
                    "a forwarded connection was reset"
                );
                self.dispatcher
                    .lock()
                    .tcp_failed(self.conn, &self.uri, self.id);
            }
        }
    }

    async fn upload(
        &self,
        mut uploads: mpsc::UnboundedReceiver<Upload>,
        mut write: tokio::net::tcp::WriteHalf<'_>,
    ) -> io::Result<()> {
        while let Some(upload) = uploads.recv().await {
            let (bytes, end) = match upload {
                Upload::Data(data, bytes) => {
                    write.write_all(&data).await?;
                    (bytes, false)
                }
                Upload::End(bytes) => {
                    write.shutdown().await?;
                    (bytes, true)
                }
            };
            self.dispatcher
                .lock()
                .tcp_written(self.conn, &self.uri, self.id, bytes);
            if end {
                return Ok(());
            }
        }
        // The channel is gone, and with it this task at its next pause.
        Err(io::ErrorKind::ConnectionAborted.into())
    }

    async fn download(&self, mut read: tokio::net::tcp::ReadHalf<'_>) -> io::Result<()> {
        let mut buffer = vec![0; MOST_READ];
        loop {
            // Reading on only when the client took the last bytes slows the
            // destination down to the client's pace.
            let room = self.windows.drained(&self.uri).await;
            let most = data_room(&self.uri, room).min(buffer.len());
            let count = read.read(&mut buffer[..most]).await?;
            self.dispatcher
                .lock()
                .tcp_read(self.conn, &self.uri, self.id, &buffer[..count]);
            if count == 0 {
                return Ok(());
            }
        }
    }
}

fn data_message(uri: &str, data: &str) -> String {
    notification("tcp/data", json!({"channel": uri, "data": data}))
}

/// The bytes that fit in one `tcp/data` message of `frame` UTF-16 bytes.
fn data_room(uri: &str, frame: u64) -> usize {
    let characters = frame.saturating_sub(size(&data_message(uri, ""))) / 2;
    usize::try_from(characters / 4 * 3).unwrap_or(0).max(1)
}

impl Core {
    /// How many connections an owner has open.
    #[cfg(test)]
    pub(in crate::host) fn tcp_held(&self, owner: &OwnerId) -> usize {
        let left = self.tcp_open.get(owner);
        left.map_or(0, |left| MOST_OPEN - left.available_permits())
    }

    /// A `createTcpConnection` request. Its answer goes out by itself, so the
    /// client's other messages do not wait for the destination.
    pub(in crate::host) fn create_tcp(
        &mut self,
        dispatcher: &Dispatcher,
        conn: ConnId,
        request: &Value,
        raw: &Value,
    ) {
        let entry = self.conns.get(&conn);
        let about = About {
            conn,
            actor: entry.and_then(|entry| entry.actor.clone()),
            port: raw["port"].as_i64().unwrap_or_default(),
        };
        if let Err(error) = self.start_tcp(dispatcher, about.clone(), request, raw) {
            about.refused(&error);
            self.send(conn, reply(request, Err(error)));
        }
    }

    fn start_tcp(
        &mut self,
        dispatcher: &Dispatcher,
        about: About,
        request: &Value,
        raw: &Value,
    ) -> Result<(), RpcError> {
        let conn = about.conn;
        if !self.is_ready(conn) {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "initialize or reconnect first",
            ));
        }
        let CreateTcpConnectionParams {
            channel: uri,
            host,
            port,
            ..
        } = params(raw)?;
        let invalid = |why: &str| rpc_error(rpc_codes::INVALID_PARAMS, why);
        if uri.len() <= SCHEME.len() || uri.len() > MOST_URI || !uri.starts_with(SCHEME) {
            return Err(invalid(
                "channel must be an ahp-tcp: URI of at most 256 bytes",
            ));
        }
        let port = u16::try_from(port)
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| invalid("port must be from 1 to 65535"))?;
        if host.is_empty() || host.len() > MOST_HOST {
            return Err(invalid("host must be a DNS name or an IP address"));
        }
        let waits = self.tcp_waits;
        let owner = self
            .owner_of(conn)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        let entry = self
            .conns
            .get_mut(&conn)
            .filter(|entry| entry.tx.is_some())
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        if entry.tunnels.contains_key(&uri) {
            return Err(rpc_error(
                ahp_codes::ALREADY_EXISTS,
                "the channel is already in use; choose another ahp-tcp: URI",
            ));
        }
        let full = || open_failed("too many connections are open; close one first");
        // Channels that were reset and never unsubscribed count here only.
        if entry.tunnels.len() >= MOST_OPEN {
            return Err(full());
        }
        let permit = Arc::clone(
            self.tcp_open
                .entry(owner)
                .or_insert_with(|| Arc::new(Semaphore::new(MOST_OPEN))),
        )
        .try_acquire_owned()
        .map_err(|_| full())?;
        self.touch += 1;
        let id = self.touch;
        let job = Job {
            dispatcher: dispatcher.clone(),
            conn,
            uri: uri.clone(),
            id,
            waits,
            windows: Arc::clone(&entry.windows),
            permit: Arc::new(permit),
            about,
        };
        while entry.tcp_tasks.try_join_next().is_some() {}
        let task = entry.tcp_tasks.spawn(job.run(host, port));
        let phase = Phase::Opening {
            request: request.clone(),
        };
        entry.tunnels.insert(uri, Tunnel { id, phase, task });
        Ok(())
    }

    fn tunnel(&mut self, conn: ConnId, uri: &str, id: u64) -> Option<&mut Tunnel> {
        let tunnel = self.conns.get_mut(&conn)?.tunnels.get_mut(uri)?;
        (tunnel.id == id).then_some(tunnel)
    }

    fn tcp_opened(
        &mut self,
        conn: ConnId,
        uri: &str,
        id: u64,
        outcome: Result<oneshot::Sender<mpsc::UnboundedReceiver<Upload>>, RpcError>,
    ) {
        let Some(tunnel) = self.tunnel(conn, uri, id) else {
            return;
        };
        let Phase::Opening { request } = &tunnel.phase else {
            return;
        };
        let request = request.clone();
        let answer = match outcome {
            Ok(subscribed) => {
                tunnel.phase = Phase::Waiting(subscribed);
                Ok(json!({}))
            }
            Err(error) => {
                self.forget_tunnel(conn, uri);
                Err(error)
            }
        };
        self.send(conn, reply(&request, answer));
    }

    /// The client did not subscribe in time.
    fn tcp_expired(&mut self, conn: ConnId, uri: &str, id: u64) {
        if let Some(tunnel) = self.tunnel(conn, uri, id) {
            if matches!(tunnel.phase, Phase::Running(_)) {
                // It did, just as the wait ended.
                return self.reset_tcp(conn, uri);
            }
            tracing::info!(
                surface = "agent_host",
                action = "tcp.subscribe",
                connection = conn,
                "closing a forwarded connection nobody subscribed to"
            );
            self.forget_tunnel(conn, uri);
        }
    }

    fn forget_tunnel(&mut self, conn: ConnId, uri: &str) -> Option<Tunnel> {
        let entry = self.conns.get_mut(&conn)?;
        let tunnel = entry.tunnels.remove(uri)?;
        entry.forget(uri);
        Some(tunnel)
    }

    /// A `subscribe` for a TCP channel, which only the AHP connection that
    /// made it knows. `None` when the channel is of another kind.
    pub(super) fn subscribe_tcp(
        &mut self,
        conn: ConnId,
        params: &SubscribeParams,
    ) -> Option<Result<Value, RpcError>> {
        let uri = params.channel.as_str();
        uri.starts_with(SCHEME)
            .then(|| self.open_tcp_window(conn, uri, params))
    }

    fn open_tcp_window(
        &mut self,
        conn: ConnId,
        uri: &str,
        params: &SubscribeParams,
    ) -> Result<Value, RpcError> {
        let seq = self.seq;
        let invalid = |why: &str| rpc_error(rpc_codes::INVALID_PARAMS, why);
        let entry = self
            .conns
            .get_mut(&conn)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        let tunnel = entry
            .tunnels
            .get_mut(uri)
            .filter(|tunnel| matches!(tunnel.phase, Phase::Waiting(_) | Phase::Running(_)))
            .ok_or_else(|| {
                let why =
                    format!("channel not found: {uri}; open it with createTcpConnection first");
                rpc_error(ahp_codes::NOT_FOUND, why)
            })?;
        let offer = params.flow_control.as_ref().ok_or_else(|| {
            invalid("a TCP channel needs flowControl; subscribe with flowControl.receive")
        })?;
        let window = Window::accept(uri, &offer.receive)
            .map_err(invalid)?
            .ok_or_else(|| {
                invalid("the channel's URI leaves no room in a frame; offer a larger maxFrameBytes")
            })?;
        if !entry.windows.has_room(uri) {
            return Err(rpc_error(
                rpc_codes::INVALID_REQUEST,
                "the snapshots of earlier subscribe requests still wait for credit; send channel/credit for them first",
            ));
        }
        if matches!(tunnel.phase, Phase::Waiting(_)) {
            let (uploads, receiver) = mpsc::unbounded_channel();
            let running = Phase::Running(Running {
                uploads,
                unwritten: 0,
                withheld: 0,
                client_ended: false,
                host_ended: false,
            });
            if let Phase::Waiting(subscribed) = std::mem::replace(&mut tunnel.phase, running)
                && subscribed.send(receiver).is_err()
            {
                self.forget_tunnel(conn, uri);
                let why = "the channel was closed because nobody subscribed in time; open a new one with createTcpConnection";
                return Err(rpc_error(ahp_codes::NOT_FOUND, why));
            }
        }
        let snapshot = json!({"resource": uri, "state": {}, "fromSeq": seq});
        let first = snapshot_message(uri, &snapshot);
        entry.windows.open(uri, window, Some(first), Vec::new());
        entry.incoming.entry(uri.to_owned()).or_default();
        Ok(json!({"flowControl": flow_control(window)}))
    }

    /// Bytes from the destination, or its end when there are none.
    fn tcp_read(&mut self, conn: ConnId, uri: &str, id: u64, bytes: &[u8]) {
        let Some(Tunnel {
            phase: Phase::Running(running),
            ..
        }) = self.tunnel(conn, uri, id)
        else {
            return;
        };
        let message = if bytes.is_empty() {
            running.host_ended = true;
            notification("tcp/eof", json!({"channel": uri}))
        } else {
            data_message(uri, &STANDARD.encode(bytes))
        };
        self.send_on(conn, uri, message, None);
    }

    /// The task is done with a message from the client.
    fn tcp_written(&mut self, conn: ConnId, uri: &str, id: u64, bytes: u64) {
        let Some(Tunnel {
            phase: Phase::Running(running),
            ..
        }) = self.tunnel(conn, uri, id)
        else {
            return;
        };
        running.unwritten -= 1;
        let withheld = if running.unwritten == 0 {
            std::mem::take(&mut running.withheld)
        } else {
            0
        };
        self.release(conn, uri, bytes + withheld);
    }

    /// The connection to the destination broke.
    fn tcp_failed(&mut self, conn: ConnId, uri: &str, id: u64) {
        if self.tunnel(conn, uri, id).is_some() {
            self.reset_tcp(conn, uri);
        }
    }

    /// Abort a channel and tell the client.
    fn reset_tcp(&mut self, conn: ConnId, uri: &str) {
        self.end_tcp(conn, uri);
        self.send(conn, notification("tcp/reset", json!({"channel": uri})));
    }

    /// Close the connection to the destination, and drop what still waits for
    /// either side.
    pub(super) fn end_tcp(&mut self, conn: ConnId, uri: &str) {
        let Some(entry) = self.conns.get_mut(&conn) else {
            return;
        };
        let Some(tunnel) = entry.tunnels.get_mut(uri) else {
            return;
        };
        if matches!(tunnel.phase, Phase::Opening { .. }) {
            self.unsubscribe_tcp(conn, uri);
            return;
        }
        tunnel.task.abort();
        tunnel.phase = Phase::Over;
        entry.windows.discard(uri);
    }

    /// A message, or with `None` a part of one, that the client sent on a TCP
    /// channel and that took `bytes` of its window.
    pub(super) fn tcp_sent(
        &mut self,
        conn: ConnId,
        uri: &str,
        bytes: u64,
        message: Option<(&str, &Value)>,
    ) {
        let entry = self.conns.get_mut(&conn);
        let tunnel = entry.and_then(|entry| entry.tunnels.get_mut(uri));
        let Some(tunnel) = tunnel else {
            return;
        };
        let running = match &mut tunnel.phase {
            Phase::Running(running) => running,
            Phase::Over => return self.release(conn, uri, bytes),
            // The client has to subscribe before it can send.
            Phase::Opening { .. } => return self.end_tcp(conn, uri),
            Phase::Waiting(_) => return self.reset_tcp(conn, uri),
        };
        let upload = match message {
            None if running.unwritten == 0 => return self.release(conn, uri, bytes),
            None => {
                // It is not released while the destination is behind, or
                // one client could make the host hold any amount.
                running.withheld += bytes;
                return;
            }
            Some(("tcp/data", params)) if !running.client_ended => {
                let data = params["data"].as_str().unwrap_or_default();
                STANDARD
                    .decode(data)
                    .ok()
                    .filter(|data| !data.is_empty())
                    .map(|data| Upload::Data(data, bytes))
            }
            Some(("tcp/eof", _)) if !running.client_ended => {
                running.client_ended = true;
                Some(Upload::End(bytes))
            }
            Some(("tcp/data" | "tcp/eof", _)) => None,
            Some((method, params)) => {
                // Every message here names this channel, so none is for automations.
                drop(self.data(conn, method, params));
                return self.release(conn, uri, bytes);
            }
        };
        let Some(upload) = upload else {
            self.reset_tcp(conn, uri);
            return self.release(conn, uri, bytes);
        };
        running.unwritten += 1;
        // The task is gone only when the connection just broke, and is then
        // about to say so.
        drop(running.uploads.send(upload));
    }

    /// The client closed the channel. Returns whether there was one.
    pub(super) fn unsubscribe_tcp(&mut self, conn: ConnId, uri: &str) -> bool {
        let drain = self.tcp_waits.drain;
        let Some(entry) = self.conns.get_mut(&conn) else {
            return false;
        };
        let told = entry.windows.is_told(uri);
        let Some(tunnel) = self.forget_tunnel(conn, uri) else {
            return false;
        };
        let task = tunnel.task;
        match tunnel.phase {
            Phase::Running(running) if running.client_ended && running.host_ended && told => {
                if let Some(entry) = self.conns.get_mut(&conn) {
                    entry.tcp_tasks.spawn(async move {
                        tokio::time::sleep(drain).await;
                        task.abort();
                    });
                }
            }
            Phase::Opening { request } => {
                task.abort();
                let error = open_failed(
                    "the client closed or used the channel before it was open; wait for the answer to createTcpConnection",
                );
                self.send(conn, reply(&request, Err(error)));
            }
            _ => task.abort(),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Limits;
    use crate::host::window::Incoming;

    const URI: &str = "ahp-tcp:/t1";

    #[test]
    fn a_name_that_also_points_elsewhere_reaches_only_this_machine() {
        let found = [
            "10.0.0.1:80",
            "127.0.0.1:80",
            "[::1]:80",
            "[fd00::1]:80",
            "[::ffff:127.0.0.1]:81",
        ];
        let own = own_addresses(found.iter().map(|address| address.parse().unwrap()));
        assert_eq!(
            own,
            ["127.0.0.1:80", "[::1]:80", "127.0.0.1:81"].map(|a| a.parse().unwrap())
        );
    }

    /// A channel whose task takes nothing, and what has to live as long.
    fn stuck(core: &mut Core) -> (ConnId, impl Sized + use<>) {
        let (tx, sent) = mpsc::channel(64);
        let conn = core.add_conn(OwnerId::new("alice"), tx, Arc::default(), Arc::default());
        let (uploads, waiting) = mpsc::unbounded_channel();
        let phase = Phase::Running(Running {
            uploads,
            unwritten: 0,
            withheld: 0,
            client_ended: false,
            host_ended: false,
        });
        let task = tokio::spawn(std::future::pending::<()>()).abort_handle();
        let entry = core.conns.get_mut(&conn).unwrap();
        let tunnel = Tunnel { id: 7, phase, task };
        entry.tunnels.insert(URI.to_owned(), tunnel);
        entry.incoming.insert(URI.to_owned(), Incoming::default());
        (conn, (waiting, sent))
    }

    #[tokio::test]
    async fn frames_are_released_only_while_the_destination_keeps_up() {
        let mut core = Core::new(Limits::default(), Vec::new());
        let (conn, _waiting) = stuck(&mut core);
        let released = |core: &Core| core.conns[&conn].incoming[URI].released();
        let send = |core: &mut Core, method: &str, params: Value| {
            let text = notification(method, params.clone());
            drop(core.notified(conn, method, &params, &text));
            size(&text)
        };
        let part = json!({"channel": URI, "data": "{"});
        let first = send(&mut core, "channel/frame", part.clone());
        assert_eq!(released(&core), first);
        let rest = json!({"channel": URI, "final": true, "data": &data_message(URI, "SGk=")[1..]});
        let last = send(&mut core, "channel/frame", rest);
        assert_eq!(released(&core), first, "not written yet");
        let more = send(&mut core, "channel/frame", part);
        assert_eq!(released(&core), first, "the destination is behind");
        // A task of an earlier channel with this URI says nothing of this one.
        core.tcp_written(conn, URI, 6, last);
        assert_eq!(released(&core), first);
        core.tcp_written(conn, URI, 7, last);
        assert_eq!(released(&core), first + last + more);
    }

    #[tokio::test]
    async fn a_channel_subscribed_to_just_as_the_wait_ends_is_reset() {
        let mut core = Core::new(Limits::default(), Vec::new());
        let (conn, _waiting) = stuck(&mut core);
        core.tcp_expired(conn, URI, 7);
        let tunnel = &core.conns[&conn].tunnels[URI];
        assert!(matches!(tunnel.phase, Phase::Over));
    }

    #[tokio::test]
    async fn closing_a_connection_ends_its_tasks_at_once() {
        let mut core = Core::new(Limits::default(), Vec::new());
        let (conn, _waiting) = stuck(&mut core);
        let tasks = &mut core.conns.get_mut(&conn).unwrap().tcp_tasks;
        tasks.spawn(std::future::pending());
        core.close(conn);
        let tasks = &mut core.conns.get_mut(&conn).unwrap().tcp_tasks;
        let ended = timeout(Duration::from_secs(5), tasks.join_next()).await;
        assert!(ended.unwrap().unwrap().unwrap_err().is_cancelled());
    }
}
