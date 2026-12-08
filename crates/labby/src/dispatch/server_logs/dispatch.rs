use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, LazyLock};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, require_str, to_json};
use crate::dispatch::redact::is_sensitive_key;
use crate::dispatch::server_logs::catalog::ACTIONS;
use crate::dispatch::server_logs::client::{LogFile, display_path, log_dir, log_files};
use crate::dispatch::server_logs::params::{QueryParams, parse};

static QUERY_SCAN_PERMITS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));

pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload("server_logs", ACTIONS)),
        "schema" => {
            let a = require_str(&params, "action")?;
            action_schema(ACTIONS, a)
        }
        "server_logs.query" => {
            let params = parse(&params)?;
            let permit = QUERY_SCAN_PERMITS
                .clone()
                .acquire_owned()
                .await
                .map_err(|err| ToolError::Sdk {
                    sdk_kind: "internal_error".to_string(),
                    message: format!("server log query semaphore closed: {err}"),
                })?;
            let result = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                query(params)
            })
            .await
            .map_err(|err| ToolError::Sdk {
                sdk_kind: "internal_error".to_string(),
                message: format!("server log query worker failed: {err}"),
            })??;
            to_json(result)
        }
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `server_logs.{unknown}`"),
            valid: ACTIONS.iter().map(|a| a.name.to_string()).collect(),
            hint: None,
        }),
    }
}

#[derive(Debug, Serialize)]
struct QueryResult {
    kind: &'static str,
    log_dir: String,
    filters: AppliedFilters,
    files: Vec<FileSummary>,
    entries: Vec<LogEntry>,
    available_sources: Vec<String>,
    available_sources_complete: bool,
    matched: usize,
    scanned_lines: usize,
    malformed_lines: usize,
    scanned_bytes: u64,
    max_scan_bytes: u64,
    truncated: bool,
    /// Retained daily files at or above `LOG_DAY_WARN_BYTES`, whatever the
    /// filters. Non-empty means something is flooding the log.
    oversized_files: Vec<super::OversizedLogFile>,
}

#[derive(Debug, Serialize)]
struct AppliedFilters {
    limit: usize,
    level: Option<String>,
    levels: Vec<String>,
    target: Option<String>,
    service: Option<String>,
    action: Option<String>,
    kind: Option<String>,
    query: Option<String>,
    file: Option<String>,
    stop_after_limit: bool,
    correlated_only: bool,
}

#[derive(Debug, Serialize)]
struct FileSummary {
    name: String,
    path: String,
    bytes: u64,
    scanned_bytes: u64,
    modified_unix_ms: Option<u128>,
}

#[derive(Debug, Clone, Serialize)]
struct LogEntry {
    timestamp: Option<String>,
    level: Option<String>,
    target: Option<String>,
    message: Option<String>,
    service: Option<String>,
    action: Option<String>,
    kind: Option<String>,
    file: String,
    fields: Value,
}

fn query(params: QueryParams) -> Result<QueryResult, ToolError> {
    let dir = log_dir();
    query_from_dir(&dir, params)
}

