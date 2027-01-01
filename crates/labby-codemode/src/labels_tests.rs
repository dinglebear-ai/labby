use super::*;

fn labelled(schemes: Value) -> Value {
    json!({"_meta": {DATA_LABELS_KEY: {"schemes": schemes}}})
}

fn server(name: &str) -> LabelSource {
    LabelSource::Server(name.into())
}

#[test]
fn nothing_labelled_reports_nothing() {
    let labels = RunLabels::default();
    labels.note_result("a::b", &json!({"content": []}), &server("a"));
    assert_eq!(labels.report(), None);
}

#[test]
fn flags_only_ever_turn_on_and_every_origin_is_kept() {
    let labels = RunLabels::default();
    let sensitive = labelled(json!({"basic.v1": {"sensitive": true}}));
    labels.note_result("mail::read", &sensitive, &server("mail"));
    labels.note_result("mail::read", &sensitive, &server("mail"));
    labels.note_result(
        "web::get",
        &labelled(json!({"basic.v1": {"sensitive": false, "untrusted": true}})),
        &server("web"),
    );
    labels.note_answer(
        "notes::all",
        BASIC_SCHEME,
        json!({"sensitive": true}),
        LabelSource::Settings,
    );
    let report = labels.report().unwrap();
    assert_eq!(
        report.schemes[BASIC_SCHEME],
        json!({"sensitive": true, "untrusted": true})
    );
    assert_eq!(report.records.len(), 3);
    assert_eq!(report.records[0].times, 2);
    assert_eq!(
        serde_json::to_value(&report.records[0]).unwrap()["source"],
        json!({"from": "server", "name": "mail"})
    );
    assert_eq!(
        serde_json::to_value(&report.records[2]).unwrap()["source"],
        json!({"from": "settings"})
    );
}

#[test]
fn labels_on_blocks_resources_and_prompt_messages_are_found() {
    let block = |name: &str| labelled(json!({(name): {"x": 1}}));
    let mut embedded = json!({"type": "resource"});
    embedded["resource"] = block("embedded.v1");
    let mut message = json!({"role": "user"});
    message["content"] = block("message.v1");
    let answer = json!({
        "content": [block("block.v1"), embedded],
        "contents": [block("item.v1")],
        "messages": [message],
    });
    let labels = RunLabels::default();
    labels.note_result("a::b", &answer, &LabelSource::Labby);
    let report = labels.report().unwrap();
    let found: Vec<_> = report.records.iter().map(|r| r.scheme.as_str()).collect();
    assert_eq!(found, ["block.v1", "embedded.v1", "item.v1", "message.v1"]);
    assert!(
        report.schemes.is_empty(),
        "an unknown scheme is reported, not combined"
    );
}

#[test]
fn the_strictest_data_class_wins_and_an_unknown_one_is_not_guessed() {
    let labels = RunLabels::default();
    for (class, scope) in [
        ("internal", "gdpr"),
        ("restricted", "hipaa"),
        ("public", "gdpr"),
    ] {
        labels.note_result(
            "a::b",
            &labelled(json!({"data-class.v1": {"class": class, "regulatory": [scope]}})),
            &server("a"),
        );
    }
    assert_eq!(
        labels.report().unwrap().schemes[DATA_CLASS_SCHEME],
        json!({"class": "restricted", "regulatory": ["gdpr", "hipaa"]})
    );
    labels.note_result(
        "a::b",
        &labelled(json!({"data-class.v1": {"class": "cosmic"}})),
        &server("a"),
    );
    assert_eq!(
        labels.report().unwrap().schemes[DATA_CLASS_SCHEME],
        json!({"class": "restricted", "regulatory": ["gdpr", "hipaa"]})
    );
}

#[test]
fn fides_stays_open_only_while_every_answer_says_so() {
    let open =
        labelled(json!({"ifc.fides.v1": {"integrity": "trusted", "confidentiality": "public"}}));
    let labels = RunLabels::default();
    labels.note_result("a::b", &open, &server("a"));
    assert_eq!(
        labels.report().unwrap().schemes[FIDES_SCHEME],
        json!({"integrity": "trusted", "confidentiality": "public"})
    );
    labels.note_result("a::c", &json!({"content": []}), &server("a"));
    assert_eq!(
        labels.report().unwrap().schemes[FIDES_SCHEME],
        json!({"integrity": "untrusted", "confidentiality": "private"})
    );
}

