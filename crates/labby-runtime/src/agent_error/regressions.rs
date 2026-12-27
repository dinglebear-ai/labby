use super::*;

#[test]
fn busy_is_a_retryable_admission_limit() {
    let busy = metadata_for_kind("busy", Some(250));
    assert_eq!(busy, metadata_for_kind("queue_saturated", Some(250)));
    assert_eq!(busy.origin, AgentErrorOrigin::Budget);
    assert_eq!(busy.side_effects, AgentSideEffectRisk::NoneExpected);
    assert_eq!(busy.recovery.action, AgentRecoveryAction::RetryLater);
}

#[test]
fn page_tool_failures_never_promise_that_nothing_ran() {
    let failed = metadata_for_kind("tool_failed", None);
    assert_eq!(failed.origin, AgentErrorOrigin::ToolExecution);
    assert_eq!(failed.side_effects, AgentSideEffectRisk::Possible);
    assert!(failed.recovery.guidance.contains("Check the page"));
    for kind in [
        "tool_failed",
        "stale_document",
        "stale_catalog",
        "tool_not_found",
        "webmcp_unavailable",
        "browser_call_capacity_exhausted",
        "renderer_crashed",
        "worker_crashed",
        "tool_timeout",
        "cancelled",
    ] {
        let value = metadata_for_kind(kind, None);
        assert_ne!(
            value.side_effects,
            AgentSideEffectRisk::NoneExpected,
            "{kind}"
        );
        assert!(
            matches!(
                value.recovery.same_arguments,
                AgentSameArgumentsRetry::Discouraged | AgentSameArgumentsRetry::Never
            ),
            "{kind}"
        );
        assert!(
            value.recovery.guidance.contains("effects")
                || value.recovery.guidance.contains("already acted"),
            "{kind}"
        );
    }
    for kind in ["stale_document", "stale_catalog", "tool_not_found"] {
        let recovery = recovery_for_kind(kind, None, false);
        assert_eq!(recovery.action, AgentRecoveryAction::Rediscover, "{kind}");
        assert!(recovery.guidance.contains("browser.session.get"), "{kind}");
    }
}

#[test]
fn a_missing_daemon_got_no_request_and_has_to_be_started() {
    let value = metadata_for_kind("daemon_unavailable", None);
    assert_eq!(value.side_effects, AgentSideEffectRisk::NoneExpected);
    assert_eq!(value.recovery.action, AgentRecoveryAction::StartDependency);
    assert_eq!(
        value.recovery.same_arguments,
        AgentSameArgumentsRetry::Conditional
    );
    // A daemon that refuses the token is not found either.
    for expected in ["`labby serve`", "LABBY_MCP_HTTP_TOKEN", "`--server URL`"] {
        assert!(value.recovery.guidance.contains(expected), "{expected}");
    }
}