fn query_from_dir(dir: &Path, params: QueryParams) -> Result<QueryResult, ToolError> {
    let files = log_files(&dir)?;
    let filters = NormalizedFilters::from(&params);
    let mut remaining_bytes = params.max_scan_bytes;
    let mut summaries = Vec::new();
    let mut entries = Vec::new();
    let mut available_sources = BTreeSet::new();
    let mut available_sources_complete = true;
    let mut scanned_lines = 0usize;
    let mut malformed_lines = 0usize;
    let mut matched_total = 0usize;
    let mut scanned_bytes = 0u64;
    let mut truncated = false;

    'files: for file in files.iter().rev() {
        if !matches_file_filter(file, &filters) {
            continue;
        }
        if remaining_bytes == 0 {
            truncated = true;
            available_sources_complete = false;
            break;
        }
        let bytes_to_read = remaining_bytes.min(file.bytes);
        if bytes_to_read < file.bytes {
            truncated = true;
            available_sources_complete = false;
        }
        remaining_bytes -= bytes_to_read;
        scanned_bytes += bytes_to_read;
        summaries.push(FileSummary {
            name: file.name.clone(),
            path: display_path(&file.path),
            bytes: file.bytes,
            scanned_bytes: bytes_to_read,
            modified_unix_ms: file.modified_unix_ms,
        });

        let text = read_tail(&file.path, file.bytes, bytes_to_read)?;
        for line in text.lines().rev() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            scanned_lines += 1;
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                malformed_lines += 1;
                continue;
            };
            let Some(entry) = normalize_entry(&value, &file.name) else {
                malformed_lines += 1;
                continue;
            };
            if let Some(service) = &entry.service {
                available_sources.insert(service.clone());
            }
            if filters.correlated_only && !entry_has_correlation(&entry) {
                continue;
            }
            if !entry_matches(&entry, &filters) {
                continue;
            }
            matched_total += 1;
            if entries.len() < params.limit {
                entries.push(entry);
                if params.stop_after_limit && entries.len() >= params.limit {
                    truncated = true;
                    available_sources_complete = false;
                    break 'files;
                }
            } else {
                truncated = true;
            }
        }
    }

    Ok(QueryResult {
        kind: "server_logs",
        log_dir: display_path(dir),
        filters: AppliedFilters {
            limit: params.limit,
            level: params.level,
            levels: params.levels,
            target: params.target,
            service: params.service,
            action: params.action,
            kind: params.kind,
            query: params.query,
            file: params.file,
            stop_after_limit: params.stop_after_limit,
            correlated_only: params.correlated_only,
        },
        files: summaries,
        entries,
        available_sources: available_sources.into_iter().collect(),
        available_sources_complete,
        matched: matched_total,
        scanned_lines,
        malformed_lines,
        scanned_bytes,
        max_scan_bytes: params.max_scan_bytes,
        truncated,
        oversized_files: files
            .iter()
            .rev()
            .filter(|file| file.bytes >= super::LOG_DAY_WARN_BYTES)
            .map(|file| super::OversizedLogFile {
                name: file.name.clone(),
                bytes: file.bytes,
            })
            .collect(),
    })
}

