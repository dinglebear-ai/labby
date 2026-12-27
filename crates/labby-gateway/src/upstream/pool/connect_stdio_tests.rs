//! Regression coverage for the stdio (child-process) connect path.

use std::os::unix::fs::PermissionsExt as _;

use super::connect_stdio::{
    connect_stdio_upstream, prefers_legacy_stdio_lifecycle, stdio_lifecycle_key,
};
use super::testsupport::test_upstream_config;

/// A child that exits before answering the handshake proves nothing about its
/// MCP lifecycle: it must be spawned exactly once, and its command must not be
/// remembered as a legacy-lifecycle server.
#[tokio::test]
async fn stdio_child_exiting_before_the_handshake_is_spawned_exactly_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let spawn_log = dir.path().join("spawns.log");
    let script = dir.path().join("exit-immediately.sh");
    std::fs::write(&script, "#!/bin/sh\necho spawned >> \"$1\"\nexit 1\n").expect("write fixture");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut config = test_upstream_config();
    config.name = "exits-before-handshake".to_string();
    config.command = Some(script.to_string_lossy().into_owned());
    config.args = vec![spawn_log.to_string_lossy().into_owned()];
    let command = config.command.as_deref().expect("command");

    let error = connect_stdio_upstream(command, &config.args, &config, None, None, (), None)
        .await
        .expect_err("a child that exits before answering the handshake must fail to connect");

    let spawns = std::fs::read_to_string(&spawn_log).unwrap_or_default();
    assert_eq!(
        spawns.lines().count(),
        1,
        "child must be spawned exactly once; connect error: {error:#}"
    );
    let key = stdio_lifecycle_key(&config.name, command, &config.args);
    assert!(
        !prefers_legacy_stdio_lifecycle(&key),
        "a child that died before the handshake must not be remembered as a legacy lifecycle"
    );
}

/// Stderr from a dying child is not a lifecycle rejection. Even when the tail
/// happens to contain text the compatibility classifier looks for, a child
/// that closed its stdout before answering must not be respawned.
///
/// This covers the child-exit gate. The `_alive_` test below covers the same
/// hazard for a child that is still running, where that gate cannot help.
#[tokio::test]
async fn stdio_child_exiting_with_lifecycle_looking_stderr_is_not_retried() {
    let dir = tempfile::tempdir().expect("tempdir");
    let spawn_log = dir.path().join("spawns.log");
    let script = dir.path().join("crash-with-noise.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\necho spawned >> \"$1\"\necho 'Error: Method not found' >&2\nexit 1\n",
    )
    .expect("write fixture");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut config = test_upstream_config();
    config.name = "crashes-with-lifecycle-noise".to_string();
    config.command = Some(script.to_string_lossy().into_owned());
    config.args = vec![spawn_log.to_string_lossy().into_owned()];
    let command = config.command.as_deref().expect("command");

    let error = connect_stdio_upstream(command, &config.args, &config, None, None, (), None)
        .await
        .expect_err("a crashing child must fail to connect");

    let spawns = std::fs::read_to_string(&spawn_log).unwrap_or_default();
    assert_eq!(
        spawns.lines().count(),
        1,
        "stderr noise must not trigger a lifecycle respawn; connect error: {error:#}"
    );
    let key = stdio_lifecycle_key(&config.name, command, &config.args);
    assert!(
        !prefers_legacy_stdio_lifecycle(&key),
        "a crashing child must not be remembered as a legacy lifecycle"
    );
}

/// A live child's stderr must never drive lifecycle classification.
///
/// The child-exit gate cannot help here. That gate records stdout EOF, so it
/// only fires once the child stops talking; this fixture answers on stdout and
/// keeps the pipe open, which is exactly the shape of a healthy server that
/// merely logged something unfortunate. The only thing then standing between an
/// ordinary log line and a spurious respawn is that classification reads the
/// MCP error alone.
///
/// The fixture logs "Method not found" (everyday MCP server log vocabulary) and
/// fails the handshake for an unrelated protocol reason: it answers the probe
/// with a well-formed JSON-RPC result of the wrong shape. Feeding stderr to the
/// classifier turns that into a legacy downgrade and a second spawn.
#[tokio::test]
async fn stdio_live_child_stderr_never_drives_lifecycle_classification() {
    let dir = tempfile::tempdir().expect("tempdir");
    let spawn_log = dir.path().join("spawns.log");
    let script = dir.path().join("noisy-but-alive.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
echo spawned >> "$1"
echo 'Error: Method not found' >&2
read request
id=`printf '%s' "$request" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'`
[ -z "$id" ] && id=0
printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
sleep 10
"#,
    )
    .expect("write fixture");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut config = test_upstream_config();
    config.name = "alive-with-lifecycle-noise".to_string();
    config.command = Some(script.to_string_lossy().into_owned());
    config.args = vec![spawn_log.to_string_lossy().into_owned()];
    let command = config.command.as_deref().expect("command");

    let error = connect_stdio_upstream(command, &config.args, &config, None, None, (), None)
        .await
        .expect_err("a wrong-shaped handshake result must fail to connect");

    let spawns = std::fs::read_to_string(&spawn_log).unwrap_or_default();
    assert_eq!(
        spawns.lines().count(),
        1,
        "a live child's stderr must not trigger a lifecycle respawn; connect error: {error:#}"
    );
    let key = stdio_lifecycle_key(&config.name, command, &config.args);
    assert!(
        !prefers_legacy_stdio_lifecycle(&key),
        "log noise must not be remembered as a legacy lifecycle"
    );
}

