//! What Labby sends, against the schemas and examples of the specification. The
//! files in `labels/` are copies from
//! modelcontextprotocol/experimental-ext-tool-annotations (Apache-2.0) at the
//! commit pinned in `labby_runtime::mcp_extensions`. That repository has no
//! suite that runs against a server, so the cases follow its
//! `tests/data-labels.test.mjs` and `tests/primitive-annotations.test.mjs`.

use labby_codemode::labels::{LabelSource, RunLabels, is_scheme_id};
use labby_gateway::labels::run_meta;
use rmcp::model::ContentBlock;

use super::*;

const DATA_LABELS: &str = include_str!("labels/data-labels.schema.json");
const PRIMITIVE_ANNOTATIONS: &str = include_str!("labels/primitive-annotations.schema.json");
const TOOL_EFFECT: &str = include_str!("labels/webmcp-tool-annotations.schema.json");
const MULTI_SCHEME: &str = include_str!("labels/result-multi-scheme.json");
const BLOCK_LEVEL: &str = include_str!("labels/result-block-level.json");
const PURVIEW: &str = include_str!("labels/result-purview-labels.json");
const TOOL: &str = include_str!("labels/tool-definition.json");

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// What is wrong with VALUE as the DEFINITION of SCHEMA, or as SCHEMA itself.
fn errors(schema: &str, definition: &str, value: &Value) -> Vec<String> {
    let mut schema = parse(schema);
    if !definition.is_empty() {
        schema["$ref"] = json!(format!("#/$defs/{definition}"));
    }
    jsonschema::validator_for(&schema)
        .unwrap()
        .iter_errors(value)
        .map(|error| error.to_string())
        .collect()
}

#[track_caller]
fn assert_valid(schema: &str, definition: &str, value: &Value) {
    let errors = errors(schema, definition, value);
    assert!(errors.is_empty(), "{errors:?}\n{value:#}");
}

/// The answer of a run that got ANSWER from a connected server.
fn run_answer(answer: &Value) -> Value {
    let run = RunLabels::default();
    let source = LabelSource::Server("mail".to_owned());
    run.note_result("mail::read", answer, &source);
    let mut result = CallToolResult::success(vec![ContentBlock::text("done")]);
    label_run(&mut result, run_meta(&run), 24_576);
    serde_json::to_value(result).unwrap()
}

