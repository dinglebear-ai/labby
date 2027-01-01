//! Protocol regressions: every catchable rejection is acknowledged before Done.

use super::*;
use crate::protocol::CodeModeRunnerInput;

fn request_script(requests: &[CodeModeRunnerOutput], capture: &Path) -> String {
    let mut script = String::from("IFS= read -r _\n");
    for request in requests {
        let json = serde_json::to_string(request).expect("request JSON");
        script.push_str(&format!(
            "printf '%s\\n' '{}'\nIFS= read -r reply || exit 21\nprintf '%s\\n' \"$reply\" >>\"{}\"\n",
            json.replace('\'', "'\"'\"'"), capture.display(),
        ));
    }
    script.push_str("printf '%s\\n' '{\"type\":\"done\"}'\nIFS= read -r _\n");
    script
}

fn replies(capture: &Path) -> Vec<CodeModeRunnerInput> {
    std::fs::read_to_string(capture)
        .expect("wire capture")
        .lines()
        .map(|line| serde_json::from_str(line).expect("typed wire reply"))
        .collect()
}

#[tokio::test]
async fn retrieval_after_internal_ceiling_rejects_every_promise_with_a_budget_error() {
    let mut requests: Vec<_> = (0..MAX_INTERNAL_CALLS_PER_RUN as u64)
        .map(|seq| CodeModeRunnerOutput::ToolCall {
            full_result: false,
            seq,
            id: "__lab_internal::semantic_rank".into(),
            params: json!({"query":"q","limit":1}),
        })
        .collect();
    let retrievals = [
        "read_artifact",
        "artifact_info",
        "list_artifacts",
        "list_resources",
        "read_resource",
        "get_prompt",
        "extension_request",
        "list_skills",
        "get_skill",
    ];
    for (index, name) in retrievals.iter().enumerate() {
        requests.push(CodeModeRunnerOutput::ToolCall {
            full_result: false,
            seq: (MAX_INTERNAL_CALLS_PER_RUN + index) as u64,
            id: format!("__lab_internal::{name}"),
            params: json!({}),
        });
    }
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let mut runner = PooledRunner::spawn_stub_script(&request_script(&requests, capture.path()))
        .expect("protocol stub");
    let host = NoopHost::default();
    let config = test_config(Duration::from_secs(15));
    let outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let DriveOutcome::Completed(response) = outcome else {
        panic!("every internal promise must settle")
    };
    assert_eq!(response.calls, Vec::<CodeModeExecutedCall>::new());
    let replies = replies(capture.path());
    assert_eq!(replies.len(), requests.len());
    for (index, reply) in replies.iter().enumerate().skip(MAX_INTERNAL_CALLS_PER_RUN) {
        let CodeModeRunnerInput::ToolError { seq, error } = reply else {
            panic!("retrieval must reject, not invent empty data")
        };
        assert_eq!(*seq, index as u64);
        assert_eq!(error.kind(), "internal_call_budget_exceeded");
        assert_eq!(error.origin, crate::CodeModeErrorOrigin::Budget);
    }
}

#[tokio::test]
async fn host_rejects_oversized_ids_without_echoing_or_retaining_them() {
    let ids = [
        "x".repeat(crate::protocol::MAX_TOOL_ID_BYTES + 1),
        "é".repeat(crate::protocol::MAX_TOOL_ID_BYTES / 2 + 1),
    ];
    let requests: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(seq, id)| CodeModeRunnerOutput::ToolCall {
            full_result: false,
            seq: seq as u64,
            id: id.clone(),
            params: json!({}),
        })
        .collect();
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let mut runner = PooledRunner::spawn_stub_script(&request_script(&requests, capture.path()))
        .expect("protocol stub");
    let host = NoopHost::default();
    let config = test_config(Duration::from_secs(5));
    let outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let DriveOutcome::Completed(response) = outcome else {
        panic!("oversized IDs must be catchable")
    };
    assert_eq!(response.calls.len(), ids.len());
    assert!(
        response
            .calls
            .iter()
            .all(|call| call.id == protocol_boundary::OVERSIZED_TOOL_CALL_ID
                && call.params.is_none()
                && call.error_kind.as_deref() == Some("budget_exceeded"))
    );
    let wire = std::fs::read_to_string(capture.path()).expect("capture");
    let trace = serde_json::to_string(&response.calls).expect("trace JSON");
    for id in &ids {
        assert!(!wire.contains(id));
        assert!(!trace.contains(id));
    }
    assert_eq!(
        replies(capture.path()).len(),
        ids.len(),
        "every rejected seq acknowledged before Done"
    );
}

