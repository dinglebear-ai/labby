//! `--param` values arrive with the types that the snippet declares.
#![cfg(feature = "gateway")]

use std::path::Path;
use std::process::{Command, Output, Stdio};

const SNIPPET: &str = "---
name: typed
description: Returns its input
inputs:
  ticket:
    type: string
  count:
    type: integer
  ratio:
    type: number
  deep:
    type: boolean
  hosts:
    type: array
  options:
    type: object
  extra:
    type: json
---
```js
async (input) => input
```
";

/// Test the snippet offline: `expect` holds what it must have been given.
fn test_snippet(home: &Path, params: &[&str], expect: &serde_json::Value) -> Output {
    let snippets = home.join(".labby/snippets");
    std::fs::create_dir_all(&snippets).unwrap();
    std::fs::write(snippets.join("typed.md"), SNIPPET).unwrap();
    let fixture = home.join("fixture.json");
    std::fs::write(
        &fixture,
        serde_json::json!({ "expect": expect }).to_string(),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_labby"));
    command
        .args(["--json", "snippet", "test", "typed", "--fixture"])
        .arg(&fixture)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("LABBY_HOME", home.join(".labby"))
        .stdin(Stdio::null())
        .current_dir(home);
    for param in params {
        command.args(["--param", param]);
    }
    command.output().unwrap()
}

#[test]
fn a_param_takes_the_type_that_the_snippet_declares() {
    let home = tempfile::tempdir().unwrap();
    for (param, pointer, value) in [
        ("ticket=4711", "/ticket", serde_json::json!("4711")),
        ("ticket=TRUE", "/ticket", serde_json::json!("TRUE")),
        ("ticket=\"a\"", "/ticket", serde_json::json!("\"a\"")),
        ("ticket=ABC-12", "/ticket", serde_json::json!("ABC-12")),
        ("count=7", "/count", serde_json::json!(7)),
        ("ratio=1.50", "/ratio", serde_json::json!(1.5)),
        ("deep=True", "/deep", serde_json::json!(true)),
        (
            "hosts=[\"nas\",\"pi\"]",
            "/hosts",
            serde_json::json!(["nas", "pi"]),
        ),
        (
            "options={\"deep\":true}",
            "/options",
            serde_json::json!({"deep": true}),
        ),
        ("extra=[1]", "/extra", serde_json::json!([1])),
        ("extra=plain", "/extra", serde_json::json!("plain")),
    ] {
        let output = test_snippet(
            home.path(),
            &[param],
            &serde_json::json!({ pointer: value }),
        );
        assert!(
            output.status.success(),
            "--param {param}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn a_param_of_the_wrong_type_is_still_refused() {
    let home = tempfile::tempdir().unwrap();
    for param in ["hosts=nas,pi", "count=many", "deep=\"true\"", "other=1"] {
        let output = test_snippet(home.path(), &[param], &serde_json::json!({}));
        assert!(!output.status.success(), "--param {param} was accepted");
    }
}