fn read_tail(path: &Path, file_bytes: u64, bytes_to_read: u64) -> Result<String, ToolError> {
    let mut file = std::fs::File::open(path).map_err(|err| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to open server log file `{}`: {err}", path.display()),
    })?;
    let offset = file_bytes.saturating_sub(bytes_to_read);
    let starts_on_boundary = if offset == 0 {
        true
    } else {
        file.seek(SeekFrom::Start(offset - 1))
            .map_err(|err| ToolError::internal_message(err.to_string()))?;
        let mut preceding = [0_u8];
        match file.read_exact(&mut preceding) {
            Ok(()) => (),
            // Log rotation/truncation can invalidate the inventory size. There
            // is no tail at this offset; do not fail queries of the other files.
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(String::new()),
            Err(err) => return Err(ToolError::internal_message(err.to_string())),
        }
        preceding[0] == b'\n'
    };
    file.seek(SeekFrom::Start(offset))
        .map_err(|err| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to seek server log file `{}`: {err}", path.display()),
        })?;
    let mut bytes = Vec::new();
    file.take(bytes_to_read)
        .read_to_end(&mut bytes)
        .map_err(|err| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to read server log file `{}`: {err}", path.display()),
        })?;
    if !starts_on_boundary {
        if let Some(index) = bytes.iter().position(|byte| *byte == b'\n') {
            bytes.drain(..=index);
        } else {
            bytes.clear();
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn normalize_entry(value: &Value, file: &str) -> Option<LogEntry> {
    let object = value.as_object()?;
    let mut fields = object
        .get("fields")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    // Baggage can carry arbitrary caller data, including sensitive values.
    // It is propagated on the wire but never returned as log correlation.
    fields.remove("baggage");
    promote_correlation_fields(object, &mut fields);
    let redacted_fields = redact_fields(Value::Object(fields));
    Some(LogEntry {
        timestamp: string_field(value, "timestamp"),
        level: string_field(value, "level").map(|level| level.to_ascii_uppercase()),
        target: string_field(value, "target"),
        message: string_field(&redacted_fields, "message"),
        service: string_field(&redacted_fields, "service"),
        action: string_field(&redacted_fields, "action"),
        kind: string_field(&redacted_fields, "kind"),
        file: file.to_string(),
        fields: redacted_fields,
    })
}

const CORRELATION_KEYS: [&str; 3] = ["trace_id", "request_id", "execution_id"];
const PROMOTED_STRING_CORRELATION_KEYS: [&str; 4] =
    ["trace_id", "request_id", "execution_id", "span_id"];
const PROMOTED_U64_CORRELATION_KEYS: [&str; 1] = ["call_ordinal"];

fn promote_correlation_fields(
    object: &serde_json::Map<String, Value>,
    fields: &mut serde_json::Map<String, Value>,
) {
    // Top-level serializer fields are a fallback. Active tracing spans are
    // host-owned correlation context and therefore override same-named event
    // fields when present. This prevents a tool/upstream-controlled payload
    // from winning over the gateway's trace identity.
    promote_correlation_from_map(object, fields, false);
    if let Some(spans) = object.get("spans").and_then(Value::as_array) {
        // tracing-subscriber emits the active span stack outer -> inner. Walk
        // that order with overwrite enabled so the nearest span wins.
        for span in spans.iter().filter_map(Value::as_object) {
            promote_correlation_from_map(span, fields, true);
        }
    }
    if let Some(span) = object.get("span").and_then(Value::as_object) {
        promote_correlation_from_map(span, fields, true);
    }
}

fn promote_correlation_from_map(
    source: &serde_json::Map<String, Value>,
    fields: &mut serde_json::Map<String, Value>,
    overwrite: bool,
) {
    for key in PROMOTED_STRING_CORRELATION_KEYS {
        if !overwrite && fields.get(key).and_then(Value::as_str).is_some() {
            continue;
        }
        if let Some(value) = source
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            fields.insert(key.to_string(), Value::String(value.to_string()));
        }
    }
    for key in PROMOTED_U64_CORRELATION_KEYS {
        if !overwrite && fields.get(key).and_then(Value::as_u64).is_some() {
            continue;
        }
        if let Some(value) = source.get(key).and_then(Value::as_u64) {
            fields.insert(key.to_string(), Value::from(value));
        }
    }
}

fn entry_has_correlation(entry: &LogEntry) -> bool {
    CORRELATION_KEYS.iter().any(|key| {
        entry
            .fields
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
    })
}

fn redact_fields(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    if is_sensitive_key(&key) {
                        (key, json!("[redacted]"))
                    } else {
                        (key, redact_fields(value))
                    }
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.into_iter().map(redact_fields).collect()),
        other => other,
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

#[derive(Debug)]
struct NormalizedFilters {
    level: Option<String>,
    levels: Vec<String>,
    target: Option<String>,
    service: Option<String>,
    action: Option<String>,
    kind: Option<String>,
    query: Option<String>,
    file: Option<String>,
    correlated_only: bool,
}

impl From<&QueryParams> for NormalizedFilters {
    fn from(params: &QueryParams) -> Self {
        Self {
            level: params.level.clone(),
            levels: params.levels.clone(),
            target: params.target.as_deref().map(str::to_ascii_lowercase),
            service: params.service.as_deref().map(str::to_ascii_lowercase),
            action: params.action.as_deref().map(str::to_ascii_lowercase),
            kind: params.kind.as_deref().map(str::to_ascii_lowercase),
            query: params.query.as_deref().map(str::to_ascii_lowercase),
            file: params.file.as_deref().map(str::to_ascii_lowercase),
            correlated_only: params.correlated_only,
        }
    }
}

fn matches_file_filter(file: &LogFile, filters: &NormalizedFilters) -> bool {
    filters
        .file
        .as_deref()
        .is_none_or(|needle| contains_lower(&file.name, needle))
}

fn entry_matches(entry: &LogEntry, filters: &NormalizedFilters) -> bool {
    if let Some(level) = &filters.level
        && entry.level.as_deref() != Some(level.as_str())
    {
        return false;
    }
    if !filters.levels.is_empty()
        && !entry
            .level
            .as_ref()
            .is_some_and(|level| filters.levels.contains(level))
    {
        return false;
    }
    if !matches_optional(&entry.target, &filters.target) {
        return false;
    }
    if !matches_optional(&entry.service, &filters.service) {
        return false;
    }
    if !matches_optional(&entry.action, &filters.action) {
        return false;
    }
    if !matches_optional(&entry.kind, &filters.kind) {
        return false;
    }
    if let Some(query) = &filters.query {
        if !entry_contains_query(entry, query) {
            return false;
        }
    }
    true
}

fn matches_optional(value: &Option<String>, filter: &Option<String>) -> bool {
    match filter.as_deref() {
        None => true,
        Some(needle) => value
            .as_deref()
            .is_some_and(|value| contains_lower(value, needle)),
    }
}

fn entry_contains_query(entry: &LogEntry, needle: &str) -> bool {
    [
        entry.timestamp.as_deref(),
        entry.level.as_deref(),
        entry.target.as_deref(),
        entry.message.as_deref(),
        entry.service.as_deref(),
        entry.action.as_deref(),
        entry.kind.as_deref(),
        Some(entry.file.as_str()),
    ]
    .into_iter()
    .flatten()
    .any(|value| contains_lower(value, needle))
        || value_contains_query(&entry.fields, needle)
}

fn value_contains_query(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(value) => contains_lower(value, needle),
        Value::Number(value) => value.to_string().contains(needle),
        Value::Bool(value) => value.to_string().contains(needle),
        Value::Array(values) => values
            .iter()
            .any(|value| value_contains_query(value, needle)),
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| contains_lower(key, needle) || value_contains_query(value, needle)),
        Value::Null => false,
    }
}

