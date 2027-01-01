//! Cursor-based replay over an inbox's event log, shared by `events/poll`,
//! `events/stream`, and webhook resumption.
//!
//! Every notice carries a per-inbox sequence number allocated in its publishing
//! transaction, so sequences are gap-free. A cursor names one inbox and one
//! position. Reading from a cursor returns retained events after that position;
//! any sequence the reader expected but cannot see (expired, pruned, or past
//! the `maxAgeMs` floor) makes the batch `truncated`.
use rusqlite::{Connection, OptionalExtension as _, params};

use super::super::codemode_notices::NoticeError;
use super::types::{EventError, EventFilter, EventKind, timestamp};

const CURSOR_PREFIX: &str = "lbe1";
pub(crate) const DEFAULT_MAX_EVENTS: u32 = 50;
pub(crate) const MAX_EVENTS: u32 = 100;

/// A position in one inbox's event log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EventCursor {
    inbox_id: String,
    seq: i64,
}

impl EventCursor {
    pub(crate) fn new(inbox_id: &str, seq: i64) -> Self {
        Self {
            inbox_id: inbox_id.to_owned(),
            seq,
        }
    }

    pub(crate) fn encode(&self) -> String {
        format!("{CURSOR_PREFIX}.{}.{}", self.inbox_id, self.seq)
    }

    /// Cursors are opaque to clients. A cursor that does not parse is invalid
    /// input; one that parses but names another inbox is treated as stale.
    pub(crate) fn parse(raw: &str) -> Result<Self, EventError> {
        if raw.len() > 128 || raw.chars().any(char::is_control) {
            return Err(EventError::Invalid);
        }
        let mut parts = raw.split('.');
        let (Some(CURSOR_PREFIX), Some(inbox_id), Some(seq), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(EventError::Invalid);
        };
        if inbox_id.is_empty()
            || !inbox_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(EventError::Invalid);
        }
        let seq = seq.parse::<i64>().map_err(|_| EventError::Invalid)?;
        if seq < 0 {
            return Err(EventError::Invalid);
        }
        Ok(Self::new(inbox_id, seq))
    }
}

/// What to read and how much.
#[derive(Clone, Debug)]
pub(crate) struct ReplayRequest {
    pub(super) cursor: Option<String>,
    pub(super) max_age_ms: Option<u64>,
    pub(super) max_events: u32,
    pub(super) filter: EventFilter,
}

