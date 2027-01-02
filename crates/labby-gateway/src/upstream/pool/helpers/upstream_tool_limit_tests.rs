use super::*;

#[test]
fn upstream_tool_limit_parser_is_bounded() {
    assert_eq!(parse_upstream_tool_limit("1"), Ok(1));
    assert_eq!(parse_upstream_tool_limit("4096"), Ok(4096));
    for bad in ["0", "4097", "-1", "invalid", "18446744073709551616"] {
        assert!(parse_upstream_tool_limit(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn upstream_tool_limit_env_takes_precedence_over_config() {
    if crate::upstream::test_isolation::run(
        "upstream::pool::helpers::upstream_tool_limit_tests::upstream_tool_limit_env_takes_precedence_over_config",
        &[("LABBY_UPSTREAM_MAX_TOOLS", "3072")],
    )
    .await
    {
        return;
    }
    install_upstream_tool_limit_default(Some(1024));
    assert_eq!(upstream_tool_limit(), 3072);
    install_upstream_tool_limit_default(Some(4096));
    assert_eq!(upstream_tool_limit(), 3072);
}

#[tokio::test]
async fn invalid_upstream_tool_limit_env_fails_closed() {
    if crate::upstream::test_isolation::run(
        "upstream::pool::helpers::upstream_tool_limit_tests::invalid_upstream_tool_limit_env_fails_closed",
        &[("LABBY_UPSTREAM_MAX_TOOLS", "4097")],
    )
    .await
    {
        return;
    }
    install_upstream_tool_limit_default(Some(3072));
    assert_eq!(upstream_tool_limit(), 1);
}

#[tokio::test]
async fn reloaded_tool_limit_replaces_earlier_values() {
    if crate::upstream::test_isolation::run(
        "upstream::pool::helpers::upstream_tool_limit_tests::reloaded_tool_limit_replaces_earlier_values",
        &[],
    ).await {
        return;
    }
    install_upstream_tool_limit_default(Some(3072));
    assert_eq!(upstream_tool_limit(), 3072);
    install_upstream_tool_limit_default(Some(512));
    assert_eq!(upstream_tool_limit(), 512);
    install_upstream_tool_limit_default(None);
    assert_eq!(
        upstream_tool_limit(),
        labby_runtime::gateway_config::DEFAULT_UPSTREAM_TOOL_LIMIT
    );
}
