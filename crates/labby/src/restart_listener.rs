//! The HTTP listener that outlives a restart of `labby.service`.
//!
//! systemd keeps a duplicate of the listening socket in the unit's file
//! descriptor store. While one process stops and the next one starts, the
//! kernel queues new connections on it instead of refusing them, so a reverse
//! proxy waits rather than answering HTTP 502. Without a store (another
//! supervisor, or an older unit), every function here does nothing.

#[cfg(all(feature = "systemd", unix))]
mod systemd {
    use std::net::TcpListener;
    use std::sync::Mutex;

    /// Name of the stored descriptor. Any other one is left alone.
    const NAME: &str = "labby-http";

    static INHERITED: Mutex<Option<TcpListener>> = Mutex::new(None);

    fn position(names: &str) -> Option<usize> {
        names.split(':').position(|name| name == NAME)
    }

    /// Take the listener the previous process left. Call it before any other
    /// thread starts: it removes systemd's `LISTEN_*` variables.
    pub fn receive() {
        let ours =
            std::env::var("LISTEN_PID").is_ok_and(|pid| pid.parse() == Ok(std::process::id()));
        let index = std::env::var("LISTEN_FDNAMES")
            .ok()
            .and_then(|names| position(&names));
        let (true, Some(index)) = (ours, index) else {
            return;
        };
        match listenfd::ListenFd::from_env().take_tcp_listener(index) {
            Ok(listener) => {
                *INHERITED
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = listener;
            }
            // Tracing is not set up yet.
            Err(error) => eprintln!("labby: the kept HTTP listener is not usable: {error}"),
        }
    }

    /// The listener the previous process left, when it is bound to `addr`.
    /// One for another address (the configuration changed) is closed.
    pub(crate) async fn take(addr: &str) -> Option<tokio::net::TcpListener> {
        let kept = INHERITED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        let bound = kept.local_addr().ok()?;
        let wanted = tokio::net::lookup_host(addr)
            .await
            .is_ok_and(|mut wanted| wanted.any(|wanted| wanted == bound));
        let listener = if wanted {
            kept.set_nonblocking(true)
                .and_then(|()| tokio::net::TcpListener::from_std(kept))
                .ok()
        } else {
            // Closed now: `forget` below waits for the address to be free.
            drop(kept);
            None
        };
        if listener.is_none() {
            forget(bound).await;
        }
        tracing::info!(
            subsystem = "api_server",
            phase = "listener.inherited",
            %bound,
            addr,
            used = listener.is_some(),
            "previous process left its HTTP listener"
        );
        listener
    }

    /// Close the listener the previous process left, for a transport that does
    /// not serve HTTP on it.
    pub(crate) async fn release() {
        let kept = INHERITED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(bound) = kept.and_then(|kept| kept.local_addr().ok()) {
            forget(bound).await;
        }
    }

    /// Have systemd close its duplicate of the listener on `bound`, and wait
    /// for that: the new address can be the same port on another interface.
    async fn forget(bound: std::net::SocketAddr) {
        tell(&[
            sd_notify::NotifyState::FdStoreRemove,
            sd_notify::NotifyState::FdName(NAME),
        ]);
        for _ in 0..40 {
            if tokio::net::TcpListener::bind(bound).await.is_ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Ask systemd to hold `listener` open until the next process takes it.
    /// systemd ignores a socket it already holds.
    pub(crate) fn keep(listener: &tokio::net::TcpListener) {
        use std::os::fd::AsFd as _;

        if let Err(error) = sd_notify::notify_with_fds(
            &[
                sd_notify::NotifyState::FdStore,
                sd_notify::NotifyState::FdName(NAME),
            ],
            &[listener.as_fd()],
        ) {
            warn(&error);
        }
    }

    fn tell(state: &[sd_notify::NotifyState<'_>]) {
        if let Err(error) = sd_notify::notify(state) {
            warn(&error);
        }
    }

    fn warn(error: &std::io::Error) {
        tracing::warn!(
            subsystem = "api_server",
            phase = "listener.keep",
            %error,
            "systemd was not told about the HTTP listener; a restart refuses connections"
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_the_labby_listener_is_taken() {
            assert_eq!(position("labby-http"), Some(0));
            assert_eq!(position("other.socket:labby-http"), Some(1));
            assert_eq!(position("labby.socket:connection"), None);
            assert_eq!(position(""), None);
        }

        #[tokio::test]
        async fn a_listener_is_used_only_for_the_address_it_is_bound_to() {
            let bound = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = bound.local_addr().expect("address").to_string();
            *INHERITED.lock().expect("lock") = Some(bound.try_clone().expect("clone"));
            assert!(take("127.0.0.1:1").await.is_none(), "another address");
            assert!(take(&addr).await.is_none(), "it was closed");

            *INHERITED.lock().expect("lock") = Some(bound.try_clone().expect("clone"));
            release().await;
            assert!(take(&addr).await.is_none(), "another transport closed it");

            *INHERITED.lock().expect("lock") = Some(bound);
            let taken = take(&addr).await.expect("same address");
            let client = tokio::net::TcpStream::connect(&addr);
            let (accepted, connected) = tokio::join!(taken.accept(), client);
            accepted.expect("accept");
            connected.expect("connect");
        }
    }
}

#[cfg(all(feature = "systemd", unix))]
pub use systemd::receive;
#[cfg(all(feature = "systemd", unix))]
pub(crate) use systemd::{keep, release, take};

#[cfg(not(all(feature = "systemd", unix)))]
pub fn receive() {}

#[cfg(not(all(feature = "systemd", unix)))]
pub(crate) async fn take(_addr: &str) -> Option<tokio::net::TcpListener> {
    None
}

#[cfg(not(all(feature = "systemd", unix)))]
pub(crate) async fn release() {}

#[cfg(not(all(feature = "systemd", unix)))]
pub(crate) fn keep(_listener: &tokio::net::TcpListener) {}
