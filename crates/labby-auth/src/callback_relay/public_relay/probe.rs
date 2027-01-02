//! Bounded reachability probe for one relay target.
//!
//! The probe only opens a TCP connection and closes it. It never sends an HTTP
//! request: the listener behind a target is the client that waits for its
//! sign-in callback, and a request would be taken for that callback.

use std::io;
use std::time::Duration;

use tokio::net::TcpStream;

/// What a target did when Labby tried to connect to it.
#[derive(Debug)]
pub enum ProbeOutcome {
    /// Something accepted the connection.
    Answering,
    /// The host refused it: it is up, and nothing listens on that port.
    NotListening(io::Error),
    /// Nothing came back in time.
    TimedOut,
    /// The host could not be reached or its name not be resolved.
    Unreachable(io::Error),
}

/// Connect to `host:port`, waiting at most `timeout`.
pub async fn probe_target(host: &str, port: u16, timeout: Duration) -> ProbeOutcome {
    // A URL writes an IPv6 host in brackets; a socket address lookup does not.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
        Ok(Ok(_)) => ProbeOutcome::Answering,
        Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused => {
            ProbeOutcome::NotListening(error)
        }
        Ok(Err(error)) => ProbeOutcome::Unreachable(error),
        Err(_) => ProbeOutcome::TimedOut,
    }
}

#[cfg(test)]
mod tests;
