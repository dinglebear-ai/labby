#![allow(clippy::panic)]
use super::*;

#[test]
fn generated_wrapper_uses_the_shared_composed_snippet_budget() {
    let wrapped = wrap_code_mode("async () => ({ ok: true })", "");
    assert!(wrapped.contains(&format!(
        "globalThis.__labSnippetMaxBytes = {MAX_SNIPPET_RESOLVED_BYTES_PER_RUN};"
    )));
}

#[test]
fn loose_nested_artifact_error_handling_is_valid_in_quickjs() {
    let source = r#"
        const outcomes = [];
        for (const path of ["first", "second"]) {
          try {
            await writeArtifact(path, "payload");
            outcomes.push("published");
          } catch (error) {
            outcomes.push(JSON.parse(error.message).kind);
          }
        }
        return outcomes;
    "#;
    let runtime = js::Runtime::new(js::Config::default()).expect("QuickJS runtime");
    let normalized = crate::normalize_user_code(source);
    runtime.context().with(|cx| {
        cx.eval::<(), _>("globalThis.__testArtifactSeq = 0; globalThis.__labEmitArtifactWrite = () => globalThis.__testArtifactSeq++;")
            .expect("fixture emitter");
        let wrapped = wrap_code_mode(&normalized, "");
        cx.eval::<(), _>(wrapped).map_err(|error| {
            format!("{}\n{normalized}", runtime.failure(&cx, error).message)
        }).expect("normalized fixture must parse");
    });
    runtime.resolve_pending_jobs().expect("first request");
    for seq in 0..2 {
        assert!(matches!(
            js_main_promise_state(&runtime).expect("pending state"),
            JsMainPromiseState::Pending
        ));
        js_settle_tool_promise(
            &runtime,
            &CodeModeRunnerInput::ToolError {
                seq,
                error: Box::new(CodeModeCallError::new(
                    "invalid_param",
                    "reserved metadata path",
                )),
            },
        )
        .expect("artifact rejection remains catchable");
    }
    let result = match js_main_promise_state(&runtime).expect("settled state") {
        JsMainPromiseState::Resolved(result) => result,
        _ => None,
    };
    assert_eq!(
        result,
        Some(serde_json::json!(["invalid_param", "invalid_param"]))
    );
}

#[test]
fn full_result_helper_exposes_both_success_channels_in_quickjs() {
    let runtime = js::Runtime::new(js::Config::default()).expect("QuickJS runtime");
    let proxy = crate::preamble::generate_discovery_js(&[], 0.5, &[]).unwrap();
    runtime.context().with(|cx| {
        cx.eval::<(), _>("globalThis.__labEmitToolCall = (id, params, full) => { globalThis.requestFull = full; return 0; };").unwrap();
        cx.eval::<(), _>(wrap_code_mode(
            "async () => { const r = await codemode.callToolResult('demo::lookup', {}); return { data:r.structuredContent.rows, notice:r.content[1].text }; }",
            &proxy,
        )).unwrap();
    });
    runtime.resolve_pending_jobs().unwrap();
    assert!(
        matches!(
            js_main_promise_state(&runtime).unwrap(),
            JsMainPromiseState::Pending
        ),
        "full-result call must reach the bridge"
    );
    let full: bool = runtime
        .context()
        .with(|cx| cx.globals().get("requestFull"))
        .unwrap();
    assert!(full);
    js_settle_tool_promise(&runtime, &CodeModeRunnerInput::ToolResult {
        seq:0,
        result: serde_json::json!({"structuredContent":{"rows":[1]},"content":[{"type":"text","text":"{\"rows\":[1]}"},{"type":"text","text":"Independent advisory"}]}),
    }).unwrap();
    let result = match js_main_promise_state(&runtime).unwrap() {
        JsMainPromiseState::Resolved(result) => result,
        _ => None,
    };
    assert_eq!(
        result,
        Some(serde_json::json!({"data":[1],"notice":"Independent advisory"}))
    );
}

/// Evaluate `code` in the real wrapper and return its answer.
fn answer(code: &str) -> Value {
    let runtime = js::Runtime::new(js::Config::default()).expect("QuickJS runtime");
    runtime
        .run(|cx| cx.eval::<(), _>(wrap_code_mode(code, "")))
        .expect("wrapped script");
    runtime.resolve_pending_jobs().expect("settled script");
    match js_main_promise_state(&runtime).expect("settled state") {
        JsMainPromiseState::Resolved(result) => result.expect("an answer"),
        JsMainPromiseState::Rejected(message) => panic!("the script failed: {message}"),
        JsMainPromiseState::Pending => panic!("the script is still pending"),
    }
}

#[test]
fn half_an_emoji_does_not_lose_the_answer() {
    assert_eq!(
        answer(
            r"async () => ({ id: 7, preview: 'Party 🎉🎉'.slice(0, 7), ['k\ud83c']: ['\udf89', '\\ud83c'] })"
        ),
        serde_json::json!({"id": 7, "preview": "Party \u{FFFD}", "k\u{FFFD}": ["\u{FFFD}", "\\ud83c"]})
    );
}