#[tokio::test]
async fn repeated_budget_rejections_stop_at_trace_capacity_without_an_ack_stall() {
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let script = format!(
        r#"
IFS= read -r _
i=0
while [ "$i" -le {limit} ]; do
  printf '{{"type":"tool_call","seq":%d,"id":"fixture::rejected","params":{{}}}}\n' "$i"
  IFS= read -r reply || exit 21
  printf '%s\n' "$reply" >>"{capture}"
  i=$((i+1))
done
printf '%s\n' '{{"type":"done"}}'
IFS= read -r _
"#,
        limit = MAX_HOST_TRACE_ROWS,
        capture = capture.path().display()
    );
    let mut runner = PooledRunner::spawn_stub_script(&script).expect("protocol stub");
    let host = NoopHost::default();
    let config = test_config(Duration::from_secs(30));
    let outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let DriveOutcome::RunnerUnhealthy(error) = outcome else {
        panic!("trace overflow must fail explicitly")
    };
    assert_eq!(error.kind(), "trace_budget_exceeded");
    assert_eq!(error.calls().len(), MAX_HOST_TRACE_ROWS);
    assert_eq!(
        replies(capture.path()).len(),
        error.calls().len(),
        "all retained/rejected requests were acknowledged; overflow ends execution"
    );
    assert!(
        error
            .calls()
            .iter()
            .any(|call| call.error_kind.as_deref() == Some("call_budget_exceeded"))
    );
    assert!(runner.child.try_wait().expect("child status").is_some());
}

#[tokio::test]
async fn non_admin_writable_runner_cannot_publish_metadata_path_aliases() {
    use crate::types::CodeModeCallerCapabilities;

    let aliases = [
        "./.labby-artifact-metadata/payload",
        "././.labby-artifact-metadata/payload",
        r".\.labby-artifact-metadata\payload",
        "./.LABBY-ARTIFACT-METADATA/payload",
        "./.Labby-Artifact-Metadata/payload",
    ];
    let requests: Vec<_> = aliases
        .iter()
        .enumerate()
        .map(|(seq, path)| CodeModeRunnerOutput::ArtifactWrite {
            seq: seq as u64,
            path: (*path).into(),
            content: "payload".into(),
            content_type: None,
            encoding: None,
        })
        .collect();
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let mut runner = PooledRunner::spawn_stub_script(&request_script(&requests, capture.path()))
        .expect("protocol stub");
    let host = NoopHost::default();
    let mut config = test_config(Duration::from_secs(5));
    config.caller = CodeModeCaller::Scoped {
        host_context: Default::default(),
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: false,
            is_admin: false,
        },
        sub: Some("metadata-alias-regression".into()),
    };
    assert!(config.caller.can_execute());
    assert!(!config.caller.is_admin());
    let root = config.test_artifact_root();
    let outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let DriveOutcome::Completed(response) = outcome else {
        panic!("reserved-path errors must be catchable")
    };
    assert_eq!(response.calls.len(), aliases.len());
    assert_eq!(response.artifacts, Vec::<CodeModeArtifactReceipt>::new());
    assert!(
        !root.exists(),
        "all aliases reject before mkdir/admission/publication"
    );
    let replies = replies(capture.path());
    assert_eq!(replies.len(), aliases.len());
    for reply in replies {
        let CodeModeRunnerInput::ToolError { error, .. } = reply else {
            panic!("reserved alias must reject")
        };
        assert_eq!(
            error.kind(),
            "invalid_param",
            "caller has execute authority; this is path rejection, not an admin gate"
        );
    }
}

