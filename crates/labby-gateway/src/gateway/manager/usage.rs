//! `GatewayManager` facade over `UsageStore`, backing the
//! `gateway.usage.metrics` / `gateway.usage.calls` actions. Proxied upstream
//! calls are written inline in `UpstreamPool` (see
//! `upstream/pool/usage_record.rs`); skill reads and snippet runs, which Labby
//! serves itself, are written through [`GatewayManager::record_capability_use`].

use labby_runtime::error::ToolError;

use crate::usage::query::{
    DEFAULT_CALLS_LIMIT, MAX_CALLS_LIMIT, MAX_METRICS_BUCKETS, UsageCallsQuery, UsageCursor,
    UsageMetricsQuery,
};

use super::GatewayManager;
use crate::gateway::params::{
    GatewayEnrichmentScope, GatewayUsageCallsParams, GatewayUsageMetricsParams,
};
use crate::gateway::types::{
    GatewayUsageActorCount, GatewayUsageAttributionFilters, GatewayUsageCallView,
    GatewayUsageCallsView, GatewayUsageClientEdge, GatewayUsageErrorCount, GatewayUsageFacets,
    GatewayUsageHourCount, GatewayUsageLatencyStat, GatewayUsageMetricsView,
    GatewayUsageTimeBucket, GatewayUsageToolCount, GatewayUsageToolFacet,
    GatewayUsageUpstreamCount,
};

/// One use of a capability Labby serves itself, such as a skill read or a
/// snippet run. See the `CAPABILITY_*` constants in `crate::usage` for the
/// operations each capability records.
#[derive(Debug, Clone, Copy)]
pub struct CapabilityUse<'a> {
    pub capability: &'static str,
    pub operation: &'static str,
    /// The serving origin: a skill's origin label, or `labby` for snippets.
    pub origin: &'a str,
    /// The skill or snippet name.
    pub name: &'a str,
    /// `ok`, `not_found`, or the failure's error kind.
    pub outcome: &'a str,
    pub elapsed: std::time::Duration,
    /// Whether the use ran on a per-subject OAuth upstream connection. Only
    /// the fact is stored, never the subject.
    pub subject_scoped: bool,
}

/// Callers pass validated identities (a skill path is at most 1,024
/// characters, like its URI) or `UNRESOLVED_NAME`, so this cap never splits a
/// real name; it only bounds a misbehaving caller.
const MAX_CAPABILITY_NAME_CHARS: usize = 1_024;

/// Telemetry is on by default, so a missing store has one of two causes, and the
/// operator needs to know which: the opt-out variable, or a store that failed to
/// open (for example a usage.db written by a newer binary after a rollback).
fn usage_store_unavailable() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "usage_store_unavailable".to_string(),
        message: "gateway usage telemetry is not recording on this instance: either \
                  LABBY_GATEWAY_USAGE_DISABLED=1 turned it off, or the usage store failed \
                  to open at startup (the server's health and startup log name the reason)"
            .to_string(),
    }
}

impl GatewayManager {
    /// Record one skill or snippet use in the usage store, attributed to the
    /// inbound caller. Fire-and-forget: a disabled or saturated store drops it.
    pub fn record_capability_use(&self, usage: CapabilityUse<'_>) {
        let Some(store) = self.usage_store.clone() else {
            return;
        };
        store.record_detached_with_drain(
            crate::usage::UpstreamCallRecord {
                upstream_name: usage.origin.to_string(),
                tool_name: usage.name.chars().take(MAX_CAPABILITY_NAME_CHARS).collect(),
                capability: usage.capability.to_string(),
                operation: usage.operation.to_string(),
                outcome: usage.outcome.to_string(),
                elapsed_ms: i64::try_from(usage.elapsed.as_millis()).unwrap_or(i64::MAX),
                subject_scoped: usage.subject_scoped,
                ..crate::usage::UpstreamCallRecord::attributed_now()
            },
            self.rolling_upstream_source.clone(),
        );
    }

    /// Wait, at most `timeout`, for queued usage writes to land. For one-shot
    /// processes such as the CLI; a long-running server never needs it.
    pub async fn flush_usage_writes(&self, timeout: std::time::Duration) {
        if let Some(store) = &self.usage_store
            && !store.flush_pending_writes(timeout).await
        {
            tracing::warn!("usage writes still pending at exit; some rows may be lost");
        }
    }

