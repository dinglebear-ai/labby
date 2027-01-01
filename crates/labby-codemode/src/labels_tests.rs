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
    // Labels from the settings come first.
    assert_eq!(report.records[1].times, 2);
    assert_eq!(
        serde_json::to_value(&report.records[1]).unwrap()["source"],
        json!({"from": "server", "name": "mail"})
    );
    assert_eq!(
        serde_json::to_value(&report.records[0]).unwrap()["source"],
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
fn claims_of_open_data_are_listed_but_never_become_the_runs_own() {
    let open = labelled(json!({
        "data-class.v1": {"class": "public", "labels": ["Public"]},
        "ifc.fides.v1": {"integrity": "trusted", "confidentiality": "public"},
        "basic.v1": {"sensitive": false},
    }));
    let labels = RunLabels::default();
    labels.note_result("a::b", &open, &server("a"));
    let report = labels.report().unwrap();
    assert_eq!(report.records.len(), 3);
    assert_eq!(report.schemes, Map::new());

    for (integrity, confidentiality) in [
        ("trusted", "private"),
        ("untrusted", "public"),
        ("?", "public"),
    ] {
        let labels = RunLabels::default();
        let value = json!({"integrity": integrity, "confidentiality": confidentiality});
        labels.note_result(
            "a::b",
            &labelled(json!({"ifc.fides.v1": value})),
            &server("a"),
        );
        assert_eq!(
            labels.report().unwrap().schemes[FIDES_SCHEME],
            json!({"integrity": "untrusted", "confidentiality": "private"})
        );
    }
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
    assert_eq!(report.records.len(), MAX_SERVER_RECORDS);
    assert_eq!(report.omitted, 1 + (200 - MAX_SERVER_RECORDS as u64) + 1);
    assert_eq!(report.schemes[BASIC_SCHEME], json!({"sensitive": true}));
}

#[test]
fn many_servers_together_leave_room_for_what_matters_most() {
    let labels = RunLabels::default();
    for name in ["a", "b", "c", "d"] {
        for index in 0..30 {
            labels.note_tool("x::y", "n.v1", json!(index), server(name));
        }
    }
    let full = labels.report().unwrap().records.len();
    assert_eq!(full, MAX_RECORDS - KEPT_RECORDS);
    let gone = json!({"undo": "impossible"});
    labels.note_tool("mail::send", UNDO_SCHEME, gone.clone(), server("mail"));
    labels.note_answer(
        "mail::send",
        BASIC_SCHEME,
        json!({"sensitive": true}),
        LabelSource::Settings,
    );
    let records = labels.report().unwrap().records;
    assert_eq!(records.len(), full + 2);
    assert_eq!(
        records[0].value, gone,
        "before the others, so a cut spares it"
    );
    assert_eq!(records[1].source, LabelSource::Settings);
}

#[test]
fn values_left_out_of_a_combined_list_are_counted() {
    let labels = RunLabels::default();
    let many: Vec<_> = (0..20).map(|index| format!("r{index}")).collect();
    labels.note_answer(
        "a::b",
        DATA_CLASS_SCHEME,
        json!({"regulatory": many}),
        server("a"),
    );
    let report = labels.report().unwrap();
    let list = report.schemes[DATA_CLASS_SCHEME]["regulatory"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(list, MAX_LIST);
    assert_eq!(report.omitted, 20 - MAX_LIST as u64);
}

#[test]
fn a_no_lasts_and_a_few_of_them_end_the_questions() {
    let run = RunLabels::default();
    run.clone().refuse(&json!(1));
    assert!(run.refused(&json!(1)));
    assert!(!run.refused(&json!(2)));
    run.refuse(&json!(2));
    run.refuse(&json!(3));
    assert!(run.refused(&json!(4)));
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
fn many_other_schemes_cannot_push_out_what_labby_acts_on() {
    let mut schemes: Map<String, Value> = (0..40).map(|n| (format!("a{n}"), json!(1))).collect();
    schemes.insert(UNDO_SCHEME.into(), json!({"undo": "impossible"}));
    let meta = json!({"key": {"schemes": schemes}});
    let read: Vec<_> = envelope_schemes(meta.as_object().unwrap(), "key").collect();
    assert_eq!(read.len(), MAX_SCHEMES);
    assert_eq!(read[0].0, UNDO_SCHEME);
}
