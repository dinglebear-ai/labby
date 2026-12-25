//! What the crate logs, for tests to read.

use std::cell::RefCell;
use std::io::Write;
use std::sync::Once;

thread_local! {
    static LOG: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// The lines logged on this thread at the default level while it lives.
pub(crate) struct TestLog(());

/// One subscriber for all threads: with one for each test, `tracing` can miss
/// lines of a test while another test's comes or goes.
struct Sink;

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        LOG.with_borrow_mut(|log| {
            if let Some(log) = log {
                log.extend_from_slice(bytes);
            }
        });
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl TestLog {
    pub(crate) fn start() -> Self {
        static ON: Once = Once::new();
        ON.call_once(|| {
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .with_writer(|| Sink)
                .init();
        });
        LOG.set(Some(Vec::new()));
        Self(())
    }

    pub(crate) fn text(&self) -> String {
        LOG.with_borrow(|log| String::from_utf8_lossy(log.as_deref().unwrap()).into_owned())
    }

    /// The one line that has all of `parts`.
    pub(crate) fn line(&self, parts: &[&str]) -> String {
        let text = self.text();
        let mut found = text
            .lines()
            .filter(|line| parts.iter().all(|part| line.contains(part)));
        let line = found.next();
        assert!(line.is_some(), "no line has {parts:?}:\n{text}");
        assert_eq!(found.next(), None, "twice in the log: {parts:?}");
        line.unwrap_or_default().to_owned()
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        LOG.set(None);
    }
}