    pub async fn usage_metrics(
        &self,
        params: GatewayUsageMetricsParams,
    ) -> Result<GatewayUsageMetricsView, ToolError> {
        self.usage_metrics_scoped(params, GatewayEnrichmentScope::default())
            .await
    }

    pub(crate) async fn usage_metrics_scoped(
        &self,
        params: GatewayUsageMetricsParams,
        scope: GatewayEnrichmentScope,
    ) -> Result<GatewayUsageMetricsView, ToolError> {
        let Some(store) = &self.usage_store else {
            return Err(usage_store_unavailable());
        };
        let allowed_upstreams = scoped_allowed_upstreams(&scope, params.upstream.as_deref())?;
        let attribution_filters = attribution_filter_echo(
            &params.client_name,
            &params.client_version,
            &params.agent_id,
        );
        let timezone_offset_minutes =
            validate_timezone_offset(params.timezone_offset_minutes.unwrap_or(0))?;
        let metrics = store
            .metrics(UsageMetricsQuery {
                since_unix: params.since_unix,
                until_unix: params.until_unix,
                upstream: params.upstream,
                tool: params.tool,
                capability: params.capability,
                operation: params.operation,
                subject_scoped: params.subject_scoped,
                actor: params.actor,
                client_name: params.client_name,
                client_version: params.client_version,
                agent_id: params.agent_id,
                outcome: params.outcome,
                search: params.search,
                bucket_count: params.bucket_count.unwrap_or(0).min(MAX_METRICS_BUCKETS),
                timezone: params.timezone,
                timezone_offset_minutes,
                include_facets: params.include_facets.unwrap_or(false),
                include_upstream_timeseries: params.include_upstream_timeseries,
                include_client_edges: params.include_client_edges,
                allowed_upstreams,
            })
            .await?;
        let map_tool = |t: crate::usage::query::UsageToolCount| GatewayUsageToolCount {
            upstream: t.upstream,
            tool: t.tool,
            capability: t.capability,
            operation: t.operation,
            subject_scoped: t.subject_scoped,
            calls: t.calls,
            failed: t.failed,
        };
        Ok(GatewayUsageMetricsView {
            window_total_calls: metrics.window_total_calls,
            total_calls: metrics.total_calls,
            error_calls: metrics.error_calls,
            avg_elapsed_ms: metrics.avg_elapsed_ms,
            p50_elapsed_ms: metrics.p50_elapsed_ms,
            p95_elapsed_ms: metrics.p95_elapsed_ms,
            p99_elapsed_ms: metrics.p99_elapsed_ms,
            distinct_tools: metrics.distinct_tools,
            distinct_actors: metrics.distinct_actors,
            attribution_filters,
            actor_populations: metrics.actor_populations,
            peak_per_min: metrics.peak_per_min,
            top_tools: metrics.top_tools.into_iter().map(map_tool).collect(),
            least_tools: metrics.least_tools.into_iter().map(map_tool).collect(),
            top_actors: metrics
                .top_actors
                .into_iter()
                .map(|a| GatewayUsageActorCount {
                    actor: a.actor,
                    attribution: a.attribution,
                    calls: a.calls,
                })
                .collect(),
            slowest_tools: metrics
                .slowest_tools
                .into_iter()
                .map(|t| GatewayUsageLatencyStat {
                    upstream: t.upstream,
                    tool: t.tool,
                    capability: t.capability,
                    operation: t.operation,
                    subject_scoped: t.subject_scoped,
                    avg_elapsed_ms: t.avg_elapsed_ms,
                })
                .collect(),
            errors: metrics
                .errors
                .into_iter()
                .map(|e| GatewayUsageErrorCount {
                    kind: e.kind,
                    calls: e.calls,
                })
                .collect(),
            upstreams: metrics
                .upstreams
                .into_iter()
                .map(|u| GatewayUsageUpstreamCount {
                    upstream: u.upstream,
                    calls: u.calls,
                    failed: u.failed,
                    avg_elapsed_ms: u.avg_elapsed_ms,
                    p50_elapsed_ms: u.p50_elapsed_ms,
                })
                .collect(),
            hourly: metrics
                .hourly
                .into_iter()
                .map(|h| GatewayUsageHourCount {
                    hour: h.hour,
                    calls: h.calls,
                })
                .collect(),
            timeseries: metrics
                .timeseries
                .into_iter()
                .map(|b| GatewayUsageTimeBucket {
                    ts_unix: b.ts_unix,
                    calls: b.calls,
                    failed: b.failed,
                    outcomes: b
                        .outcomes
                        .into_iter()
                        .map(|outcome| GatewayUsageErrorCount {
                            kind: outcome.kind,
                            calls: outcome.calls,
                        })
                        .collect(),
                })
                .collect(),
            upstream_timeseries: metrics.upstream_timeseries.map(|series| {
                series
                    .into_iter()
                    .map(|(name, buckets)| {
                        (
                            name,
                            buckets
                                .into_iter()
                                .map(|b| GatewayUsageTimeBucket {
                                    ts_unix: b.ts_unix,
                                    calls: b.calls,
                                    failed: b.failed,
                                    outcomes: b
                                        .outcomes
                                        .into_iter()
                                        .map(|o| GatewayUsageErrorCount {
                                            kind: o.kind,
                                            calls: o.calls,
                                        })
                                        .collect(),
                                })
                                .collect(),
                        )
                    })
                    .collect()
            }),
            client_edges_truncated: metrics
                .client_edges
                .as_ref()
                .map(|(_, truncated)| *truncated),
            client_edges: metrics.client_edges.map(|(edges, _)| {
                edges
                    .into_iter()
                    .map(|edge| GatewayUsageClientEdge {
                        inbound_actor: edge.inbound_actor,
                        client_name: edge.client_name,
                        client_version: edge.client_version,
                        authorized_client_id: edge.authorized_client_id,
                        network_origin: edge.network_origin,
                        agent_id: edge.agent_id,
                        upstream: edge.upstream,
                        calls: edge.calls,
                        failed: edge.failed,
                        avg_elapsed_ms: edge.avg_elapsed_ms,
                    })
                    .collect()
            }),
            facets: GatewayUsageFacets {
                tools: metrics
                    .facets
                    .tools
                    .into_iter()
                    .map(|t| GatewayUsageToolFacet {
                        upstream: t.upstream,
                        tool: t.tool,
                    })
                    .collect(),
                capabilities: metrics.facets.capabilities,
                operations: metrics.facets.operations,
                subject_scopes: metrics.facets.subject_scopes,
                actors: metrics.facets.actors,
                upstreams: metrics.facets.upstreams,
                outcomes: metrics.facets.outcomes,
            },
        })
    }

