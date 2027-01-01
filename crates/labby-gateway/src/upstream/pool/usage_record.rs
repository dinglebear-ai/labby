//! Fire-and-forget usage-record write, called from `capability_call.rs` after
//! every tool/resource/prompt call outcome. Never blocks or fails the call
//! path: a pool without a usage store is a no-op, and the write itself goes
//! through the bounded, best-effort `UsageStore::record_detached`.

use rmcp::model::{CallToolResponse, CallToolResult};

use crate::usage::UpstreamCallRecord;

use super::UpstreamPool;
use super::logging::UpstreamRequestLog;

pub(super) fn record_usage_call(
    pool: &UpstreamPool,
    event: UpstreamRequestLog<'_>,
    subject: Option<&str>,
    outcome: &'static str,
    elapsed_ms: u128,
) {
    record_usage_call_with_response(pool, event, subject, outcome, elapsed_ms, None);
}

/// The outcome of a call the upstream answered. A tool that answers
/// `isError: true` ran and failed.
pub(super) fn answered_outcome<R: std::any::Any>(result: &R) -> &'static str {
    let result: &dyn std::any::Any = result;
    let tool_result = match result.downcast_ref::<CallToolResponse>() {
        Some(CallToolResponse::Complete(result)) => Some(result),
        _ => result.downcast_ref::<CallToolResult>(),
    };
    if tool_result.is_some_and(|result| result.is_error == Some(true)) {
        "tool_error"
    } else {
        "ok"
    }
}

pub(super) fn record_usage_call_with_response(
    pool: &UpstreamPool,
    event: UpstreamRequestLog<'_>,
    _subject: Option<&str>,
    outcome: &'static str,
    elapsed_ms: u128,
    response_bytes: Option<usize>,
) {
    // Skill uses are recorded once, by skill name, at the skill facade
    // (`GatewayManager::record_capability_use`), which sees every logical get
    // and read. The pool's skills RPCs (catalog sweeps, speculative gets, file
    // reads) are transport for those uses; recording them too would count one
    // client get two or three times.
    if event.capability == crate::usage::CAPABILITY_SKILLS {
        return;
    }
    let Some(store) = pool.usage_store.clone() else {
        return;
    };
    let record = UpstreamCallRecord {
        upstream_name: event.upstream.to_string(),
        tool_name: event.item.unwrap_or_default().to_string(),
        capability: event.capability.to_string(),
        operation: event.operation.to_string(),
        subject_scoped: event.subject_scoped,
        outcome: outcome.to_string(),
        elapsed_ms: i64::try_from(elapsed_ms).unwrap_or(i64::MAX),
        response_bytes: response_bytes.and_then(|value| i64::try_from(value).ok()),
        ..UpstreamCallRecord::attributed_now()
    };
    store.record_detached(record);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn inbound_actor_attributes_shared_calls_without_persisting_upstream_subject() {
        let directory = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.sqlite3"))
                .await
                .unwrap(),
        );
        let pool = UpstreamPool::new().with_usage_store(Some(std::sync::Arc::clone(&store)));
        labby_runtime::usage_actor::scope(Some("sub:verified123".into()), async {
            record_usage_call(
                &pool,
                UpstreamRequestLog::tool("shared", "search", false),
                None,
                "ok",
                12,
            );
            record_usage_call(
                &pool,
                UpstreamRequestLog::tool("oauth", "search", true),
                Some("credential-subject"),
                "ok",
                13,
            );
        })
        .await;
        record_usage_call(
            &pool,
            UpstreamRequestLog::tool("historical-shape", "search", false),
            None,
            "ok",
            14,
        );
        store.drain_pending_writes().await;
        let rows = store.with_conn(|connection| {
            let mut statement = connection.prepare("SELECT upstream_name,actor,subject_scoped,upstream_subject_tag FROM upstream_calls ORDER BY upstream_name").map_err(crate::usage::store::sqlite_error)?;
            statement.query_map([], |row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, bool>(2)?,row.get::<_, Option<String>>(3)?))).map_err(crate::usage::store::sqlite_error)?.collect::<Result<Vec<_>, _>>().map_err(crate::usage::store::sqlite_error)
        }).await.unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    "historical-shape".into(),
                    "unattributed".into(),
                    false,
                    None
                ),
                ("oauth".into(), "sub:verified123".into(), true, None),
                ("shared".into(), "sub:verified123".into(), false, None),
            ]
        );
    }

    #[tokio::test]
    async fn pool_skill_rpcs_leave_counting_to_the_skill_facade() {
        let directory = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(
            crate::usage::UsageStore::open(directory.path().join("usage.sqlite3"))
                .await
                .unwrap(),
        );
        let pool = UpstreamPool::new().with_usage_store(Some(std::sync::Arc::clone(&store)));
        record_usage_call(
            &pool,
            UpstreamRequestLog::skill("fed", "skill://fed/demo/SKILL.md", false),
            None,
            "ok",
            5,
        );
        record_usage_call(
            &pool,
            UpstreamRequestLog::skills_list("fed", false),
            None,
            "ok",
            5,
        );
        record_usage_call(
            &pool,
            UpstreamRequestLog::tool("fed", "search", false),
            None,
            "ok",
            5,
        );
        store.drain_pending_writes().await;
        let (rows, _, _) = store
            .list_calls(crate::usage::query::UsageCallsQuery {
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "only the tool call is a pool-owned use");
        assert_eq!(rows[0].capability, "tools");
    }
}
