use super::*;

#[tokio::test]
async fn state_and_git_serialize_by_workspace_while_other_stripes_can_run() {
    let caller = |subject: &str| CodeModeCaller::Scoped {
        host_context: Default::default(),
        capabilities: crate::CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: true,
            is_admin: true,
        },
        sub: Some(subject.to_owned()),
    };
    let (alice, first) = workspace_identity(&caller("alice")).unwrap();
    let (same, second) = workspace_identity(&caller("alice")).unwrap();
    let (bob, other) = workspace_identity(&caller("bob")).unwrap();
    assert_eq!(alice, same);
    assert_ne!(alice, bob);
    let held = first.lock().await;
    assert!(second.try_lock().is_err());
    assert!(other.try_lock().is_ok());
    drop(held);
    assert!(second.try_lock().is_ok());
}

#[test]
fn trace_argument_digest_uses_redacted_values() {
    let first = crate::trace::redact_trace_params(&json!({"password": "one"}), true).unwrap();
    let second = crate::trace::redact_trace_params(&json!({"password": "two"}), true).unwrap();
    let digest = trace_argument_digest(&first);
    assert!(digest.starts_with("trace-sha256:"));
    assert_eq!(digest, trace_argument_digest(&second));
}