#[tokio::test]
async fn over_ceiling_full_result_internal_calls_reject_without_discovery_fallback() {
    let mut requests: Vec<_> = (0..MAX_INTERNAL_CALLS_PER_RUN as u64)
        .map(|seq| CodeModeRunnerOutput::ToolCall {
            seq,
            id: "__lab_internal::semantic_rank".into(),
            params: json!({"query":"q","limit":1}),
            full_result: false,
        })
        .collect();
    requests.push(CodeModeRunnerOutput::ToolCall {
        seq: MAX_INTERNAL_CALLS_PER_RUN as u64,
        id: "__lab_internal::semantic_rank".into(),
        params: json!({"query":"q","limit":1}),
        full_result: true,
    });
    let capture = tempfile::NamedTempFile::new().unwrap();
    let mut runner =
        PooledRunner::spawn_stub_script(&request_script(&requests, capture.path())).unwrap();
    let host = NoopHost::default();
    let cfg = test_config(Duration::from_secs(15));
    let outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(&mut runner, &cfg, tokio::time::Instant::now() + cfg.timeout)
        .await;
    assert!(matches!(outcome, DriveOutcome::Completed(_)));
    let replies = replies(capture.path());
    let CodeModeRunnerInput::ToolError { error, .. } = replies.last().unwrap() else {
        panic!("raw reserved call must reject")
    };
    assert_eq!(error.kind(), "internal_call_budget_exceeded");
}

/// Shell that emits one `tool_call` line whose `params.x` string is `len` bytes,
/// generated in the stub so the payload never passes through `sh -c` argv.
fn big_tool_call_line(seq: u64, len: usize) -> String {
    format!(
        "printf '{{\"type\":\"tool_call\",\"seq\":{seq},\"id\":\"fixture::big\",\"params\":{{\"x\":\"'\n\
         /usr/bin/head -c {len} /dev/zero | /usr/bin/tr '\\000' x\n\
         printf '\"}}}}\\n'\n"
    )
}

#[tokio::test]
async fn host_rejects_oversized_call_params_before_dispatch() {
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let script = format!(
        "IFS= read -r _\n{}IFS= read -r reply || exit 21\nprintf '%s\\n' \"$reply\" >>\"{}\"\n\
         printf '%s\\n' '{{\"type\":\"done\"}}'\nIFS= read -r _\n",
        big_tool_call_line(0, crate::protocol::MAX_TOOL_PARAMS_BYTES),
        capture.path().display()
    );
    let mut runner = PooledRunner::spawn_stub_script(&script).expect("protocol stub");
    let host = NoopHost::default();
    let config = test_config(Duration::from_secs(15));
    let outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let DriveOutcome::Completed(response) = outcome else {
        panic!("oversized params must be catchable")
    };
    let [call] = response.calls.as_slice() else {
        panic!("one rejected trace row")
    };
    assert_eq!(call.error_kind.as_deref(), Some("budget_exceeded"));
    assert!(call.params.is_none());
    let wire = std::fs::read_to_string(capture.path()).expect("capture");
    assert!(wire.len() < 4096, "rejection must not echo the payload");
    let wire_replies = replies(capture.path());
    let [CodeModeRunnerInput::ToolError { seq: 0, error }] = wire_replies.as_slice() else {
        panic!("seq 0 must be rejected")
    };
    assert_eq!(error.kind(), "budget_exceeded");
}

