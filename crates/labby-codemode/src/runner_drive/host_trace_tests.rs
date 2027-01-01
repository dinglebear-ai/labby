use super::*;

fn rejected(id: String) -> CodeModeExecutedCall {
    CodeModeExecutedCall {
        upstream_content: None,
        id,
        ok: false,
        elapsed_ms: 0,
        start_ms: None,
        params: None,
        params_digest: None,
        error_kind: Some("call_budget_exceeded".into()),
        ui: None,
    }
}

#[test]
fn rejected_rows_and_pending_reservations_share_the_trace_count_limit() {
    let mut trace = HostTrace::default();
    for seq in 0..MAX_HOST_TRACE_ROWS as u64 {
        trace.reserve(seq, "fixture::rejected").expect("capacity");
        if seq % 2 == 0 {
            trace
                .try_push((seq, rejected("fixture::rejected".into())))
                .expect("failure row");
        }
    }
    assert_eq!(
        trace
            .reserve(MAX_HOST_TRACE_ROWS as u64, "fixture::extra")
            .unwrap_err()
            .kind(),
        "trace_budget_exceeded"
    );
    assert_eq!(
        trace.calls.len() + trace.reservations.len(),
        MAX_HOST_TRACE_ROWS
    );
}

#[test]
fn what_a_call_said_about_effects_outweighs_its_kind() {
    let later = CodeModeCallError::new("invalid_param", "later").with_tool("a::later");
    for (error, expected) in [
        (CodeModeCallError::new("input_timeout", "refused"), false),
        (
            CodeModeCallError::new("input_timeout", "asked halfway")
                .with_side_effects(crate::CodeModeSideEffectRisk::Possible),
            true,
        ),
    ] {
        let mut trace = HostTrace::default();
        trace.note_failure(1, &error);
        let mut row = rejected("a::deploy".into());
        row.error_kind = Some("input_timeout".into());
        trace.try_push((1, row)).expect("failure row");
        assert_eq!(trace.may_have_had_effects(&later, |_| false), expected);
    }
}

#[test]
fn all_failure_metadata_counts_toward_serialized_trace_bytes() {
    let mut trace = HostTrace::default();
    let row = rejected("é".repeat(crate::protocol::MAX_TOOL_ID_BYTES / 2));
    trace.reserve(0, &row.id).expect("capacity");
    let expected = serde_json::to_vec(&row).expect("row JSON").len();
    trace.try_push((0, row)).expect("failure row");
    assert_eq!(trace.bytes, expected);
    let mut oversized = rejected("fixture::large-metadata".into());
    oversized.params = Some(json!({"message": "x".repeat(MAX_HOST_TRACE_BYTES)}));
    assert_eq!(
        trace.try_push((1, oversized)).unwrap_err().kind(),
        "trace_budget_exceeded"
    );
    assert_eq!(trace.len(), 1);
    assert_eq!(trace.bytes, expected, "overflow must not retain its row");
    assert!(serde_json::to_vec(&sorted_calls(&trace)).unwrap().len() <= MAX_HOST_TRACE_BYTES);
}

#[test]
fn overflow_contract_preserves_completed_provenance_and_possible_effects() {
    let mut trace = HostTrace::default();
    trace
        .reserve(7, "fixture::completed")
        .expect("row reservation");
    let mut completed = rejected("fixture::completed".into());
    completed.ok = true;
    completed.error_kind = None;
    completed.params = Some(json!({"metadata": "x".repeat(MAX_HOST_TRACE_BYTES)}));
    let error = CodeModeExecutionError::with_trace(
        trace
            .try_push((7, completed))
            .expect_err("metadata overflow"),
        Vec::new(),
    )
    .into_call_error();
    assert_eq!(error.kind(), "trace_budget_exceeded");
    assert_eq!(error.origin, crate::CodeModeErrorOrigin::Budget);
    assert_eq!(error.side_effects, crate::CodeModeSideEffectRisk::Possible);
    assert_eq!(
        error
            .evidence
            .as_ref()
            .unwrap()
            .structured_content
            .as_ref()
            .unwrap()["trace_event"]["ok"],
        true
    );
    let restored = CodeModeCallError::from(error.clone().into_contract_tool_error());
    assert_eq!(restored, error);
    assert!(serde_json::to_vec(&error).expect("contract JSON").len() < 4096);
    assert!(trace.is_empty());
}
