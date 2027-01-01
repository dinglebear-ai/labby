//! Runs normalized scripts in QuickJS: every script must make its calls and
//! hand back its answer, whatever its layout.
#![allow(clippy::panic)]

use serde_json::{Value, json};

/// The `write(...)` calls a script made and the answer it returned.
fn run(code: &str) -> (Vec<Value>, Value) {
    let runtime = crate::js::Runtime::new(crate::js::Config::default()).unwrap();
    let script = format!(
        "globalThis.calls = [];
        globalThis.write = async (text) => {{ calls.push(text); return {{ id: calls.length }}; }};
        globalThis.outcome = {{}};
        {codec}
        (async () => {{\n{invoker}}})().then(
            (value) => {{
                if (typeof value === 'function') outcome.error = 'the answer is a function';
                else outcome.result = value;
            }},
            (error) => {{ outcome.error = String(error); }}
        );",
        codec = crate::wrapper::CODE_MODE_VALUE_CODEC_JS,
        invoker = crate::wrapper::code_mode_main_invoker(&super::normalize_user_code(code)),
    );
    runtime
        .run(|cx| cx.eval::<(), _>(script))
        .unwrap_or_else(|failure| panic!("does not parse: {}\n{code}", failure.message));
    runtime.resolve_pending_jobs().unwrap();
    let outcome: String = runtime
        .run(|cx| cx.eval("JSON.stringify([calls, outcome])"))
        .unwrap();
    let outcome: Value = serde_json::from_str(&outcome).unwrap();
    assert_eq!(outcome[1]["error"], Value::Null, "script failed:\n{code}");
    (
        outcome[0].as_array().unwrap().clone(),
        outcome[1]["result"].clone(),
    )
}

/// `code` must call `write("ran")` once and answer `expected`.
#[track_caller]
fn assert_runs(code: &str, expected: Value) {
    assert_eq!(run(code), (vec![json!("ran")], expected), "{code}");
}

/// `code` must answer `expected`; it makes no calls.
#[track_caller]
fn assert_answers(code: &str, expected: Value) {
    assert_eq!(run(code), (vec![], expected), "{code}");
}

#[test]
fn a_function_with_a_brace_or_quote_in_a_regex_runs() {
    for (regex, answer) in [
        ("/}/g", "a-b'c`d"),
        ("/'/g", "a}b-c`d"),
        ("/`/g", "a}b'c-d"),
        ("/[/}]/g", "a-b'c`d"),
    ] {
        assert_runs(
            &format!(
                "async function main() {{\n  await write('ran');\n  return \"a}}b'c`d\".replace({regex}, '-');\n}}"
            ),
            json!(answer),
        );
    }
}

#[test]
fn a_function_with_a_default_object_parameter_runs() {
    assert_runs(
        "async function main({ text = 'ran' } = {}) {\n  await write(text);\n  return 'done';\n}",
        json!("done"),
    );
}

#[test]
fn comments_around_a_function_do_not_stop_it() {
    for function in [
        "async () => {\n  await write('ran');\n  return 'done';\n}",
        "async function main() {\n  await write('ran');\n  return 'done';\n}",
        "export default async () => {\n  await write('ran');\n  return 'done';\n}",
        "export default async function () {\n  await write('ran');\n  return 'done';\n}",
    ] {
        assert_runs(&format!("// add a note\n{function}"), json!("done"));
        assert_runs(
            &format!("/* one */\n// it's two\n{function}"),
            json!("done"),
        );
        assert_runs(
            &format!("/*//////\n  HELPERS\n//////*/\n{function}\n/*/ end /*/"),
            json!("done"),
        );
        assert_runs(&format!("{function}; // that's all"), json!("done"));
        assert_runs(&format!("{function}\n/* }} */\n// end"), json!("done"));
    }
}

