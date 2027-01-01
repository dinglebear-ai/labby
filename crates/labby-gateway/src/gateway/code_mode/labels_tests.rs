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

/// Says yes to every question and counts them.
#[derive(Default)]
struct Yes(std::sync::atomic::AtomicUsize);

impl labby_codemode::CodeModeInputBroker for Yes {
    fn request_input(
        &self,
        requests: labby_codemode::CodeModeInputRequests,
    ) -> futures::future::BoxFuture<
        '_,
        Result<labby_codemode::CodeModeInputResponses, labby_codemode::CodeModeInputError>,
    > {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let yes = json!({"action": "accept", "content": {"confirm": true}});
        let answers = requests.into_iter().map(|(key, _)| (key, yes.clone()));
        Box::pin(std::future::ready(Ok(answers.collect())))
    }

    fn client_capabilities(&self) -> Option<Value> {
        None
    }
}

#[tokio::test]
async fn a_yes_holds_once_for_the_same_call_after_a_sign_in() {
    let person = std::sync::Arc::new(Yes::default());
    let clock = labby_codemode::RunClock::new(
        tokio::time::Instant::now() + std::time::Duration::from_secs(60),
    );
    let input = RunInput::new(person.clone(), clock);
    let run = RunLabels::default();
    let rules = LabelRules::new(&Default::default());
    let called = CalledTool::new("far", "far::codemode", "codemode");
    let other = CalledTool::new("elsewhere", "far::codemode", "codemode");
    let label = |tool: &str| UndoLabel {
        undo: Undo::Impossible,
        scheme: crate::labels::UNDO_SCHEME,
        value: json!({"undo": "impossible"}),
        source: LabelSource::Settings,
        reaches: Reach::Tool(tool.to_owned()),
    };
    let arguments = |to: &str| Map::from_iter([("to".to_owned(), json!(to))]);
    let asked = || person.0.load(std::sync::atomic::Ordering::SeqCst);

    let (run, rules, input) = (&run, &rules, &input);
    let call = async |called: &CalledTool, to: &str, tool: &str, key: &str| {
        let (label, arguments) = (label(tool), arguments(to));
        before_call(
            run,
            rules,
            called,
            Some(&label),
            &arguments,
            Some((input, key)),
        )
        .await
        .expect("yes");
    };
    call(&called, "a", "mail::send", "cm1").await;
    call(&called, "a", "mail::send", "cm1.again").await;
    assert_eq!(asked(), 1, "the same call");
    call(&called, "a", "mail::send", "cm1.again").await;
    assert_eq!(asked(), 2, "a yes counts once");

    for (key, called, to, tool) in [
        ("cm2", &called, "b", "mail::send"),
        ("cm3", &called, "a", "bank::transfer"),
        ("cm4", &other, "a", "mail::send"),
    ] {
        let before = asked();
        call(
            &CalledTool::new("far", "far::codemode", "codemode"),
            "a",
            "mail::send",
            key,
        )
        .await;
        call(called, to, tool, &format!("{key}{REPEATED}")).await;
        assert_eq!(asked(), before + 2, "{key} is another call");
    }
}