impl ReplayRequest {
    /// The type of event this reads, and whether its reader had read before.
    pub(crate) fn wants(&self) -> (EventKind, bool) {
        (self.filter.event, self.cursor.is_some())
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct ReplayBatch {
    pub events: Vec<serde_json::Value>,
    pub cursor: String,
    pub truncated: bool,
    pub has_more: bool,
    /// Sequence the returned cursor points at.
    pub position: i64,
    /// Sequence the read started after; the resume point for a stream.
    pub start: i64,
}

impl ReplayBatch {
    pub(crate) fn start_cursor(&self, inbox_id: &str) -> String {
        EventCursor::new(inbox_id, self.start).encode()
    }
}

/// The wire body of one event, shared by webhook, poll, and push delivery.
#[allow(clippy::too_many_arguments)]
pub(crate) fn event_body(
    inbox_id: &str,
    seq: i64,
    notice_id: &str,
    source: &str,
    level: &str,
    message: &str,
    created: i64,
    expires: i64,
    message_id: Option<&str>,
    alert: Option<&serde_json::Value>,
) -> Result<serde_json::Value, NoticeError> {
    let kind = EventKind::of_source(source);
    let mut data = match (kind, alert) {
        (EventKind::Alert(_), Some(alert)) => {
            let mut data = alert.clone();
            data["message"] = message.into();
            data
        }
        _ => serde_json::json!({
            "id": notice_id, "source": source, "level": level,
            "message": message, "expires_at_unix_ms": expires
        }),
    };
    if let Some(message_id) = message_id {
        data["message_id"] = serde_json::Value::String(message_id.to_owned());
    }
    Ok(serde_json::json!({
        "eventId": notice_id,
        "name": kind.name(),
        "timestamp": timestamp(created)?,
        "cursor": EventCursor::new(inbox_id, seq).encode(),
        "data": data
    }))
}

struct Row {
    seq: i64,
    id: String,
    source: String,
    level: String,
    message: String,
    created: i64,
    expires: i64,
    message_id: Option<String>,
    /// What an alert is about, kept as the fifth field of the stored payload.
    alert: Option<serde_json::Value>,
}

/// The current head of an inbox's log, or `NotFound` for a missing inbox.
pub(crate) fn head(db: &Connection, inbox_id: &str, now: i64) -> Result<i64, NoticeError> {
    db.query_row(
        "SELECT last_seq FROM agent_inboxes WHERE id=?1 AND expires>?2",
        params![inbox_id, now],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(NoticeError::NotFound)
}

fn matches(filter: &EventFilter, row: &Row) -> bool {
    // One inbox holds either ordinary notices or message references; the
    // filter still checks, so a misrouted row is never delivered.
    filter.event == EventKind::of_source(&row.source)
        && filter.session_messages == row.message_id.is_some()
        && filter
            .source
            .as_deref()
            .is_none_or(|source| source == row.source)
}

/// Read events after `request.cursor`. A null cursor starts from now.
pub(crate) fn read(
    db: &Connection,
    inbox_id: &str,
    request: &ReplayRequest,
    now: i64,
) -> Result<ReplayBatch, EventError> {
    let last = head(db, inbox_id, now)?;
    let Some(raw) = request.cursor.as_deref() else {
        return Ok(ReplayBatch {
            events: Vec::new(),
            cursor: EventCursor::new(inbox_id, last).encode(),
            truncated: false,
            has_more: false,
            position: last,
            start: last,
        });
    };
    let cursor = EventCursor::parse(raw)?;
    // A cursor for another (or a recreated) inbox, or one from the future,
    // cannot be honored. Replay whatever this inbox still retains.
    let (start, mut truncated) = if cursor.inbox_id == inbox_id && cursor.seq <= last {
        (cursor.seq, false)
    } else {
        (0, true)
    };
    let rows = {
        let mut query = db.prepare(
            "SELECT seq,id,source,level,message,created,expires,message_id,json_extract(payload,'$[4]') FROM agent_notices
             WHERE inbox_id=?1 AND seq>?2 AND seq<=?3 AND expires>?4 ORDER BY seq",
        )?;
        query
            .query_map(params![inbox_id, start, last, now], |r| {
                Ok(Row {
                    seq: r.get(0)?,
                    id: r.get(1)?,
                    source: r.get(2)?,
                    level: r.get(3)?,
                    message: r.get(4)?,
                    created: r.get(5)?,
                    expires: r.get(6)?,
                    message_id: r.get(7)?,
                    alert: r
                        .get::<_, Option<String>>(8)?
                        .and_then(|alert| serde_json::from_str(&alert).ok()),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    // Sequences are gap-free, so fewer live rows than positions means some
    // events after the cursor are gone.
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) < last - start {
        truncated = true;
    }
    let floor = request
        .max_age_ms
        .map(|age| now.saturating_sub(i64::try_from(age).unwrap_or(i64::MAX)));
    let limit = request.max_events.clamp(1, MAX_EVENTS) as usize;
    let mut events = Vec::new();
    let mut position = last;
    let mut has_more = false;
    for (index, row) in rows.iter().enumerate() {
        if floor.is_some_and(|floor| row.created < floor) {
            truncated = true;
            continue;
        }
        if !matches(&request.filter, row) {
            continue;
        }
        if events.len() == limit {
            has_more = true;
            position = rows[index - 1].seq;
            break;
        }
        events.push(event_body(
            inbox_id,
            row.seq,
            &row.id,
            &row.source,
            &row.level,
            &row.message,
            row.created,
            row.expires,
            row.message_id.as_deref(),
            row.alert.as_ref(),
        )?);
    }
    Ok(ReplayBatch {
        events,
        cursor: EventCursor::new(inbox_id, position).encode(),
        truncated,
        has_more,
        position,
        start,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE agent_inboxes (id TEXT PRIMARY KEY, expires INTEGER, last_seq INTEGER);
             CREATE TABLE agent_notices (id TEXT PRIMARY KEY, inbox_id TEXT, seq INTEGER,
                source TEXT, level TEXT, message TEXT, created INTEGER, expires INTEGER, message_id TEXT,
                payload TEXT NOT NULL DEFAULT '[]');
             INSERT INTO agent_inboxes VALUES('inbox_A', 10000, 0);",
        )
        .unwrap();
        db
    }

    fn publish(db: &Connection, source: &str, created: i64, expires: i64) -> i64 {
        let seq: i64 = db
            .query_row(
                "UPDATE agent_inboxes SET last_seq=last_seq+1 WHERE id='inbox_A' RETURNING last_seq",
                [],
                |r| r.get(0),
            )
            .unwrap();
        db.execute(
            "INSERT INTO agent_notices VALUES(?1,'inbox_A',?2,?3,'info','m',?4,?5,NULL,'[]')",
            params![format!("notice_{seq}"), seq, source, created, expires],
        )
        .unwrap();
        seq
    }

    fn request(cursor: Option<String>) -> ReplayRequest {
        ReplayRequest {
            cursor,
            max_age_ms: None,
            max_events: DEFAULT_MAX_EVENTS,
            filter: EventFilter::default(),
        }
    }

    fn ids(batch: &ReplayBatch) -> Vec<&str> {
        batch
            .events
            .iter()
            .map(|e| e["eventId"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn null_cursor_starts_from_now_and_replays_later_events() {
        let db = store();
        publish(&db, "a", 1, 5000);
        let start = read(&db, "inbox_A", &request(None), 10).unwrap();
        assert_eq!(start.events.len(), 0);
        assert!(!start.truncated);
        assert_eq!(start.cursor, "lbe1.inbox_A.1");
        publish(&db, "a", 20, 5000);
        publish(&db, "b", 21, 5000);
        let next = read(&db, "inbox_A", &request(Some(start.cursor)), 30).unwrap();
        assert_eq!(ids(&next), ["notice_2", "notice_3"]);
        assert_eq!(next.events[1]["cursor"], "lbe1.inbox_A.3");
        assert_eq!(next.cursor, "lbe1.inbox_A.3");
        assert!(!next.truncated && !next.has_more);
    }

    #[test]
    fn expired_events_after_the_cursor_truncate() {
        let db = store();
        publish(&db, "a", 1, 15);
        publish(&db, "a", 2, 5000);
        let batch = read(&db, "inbox_A", &request(Some("lbe1.inbox_A.0".into())), 20).unwrap();
        assert_eq!(ids(&batch), ["notice_2"]);
        assert!(batch.truncated);
    }

    #[test]
    fn foreign_or_future_cursors_replay_retained_history_as_truncated() {
        let db = store();
        publish(&db, "a", 1, 5000);
        for raw in ["lbe1.inbox_B.0", "lbe1.inbox_A.99"] {
            let batch = read(&db, "inbox_A", &request(Some(raw.into())), 20).unwrap();
            assert_eq!(ids(&batch), ["notice_1"], "{raw}");
            assert!(batch.truncated, "{raw}");
        }
        for raw in [
            "",
            "lbe1.inbox_A",
            "lbe2.inbox_A.1",
            "lbe1.inbox_A.-1",
            "lbe1.a.b.1",
        ] {
            assert_eq!(
                read(&db, "inbox_A", &request(Some(raw.into())), 20),
                Err(EventError::Invalid),
                "{raw}"
            );
        }
    }

    #[test]
    fn max_events_pages_with_an_intermediate_cursor() {
        let db = store();
        for i in 0..5 {
            publish(&db, "a", i, 5000);
        }
        let mut req = request(Some("lbe1.inbox_A.0".into()));
        req.max_events = 2;
        let first = read(&db, "inbox_A", &req, 20).unwrap();
        assert_eq!(ids(&first), ["notice_1", "notice_2"]);
        assert!(first.has_more);
        assert_eq!(first.cursor, "lbe1.inbox_A.2");
        req.cursor = Some(first.cursor);
        let second = read(&db, "inbox_A", &req, 20).unwrap();
        assert_eq!(ids(&second), ["notice_3", "notice_4"]);
        req.cursor = Some(second.cursor);
        let last = read(&db, "inbox_A", &req, 20).unwrap();
        assert_eq!(ids(&last), ["notice_5"]);
        assert!(!last.has_more);
    }

    #[test]
    fn filters_skip_without_truncating_and_max_age_truncates() {
        let db = store();
        publish(&db, "a", 1, 5000);
        publish(&db, "b", 50, 5000);
        publish(&db, "a", 90, 5000);
        let mut req = request(Some("lbe1.inbox_A.0".into()));
        req.filter.source = Some("a".into());
        let batch = read(&db, "inbox_A", &req, 100).unwrap();
        assert_eq!(ids(&batch), ["notice_1", "notice_3"]);
        assert!(!batch.truncated);
        assert_eq!(batch.cursor, "lbe1.inbox_A.3");
        req.max_age_ms = Some(20);
        let aged = read(&db, "inbox_A", &req, 100).unwrap();
        assert_eq!(ids(&aged), ["notice_3"]);
        assert!(aged.truncated);
    }

    #[test]
    fn missing_inbox_is_not_found() {
        let db = store();
        assert_eq!(
            read(&db, "inbox_Z", &request(None), 1),
            Err(EventError::Store(NoticeError::NotFound))
        );
    }
}