#[test]
fn an_entry_function_after_other_declarations_runs() {
    for code in [
        "const text = 'ran';\nasync function main() {\n  await write(text);\n  return 'done';\n}",
        "async function main() {\n  await write(text());\n  return 'done';\n}\nfunction text() { return 'ran'; }",
        "function text() { return 'ran'; }\nasync function save() {\n  await write(text());\n  return 'done';\n}",
        "const text = 'ran';\nconst main = async () => {\n  await write(text);\n  return 'done';\n};",
        "const text = 'ran';\nasync () => {\n  await write(text);\n  return 'done';\n}",
        "const text = 'ran';\nasync function () {\n  await write(text);\n  return 'done';\n}",
        "export default async function main() {\n  await write(text());\n  return 'done';\n}\nfunction text() { return 'ran'; }",
        "export default async function () {\n  await write(text);\n  return 'done';\n}\nexport const text = 'ran';",
        "export default async () => {\n  await write(text());\n  return 'done';\n};\nfunction text() { return 'ran'; }",
    ] {
        assert_runs(code, json!("done"));
    }
}

#[test]
fn an_entry_function_the_script_calls_itself_runs_once() {
    for code in [
        "async function main() {\n  await write('ran');\n  return 'done';\n}\nawait main();",
        "async function main() {\n  await write('ran');\n  return 'done';\n}\nmain()",
        "return await main();\nasync function main() {\n  await write('ran');\n  return 'done';\n}",
        "await main();\nasync function main() {\n  await write('ran');\n  return 'done';\n}",
        "const main = async () => {\n  await write('ran');\n  return 'done';\n}\nmain()",
        "const main = async () => { await write('ran'); return 'done'; }, answer = await main();\nanswer",
        "export default async function main() {\n  await write('ran');\n  return 'done';\n}\nmain()",
    ] {
        assert_runs(code, json!("done"));
    }
}

#[test]
fn the_last_line_is_the_answer_without_semicolons() {
    for code in [
        "const note = await write('ran')\nnote",
        "const note = await write('ran') // save it\nnote // the answer",
        "const note = await write('ran')\n\n/* the answer */\nnote;",
        "let note\nif (true) {\n  note = await write('ran');\n}\nnote",
        "let note\nfor (const text of ['ran']) { note = await write(text) }\n({ ...note })",
        "let note\ntry { note = await write('ran') } catch (error) { note = null }\nnote",
        "let note\ndo { note = await write('ran') } while (!note)\nnote",
        "const save = async () => {\n  return await write('ran')\n}\nawait save()",
        "const notes = []\nfor (const text of ['ran'])\n  notes.push(await write(text))\nnotes[0]",
        "await write('ran')",
    ] {
        assert_runs(code, json!({"id": 1}));
    }
}

#[test]
fn a_line_that_continues_the_one_before_is_not_split_off() {
    for (code, expected) in [
        (
            "const a = [3, 1, 2]\na\n  .sort()\n  .join('')",
            json!("123"),
        ),
        ("const a = 4\nconst b = a\n  / 2\nb", json!(2)),
        ("const a = 1\na ?\n  'yes'\n  : 'no'", json!("yes")),
        ("const a = 1; if (a) 'x'; else 'y'", Value::Null),
        ("let a = 1\nif (a)\n  a = 2\nelse\n  a = 3\na", json!(2)),
        ("let a = 1\nwhile (a < 5)\n  a++\na", json!(5)),
        (
            "const a = {\n  b: 1,\n  c: 2\n}\na",
            json!({"b": 1, "c": 2}),
        ),
    ] {
        assert_answers(code, expected);
    }
    // An `if` whose body stands on the next line guards that line.
    assert_answers("if (false)\n  write('no')", Value::Null);
    assert_answers("const no = false\nif (no)\n  write('no')", Value::Null);
}

#[test]
fn a_last_block_is_not_read_as_an_object() {
    assert_runs(
        "if (true) {\n  const x = 1;\n}\n{\n  const text = 'ran';\n  await write(text);\n}",
        Value::Null,
    );
    assert_answers("{ a: 1, b: [2] }", json!({"a": 1, "b": [2]}));
}

