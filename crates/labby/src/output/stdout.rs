//! The one place where CLI commands write their results to standard output.
//!
//! `println!` panics when a write fails, so command code writes through these
//! functions instead. A reader that closes the pipe (`labby logs | head`) has
//! seen all it wants: the rest of the output is dropped and the command goes on
//! to its own exit status. Every other failure, such as a full disk, is an
//! [`OutputError`] that reaches the normal error envelope.
//!
//! Protocol streams (`labby mcp`, `labby serve`) do not use this module.

use std::fmt::Display;
use std::io::{self, ErrorKind, Write as _};

/// The command result could not be written to standard output.
///
/// This says nothing about the operation behind the command, which may already
/// have completed.
#[derive(Debug, thiserror::Error)]
#[error(
    "Labby could not write the command output to standard output: {0}. The command itself may already have completed."
)]
pub struct OutputError(io::Error);

/// Write `text` as is. `Ok(false)` means that nobody reads the output any more.
pub fn deliver(text: &str) -> Result<bool, OutputError> {
    let mut stdout = io::stdout().lock();
    settle(
        stdout
            .write_all(text.as_bytes())
            .and_then(|()| stdout.flush()),
    )
}

/// Write `text` as is.
pub fn write_text(text: &str) -> Result<(), OutputError> {
    deliver(text).map(drop)
}

/// Write `line` and a line break.
pub fn write_line(line: impl Display) -> Result<(), OutputError> {
    write_text(&format!("{line}\n"))
}

/// Finish output that someone else (Clap) wrote to standard output.
pub fn finish(written: io::Result<()>) -> Result<(), OutputError> {
    settle(written.and_then(|()| io::stdout().lock().flush())).map(drop)
}

fn settle(written: io::Result<()>) -> Result<bool, OutputError> {
    match written {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(OutputError(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_closed_pipe_counts_as_delivered_enough() {
        assert!(settle(Ok(())).unwrap());
        assert!(!settle(Err(ErrorKind::BrokenPipe.into())).unwrap());
        let error = settle(Err(ErrorKind::StorageFull.into())).unwrap_err();
        assert!(error.to_string().contains("may already have completed"));
    }
}