    pub async fn usage_calls(
        &self,
        params: GatewayUsageCallsParams,
    ) -> Result<GatewayUsageCallsView, ToolError> {
        self.usage_calls_scoped(params, GatewayEnrichmentScope::default())
            .await
    }

    pub(crate) async fn usage_calls_scoped(
        &self,
        params: GatewayUsageCallsParams,
        scope: GatewayEnrichmentScope,
    ) -> Result<GatewayUsageCallsView, ToolError> {
        let Some(store) = &self.usage_store else {
            return Err(usage_store_unavailable());
        };
        let allowed_upstreams = scoped_allowed_upstreams(&scope, params.upstream.as_deref())?;
        let attribution_filters = attribution_filter_echo(
            &params.client_name,
            &params.client_version,
            &params.agent_id,
        );
        if params.offset.unwrap_or(0) > 0 {
            return Err(ToolError::InvalidParam {
                message: "offset pagination is disabled; pass the previous page's cursor"
                    .to_string(),
                param: "offset".to_string(),
            });
        }
        let cursor = params
            .cursor
            .as_deref()
            .map(parse_usage_cursor)
            .transpose()?;
        let limit = params
            .limit
            .unwrap_or(DEFAULT_CALLS_LIMIT)
            .clamp(1, MAX_CALLS_LIMIT);
        let (rows, total_matching, next_cursor, latest_ingested_call_id) = store
            .list_calls_with_ingestion_watermark(UsageCallsQuery {
                since_unix: params.since_unix,
                until_unix: params.until_unix,
                upstream: params.upstream,
                tool: params.tool,
                capability: params.capability,
                operation: params.operation,
                subject_scoped: params.subject_scoped,
                actor: params.actor,
                client_name: params.client_name,
                client_version: params.client_version,
                agent_id: params.agent_id,
                outcome: params.outcome,
                search: params.search,
                allowed_upstreams,
                limit,
                cursor,
                include_total: params.include_total.unwrap_or(false),
            })
            .await?;
        Ok(GatewayUsageCallsView {
            attribution_filters,
            calls: rows
                .into_iter()
                .map(|r| GatewayUsageCallView {
                    id: r.id,
                    ts_unix: r.ts_unix,
                    upstream: r.upstream,
                    tool: r.tool,
                    capability: r.capability,
                    operation: r.operation,
                    subject_scoped: r.subject_scoped,
                    actor: r.actor,
                    attribution: r.attribution,
                    outcome: r.outcome,
                    elapsed_ms: r.elapsed_ms,
                    response_bytes: r.response_bytes,
                })
                .collect(),
            total_matching,
            next_cursor: next_cursor.map(format_usage_cursor),
            latest_ingested_call_id,
        })
    }
}