#[test]
fn one_line_scripts_are_not_cut_at_slashes_or_templates() {
    for (code, expected) in [
        (
            r"async () => 'https://a.b'.replace(/^https?:\/\//, '')",
            json!("a.b"),
        ),
        (r"'https://a.b'.replace(/^https?:\/\//, '')", json!("a.b")),
        (
            "async () => `${[1, 2].map(i => `https://x/${i}`).join(',')}`",
            json!("https://x/1,https://x/2"),
        ),
        (
            "const f = (o) => `${Object.keys(o).map(k => `${k}: {${o[k]}}`).join(';')}`; f({ a: 1 })",
            json!("a: {1}"),
        ),
    ] {
        assert_answers(code, expected);
    }
}

#[test]
fn a_slash_is_told_apart_as_regex_or_division() {
    for (code, expected) in [
        ("const a = 8, g = 2; const b = a / 2 / g; b", json!(2)),
        (
            "const a = [8]; const b = (a[0]) / 2; \"'\"; b / a[0] / 1",
            json!(0.5),
        ),
        ("let i = 8; const b = i++ / 2; '}'.length + b / 1", json!(5)),
        ("const x = `${8}`; const y = `${x}` / 2; y", json!(4)),
        (
            "const o = { a: 8 }; const b = { a: 8 }.a / 2; b / o.a",
            json!(0.5),
        ),
        (
            "const o = { return: 8 }; const b = o.return / 2; b; '/'",
            json!("/"),
        ),
        (
            "const a = 'x;y'; if (a) /;/.test(a); a.split(/;/)",
            json!(["x", "y"]),
        ),
        (
            "function f() { return /[;}']/.test(';') }\nf()",
            json!(true),
        ),
        ("const f = (s) => /}/.test(s); f('}')", json!(true)),
        ("{ const a = 1; }\n/'/.test(\"'\")", json!(true)),
        (
            "class A { f() { return /}/.test('}'); } }\nnew A().f()",
            json!(true),
        ),
        ("const a = typeof /'/; a", json!("object")),
    ] {
        assert_answers(code, expected);
    }
}

#[test]
fn a_source_at_the_size_limit_made_of_export_default_is_normalized() {
    for part in ["; export default ", "export default "] {
        let code = part.repeat(crate::config::MAX_SOURCE_BYTES / part.len());
        // One call for each repetition would not fit on this stack.
        let normalized = std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || super::normalize_user_code(&code))
            .unwrap()
            .join()
            .expect("normalized");
        assert!(normalized.starts_with("async () =>"), "{part}");
    }
}

#[test]
fn a_script_that_ends_with_an_answer_does_not_run_an_unused_entry_function() {
    for main in [
        "const main = async () => { await write('main'); return 'main'; };",
        "async function main() { await write('main'); return 'main'; }",
    ] {
        assert_runs(
            &format!("{main}\nawait write('ran');\n'done'"),
            json!("done"),
        );
    }
}

#[test]
fn a_function_name_with_a_combining_mark_is_kept_whole() {
    assert_runs(
        "async function cafe\u{301}() { await write('ran'); return 'done'; }",
        json!("done"),
    );
}

#[test]
fn a_string_that_goes_on_after_a_windows_line_end_is_one_string() {
    assert_runs(
        "await write('ran');\r\nconst text = 'do\\\r\nne';\r\ntext",
        json!("done"),
    );
}

#[test]
fn a_comment_ends_at_every_line_end_of_the_language() {
    for end in ["\n", "\r", "\r\n", "\u{2028}", "\u{2029}"] {
        assert_runs(
            &format!("const text = 'done'; // why{end}await write('ran');{end}text"),
            json!("done"),
        );
    }
}

#[test]
fn an_entry_function_that_names_itself_all_over_a_large_source_is_read_once() {
    let part = "main;";
    let body = part.repeat((crate::config::MAX_SOURCE_BYTES - 100) / part.len());
    let started = std::time::Instant::now();
    let normalized = super::normalize_user_code(&format!("async function main() {{ {body} }}"));
    assert!(normalized.contains("return main();"));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}