/// A legacy server that terminates on an unknown first request leaves nothing
/// to classify, so the operator can pin it to `initialize`. The child records
/// the first request it receives and exits.
#[tokio::test]
async fn stdio_lifecycle_initialize_override_opens_with_initialize() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first_request = dir.path().join("first-request.log");
    let script = dir.path().join("record-first-request.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nIFS= read -r line\nprintf '%s\\n' \"$line\" > \"$1\"\nexit 1\n",
    )
    .expect("write fixture");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut config = test_upstream_config();
    config.name = "pinned-legacy".to_string();
    config.command = Some(script.to_string_lossy().into_owned());
    config.args = vec![first_request.to_string_lossy().into_owned()];
    config.lifecycle = Some(labby_runtime::gateway_config::UpstreamLifecycle::Initialize);
    let command = config.command.as_deref().expect("command");

    drop(connect_stdio_upstream(command, &config.args, &config, None, None, (), None).await);

    let first = std::fs::read_to_string(&first_request).expect("child recorded its first request");
    assert!(
        first.contains("\"initialize\"") && !first.contains("server/discover"),
        "a lifecycle=initialize upstream must open with initialize, got: {first}"
    );
}

/// A live child that rejects discovery with the "method not found" code speaks
/// the `initialize` lifecycle, however it words the message.
#[tokio::test]
async fn stdio_upstream_falls_back_on_the_method_not_found_code_whatever_its_message() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("terse-legacy.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=`printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'`
  case "$line" in
    *'"server/discover"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"no"}}\n' "$id" ;;
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"terse","version":"1"}}}\n' "$id" ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
  esac
done
"#,
    )
    .expect("write fixture");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut config = test_upstream_config();
    config.name = "terse-legacy".to_string();
    config.command = Some(script.to_string_lossy().into_owned());
    let command = config.command.as_deref().expect("command");

    use crate::test_support::{SharedBuf, captured_logs};
    use tracing::instrument::WithSubscriber as _;

    let logs = SharedBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .finish();
    let (_connection, tools) =
        connect_stdio_upstream(command, &config.args, &config, None, None, (), None)
            .with_subscriber(subscriber)
            .await
            .expect("a method-not-found rejection should lead to initialize");
    assert_eq!(tools.len(), 1);
    let events = captured_logs(&logs);
    assert!(events.contains("upstream.lifecycle.fallback"));
    assert!(events.contains("upstream.protocol.discovered"));
    assert!(!events.contains("upstream.protocol.discovery_failed"));
}

/// A child gets the allowlisted parent variables and what its own config
/// declares, and nothing else of Labby's environment. The parent's variables
/// have to be real ones, so this runs in a subprocess that has them.
#[tokio::test]
async fn stdio_child_gets_only_allowlisted_and_declared_environment() {
    let path = std::env::var("PATH").expect("PATH");
    if crate::upstream::test_isolation::run(
        "upstream::pool::connect_stdio_tests::stdio_child_gets_only_allowlisted_and_declared_environment",
        &[
            ("PATH", &path),
            ("LANG", "C"),
            ("LABBY_CHILD_ENV_CANARY", "parent-only"),
            ("CHILD_ENV_CANARY", "parent-only"),
        ],
    )
    .await
    {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let receipt = dir.path().join("environment");
    let mut config = test_upstream_config();
    config.name = "reports-its-environment".to_string();
    config.command = Some("sh".to_string());
    config.args = vec![
        "-c".to_string(),
        "env > \"$1\"".to_string(),
        "environment-fixture".to_string(),
        receipt.to_string_lossy().into_owned(),
    ];
    config
        .env
        .insert("DECLARED_FOR_CHILD".to_string(), "declared".to_string());

    connect_stdio_upstream("sh", &config.args, &config, None, None, (), None)
        .await
        .expect_err("the fixture speaks no MCP");

    let environment = std::fs::read_to_string(&receipt).expect("the child's environment");
    let lines: Vec<&str> = environment.lines().collect();
    assert_eq!(
        std::env::var("LABBY_CHILD_ENV_CANARY").as_deref(),
        Ok("parent-only")
    );
    assert!(!environment.contains("parent-only"), "{environment}");
    assert!(!environment.contains("CANARY"), "{environment}");
    assert!(
        lines.contains(&format!("PATH={path}").as_str()),
        "{environment}"
    );
    assert!(lines.contains(&"LANG=C"), "{environment}");
    assert!(
        lines.contains(&"DECLARED_FOR_CHILD=declared"),
        "{environment}"
    );
}