#[tokio::test]
async fn host_bounds_params_held_by_pending_calls_per_run() {
    // Each call is under the per-call cap, but the calls never settle (the host
    // blocks), so admission must stop once the run's pending bytes would exceed
    // the per-run cap.
    let per_call = 7 * 1024 * 1024;
    let admitted = crate::protocol::MAX_PENDING_TOOL_PARAMS_BYTES_PER_RUN / (per_call + 64);
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let mut script = String::from("IFS= read -r _\n");
    for seq in 0..=admitted as u64 {
        script.push_str(&big_tool_call_line(seq, per_call));
    }
    script.push_str(&format!(
        "IFS= read -r reply || exit 21\nprintf '%s\\n' \"$reply\" >>\"{}\"\nexit 0\n",
        capture.path().display()
    ));
    let mut runner = PooledRunner::spawn_stub_script(&script).expect("protocol stub");
    let host = DelayedToolHost {
        inner: NoopHost::default(),
        delay: Duration::from_mins(1),
    };
    let config = test_config(Duration::from_mins(1));
    let _outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let wire_replies = replies(capture.path());
    let [CodeModeRunnerInput::ToolError { seq, error }] = wire_replies.as_slice() else {
        panic!("only the over-budget call is answered while earlier calls block")
    };
    assert_eq!(*seq, admitted as u64);
    assert_eq!(error.kind(), "budget_exceeded");
}

#[tokio::test]
async fn host_rejects_oversized_step_names_without_echoing_or_retaining_them() {
    let name = "s".repeat(crate::protocol::MAX_STEP_NAME_BYTES + 1);
    let requests = [CodeModeRunnerOutput::StepBegin {
        seq: 0,
        name: name.clone(),
    }];
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let mut runner = PooledRunner::spawn_stub_script(&request_script(&requests, capture.path()))
        .expect("protocol stub");
    let host = NoopHost::default();
    let config = test_config(Duration::from_secs(5));
    let outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    assert!(matches!(outcome, DriveOutcome::Completed(_)));
    let wire = std::fs::read_to_string(capture.path()).expect("capture");
    assert!(!wire.contains(&name));
    let wire_replies = replies(capture.path());
    let [CodeModeRunnerInput::ToolError { seq: 0, error }] = wire_replies.as_slice() else {
        panic!("the oversized step must be rejected")
    };
    assert_eq!(error.kind(), "budget_exceeded");
}

#[test]
fn reused_pending_sequence_is_a_protocol_fault() {
    let config = test_config(Duration::from_secs(5));
    let mut state = DriveState::for_config(&config);
    state
        .reserve_pending_params(7, 10)
        .expect("first reservation");
    assert!(
        state.reserve_pending_params(7, 10).is_err(),
        "a reused seq must not overwrite the pending reservation"
    );
    assert_eq!(state.pending_params_bytes(), 10);
    state.release_pending_params(7);
    assert_eq!(state.pending_params_bytes(), 0);
    state
        .reserve_pending_params(7, 10)
        .expect("a released seq may be reserved again");
}

#[tokio::test]
async fn settled_calls_release_their_pending_params() {
    // Ten 7 MiB calls exceed the 64 MiB pending budget in total, but each is
    // settled before the next is issued, so all are admitted.
    let per_call = 7 * 1024 * 1024;
    let calls = 10u64;
    assert!(per_call * calls as usize > crate::protocol::MAX_PENDING_TOOL_PARAMS_BYTES_PER_RUN);
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let mut script = String::from("IFS= read -r _\n");
    for seq in 0..calls {
        script.push_str(&big_tool_call_line(seq, per_call));
        script.push_str(&format!(
            "IFS= read -r reply || exit 21\nprintf '%s\\n' \"$reply\" >>\"{}\"\n",
            capture.path().display()
        ));
    }
    script.push_str("printf '%s\\n' '{\"type\":\"done\"}'\nIFS= read -r _\n");
    let mut runner = PooledRunner::spawn_stub_script(&script).expect("protocol stub");
    let host = NoopHost::default();
    let config = test_config(Duration::from_mins(1));
    let _outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let wire_replies = replies(capture.path());
    assert_eq!(wire_replies.len(), calls as usize);
    for reply in &wire_replies {
        if let CodeModeRunnerInput::ToolError { error, .. } = reply {
            assert_ne!(
                error.kind(),
                "budget_exceeded",
                "a settled call must release its pending params"
            );
        }
    }
}

