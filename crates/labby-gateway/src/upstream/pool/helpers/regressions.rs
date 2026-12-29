use super::*;

#[tokio::test]
async fn invalid_response_cap_keeps_the_reloadable_config_limit() {
    for raw in ["0", "invalid", "  "] {
        if !crate::upstream::test_isolation::run(
            "upstream::pool::helpers::tests::regressions::invalid_response_cap_keeps_the_reloadable_config_limit",
            &[("LABBY_UPSTREAM_MAX_RESPONSE_BYTES", raw)],
        )
        .await
        {
            install_max_response_bytes_default(Some(4096));
            assert_eq!(max_response_bytes(), 4096);
            install_max_response_bytes_default(Some(8192));
            assert_eq!(max_skill_response_bytes(), 8192);
            return;
        }
    }
}

#[test]
fn a_command_that_is_not_installed_is_never_an_authentication_failure() {
    for name in ["oauth-proxy", "token-server", "bearer-mcp", "dns-timeout"] {
        for error in [
            format!("sandboxed stdio executable {name} was not found on PATH"),
            format!("resolve sandboxed stdio executable /opt/my {name} tools/run"),
            format!(
                "resolve sandboxed stdio executable /opt/{name}: No such file or directory (os error 2)"
            ),
            format!("upstream stderr:\nsh: 1: {name}: not found"),
            format!("upstream stderr:\nsh: 1: exec: {name}: not found"),
            format!("upstream stderr:\n/opt/run: 3: {name}: not found"),
            format!("connection closed\nbash: line 1: {name}: command not found"),
            format!("bash: line 1: /opt/{name}: No such file or directory"),
            format!("zsh: command not found: {name}"),
            format!("/usr/bin/env: \u{2018}{name}\u{2019}: No such file or directory"),
            format!("bwrap: execvp {name}: No such file or directory"),
            format!("Error: spawn {name} ENOENT"),
            format!(
                "error: Failed to spawn: `{name}`\n  Caused by: No such file or directory (os error 2)"
            ),
            format!(
                "docker: Error response from daemon: exec: \"{name}\": executable file not found in $PATH"
            ),
            format!(
                "Error: spawn {name} ENOENT\n    at onErrorNT (node:internal) {{\n  errno: -2,\n  code: 'ENOENT',\n  syscall: 'spawn {name}',\n  path: '{name}',\n  spawnargs: [ '--token', 'x' ]\n}}"
            ),
            format!(
                "Error: spawn {name} ENOENT\n  syscall: 'spawn {name}',\n  path: '{name}',\n  spawnargs: [\n    '--token',\n    'x'\n  ]\n}}"
            ),
            format!("failed to run `{name}`: No such file or directory (os error 2)"),
        ] {
            let kind = classify_upstream_error(&error);
            assert_eq!(kind, "connection_error", "{error}");
            assert!(!auth_error_should_backoff_aggressively(kind));
        }
    }
}

#[cfg(unix)]
#[test]
fn a_real_shell_reporting_a_missing_command_is_a_connection_error() {
    let output = std::process::Command::new("sh")
        .args(["-c", "labby-test-missing-oauth-token"])
        .output()
        .expect("run sh");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("labby-test-missing-oauth-token"));
    assert_eq!(classify_upstream_error(&stderr), "connection_error");
}

#[test]
fn a_discovery_timeout_is_a_timeout_whatever_the_address() {
    for target in ["oauth-proxy", "https://oauth.example/mcp?token=[redacted]"] {
        let error = format!(
            "{DISCOVERY_TIMED_OUT}15s waiting for http MCP list_tools response from {target}"
        );
        assert_eq!(classify_upstream_error(&error), "timeout", "{error}");
    }
}

#[test]
fn authentication_failures_keep_their_kind() {
    for (error, kind) in [
        ("401 Unauthorized", "auth_failed"),
        ("oauth_required: no stored credentials", "auth_failed"),
        ("OAuth token not found", "auth_failed"),
        ("resource not found: bearer token rejected", "auth_required"),
        ("error: api key not found", "auth_required"),
        ("oauth refresh: token: not found", "auth_failed"),
        ("Failed to spawn session: 401 Unauthorized", "auth_failed"),
        (
            "upstream stderr:\nsh: 1: token-helper: not found\nHTTP 403 Forbidden",
            "auth_failed",
        ),
        (
            "Failed to spawn session: 401 Unauthorized\nwarning: cache: No such file or directory",
            "auth_failed",
        ),
        (
            "Error: spawn helper ENOENT\n  syscall: 'spawn helper',\n  spawnargs: [\n    'x'\n  ]\n}\nHTTP 403 Forbidden",
            "auth_failed",
        ),
        (
            "Error: ENOENT: no such file or directory, open '/run/token'\n  syscall: 'open',\n  path: '/run/token'",
            "auth_required",
        ),
        (
            "HTTP 401 Unauthorized: sandboxed stdio executable x was not found on PATH",
            "auth_failed",
        ),
    ] {
        assert_eq!(classify_upstream_error(error), kind, "{error}");
    }
    assert_eq!(classify_upstream_error(""), "connection_error");
}
