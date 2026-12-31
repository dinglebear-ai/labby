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