#[tokio::test]
async fn rejected_step_names_do_not_consume_the_step_budget() {
    // More oversized steps than the per-run step budget, then a valid one: the
    // rejected names were never allocated, so the valid step is still decided.
    // Built inside the stub: ~260 KiB of names in one `sh -c` argument would
    // exceed Linux's 128 KiB per-argument limit.
    let oversized_len = crate::protocol::MAX_STEP_NAME_BYTES + 1;
    let rejected = 257u64;
    let capture = tempfile::NamedTempFile::new().expect("capture");
    let script = format!(
        r#"IFS= read -r _
name=$(/usr/bin/head -c {oversized_len} /dev/zero | /usr/bin/tr '\000' s)
i=0
while [ "$i" -lt {rejected} ]; do
  printf '{{"type":"step_begin","seq":%d,"name":"%s"}}\n' "$i" "$name"
  IFS= read -r reply || exit 21
  printf '%s\n' "$reply" >>"{capture}"
  i=$((i+1))
done
printf '{{"type":"step_begin","seq":%d,"name":"valid"}}\n' {rejected}
IFS= read -r reply || exit 21
printf '%s\n' "$reply" >>"{capture}"
printf '%s\n' '{{"type":"done"}}'
IFS= read -r _
"#,
        capture = capture.path().display()
    );
    let mut runner = PooledRunner::spawn_stub_script(&script).expect("protocol stub");
    let host = NoopHost::default();
    let config = test_config(Duration::from_secs(15));
    let _outcome = CodeModeBroker::new(Some(&host))
        .drive_runner(
            &mut runner,
            &config,
            tokio::time::Instant::now() + config.timeout,
        )
        .await;
    let wire_replies = replies(capture.path());
    assert_eq!(wire_replies.len(), rejected as usize + 1);
    assert!(
        wire_replies[..rejected as usize]
            .iter()
            .all(|reply| matches!(reply, CodeModeRunnerInput::ToolError { .. }))
    );
    assert!(matches!(
        wire_replies.last(),
        Some(CodeModeRunnerInput::StepDecision { seq, .. }) if *seq == rejected
    ));
}

#[tokio::test]
async fn local_provider_gate_and_lock_wait_settle_before_the_runner_deadline() {
    let (_, lock) = workspace_identity(&CodeModeCaller::TrustedLocal).unwrap();
    let _guard = lock.lock().await;
    let host = NoopHost::default();
    for (scope, expected) in [
        (ToolScope::new(vec!["fixture".into()], vec![]), "forbidden"),
        (ToolScope::default(), "timeout"),
    ] {
        let mut config = test_config(Duration::from_secs(2));
        config.capability_filter = scope;
        let capture = tempfile::NamedTempFile::new().unwrap();
        let request = CodeModeRunnerOutput::ToolCall {
            seq: 0,
            id: "state::list".into(),
            params: json!({}),
            full_result: false,
        };
        let mut runner =
            PooledRunner::spawn_stub_script(&request_script(&[request], capture.path())).unwrap();
        let outcome = CodeModeBroker::new(Some(&host))
            .drive_runner(
                &mut runner,
                &config,
                tokio::time::Instant::now() + config.timeout,
            )
            .await;
        assert!(matches!(outcome, DriveOutcome::Completed(_)));
        assert!(
            matches!(&replies(capture.path())[..], [CodeModeRunnerInput::ToolError { error, .. }] if error.kind() == expected)
        );
    }
}