/// Run `code` with saved snippets: each `codemode.run` resolves to the source in
/// `snippets`, in the order the script asks for them.
fn answer_with_snippets(code: &str, snippets: &[(&str, &str)]) -> Value {
    let runtime = js::Runtime::new(js::Config::default()).expect("QuickJS runtime");
    let proxy = crate::preamble::generate_discovery_js(&[], 0.5, &[]).unwrap();
    runtime
        .run(|cx| {
            cx.eval::<(), _>(
                "globalThis.asked = [];
                globalThis.seq = 0;
                globalThis.ticks = [];
                globalThis.tick = () => new Promise((resolve) => ticks.push(resolve));
                globalThis.__labEmitSnippetResolve = (name, input) => {
                  asked.push({ seq, name, input });
                  return seq++;
                };",
            )?;
            cx.eval::<(), _>(wrap_code_mode(code, &proxy))
        })
        .expect("wrapped script");
    for _ in 0..200 {
        runtime.resolve_pending_jobs().expect("queued work");
        let asked: String = runtime
            .run(|cx| cx.eval("JSON.stringify(asked.splice(0))"))
            .expect("asked snippets");
        let asked: Vec<Value> = serde_json::from_str(&asked).expect("asked snippets");
        if asked.is_empty() {
            match js_main_promise_state(&runtime).expect("state") {
                JsMainPromiseState::Resolved(result) => return result.expect("an answer"),
                JsMainPromiseState::Rejected(message) => panic!("the script failed: {message}"),
                JsMainPromiseState::Pending => runtime
                    .run(|cx| cx.eval::<(), _>("ticks.splice(0).forEach((resolve) => resolve());"))
                    .expect("tick"),
            }
            continue;
        }
        for request in asked {
            let name = request["name"].as_str().expect("snippet name");
            let (_, source) = snippets
                .iter()
                .find(|(known, _)| *known == name)
                .expect("a known snippet");
            js_settle_tool_promise(
                &runtime,
                &CodeModeRunnerInput::SnippetResolved {
                    seq: request["seq"].as_u64().expect("seq"),
                    code: (*source).to_string(),
                    input: request["input"].clone(),
                },
            )
            .expect("settled snippet");
        }
    }
    panic!("the script never finished");
}

const ECHO: (&str, &str) = (
    "echo",
    "async ({ text }) => { await tick(); return 'echo ' + text; }",
);
const USES_ECHO: (&str, &str) = (
    "uses-echo",
    "async ({ text }) => { await tick(); return 'outer ' + await codemode.run('echo', { text }); }",
);

#[test]
fn snippets_side_by_side_are_not_taken_as_nested() {
    assert_eq!(
        answer_with_snippets(
            "async () => {
              const items = ['a', 'b', 'c', 'd'], out = [];
              const worker = async () => {
                while (items.length) out.push(await codemode.run('echo', { text: items.shift() }));
              };
              await Promise.all([worker(), worker()]);
              return out;
            }",
            &[ECHO],
        ),
        serde_json::json!(["echo a", "echo b", "echo c", "echo d"])
    );
    assert_eq!(
        answer_with_snippets(
            "async () => {
              const many = Array.from({ length: 9 }, (_, i) => codemode.run('echo', { text: i }));
              await tick();
              const late = await codemode.run('uses-echo', { text: 'late' });
              return [(await Promise.all(many)).length, late];
            }",
            &[ECHO, USES_ECHO],
        ),
        serde_json::json!([9, "outer echo late"])
    );
}

#[test]
fn snippets_that_nest_too_deep_or_call_themselves_are_still_refused() {
    let caught = "async () => { try { await codemode.run('a', {}); } catch (e) { return JSON.parse(e.message).kind; } }";
    assert_eq!(
        answer_with_snippets(
            caught,
            &[
                (
                    "a",
                    "async () => { await tick(); return codemode.run('b', {}); }"
                ),
                (
                    "b",
                    "async () => { await tick(); return codemode.run('a', {}); }"
                ),
            ],
        ),
        "snippet_recursion_limit"
    );
    let chain: Vec<(String, String)> = ('a'..='j')
        .map(|name| {
            let next = char::from(name as u8 + 1);
            (
                name.to_string(),
                format!("async () => {{ await tick(); return codemode.run('{next}', {{}}); }}"),
            )
        })
        .collect();
    let chain: Vec<(&str, &str)> = chain
        .iter()
        .map(|(name, code)| (name.as_str(), code.as_str()))
        .collect();
    assert_eq!(
        answer_with_snippets(caught, &chain),
        "snippet_depth_exceeded"
    );
}

#[test]
fn a_snippet_that_ends_in_a_comment_runs() {
    assert_eq!(
        answer_with_snippets(
            "async () => await codemode.run('noted', {})",
            &[(
                "noted",
                "async () => { return { ok: true }; } // returns { ok }"
            )],
        ),
        serde_json::json!({"ok": true})
    );
}