fn contains_lower(haystack: &str, needle: &str) -> bool {
    haystack.to_ascii_lowercase().contains(needle)
}

#[cfg(test)]
mod tests {
    #[test]
    fn truncated_log_with_stale_inventory_size_does_not_fail_query() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rotated.jsonl");
        std::fs::write(&path, b"new\n").unwrap();
        assert_eq!(read_tail(&path, 100, 4).unwrap(), "");
    }

    #[test]
    fn tail_keeps_complete_record_at_exact_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        std::fs::write(&path, b"old\nnew\n").unwrap();
        assert_eq!(read_tail(&path, 8, 4).unwrap(), "new\n");
        assert_eq!(read_tail(&path, 8, 5).unwrap(), "new\n");
        assert_eq!(read_tail(&path, 8, 3).unwrap(), "");
        std::fs::write(&path, b"old\nnew").unwrap();
        assert_eq!(read_tail(&path, 7, 3).unwrap(), "new");
    }

    use super::*;

    #[test]
    fn query_reads_filters_and_redacts_server_process_logs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("lab.2026-07-12.log");
        std::fs::write(
            &log_path,
            [
                r#"{"timestamp":"2026-07-12T00:00:01Z","level":"INFO","target":"labby::mcp","fields":{"message":"started","service":"gateway","action":"serve","token":"secret-value"}}"#,
                r#"{"timestamp":"2026-07-12T00:00:02Z","level":"ERROR","target":"labby::mcp","fields":{"message":"boom","service":"gateway","action":"read_resource","kind":"internal_error"}}"#,
            ]
            .join("\n"),
        )
        .expect("write log");

        let params = QueryParams {
            limit: 10,
            level: Some("INFO".to_string()),
            levels: Vec::new(),
            target: None,
            service: Some("gateway".to_string()),
            action: None,
            kind: None,
            query: Some("started".to_string()),
            file: None,
            max_scan_bytes: 1024 * 1024,
            stop_after_limit: false,
            correlated_only: false,
        };

        let result = query_from_dir(dir.path(), params).expect("query");

        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].message.as_deref(), Some("started"));
        assert_eq!(result.entries[0].fields["token"], json!("[redacted]"));
    }

    #[test]
    fn read_tail_caps_reads_to_requested_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("lab.active.log");
        std::fs::write(&log_path, "abcd\nsecond line\n").expect("write log");

        let text = read_tail(&log_path, 4, 4).expect("tail");

        assert_eq!(text.len(), 4);
        assert_eq!(text, "abcd");
    }

    #[test]
    fn query_caps_returned_entries_but_counts_matches_within_scan_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("lab.2026-07-12.log");
        std::fs::write(
            &log_path,
            [
                r#"{"timestamp":"2026-07-12T00:00:01Z","level":"INFO","fields":{"message":"one","service":"gateway"}}"#,
                r#"{"timestamp":"2026-07-12T00:00:02Z","level":"INFO","fields":{"message":"two","service":"gateway"}}"#,
                r#"{"timestamp":"2026-07-12T00:00:03Z","level":"INFO","fields":{"message":"three","service":"gateway"}}"#,
            ]
            .join("\n"),
        )
        .expect("write log");

        let params = QueryParams {
            limit: 1,
            level: None,
            levels: Vec::new(),
            target: None,
            service: Some("gateway".to_string()),
            action: None,
            kind: None,
            query: Some("message".to_string()),
            file: None,
            max_scan_bytes: 1024 * 1024,
            stop_after_limit: false,
            correlated_only: false,
        };

        let result = query_from_dir(dir.path(), params).expect("query");

        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.matched, 3);
        assert!(result.truncated);
        assert_eq!(result.scanned_lines, 3);
    }

    #[test]
    fn query_filters_multiple_levels_and_reports_sources_from_the_bounded_scan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("lab.active.log");
        std::fs::write(
            &log_path,
            [
                r#"{"timestamp":"2026-07-12T00:00:01Z","level":"DEBUG","fields":{"message":"debug","service":"worker"}}"#,
                r#"{"timestamp":"2026-07-12T00:00:02Z","level":"INFO","fields":{"message":"info","service":"gateway"}}"#,
                r#"{"timestamp":"2026-07-12T00:00:03Z","level":"ERROR","fields":{"message":"error","service":"upstream.pool"}}"#,
            ]
            .join("\n"),
        )
        .expect("write log");

        let params = parse(&json!({
            "levels": ["error", "INFO", "error"],
            "service": "gateway",
            "limit": 10,
            "max_scan_bytes": 1024 * 1024
        }))
        .expect("parse filters");
        let result = query_from_dir(dir.path(), params).expect("query");

        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].level.as_deref(), Some("INFO"));
        assert_eq!(result.filters.level, None);
        assert_eq!(result.filters.levels, ["ERROR", "INFO"]);
        assert_eq!(
            result.available_sources,
            ["gateway", "upstream.pool", "worker"]
        );
        assert!(result.available_sources_complete);
    }

    #[test]
    fn normalize_entry_prefers_host_span_correlation_and_does_not_promote_baggage() {
        let entry = normalize_entry(
            &json!({
                "timestamp": "2026-09-20T00:00:00Z",
                "level": "INFO",
                "fields": {
                    "message": "upstream.request.finish",
                    "service": "upstream.pool",
                    "trace_id": "forged-event-trace",
                    "span_id": "forged-event-span",
                    "call_ordinal": 999,
                    "baggage": "client-secret=do-not-promote"
                },
                "span": {
                    "name": "gateway.upstream",
                    "trace_id": "0123456789abcdef0123456789abcdef",
                    "span_id": "0123456789abcdef",
                    "execution_id": "exec_trusted",
                    "call_ordinal": 4,
                    "baggage": "span-secret=still-do-not-promote"
                }
            }),
            "lab.active.log",
        )
        .expect("normalized log entry");

        assert_eq!(
            entry.fields["trace_id"],
            json!("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(entry.fields["span_id"], json!("0123456789abcdef"));
        assert_eq!(entry.fields["execution_id"], json!("exec_trusted"));
        assert_eq!(entry.fields["call_ordinal"], json!(4));
        assert!(
            entry.fields.get("baggage").is_none(),
            "untrusted baggage must not be promoted from tracing spans"
        );
    }

    #[test]
    fn normalize_entry_uses_nearest_span_and_keeps_outer_execution_context() {
        let entry = normalize_entry(
            &json!({
                "fields": {"trace_id": "event", "call_ordinal": 999},
                "spans": [
                    {"trace_id": "outer", "span_id": "parent", "execution_id": "exec_real"},
                    {"trace_id": "inner", "span_id": "child", "call_ordinal": 0}
                ]
            }),
            "lab.active.log",
        )
        .expect("normalized log entry");
        assert_eq!(entry.fields["trace_id"], "inner");
        assert_eq!(entry.fields["span_id"], "child");
        assert_eq!(entry.fields["execution_id"], "exec_real");
        assert_eq!(entry.fields["call_ordinal"], 0);
    }

    #[test]
    fn query_promotes_span_correlation_and_can_stop_after_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("lab.active.log");
        std::fs::write(
            &log_path,
            [
                r#"{"timestamp":"2026-07-12T00:00:01Z","level":"INFO","fields":{"message":"unrelated","service":"gateway"}}"#,
                r#"{"timestamp":"2026-07-12T00:00:02Z","level":"INFO","fields":{"message":"upstream.request.finish","service":"upstream.pool","event":"finish","upstream":"github"},"span":{"name":"dispatch","request_id":"req-span-123"}}"#,
                r#"{"timestamp":"2026-07-12T00:00:03Z","level":"INFO","fields":{"message":"dispatch ok","service":"gateway","request_id":"req-newest"}}"#,
            ]
            .join("\n"),
        )
        .expect("write log");

        let params = QueryParams {
            limit: 2,
            level: None,
            levels: Vec::new(),
            target: None,
            service: None,
            action: None,
            kind: None,
            query: None,
            file: None,
            max_scan_bytes: 1024 * 1024,
            stop_after_limit: true,
            correlated_only: true,
        };

        let result = query_from_dir(dir.path(), params).expect("query");

        assert_eq!(result.entries.len(), 2);
        assert_eq!(result.scanned_lines, 2);
        assert_eq!(
            result.entries[1].fields["request_id"],
            json!("req-span-123")
        );
        assert!(result.truncated);
        assert!(!result.available_sources_complete);
    }

    #[test]
    fn query_marks_single_oversized_file_as_truncated() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("lab.active.log");
        let old_line = r#"{"timestamp":"2026-07-12T00:00:01Z","level":"INFO","fields":{"message":"old hidden","service":"gateway"}}"#;
        let new_line = r#"{"timestamp":"2026-07-12T00:00:02Z","level":"INFO","fields":{"message":"new visible","service":"gateway"}}"#;
        std::fs::write(&log_path, format!("{old_line}\n{new_line}\n")).expect("write log");

        let params = QueryParams {
            limit: 10,
            level: None,
            levels: Vec::new(),
            target: None,
            service: Some("gateway".to_string()),
            action: None,
            kind: None,
            query: Some("visible".to_string()),
            file: None,
            max_scan_bytes: u64::try_from(new_line.len() + 2).expect("line length fits"),
            stop_after_limit: false,
            correlated_only: false,
        };

        let result = query_from_dir(dir.path(), params).expect("query");

        assert_eq!(result.entries.len(), 1);
        assert!(result.truncated);
        assert!(!result.available_sources_complete);
        assert_eq!(
            result.scanned_bytes,
            u64::try_from(new_line.len() + 2).unwrap()
        );
        assert!(result.scanned_bytes < result.files[0].bytes);
    }
}
