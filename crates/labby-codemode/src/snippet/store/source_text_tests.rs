//! What a snippet's author wrote is what gets stored, listed and run.

use super::*;

fn add(body: &str) -> (tempfile::TempDir, SnippetInfo) {
    let home = tempfile::tempdir().unwrap();
    let info = create_user_snippet(home.path(), "report", body, None, false).unwrap();
    (home, info)
}

fn with_header(header: &str) -> String {
    format!("---\nname: report\n{header}\n---\n```js\nasync () => 1\n```\n")
}

#[test]
fn a_header_may_fold_its_description_and_list_its_tags() {
    for (header, description) in [
        (
            "description: >-\n  Sends the weekly report\n  to the team\ntags:\n  - report\n  - \"weekly\"",
            "Sends the weekly report to the team",
        ),
        (
            "description: >\n    Sends the report\n\n    Asks: nobody\ntags:\n- report\n- weekly",
            "Sends the report\nAsks: nobody",
        ),
        (
            "description: |\n  Sends the report:\n    - weekly\ntags: # both\n  - report # one\n\n  - weekly",
            "Sends the report:\n  - weekly",
        ),
        (
            "description: Sends the weekly report\n  to the team\ntags: [report, weekly]",
            "Sends the weekly report to the team",
        ),
    ] {
        let (_home, info) = add(&with_header(header));
        assert_eq!(info.description.as_deref(), Some(description), "{header}");
        assert_eq!(info.tags, ["report", "weekly"], "{header}");
    }
}

#[test]
fn a_header_that_cannot_be_read_is_refused() {
    for header in [
        "description: x\ntags:\n  - report\n  weekly",
        "description: x\ntags: report",
        "description: >-\ntags: []",
        "description: x\n- report",
    ] {
        assert!(frontmatter(&with_header(header)).is_err(), "{header}");
    }
}

const FENCE_SCRIPTS: [&str; 4] = [
    r#"async () => ["```json", "{}", "```"].join("\n")"#,
    "async () => {\n  /* Returns\n```json\n{}\n```\n*/\n  return {};\n}",
    "async () => {\n  /*\n```js\n1\n```\n````\n*/\n  return 1;\n}",
    "async () => 1 // as in ```js",
];

#[test]
fn a_script_with_three_backticks_is_saved_whole() {
    for script in FENCE_SCRIPTS {
        let (home, _) = add(script);
        let stored = resolve_snippet(home.path(), home.path(), "report").unwrap();
        assert_eq!(code_for_snippet(&stored).unwrap(), script);
        // Reading a bare source in place finds the same script.
        validate_snippet_body("report", script).unwrap();
        for format in [
            SnippetSourceFormat::Markdown,
            SnippetSourceFormat::JavaScript,
        ] {
            let inline = resolve_inline_snippet("report", script, format).unwrap();
            assert_eq!(code_for_snippet(&inline).unwrap(), script);
        }
    }
}

#[test]
fn a_markdown_snippet_may_hold_other_blocks_and_longer_fences() {
    let body =
        "Runs async () => work.\n\n```sh\nls\n```\n\n````js\nasync () => 1 /*\n```\n*/\n````\n";
    assert_eq!(
        extract_javascript_block(body).unwrap(),
        "async () => 1 /*\n```\n*/"
    );
    validate_snippet_body("report", body).unwrap();
}
