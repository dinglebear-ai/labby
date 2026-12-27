//! Operator notification inbox.
//!
//! Earlier releases recorded failed Depot ingestion runs here. Nothing writes
//! to the inbox now; records an installation already holds stay readable.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::installation::InstallationPaths;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRecord {
    pub id: String,
    pub created_at_unix_ms: u64,
    pub level: String,
    pub title: String,
    pub body: String,
    pub source: String,
    pub dedupe_key: String,
}

/// `notifications.json`: a keyed object, or the bare record array that the
/// first releases wrote.
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredInbox {
    Keyed { records: Vec<NotificationRecord> },
    Legacy(Vec<NotificationRecord>),
}

#[derive(Clone, Debug, Default)]
pub struct NotificationCenter {
    records: Vec<NotificationRecord>,
    unreadable: bool,
}

impl NotificationCenter {
    /// The inbox of an installation whose stored records could not be read.
    #[must_use]
    pub fn unreadable() -> Self {
        Self {
            records: Vec::new(),
            unreadable: true,
        }
    }

    pub async fn open() -> Result<Self> {
        let path = InstallationPaths::resolve()?
            .root()
            .join("notifications.json");
        Self::read(&path).await
    }

    async fn read(path: &Path) -> Result<Self> {
        let bytes = match tokio::fs::read(path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", path.display()));
            }
        };
        let (StoredInbox::Keyed { records } | StoredInbox::Legacy(records)) =
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
        Ok(Self {
            records,
            unreadable: false,
        })
    }

    /// The stored records, or `None` when they could not be read. That is not
    /// an empty inbox.
    #[must_use]
    pub fn list(&self) -> Option<&[NotificationRecord]> {
        (!self.unreadable).then_some(&self.records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stored_records_from_both_file_formats_stay_readable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notifications.json");
        let missing = NotificationCenter::read(&path).await.unwrap();
        assert_eq!(missing.list().unwrap().len(), 0);

        let record = serde_json::json!({
            "id": "old", "createdAtUnixMs": 1, "level": "error", "title": "Depot ingestion failed",
            "body": "body", "source": "depot_ingest", "dedupeKey": "depot:source:job-1",
        });
        for stored in [
            serde_json::json!([record]),
            serde_json::json!({
                "records": [record],
                "source_cursors": {"source": {"key": "latest", "at": "2026-09-29T00:00:00Z"}},
                "pending_apprise": [record],
                "apprise_overflow_count": 0,
            }),
        ] {
            tokio::fs::write(&path, stored.to_string()).await.unwrap();
            let center = NotificationCenter::read(&path).await.unwrap();
            let records = center.list().unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].source, "depot_ingest");
        }
    }
}