#[test]
fn a_server_cannot_flood_or_break_the_report() {
    let labels = RunLabels::default();
    labels.note_result(
        "a::b",
        &labelled(json!({"big.v1": "x".repeat(5000), " bad id": 1, "": 2})),
        &server("a"),
    );
    for index in 0..200 {
        labels.note_result("a::b", &labelled(json!({"n.v1": index})), &server("a"));
    }
    // Still counted once the list is full.
    labels.note_result(
        "a::b",
        &labelled(json!({"basic.v1": {"sensitive": true}})),
        &server("a"),
    );
    let report = labels.report().unwrap();
    assert_eq!(report.records.len(), MAX_RECORDS);
    assert_eq!(report.omitted, 1 + (200 - MAX_RECORDS as u64) + 1);
    assert_eq!(report.schemes[BASIC_SCHEME], json!({"sensitive": true}));
}

#[test]
fn unlabelled_data_takes_back_what_would_be_a_promise() {
    let open = json!({
        "data-class.v1": {"class": "public"},
        "ifc.fides.v1": {"integrity": "trusted", "confidentiality": "public"}
    });
    let all_labelled = RunLabels::default();
    all_labelled.note_result("a::b", &labelled(open.clone()), &server("a"));
    let schemes = all_labelled.report().unwrap().schemes;
    assert_eq!(schemes[DATA_CLASS_SCHEME], json!({"class": "public"}));
    assert_eq!(schemes[FIDES_SCHEME]["integrity"], "trusted");

    let careful = |run: &RunLabels| {
        let schemes = run.report().unwrap().schemes;
        assert!(!schemes.contains_key(DATA_CLASS_SCHEME), "{schemes:?}");
        assert_eq!(
            schemes[FIDES_SCHEME],
            json!({"integrity": "untrusted", "confidentiality": "private"})
        );
    };
    // One block of two carries no label.
    let run = RunLabels::default();
    let blocks = json!({"content": [labelled(open.clone()), {"type": "text"}]});
    run.note_result("a::b", &blocks, &server("a"));
    careful(&run);
    // Another call answered, and nobody looked at it for labels.
    let run = RunLabels::default();
    let call = run.for_call();
    call.note_result("a::b", &labelled(open), &server("a"));
    call.settle();
    assert_eq!(
        run.report().unwrap().schemes[DATA_CLASS_SCHEME],
        json!({"class": "public"})
    );
    run.for_call().settle();
    careful(&run);
    // A high class still holds.
    run.note_result(
        "a::c",
        &labelled(json!({"data-class.v1": {"class": "restricted"}})),
        &server("a"),
    );
    assert_eq!(
        run.report().unwrap().schemes[DATA_CLASS_SCHEME],
        json!({"class": "restricted"})
    );
}

#[test]
fn padding_cannot_push_out_a_known_label() {
    let mut schemes = Map::new();
    for index in 0..40 {
        schemes.insert(format!("a{index}.v1"), json!(1));
    }
    schemes.insert(BASIC_SCHEME.into(), json!({"sensitive": true}));
    let labels = RunLabels::default();
    labels.note_result("a::b", &labelled(Value::Object(schemes)), &server("a"));
    let report = labels.report().unwrap();
    assert_eq!(report.schemes[BASIC_SCHEME], json!({"sensitive": true}));
    assert_eq!(report.omitted, 41 - MAX_SCHEMES as u64);
}

#[test]
fn a_nested_run_keeps_its_sources() {
    let inner = RunLabels::default();
    inner.note_tool("mail::send", "x.v1", json!(1), server("mail"));
    inner.note_answer(
        "mail::send",
        BASIC_SCHEME,
        json!({"sensitive": true}),
        LabelSource::Settings,
    );
    let report = inner.report().unwrap();
    let outer = RunLabels::default();
    outer.absorb(
        &Value::Object(report.schemes.clone()),
        &serde_json::to_value(&report.records).unwrap(),
        3,
    );
    let outer = outer.report().unwrap();
    assert_eq!(outer.records, report.records);
    assert_eq!(outer.schemes, report.schemes);
    assert_eq!(outer.omitted, 3);
}

#[test]
fn a_data_class_label_without_a_known_class_is_a_gap_but_hides_no_strict_one() {
    for vague in [json!({"regulatory": ["hipaa"]}), json!({"class": "x"})] {
        let run = RunLabels::default();
        let note = |value: Value| {
            run.note_result(
                "a::b",
                &labelled(json!({ DATA_CLASS_SCHEME: value })),
                &server("a"),
            );
            let schemes = run.report().unwrap().schemes;
            schemes
                .get(DATA_CLASS_SCHEME)
                .and_then(|class| class.get("class").cloned())
        };
        note(vague);
        assert_eq!(note(json!({"class": "public"})), None);
        assert_eq!(
            note(json!({"class": "restricted"})),
            Some(json!("restricted"))
        );
    }
}
