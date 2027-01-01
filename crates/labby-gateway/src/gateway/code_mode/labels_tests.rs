use super::*;

/// The answer of a run or snippet of a linked Labby.
fn run_answer() -> CallToolResult {
    let mut answer = CallToolResult::success(Vec::new());
    answer.meta = serde_json::from_value(json!({
        DATA_LABELS_KEY: {"schemes": {BASIC_SCHEME: {"sensitive": true}}},
        LABELS_KEY: {"omitted": u64::MAX, "labels": [
            {"about": "tool", "on": "mail::send", "scheme": "a/undo.v1", "value": {"undo": "impossible"}},
            {"about": "answer", "on": "mail::read", "scheme": BASIC_SCHEME, "value": {"sensitive": true}},
            {"about": "answer", "on": "mail::read", "scheme": "label.purview.v1", "value": ["x"]},
        ]},
    }))
    .unwrap();
    answer
}

#[test]
fn a_linked_labbys_list_counts_as_its_claims_once_each() {
    let run = RunLabels::default();
    note_answer(&run, "link::codemode", &run_answer(), "link");
    let report = run.report().unwrap();
    let mut seen = report
        .records
        .iter()
        .map(|record| (record.on.as_str(), record.scheme.as_str()))
        .collect::<Vec<_>>();
    seen.sort_unstable();
    assert_eq!(
        seen,
        [
            ("link::codemode", BASIC_SCHEME),
            ("mail::read", "label.purview.v1"),
            ("mail::send", "a/undo.v1"),
        ]
    );
    let link = LabelSource::Server("link".to_owned());
    assert!(report.records.iter().all(|record| record.source == link));
    assert_eq!(report.omitted, u64::MAX);

    // One more label left out does not wrap the count that the link sent.
    run.note_tool("a::b", "x/y.v1", json!("x".repeat(10_000)), link);
    assert_eq!(run.report().unwrap().omitted, u64::MAX);
}