/// Labels of SCHEME on the run's list, in the order they were met.
fn listed_values(answer: &Value, scheme: &str) -> Vec<Value> {
    answer["_meta"][LABELS_KEY]["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|label| label["scheme"] == scheme)
        .map(|label| label["value"].clone())
        .collect()
}

#[test]
fn what_labby_announces_and_sends_fits_the_schemas() {
    let _on = Labels::on(&["mail::*"], &["mail::*"]);
    let extensions = capabilities()
        .into_iter()
        .map(|(key, settings)| (key.to_owned(), Value::Object(settings)))
        .collect::<Map<_, _>>();
    let announced = json!({ "extensions": extensions });
    assert_valid(DATA_LABELS, "Capabilities", &announced);
    assert_valid(PRIMITIVE_ANNOTATIONS, "Capabilities", &announced);

    let registry = PermanentToolRegistry::new();
    for tool in [
        registry.gateway_status_tool(),
        registry.mcp_app_tool(false, true),
        registry.code_mode_descriptor(&[]),
    ] {
        let tool = serde_json::to_value(tool).unwrap();
        assert_valid(PRIMITIVE_ANNOTATIONS, "Definition", &tool);
        let schemes = &tool["_meta"][PRIMITIVE_ANNOTATIONS_KEY]["schemes"];
        for (scheme, value) in schemes.as_object().unwrap() {
            assert!(
                announced["extensions"][PRIMITIVE_ANNOTATIONS_KEY]["schemes"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(scheme))
            );
            assert_valid(TOOL_EFFECT, "", value);
        }
    }

    let mut own = CallToolResult::success(Vec::new());
    label_own_answer("stash", "stash.list", &mut own.meta);
    let answers = [MULTI_SCHEME, BLOCK_LEVEL, PURVIEW].map(|example| run_answer(&parse(example)));
    for answer in answers
        .into_iter()
        .chain([serde_json::to_value(own).unwrap()])
    {
        assert_valid(DATA_LABELS, "Result", &answer);
        let schemes = answer["_meta"][DATA_LABELS_KEY]["schemes"]
            .as_object()
            .unwrap();
        assert!(!schemes.is_empty());
        for scheme in schemes.keys() {
            assert!(
                announced["extensions"][DATA_LABELS_KEY]["schemes"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(scheme)),
                "{scheme} is written but not announced"
            );
        }
    }
}

#[test]
fn the_schemas_refuse_malformed_envelopes_and_labby_agrees_on_scheme_ids() {
    for (schema, definition, value) in [
        (DATA_LABELS, "Labels", json!({})),
        (
            DATA_LABELS,
            "Capability",
            json!({"schemes": ["a.v1", "a.v1"]}),
        ),
        (
            PRIMITIVE_ANNOTATIONS,
            "Definition",
            json!({"_meta": { PRIMITIVE_ANNOTATIONS_KEY: {"schemes": []}}}),
        ),
        (TOOL_EFFECT, "", json!({"effectHint": "destructive"})),
    ] {
        assert!(!errors(schema, definition, &value).is_empty(), "{value}");
    }
    for id in [
        "basic.v1",
        "com.example/a_b-c.v1",
        "9x",
        "bad id",
        "",
        ".v1",
        "é",
    ] {
        let labels = json!({"schemes": { id: {} }});
        assert_eq!(
            errors(DATA_LABELS, "Labels", &labels).is_empty(),
            is_scheme_id(id),
            "{id:?}"
        );
    }
}

#[test]
fn a_connected_servers_tool_keeps_every_label_of_the_example() {
    let example = parse(TOOL);
    let tool = || serde_json::from_value::<Tool>(example.clone()).unwrap();
    let _on = Labels::on(&[], &[]);
    let registry = crate::registry::ToolRegistry::new();
    let listed =
        serde_json::to_value(proxy_upstream_descriptor(&registry, "travel", tool())).unwrap();
    assert_valid(PRIMITIVE_ANNOTATIONS, "Definition", &listed);
    for key in [PRIMITIVE_ANNOTATIONS_KEY, "com.example/catalog-id"] {
        assert_eq!(listed["_meta"][key], example["_meta"][key]);
    }
    assert_eq!(listed["annotations"], example["annotations"]);
}

#[test]
fn labels_change_nothing_that_an_app_without_support_reads() {
    let _on = Labels::on(&[], &[]);
    let mut labelled = run_answer(&parse(MULTI_SCHEME));
    labelled.as_object_mut().unwrap().remove("_meta");
    let plain = CallToolResult::success(vec![ContentBlock::text("done")]);
    assert_eq!(labelled, serde_json::to_value(plain).unwrap());
}

#[test]
fn a_run_takes_up_every_scheme_of_a_result_whatever_its_value() {
    let _on = Labels::on(&[], &[]);
    let example = parse(MULTI_SCHEME);
    let answer = run_answer(&example);
    let schemes = &example["_meta"][DATA_LABELS_KEY]["schemes"];
    for (scheme, value) in schemes.as_object().unwrap() {
        assert_eq!(listed_values(&answer, scheme), [value.clone()]);
    }
    assert_eq!(
        answer["_meta"][DATA_LABELS_KEY]["schemes"],
        json!({
            "basic.v1": {"sensitive": true},
            "ifc.fides.v1": {"integrity": "trusted", "confidentiality": "private"},
            "data-class.v1": {"class": "confidential", "regulatory": ["hipaa"]},
        })
    );

    for value in [
        json!(true),
        json!(3),
        json!("x"),
        json!(null),
        json!([1, 2]),
    ] {
        let answer = run_answer(&json!({"content": [], "_meta": {
            DATA_LABELS_KEY: {"schemes": {"com.example.v1": value}},
        }}));
        assert_eq!(listed_values(&answer, "com.example.v1"), [value]);
        assert_eq!(
            answer["_meta"].get(DATA_LABELS_KEY),
            None,
            "an unknown scheme is listed, not combined"
        );
    }
}

#[test]
fn labels_on_single_blocks_are_read_on_their_own() {
    let _on = Labels::on(&[], &[]);
    let answer = run_answer(&parse(BLOCK_LEVEL));
    assert_eq!(
        listed_values(&answer, "basic.v1"),
        [json!({"sensitive": true, "untrusted": true})]
    );
    assert_eq!(
        listed_values(&answer, "ifc.fides.v1"),
        [json!({"integrity": "untrusted", "confidentiality": "public"})]
    );
    assert_eq!(
        answer["_meta"][DATA_LABELS_KEY]["schemes"]["ifc.fides.v1"]["confidentiality"], "private",
        "the block without this label may be anything"
    );

    let example = parse(PURVIEW);
    let blocks = example["content"].as_array().unwrap();
    let wanted = |scheme: &str| {
        blocks
            .iter()
            .filter_map(|block| {
                block["_meta"][DATA_LABELS_KEY]["schemes"]
                    .get(scheme)
                    .cloned()
            })
            .collect::<Vec<_>>()
    };
    let answer = run_answer(&example);
    for (scheme, count) in [("label.purview.v1", 3), ("ifc.fides.v1", 2)] {
        assert_eq!(wanted(scheme).len(), count);
        assert_eq!(listed_values(&answer, scheme), wanted(scheme));
    }
}
