//! Stable agent-host errors.

use thiserror::Error;

/// Agent host result.
pub type Result<T> = std::result::Result<T, AgentHostError>;

/// Failures preserved until a product surface maps them.
#[derive(Debug, Error)]
pub enum AgentHostError {
    /// Input failed protocol or parameter validation.
    #[error("invalid agent host request: {0}")]
    InvalidRequest(String),
    /// A session, account or record does not exist.
    #[error("agent host record not found: {0}")]
    NotFound(String),
    /// The caller may not act on this session or account.
    #[error("not allowed to act on this agent session or account")]
    Forbidden,
    /// The request conflicts with current state, such as a turn already running.
    #[error("agent host state conflict: {0}")]
    Conflict(String),
    /// A process that the host did not start has the agent session open.
    #[error(
        "this chat is open in another Claude Code, for example in a terminal; close it there and try again, or go on with the chat there"
    )]
    HeldElsewhere,
    /// The adapter answered with an error or broke the protocol.
    #[error("agent provider failed: {}", said(.0))]
    Provider(String),
    /// The adapter process exited.
    #[error("agent provider process exited: {0}")]
    ProviderExited(String),
    /// Spawning or talking to a process or file failed.
    #[error("agent host I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite persistence failed.
    #[error("agent host persistence failed: {0}")]
    Store(#[from] rusqlite::Error),
    /// JSON encoding or decoding failed.
    #[error("agent host JSON failed: {0}")]
    Json(#[from] serde_json::Error),
}

/// What a JSON-RPC error says, at most 300 characters. Not its `data`: that can
/// repeat what the agent was sent, and this text goes to the log.
fn said(error: &str) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(error).unwrap_or_default();
    let said = match (parsed["message"].as_str(), parsed.get("code")) {
        (Some(message), _) => message.to_owned(),
        (None, Some(code)) => format!("error {code}"),
        (None, None) => error.to_owned(),
    };
    said.chars().take(300).collect()
}

/// The details an agent's error has in its `data`, unless it says them already.
fn details(error: &str) -> Option<String> {
    let error = serde_json::from_str::<serde_json::Value>(error).ok()?;
    let data = &error["data"];
    let more = [data, &data["message"], &data["details"]];
    let more = more.iter().find_map(|more| more.as_str())?;
    let known = error["message"]
        .as_str()
        .is_some_and(|said| said.contains(more));
    (!known).then(|| more.to_owned())
}

impl AgentHostError {
    /// Stable kind for surface mapping and agent-facing errors.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) | Self::Json(_) => "invalid_param",
            Self::NotFound(_) => "not_found",
            Self::Forbidden => "forbidden",
            Self::Conflict(_) | Self::HeldElsewhere => "conflict",
            Self::Provider(_) => "upstream_error",
            Self::ProviderExited(_) => "not_connected",
            Self::Io(_) | Self::Store(_) => "internal_error",
        }
    }

    /// The error for a client: with the agent's own details, and what a person
    /// can do about it where that is known. The log gets the plain error.
    #[must_use]
    pub fn with_advice(&self) -> String {
        use std::io::ErrorKind;

        use rusqlite::ErrorCode;

        const FULL: &str = "the disk that holds Labby's data is full; free some space";
        const ACCESS: &str = "check that Labby may write in its data folder";
        const DISK: &str = "check the disk that holds Labby's data";
        let advice = match self {
            Self::Provider(error) => match details(error) {
                Some(details) => return format!("{self}: {details}"),
                None => return self.to_string(),
            },
            Self::Io(error) => match error.kind() {
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => FULL,
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => ACCESS,
                _ => return self.to_string(),
            },
            Self::Store(error) => match error.sqlite_error_code() {
                Some(ErrorCode::DiskFull) => FULL,
                Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                    "Labby's database is damaged; put a backup of it back"
                }
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
                    "another program is using Labby's database; try again"
                }
                Some(ErrorCode::ReadOnly | ErrorCode::PermissionDenied | ErrorCode::CannotOpen) => {
                    ACCESS
                }
                Some(ErrorCode::SystemIoFailure) => DISK,
                _ => return self.to_string(),
            },
            _ => return self.to_string(),
        };
        format!("{self}; {advice}")
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::ffi;

    use super::*;

    #[test]
    fn an_agents_error_reads_as_text_and_only_clients_get_its_data() {
        let sign_in = r#"{"code":-32000,"message":"Sign in","data":{"details":"run /login"}}"#;
        for (error, logged, shown) in [
            ("no such session", "no such session", "no such session"),
            (
                r#"{"code":-3,"message":"Internal"}"#,
                "Internal",
                "Internal",
            ),
            (sign_in, "Sign in", "Sign in: run /login"),
            (r#"{"code":1,"message":"a: b","data":"b"}"#, "a: b", "a: b"),
            (r#"{"code":1,"data":"mine"}"#, "error 1", "error 1: mine"),
        ] {
            let error = AgentHostError::Provider(error.into());
            assert_eq!(
                error.to_string(),
                format!("agent provider failed: {logged}")
            );
            assert_eq!(
                error.with_advice(),
                format!("agent provider failed: {shown}")
            );
        }
    }

    #[test]
    fn a_failed_store_says_what_to_do_about_it() {
        let sqlite = |code| {
            AgentHostError::from(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
        };
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        for (error, advice) in [
            (full.into(), "free some space"),
            (sqlite(ffi::SQLITE_FULL), "free some space"),
            (sqlite(ffi::SQLITE_CORRUPT), "backup"),
            (sqlite(ffi::SQLITE_NOTADB), "backup"),
            (sqlite(ffi::SQLITE_BUSY), "try again"),
            (sqlite(ffi::SQLITE_READONLY), "may write"),
            (sqlite(ffi::SQLITE_IOERR), "check the disk"),
        ] {
            let said = error.with_advice();
            assert!(said.contains(advice), "{said}");
            assert!(said.starts_with(&error.to_string()), "{said}");
        }
        let other = AgentHostError::Conflict("busy".into());
        assert_eq!(other.with_advice(), other.to_string());
    }
}
