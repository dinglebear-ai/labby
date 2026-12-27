use super::*;

#[tokio::test]
async fn server_view_warns_of_a_missing_command_as_a_connection_error() {
    for command in ["oauth-proxy", "token-server"] {
        let pool = UpstreamPool::new();
        let upstream = stdio_upstream(command, &[]);
        pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
            .await;
        pool.record_failure(
            &upstream.name,
            format!("sandboxed stdio executable {command} was not found on PATH"),
        )
        .await;
        let view = server_view_from_upstream(Some(&pool), &upstream).await;
        assert!(!view.connected);
        assert_eq!(view.warnings[0].code, "connection_error", "{command}");
    }
    assert_eq!(upstream_warning_code("401 Unauthorized"), "auth_failed");
}