fn attribution_filter_echo(
    client_name: &Option<String>,
    client_version: &Option<String>,
    agent_id: &Option<String>,
) -> Option<GatewayUsageAttributionFilters> {
    (client_name.is_some() || client_version.is_some() || agent_id.is_some()).then(|| {
        GatewayUsageAttributionFilters {
            client_name: client_name.clone(),
            client_version: client_version.clone(),
            agent_id: agent_id.clone(),
        }
    })
}

fn validate_timezone_offset(value: i32) -> Result<i32, ToolError> {
    if (-1440..=1440).contains(&value) {
        Ok(value)
    } else {
        Err(ToolError::InvalidParam {
            message: "timezone_offset_minutes must be between -1440 and 1440".to_string(),
            param: "timezone_offset_minutes".to_string(),
        })
    }
}

fn parse_usage_cursor(cursor: &str) -> Result<UsageCursor, ToolError> {
    let (ts, id) = cursor
        .split_once(':')
        .ok_or_else(|| ToolError::InvalidParam {
            message: "cursor must have the form <timestamp>:<id>".to_string(),
            param: "cursor".to_string(),
        })?;
    Ok(UsageCursor {
        ts_unix: ts.parse().map_err(|_| ToolError::InvalidParam {
            message: "cursor timestamp is invalid".to_string(),
            param: "cursor".to_string(),
        })?,
        id: id.parse().map_err(|_| ToolError::InvalidParam {
            message: "cursor id is invalid".to_string(),
            param: "cursor".to_string(),
        })?,
    })
}

fn format_usage_cursor(cursor: UsageCursor) -> String {
    format!("{}:{}", cursor.ts_unix, cursor.id)
}

/// Enforce route scope for a usage query, delegating to the shared
/// `GatewayEnrichmentScope::ensure_visible`/`allowlist` helpers also used by
/// `manager/enrichment.rs`:
///
/// - If the caller explicitly requested a single `upstream` that is not in
///   the route-visible set, fail with `unknown_upstream`.
/// - Otherwise (aggregate query, no explicit upstream), return the
///   route-visible set so the store can restrict its `WHERE` clause to it.
/// - `None` scope (root/unscoped caller) always returns `None` (no filter).
fn scoped_allowed_upstreams(
    scope: &GatewayEnrichmentScope,
    requested_upstream: Option<&str>,
) -> Result<Option<Vec<String>>, ToolError> {
    if let Some(upstream) = requested_upstream {
        scope.ensure_visible(upstream)?;
    }
    Ok(scope.allowlist())
}

#[cfg(test)]
mod timezone_tests {
    use super::validate_timezone_offset;

    #[test]
    fn timezone_offset_rejects_values_instead_of_clamping_them() {
        assert_eq!(validate_timezone_offset(-1440).unwrap(), -1440);
        assert_eq!(validate_timezone_offset(1440).unwrap(), 1440);
        assert!(validate_timezone_offset(-1441).is_err());
        assert!(validate_timezone_offset(1441).is_err());
    }
}
