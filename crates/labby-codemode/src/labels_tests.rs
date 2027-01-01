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
        json!({"regulatory": ["gdpr", "hipaa"]})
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
