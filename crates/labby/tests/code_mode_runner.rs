#![allow(
    clippy::bool_assert_comparison,
    clippy::err_expect,
    clippy::field_reassign_with_default,
    clippy::float_cmp,
    clippy::len_zero,
    clippy::manual_string_new,
    clippy::needless_raw_string_hashes,
    clippy::single_char_pattern,
    clippy::unnested_or_patterns
)]
#![cfg(feature = "gateway")]
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// Next protocol frame, skipping `idle` frames: the runner reports each time
/// it blocks for a reply, which these wire tests do not assert on.
fn read_protocol_line(reader: &mut BufReader<impl Read>) -> Value {
    loop {
        let frame = read_raw_frame(reader);
        if frame["type"] != "idle" {
            return frame;
        }
    }
}

fn read_raw_frame(reader: &mut BufReader<impl Read>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).expect("read runner output");
    assert!(!line.is_empty(), "runner closed stdout");
    serde_json::from_str(&line).expect("runner output must be JSON")
}

fn assert_done_undefined(done: &Value) {
    assert_eq!(done["result"]["state"], json!("undefined"));
    assert!(
        done["result"].get("value").is_none(),
        "undefined results must not carry a value: {}",
        done["result"]
    );
}

fn done_json_result(done: &Value) -> &Value {
    assert_eq!(
        done["result"]["state"],
        json!("json"),
        "done.result must carry a JSON value: {}",
        done["result"]
    );
    &done["result"]["value"]
}

#[test]
fn code_mode_runner_evaluates_js_in_a_minimal_host_environment() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stderr = child.stderr.take().expect("runner stderr");
    let mut stdout = BufReader::new(stdout);
    let code = r#"async () => {
        if (typeof process !== "undefined" || typeof require !== "undefined" ||
            typeof fetch !== "undefined" || typeof Deno !== "undefined" ||
            typeof Bun !== "undefined" || typeof XMLHttpRequest !== "undefined" ||
            typeof connect !== "undefined") {
          throw new Error("ambient host API exposed");
        }
        let dynamicImportWorked = false;
        try {
          await Function("return import('fs')")();
          dynamicImportWorked = true;
        } catch (_e) {}
        if (dynamicImportWorked) {
          throw new Error("dynamic import exposed host modules");
        }
        console.log("runner console check");
        const first = await callTool("lab::gateway.first", {"x": 1});
        if (first.ok) {
          await callTool("lab::gateway.second", {"from": first.value});
        }
        if (false) {
          await callTool("lab::gateway.never", {});
        }
    }"#;

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": code
        })
    )
    .expect("write start");

    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 0,
            "id": "lab::gateway.first",
            "params": {"x": 1}
        })
    );
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": 0,
            "result": {"ok": true, "value": 42}
        })
    )
    .expect("write first result");

    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 1,
            "id": "lab::gateway.second",
            "params": {"from": 42}
        })
    );
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": 1,
            "result": {"ok": true}
        })
    )
    .expect("write second result");

    // Done now carries result (the function return value) and logs.
    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done");
    // The test code has no explicit return.
    assert_done_undefined(&done);
    assert_eq!(done["logs"], json!(["runner console check"]));
    writeln!(
        stdin,
        "{}",
        json!({"type":"start","code":"async () => { console.error('second run'); }"})
    )
    .unwrap();
    let second = read_protocol_line(&mut stdout);
    assert_eq!(second["logs"], json!(["second run"]));
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
    let mut stderr_text = String::new();
    stderr
        .read_to_string(&mut stderr_text)
        .expect("read runner stderr");
    assert!(!stderr_text.contains("runner console check"));
}

#[test]
fn code_mode_runner_reports_idle_with_its_consumed_reply_count() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");
    let mut stdin = child.stdin.take().expect("runner stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("runner stdout"));
    let code = r#"async () => {
        await callTool("lab::gateway.first", {});
        await callTool("lab::gateway.second", {});
    }"#;
    writeln!(stdin, "{}", json!({"type": "start", "code": code})).expect("write start");

    assert_eq!(read_raw_frame(&mut stdout)["type"], "tool_call");
    // Blocked for the first reply, having consumed none.
    assert_eq!(
        read_raw_frame(&mut stdout),
        json!({"type": "idle", "replies": 0})
    );
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_result", "seq": 0, "result": {}})
    )
    .expect("first reply");
    assert_eq!(read_raw_frame(&mut stdout)["type"], "tool_call");
    assert_eq!(
        read_raw_frame(&mut stdout),
        json!({"type": "idle", "replies": 1})
    );
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_result", "seq": 1, "result": {}})
    )
    .expect("second reply");
    assert_eq!(read_raw_frame(&mut stdout)["type"], "done");
    drop(stdin);
    child.wait().expect("runner exits");
}

/// A step whose function throws sends no step result, so the next idle frame
/// names it. A frame without one keeps its old shape.
#[test]
fn code_mode_runner_names_a_failed_step_in_its_next_idle_frame() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");
    let mut stdin = child.stdin.take().expect("runner stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("runner stdout"));
    let code = r#"async () => {
        try { await codemode.step("broken", async () => { throw new Error("no"); }); } catch {}
        await callTool("lab::gateway.next", {});
    }"#;
    writeln!(
        stdin,
        "{}",
        json!({"type": "start", "code": code, "proxy": STEP_PROXY})
    )
    .expect("write start");
    assert_eq!(read_raw_frame(&mut stdout)["type"], "step_begin");
    assert_eq!(
        read_raw_frame(&mut stdout),
        json!({"type": "idle", "replies": 0})
    );
    writeln!(
        stdin,
        "{}",
        json!({"type": "step_decision", "seq": 0, "replay": Value::Null})
    )
    .expect("step decision");
    assert_eq!(read_raw_frame(&mut stdout)["type"], "tool_call");
    assert_eq!(
        read_raw_frame(&mut stdout),
        json!({"type": "idle", "replies": 1, "failed_steps": [0]})
    );
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_result", "seq": 1, "result": {}})
    )
    .expect("reply");
    assert_eq!(read_raw_frame(&mut stdout)["type"], "done");
    drop(stdin);
    child.wait().expect("runner exits");
}

#[test]
fn code_mode_runner_codemode_batch_partitions_success_and_failure() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    let proxy = r#"globalThis.codemode = globalThis.codemode || {};
var codemode = globalThis.codemode;
codemode.batch = async function(jobs) {
  if (!Array.isArray(jobs)) {
    throw new Error("codemode.batch requires an array of jobs");
  }
  var settled = await Promise.allSettled(jobs.map(function(job) {
    return typeof job === "function" ? Promise.resolve().then(job) : job;
  }));
  var ok = [];
  var failed = [];
  settled.forEach(function(result, index) {
    if (result.status === "fulfilled") {
      ok.push({ i: index, value: result.value });
    } else {
      var reason = result.reason;
      failed.push({ i: index, error: String(reason && reason.message ? reason.message : reason) });
    }
  });
  return { ok: ok, failed: failed, all_ok: failed.length === 0 };
};
"#;
    let code = r#"async () => {
        return await codemode.batch([
          () => Promise.resolve("first"),
          () => { throw new Error("boom"); },
          Promise.resolve({ third: true })
        ]);
    }"#;

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": code,
            "proxy": proxy
        })
    )
    .expect("write start");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done", "expected done, got: {done}");
    assert_eq!(
        done_json_result(&done),
        &json!({
            "ok": [
                { "i": 0, "value": "first" },
                { "i": 2, "value": { "third": true } }
            ],
            "failed": [
                { "i": 1, "error": "boom" }
            ],
            "all_ok": false
        })
    );

    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// The `search` action passes the caller's code to the runner *raw* (no
/// `normalize_user_code`). A non-function search input (e.g. `42`) must surface
/// as `server_error`, preserving the contract the old in-process
/// `evaluate_code_search` enforced. The runner's invoker requires the code to
/// evaluate to a function and throws a TypeError otherwise, which
/// `run_code_mode_runner_stdio` maps to `server_error`.
#[test]
fn code_mode_runner_rejects_non_function_search_input_as_server_error() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // Raw, un-normalized non-function code with the search-shaped catalog proxy.
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": "42",
            "proxy": "const tools = [];\n"
        })
    )
    .expect("write start");

    let error = read_protocol_line(&mut stdout);
    assert_eq!(error["type"], "error", "expected error, got: {error}");
    assert_eq!(
        error["kind"], "server_error",
        "non-function search input must surface as server_error, got: {error}"
    );

    // The runner is now long-lived (warm-pool): after emitting its error line it
    // resets and parks for the next Start. Closing stdin signals EOF so the
    // process shuts down cleanly with a success exit.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(
        status.success(),
        "runner exits cleanly once stdin closes after an error, got {status}"
    );
}

/// Malformed search JS (a syntax/parse error like `async () => {`) fails at the
/// top-level `cx.eval` before the main promise is ever created. That is a caller
/// mistake, so it must surface as `invalid_param` — matching the contract the old
/// in-process `evaluate_code_search` enforced — not `server_error`. (Contrast with
/// the non-function `42` case above, whose TypeError surfaces as a promise
/// rejection and stays `server_error`.)
#[test]
fn code_mode_runner_rejects_malformed_search_js_as_invalid_param() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // Raw, un-normalized malformed code (unterminated arrow body) with the
    // search-shaped catalog proxy.
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": "async () => {",
            "proxy": "const tools = [];\n"
        })
    )
    .expect("write start");

    let error = read_protocol_line(&mut stdout);
    assert_eq!(error["type"], "error", "expected error, got: {error}");
    assert_eq!(
        error["kind"], "invalid_param",
        "malformed search JS must surface as invalid_param, got: {error}"
    );

    // The runner is now long-lived (warm-pool): after emitting its error line it
    // resets and parks for the next Start. Closing stdin signals EOF so the
    // process shuts down cleanly with a success exit.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(
        status.success(),
        "runner exits cleanly once stdin closes after an error, got {status}"
    );
}

/// An *uncaught* structured rejection — the main promise throws an Error whose
/// message is a `{kind,message}` JSON payload — must preserve that `kind` in the
/// top-level error envelope rather than collapsing to a blanket `server_error`
/// (#2b). Contrast with the non-function `42` case, whose plain TypeError stays
/// `server_error`. (When the same structured error is *caught* inside the user
/// code, the run resolves normally — that path is covered by the fan-out tests.)
#[test]
fn code_mode_runner_preserves_kind_from_uncaught_structured_rejection() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // The main promise throws an Error carrying a structured {kind,message}.
    let code = r#"async () => {
        throw new Error(JSON.stringify({ kind: "rate_limited", message: "slow down" }));
    }"#;
    writeln!(stdin, "{}", json!({ "type": "start", "code": code })).expect("write start");

    let error = read_protocol_line(&mut stdout);
    assert_eq!(error["type"], "error", "expected error, got: {error}");
    assert_eq!(
        error["kind"], "rate_limited",
        "an uncaught structured rejection must preserve its kind, got: {error}"
    );

    // The runner is now long-lived (warm-pool): after emitting its error line it
    // resets and parks for the next Start. Closing stdin signals EOF so the
    // process shuts down cleanly with a success exit.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(
        status.success(),
        "runner exits cleanly once stdin closes after an error, got {status}"
    );
}

#[test]
fn code_mode_runner_tags_typed_array_results_as_base64() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": "async () => ({ bytes: new Uint8Array([1, 2, 255]) })"
        })
    )
    .expect("write start");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done");
    assert_eq!(
        done_json_result(&done)["bytes"],
        json!({
            "__labBinary": "base64",
            "type": "Uint8Array",
            "data": "AQL/"
        })
    );
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

#[test]
fn code_mode_runner_rejects_non_json_serializable_results() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": "async () => BigInt(1)"
        })
    )
    .expect("write start");

    let error = read_protocol_line(&mut stdout);
    assert_eq!(error["type"], "error", "expected error, got: {error}");
    assert_eq!(error["kind"], "invalid_param");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("JSON-serializable")),
        "unexpected error message: {error}"
    );

    // The runner is now long-lived (warm-pool): after emitting its error line it
    // resets and parks for the next Start. Closing stdin signals EOF so the
    // process shuts down cleanly with a success exit.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(
        status.success(),
        "runner exits cleanly once stdin closes after an error, got {status}"
    );
}

#[test]
fn code_mode_runner_preserves_binary_tool_args_and_results() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": "async () => { const bytes = await callTool('test::echo', { bytes: new Uint8Array([1, 2, 3]) }); return { isBytes: bytes instanceof Uint8Array, values: Array.from(bytes) }; }"
        })
    )
    .expect("write start");

    let call = read_protocol_line(&mut stdout);
    assert_eq!(call["type"], "tool_call");
    assert_eq!(
        call["params"]["bytes"],
        json!({
            "__labBinary": "base64",
            "type": "Uint8Array",
            "data": "AQID"
        })
    );
    let seq = call["seq"].as_u64().expect("seq");
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": seq,
            "result": {
                "__labBinary": "base64",
                "type": "Uint8Array",
                "data": "BAUG"
            }
        })
    )
    .expect("write result");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done");
    assert_eq!(
        done_json_result(&done),
        &json!({"isBytes": true, "values": [4, 5, 6]})
    );
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// The JS value codec must (a) honor `toJSON()` so a `Date` round-trips as its
/// ISO string instead of `{}`, (b) tag an `Int16Array` with its real class so
/// the decoder can reconstruct the correct element width, and (c) reconstruct
/// the recorded class from a binary-result sentinel — an `Int16Array` sentinel
/// must decode back into an `Int16Array`, not collapse to `Uint8Array`.
#[test]
fn code_mode_runner_round_trips_date_typed_array_and_array_buffer() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // Args carry a Date, an Int16Array([256, -1]), and an ArrayBuffer.
    let code = r"async () => {
        const buf = new Uint8Array([9, 8, 7]).buffer;
        const echoed = await callTool('test::echo', {
          when: new Date(0),
          ints: new Int16Array([256, -1]),
          raw: buf
        });
        return {
          isInt16: echoed instanceof Int16Array,
          ctor: echoed && echoed.constructor && echoed.constructor.name,
          values: Array.from(echoed)
        };
    }";

    writeln!(stdin, "{}", json!({ "type": "start", "code": code })).expect("write start");

    let call = read_protocol_line(&mut stdout);
    assert_eq!(call["type"], "tool_call");
    // (a) Date honored toJSON() → ISO string, not {}.
    assert_eq!(
        call["params"]["when"],
        json!("1970-01-01T00:00:00.000Z"),
        "Date must encode via toJSON() to its ISO string, got: {}",
        call["params"]["when"]
    );
    // (b) Int16Array tagged with its real class and little-endian bytes.
    assert_eq!(
        call["params"]["ints"],
        json!({ "__labBinary": "base64", "type": "Int16Array", "data": "AAH//w==" })
    );
    // ArrayBuffer tagged as ArrayBuffer.
    assert_eq!(call["params"]["raw"]["__labBinary"], json!("base64"));
    assert_eq!(call["params"]["raw"]["type"], json!("ArrayBuffer"));

    let seq = call["seq"].as_u64().expect("seq");
    // (c) Result is an Int16Array sentinel: bytes [1,0,2,0,3,0] → [1,2,3].
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": seq,
            "result": { "__labBinary": "base64", "type": "Int16Array", "data": "AQACAAMA" }
        })
    )
    .expect("write result");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done");
    assert_eq!(
        done_json_result(&done),
        &json!({ "isInt16": true, "ctor": "Int16Array", "values": [1, 2, 3] }),
        "Int16Array result sentinel must reconstruct as Int16Array, got: {}",
        done["result"]
    );
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

#[test]
fn code_mode_runner_fans_out_promise_all_tool_calls() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);
    let code = r#"async () => {
        const [first, second] = await Promise.all([
          callTool("lab::gateway.first", {"x": 1}),
          callTool("lab::gateway.second", {"x": 2})
        ]);
        await callTool("lab::gateway.after", {"sum": first.value + second.value});
    }"#;

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "code": code
        })
    )
    .expect("write start");

    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 0,
            "id": "lab::gateway.first",
            "params": {"x": 1}
        })
    );
    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 1,
            "id": "lab::gateway.second",
            "params": {"x": 2}
        })
    );

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": 1,
            "result": {"value": 20}
        })
    )
    .expect("write second result");
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": 0,
            "result": {"value": 10}
        })
    )
    .expect("write first result");

    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 2,
            "id": "lab::gateway.after",
            "params": {"sum": 30}
        })
    );
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": 2,
            "result": {"ok": true}
        })
    )
    .expect("write after result");

    // Done now carries result (the function return value) and logs.
    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done");
    // The test code has no explicit return.
    assert_done_undefined(&done);
    assert_eq!(done["logs"], json!([]));
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// Verify that Done carries a non-null result when the async function explicitly
/// returns a value. This tests the result field extraction fix (bead lab-y08q1.1).
#[test]
fn code_mode_runner_done_carries_return_value() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // The function fetches one tool result and returns it directly.
    let code = r#"async () => {
        const result = await callTool("test::ping", {"msg": "hello"});
        return result;
    }"#;

    writeln!(stdin, "{}", json!({"type": "start", "code": code})).expect("write start");

    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 0,
            "id": "test::ping",
            "params": {"msg": "hello"}
        })
    );
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_result", "seq": 0, "result": {"pong": true}})
    )
    .expect("write tool result");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done", "expected done message");
    // The function returned the tool result — should be non-null.
    assert_eq!(
        done_json_result(&done),
        &json!({"pong": true}),
        "done.result must carry the function return value"
    );
    assert_eq!(done["logs"], json!([]));
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// Verify that tool errors are rejected with a JSON-encoded CodeModeError object,
/// not a plain "kind: message" string. This tests the error format fix (bead lab-y08q1.1).
#[test]
fn code_mode_runner_tool_error_produces_json_encoded_error() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // The function catches the error and returns the parsed CodeModeError shape.
    // If the rejection is plain text, JSON.parse will throw SyntaxError and
    // the function itself will error, causing Done to never appear.
    let code = r#"async () => {
        try {
            await callTool("test::fail", {});
        } catch (e) {
            const parsed = JSON.parse(String(e.message));
            return {caught: true, kind: parsed.kind, msg: parsed.message};
        }
    }"#;

    writeln!(stdin, "{}", json!({"type": "start", "code": code})).expect("write start");

    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 0,
            "id": "test::fail",
            "params": {}
        })
    );
    // Inject a tool_error — the runner must reject the promise with JSON.
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_error", "seq": 0, "kind": "server_error", "message": "upstream exploded"})
    )
    .expect("write tool_error");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(
        done["type"], "done",
        "expected done message — if missing, JSON.parse threw SyntaxError"
    );
    // The catch block should have parsed the JSON error and returned the structured result.
    let result = done_json_result(&done);
    assert_eq!(result["caught"], json!(true));
    assert_eq!(result["kind"], json!("server_error"));
    assert_eq!(result["msg"], json!("upstream exploded"));
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// Verify that a tool error in the middle of a fan-out does NOT abort the run
/// (bead lab-xvff5). With `Promise.allSettled`, one rejected callTool settles as
/// `rejected` while siblings still resolve, and the function returns normally —
/// the runner must keep processing after the mid-fan-out error and emit Done with
/// both outcomes.
#[test]
fn code_mode_runner_tool_error_does_not_abort_fan_out() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    let code = r#"async () => {
        const settled = await Promise.allSettled([
          callTool("test::fail", {}),
          callTool("test::ok", {})
        ]);
        return settled.map(s => {
          if (s.status === "rejected") {
            const parsed = JSON.parse(String(s.reason.message));
            return {status: s.status, kind: parsed.kind};
          }
          return {status: s.status, value: s.value};
        });
    }"#;

    writeln!(stdin, "{}", json!({"type": "start", "code": code})).expect("write start");

    // Both callTool requests are emitted before either is answered (parallel fan-out).
    let first = read_protocol_line(&mut stdout);
    let second = read_protocol_line(&mut stdout);
    assert_eq!(first["type"], "tool_call");
    assert_eq!(second["type"], "tool_call");
    assert_eq!(first["seq"], json!(0));
    assert_eq!(second["seq"], json!(1));

    // Fail seq 0 mid-fan-out; resolve seq 1 normally.
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_error", "seq": 0, "kind": "rate_limited", "message": "slow down"})
    )
    .expect("write tool_error");
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_result", "seq": 1, "result": {"pong": true}})
    )
    .expect("write tool_result");

    // The run must NOT have aborted on the seq-0 failure — Done arrives with both outcomes.
    let done = read_protocol_line(&mut stdout);
    assert_eq!(
        done["type"], "done",
        "a mid-fan-out tool error must not abort the run"
    );
    let result = done_json_result(&done);
    assert_eq!(result[0]["status"], json!("rejected"));
    assert_eq!(result[0]["kind"], json!("rate_limited"));
    assert_eq!(result[1]["status"], json!("fulfilled"));
    assert_eq!(result[1]["value"], json!({"pong": true}));
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

#[test]
fn code_mode_runner_resolves_and_runs_snippet() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);
    let proxy = "globalThis.codemode = globalThis.codemode || {}; var codemode = globalThis.codemode; codemode.run = (name, input) => globalThis.__labRunSnippet(name, input);";

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "proxy": proxy,
            "code": "async () => await codemode.run('demo', { x: 2 })"
        })
    )
    .expect("write start");

    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "snippet_resolve",
            "seq": 0,
            "name": "demo",
            "input": {"x": 2}
        })
    );
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "snippet_resolved",
            "seq": 0,
            "code": "async (input) => input.x * 2",
            "input": {"x": 2}
        })
    )
    .expect("write snippet");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done");
    assert_eq!(done_json_result(&done), &json!(4));
    drop(stdin);
    assert!(child.wait().expect("wait for runner").success());
}

#[test]
fn code_mode_runner_snippet_can_call_tool() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);
    let proxy = "globalThis.codemode = globalThis.codemode || {}; var codemode = globalThis.codemode; codemode.run = (name, input) => globalThis.__labRunSnippet(name, input);";

    writeln!(
        stdin,
        "{}",
        json!({
            "type": "start",
            "proxy": proxy,
            "code": "async () => await codemode.run('tool-demo', { x: 3 })"
        })
    )
    .expect("write start");

    assert_eq!(read_protocol_line(&mut stdout)["type"], "snippet_resolve");
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "snippet_resolved",
            "seq": 0,
            "code": "async (input) => await callTool('lab::double', { x: input.x })",
            "input": {"x": 3}
        })
    )
    .expect("write snippet");
    assert_eq!(
        read_protocol_line(&mut stdout),
        json!({
            "type": "tool_call",
            "seq": 1,
            "id": "lab::double",
            "params": {"x": 3}
        })
    );
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": 1,
            "result": {"value": 6}
        })
    )
    .expect("write tool result");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done");
    assert_eq!(done_json_result(&done), &json!({"value": 6}));
    drop(stdin);
    assert!(child.wait().expect("wait for runner").success());
}

/// Drive the runner with `code` that makes exactly one `callTool` and returns
/// its result. Answers the single tool call with `tool_result`, then asserts
/// Done carries the returned value. Used to prove a given code shape executes
/// end-to-end through the runner's arrow-function wrapper (bead lab-vkwfa).
fn assert_single_call_round_trip(code: &str, expected_result: Value) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    writeln!(stdin, "{}", json!({"type": "start", "code": code})).expect("write start");

    let call = read_protocol_line(&mut stdout);
    assert_eq!(
        call["type"], "tool_call",
        "expected a tool_call, got: {call}"
    );
    let seq = call["seq"].as_u64().expect("seq");
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_result", "seq": seq, "result": {"pong": true}})
    )
    .expect("write tool result");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done", "expected done, got: {done}");
    assert_eq!(
        done_json_result(&done),
        &expected_result,
        "done.result must carry the function return value"
    );
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// FIX 1 (bead lab-vkwfa): a `function main` BODY form, after `normalize_user_code`,
/// must execute end-to-end through the runner's arrow-function wrapper. This is
/// non-vacuous: the raw body form is normalized to a wrapper that calls the
/// named function before being piped to the runner, exactly as the broker does.
#[test]
fn normalized_function_main_form_executes_end_to_end() {
    let body = "async function main() { return await callTool(\"test::ping\", {}); }";
    let normalized = labby_codemode::normalize_user_code(body);
    // Guard: normalize must produce a wrapper that invokes the named function,
    // otherwise this test would be vacuous (the raw form happens to wrap too).
    assert!(
        normalized.starts_with("async () => {") && normalized.contains("return main();"),
        "normalize must emit a named-function wrapper, got: {normalized}"
    );
    assert_single_call_round_trip(&normalized, json!({"pong": true}));
}

/// lab-12fm5: the runtime `codemode.*` proxy travels through the Start protocol
/// and routes `codemode.demo.ping(...)` to `callTool("demo::ping", ...)`
/// end-to-end. The proxy here is the exact shape `generate_js_proxy` emits.
/// Non-vacuous: with no proxy, `codemode` is undefined and the code would throw.
#[test]
fn codemode_proxy_routes_through_call_tool() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // Minimal proxy mirroring generate_js_proxy's output shape (var codemode = {};
    // codemode["demo"] = { ping: function(p) { return callTool(...); } };).
    let proxy = "var codemode = {};\n\
        codemode[\"demo\"] = {\n\
          \"ping\": function(p) { return callTool(\"demo::ping\", p == null ? {} : p); }\n\
        };\n";
    // Guard the in-sandbox `codemode` type, then route through the proxy.
    let code = "async () => { \
        if (typeof codemode !== \"object\") { throw new Error(\"codemode not object\"); } \
        return await codemode.demo.ping({x: 1}); \
    }";

    writeln!(
        stdin,
        "{}",
        json!({"type": "start", "code": code, "proxy": proxy})
    )
    .expect("write start");

    // The proxy must have emitted a callTool to the dotted upstream id.
    let call = read_protocol_line(&mut stdout);
    assert_eq!(
        call["type"], "tool_call",
        "expected a tool_call, got: {call}"
    );
    assert_eq!(
        call["id"], "demo::ping",
        "proxy must route to the dotted upstream tool id"
    );
    assert_eq!(call["params"], json!({"x": 1}), "proxy must forward params");
    let seq = call["seq"].as_u64().expect("seq");
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_result", "seq": seq, "result": {"pong": true}})
    )
    .expect("write tool result");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done", "expected done, got: {done}");
    assert_eq!(
        done_json_result(&done),
        &json!({"pong": true}),
        "codemode.demo.ping must resolve to the tool result"
    );
    // The runner loops (warm-pool); close stdin so it exits cleanly after Done.
    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// End-to-end regression for `codemode.describe()`'s host round trip through
/// the real protocol — every other test for this shape only string-matches
/// the generated JS source or calls the Rust dispatch function directly,
/// neither of which exercises the actual `async function`/`await`/`try`-`catch`
/// parse-and-run through a real runner subprocess. Mirrors the tool branch of
/// `codemode.describe` (`generate_discovery_js`'s output) closely enough to
/// prove two things the string-matching tests can't, by calling `describe()`
/// twice in one run: (a) a successful `describe_types` round trip lands the
/// type body in markdown with `schema_status=complete`, and (b) a REJECTED
/// `describe_types` call is caught and returned as an explicit
/// `schema_status=unavailable` + `schema_error` instead of silently looking
/// like a complete description with its parameter section missing.
#[test]
fn codemode_describe_surfaces_schema_error_when_describe_types_call_fails() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");

    let mut stdin = child.stdin.take().expect("runner stdin");
    let stdout = child.stdout.take().expect("runner stdout");
    let mut stdout = BufReader::new(stdout);

    // Minimal mirror of `codemode.describe`'s tool branch (preamble.rs's
    // `generate_discovery_js` output) — one hardcoded entry, the same
    // try/catch shape around the `describe_types` round trip.
    let proxy = r##"
var codemode = {};
codemode.describe = async function(target) {
  var entry = {
    path: "demo.ping", id: "demo::ping", helper: "codemode.demo.ping",
    signature: "codemode.demo.ping(params): Promise<unknown>", description: "Demo tool"
  };
  var markdown = "# " + entry.path + "\n\n" + entry.description +
    "\n\n- kind: `tool`\n- id: `" + entry.id + "`\n- helper: `" + entry.helper +
    "`\n- signature: `" + entry.signature + "`\n";
  var typeBody = null;
  var schemaStatus = null;
  var schemaError = null;
  try {
    var typeResponse = await callTool("__lab_internal::describe_types", { id: entry.id });
    typeBody = typeResponse && typeResponse.dts;
    if (typeBody) {
      schemaStatus = "complete";
      markdown += "\nParameters (TypeScript):\n\n```typescript\n" + typeBody + "```\n";
    } else {
      schemaStatus = "unavailable";
      schemaError = { kind: "schema_unavailable", message: "no declaration" };
      markdown += "\nParameters (TypeScript): unavailable. Inspect `schema_error`.\n";
    }
  } catch (e) {
    schemaStatus = "unavailable";
    var typeErrorMessage = String(e && e.message ? e.message : e);
    try { schemaError = JSON.parse(typeErrorMessage); }
    catch (_parseError) { schemaError = { kind: "schema_lookup_failed", message: typeErrorMessage }; }
    markdown += "\nParameters (TypeScript): unavailable. Inspect `schema_error`.\n";
  }
  return { path: entry.path, id: entry.id, kind: "tool", schema_status: schemaStatus, schema_error: schemaError, markdown: markdown };
};
"##;
    let code = r#"async () => {
        const succeeded = await codemode.describe("demo.ping");
        const failed = await codemode.describe("demo.ping");
        return { succeeded, failed };
    }"#;

    writeln!(
        stdin,
        "{}",
        json!({"type": "start", "code": code, "proxy": proxy})
    )
    .expect("write start");

    // First describe() call: reply with a real ToolResult carrying a dts —
    // proves the happy path lands the type body in markdown.
    let first_call = read_protocol_line(&mut stdout);
    assert_eq!(first_call["type"], "tool_call");
    assert_eq!(first_call["id"], "__lab_internal::describe_types");
    assert_eq!(first_call["params"], json!({ "id": "demo::ping" }));
    let first_seq = first_call["seq"].as_u64().expect("seq");
    writeln!(
        stdin,
        "{}",
        json!({
            "type": "tool_result",
            "seq": first_seq,
            "result": {"dts": "type DemoPingInput = { x: number };\n"}
        })
    )
    .expect("write tool_result");

    // Second describe() call: reply with a real tool_error — this is the case
    // the try/catch must handle: the host round trip genuinely rejected.
    let second_call = read_protocol_line(&mut stdout);
    assert_eq!(second_call["type"], "tool_call");
    assert_eq!(second_call["id"], "__lab_internal::describe_types");
    let second_seq = second_call["seq"].as_u64().expect("seq");
    writeln!(
        stdin,
        "{}",
        json!({"type": "tool_error", "seq": second_seq, "kind": "server_error", "message": "host degraded"})
    )
    .expect("write tool_error");

    let done = read_protocol_line(&mut stdout);
    assert_eq!(
        done["type"], "done",
        "describe() must still resolve — a describe_types rejection must not \
         propagate into a run failure: {done}"
    );
    let result = done_json_result(&done);

    let succeeded_markdown = result["succeeded"]["markdown"]
        .as_str()
        .expect("markdown must be a string");
    assert!(
        succeeded_markdown.contains("Parameters (TypeScript)")
            && succeeded_markdown.contains("DemoPingInput"),
        "a successful describe_types round trip must land the type body in markdown: {succeeded_markdown}"
    );
    assert_eq!(result["succeeded"]["schema_status"], "complete");
    assert!(result["succeeded"]["schema_error"].is_null());

    let failed_markdown = result["failed"]["markdown"]
        .as_str()
        .expect("markdown must be a string");
    assert!(
        failed_markdown.contains("# demo.ping"),
        "the already-resolved path/description must survive a type-fetch failure: {failed_markdown}"
    );
    assert!(
        failed_markdown.contains("Parameters (TypeScript): unavailable")
            && failed_markdown.contains("schema_error"),
        "a type-fetch failure must be explicit in the returned docs: {failed_markdown}"
    );
    assert_eq!(result["failed"]["schema_status"], "unavailable");
    assert!(
        result["failed"]["schema_error"].is_object(),
        "the lookup failure must be preserved as structured schema_error: {}",
        result["failed"]
    );

    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exited with {status}");
}

/// FIX 1 (bead lab-vkwfa): an `export default async function` form, after
/// `normalize_user_code`, must execute end-to-end. Non-vacuous: the raw form
/// would fail because `export default` is not valid in a script wrapper;
/// normalize now emits an async wrapper that invokes the exported function.
#[test]
fn normalized_export_default_form_executes_end_to_end() {
    let body = "export default async function() { return await callTool(\"test::ping\", {}); }";
    let normalized = labby_codemode::normalize_user_code(body);
    assert!(
        normalized.starts_with("async () =>")
            && normalized.contains("async function")
            && !normalized.contains("export default"),
        "normalize must emit executable script code without export syntax, got: {normalized}"
    );
    assert_single_call_round_trip(&normalized, json!({"pong": true}));
}

/// An arrow function in `export default` position *with a prologue*
/// (`const tool = "..."; export default async () => callTool(tool, {})`) must
/// execute end-to-end. Boa's parse_module cannot parse an arrow default export,
/// and its AST arms drop the prologue, so this used to loose-wrap into invalid JS
/// (or lose `tool`). Non-vacuous: the arrow references the prologue binding
/// `tool`, so if the prologue were dropped, `tool` would be undefined and no
/// tool_call would fire (the round-trip helper would fail waiting for one).
#[test]
fn normalized_export_default_arrow_with_prologue_executes_end_to_end() {
    let body = "const tool = \"test::ping\";\n\
                export default async () => await callTool(tool, {});";
    let normalized = labby_codemode::normalize_user_code(body);
    assert!(
        normalized.starts_with("async () =>") && !normalized.contains("export default"),
        "normalize must emit executable script code without export syntax, got: {normalized}"
    );
    assert_single_call_round_trip(&normalized, json!({"pong": true}));
}

/// The same prologue-preservation must hold for the *AST* path (a plain — non
/// async — arrow in `export default` position parses as a DefaultAssignmentExpression,
/// so it goes through `normalize_module_code`, not the textual fallback). Boa
/// re-renders the arrow on round-trip, so string assertions can't prove the
/// prologue binding is actually in runtime scope — this runs it. Non-vacuous: the
/// arrow references the prologue `const tool`, so a dropped prologue would leave
/// `tool` undefined and emit no tool_call.
#[test]
fn normalized_export_default_plain_arrow_with_prologue_executes_end_to_end() {
    let body = "const tool = \"test::ping\";\n\
                export default () => callTool(tool, {});";
    let normalized = labby_codemode::normalize_user_code(body);
    assert!(
        normalized.starts_with("async () =>") && !normalized.contains("export default"),
        "normalize must emit executable script code without export syntax, got: {normalized}"
    );
    assert_single_call_round_trip(&normalized, json!({"pong": true}));
}

/// The AST *function* arm with a prologue (`const tool = "...";
/// export default async function() { ... }`) goes through `normalize_module_code`
/// → `wrap_default_fn_as_iife` nested inside the prologue wrapper — a different
/// shape (double IIFE) than the arrow arms. Run it to prove the prologue binding
/// is in runtime scope for the exported function too. Non-vacuous: the function
/// references the prologue `const tool`.
#[test]
fn normalized_export_default_function_with_prologue_executes_end_to_end() {
    let body = "const tool = \"test::ping\";\n\
                export default async function() { return await callTool(tool, {}); }";
    let normalized = labby_codemode::normalize_user_code(body);
    assert!(
        normalized.starts_with("async () =>") && !normalized.contains("export default"),
        "normalize must emit executable script code without export syntax, got: {normalized}"
    );
    assert_single_call_round_trip(&normalized, json!({"pong": true}));
}

/// A *named* export the default references, with an async-arrow default — the
/// textual fallback path (boa can't parse an async-arrow `export default`, so the
/// whole module fails to parse and the prologue is recovered textually). The
/// named export's `export` keyword must be stripped, otherwise it is a syntax
/// error inside the wrapper and nothing runs. Non-vacuous: the default calls the
/// `tool` binding from `export const`, so a dropped/un-stripped export emits no
/// tool_call.
#[test]
fn normalized_async_arrow_default_with_named_export_executes_end_to_end() {
    let body = "export const tool = \"test::ping\";\n\
                export default async () => await callTool(tool, {});";
    let normalized = labby_codemode::normalize_user_code(body);
    assert!(
        normalized.starts_with("async () =>") && !normalized.contains("export "),
        "normalize must strip every `export` keyword, got: {normalized}"
    );
    assert_single_call_round_trip(&normalized, json!({"pong": true}));
}

/// Multiple prologue statements — a function declaration the default closes over
/// plus a `const` computed from it — must all land in runtime scope. Routes
/// through the AST path (plain-arrow default → DefaultAssignmentExpression),
/// exercising the `prologue.join("\n")` rendering rather than the single-`const`
/// shape the other e2e tests use. Non-vacuous: a dropped prologue leaves `mk`/
/// `tool` undefined, so no tool_call fires.
#[test]
fn normalized_export_default_multi_statement_prologue_executes_end_to_end() {
    let body = "function mk() { return \"test::ping\"; }\n\
                const tool = mk();\n\
                export default () => callTool(tool, {});";
    let normalized = labby_codemode::normalize_user_code(body);
    assert!(
        normalized.starts_with("async () =>") && !normalized.contains("export default"),
        "normalize must emit executable script code without export syntax, got: {normalized}"
    );
    assert_single_call_round_trip(&normalized, json!({"pong": true}));
}

// ===========================================================================
// Perf H1 — warm-runner pool: the runner process is long-lived and serves one
// execution per Start, building a FRESH QuickJS runtime each time. These tests
// drive ONE runner process across multiple Start messages (exactly what the
// parent pool does when it reuses a parked runner) to prove process reuse and,
// critically, JS-state isolation between consecutive executions on the SAME
// process.
// ===========================================================================

/// Spawn a single long-lived runner process and return its handles.
fn spawn_pooled_runner() -> (
    std::process::Child,
    std::process::ChildStdin,
    BufReader<std::process::ChildStdout>,
) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");
    let stdin = child.stdin.take().expect("runner stdin");
    let stdout = BufReader::new(child.stdout.take().expect("runner stdout"));
    (child, stdin, stdout)
}

/// Send one Start and read until Done, returning the Done message. Panics if the
/// runner emits a tool_call/artifact (these helpers run snippets with no I/O) or
/// an error.
fn run_once(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut BufReader<std::process::ChildStdout>,
    code: &str,
) -> Value {
    writeln!(stdin, "{}", json!({ "type": "start", "code": code })).expect("write start");
    let msg = read_protocol_line(stdout);
    assert_eq!(
        msg["type"], "done",
        "expected done from a no-I/O snippet, got: {msg}"
    );
    msg
}

/// A memory figure from `/proc/<pid>/status`, in MiB.
#[cfg(target_os = "linux")]
fn memory_mib(pid: u32, field: &str) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("status");
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .expect(field);
    let kib = line.trim().trim_end_matches("kB").trim();
    kib.parse::<u64>().expect("a size in kB") / 1024
}

/// Send one Start and return the Error the runner answers with.
fn run_to_error(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut BufReader<std::process::ChildStdout>,
    code: &str,
) -> Value {
    writeln!(stdin, "{}", json!({ "type": "start", "code": code })).expect("write start");
    let msg = read_protocol_line(stdout);
    assert_eq!(msg["type"], "error", "expected an error, got: {msg}");
    msg
}

/// Twenty runs that each keep 40 MiB alive would hold 800 MiB if the engine were
/// not freed between runs.
#[test]
#[cfg(target_os = "linux")]
fn a_pooled_runner_gives_a_finished_run_its_memory_back() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    run_once(&mut stdin, &mut stdout, "async () => 1");
    let before = memory_mib(child.id(), "VmData");
    for _ in 0..20 {
        let code = "async () => { globalThis.kept = []; \
            for (let i = 0; i < 40; i++) kept.push(new Uint8Array(1 << 20).fill(1)); \
            return kept.length }";
        let done = run_once(&mut stdin, &mut stdout, code);
        assert_eq!(done["result"]["value"], json!(40));
    }
    let grown = memory_mib(child.id(), "VmData").saturating_sub(before);
    drop(stdin);
    child.wait().expect("runner exits");
    assert!(grown < 200, "the runner grew by {grown} MiB");
}

/// The engine keeps small blocks in 4 KiB arenas. This script keeps one block in
/// each arena and moves on to the next size, which holds many times what the
/// surviving blocks add up to. The limit has to count the arenas.
#[test]
#[cfg(target_os = "linux")]
fn a_script_cannot_hold_more_than_the_heap_limit_by_fragmenting_it() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    run_once(&mut stdin, &mut stdout, "async () => 1");
    let before = memory_mib(child.id(), "VmHWM");
    let code = "async () => { const keep = []; \
        for (let n = 8; n < 480; n += 16) { \
            const drop = []; \
            const perArena = Math.max(1, Math.floor(4000 / (n + 40))); \
            const total = Math.floor(30 * 1024 * 1024 / (n + 60)); \
            for (let i = 0; i < total; i++) { \
                const s = 'a'.repeat(n - 8) + (1e7 + i); \
                (i % perArena === 0 ? keep : drop).push(s); \
            } \
        } \
        return keep.length }";
    let error = run_to_error(&mut stdin, &mut stdout, code);
    let peak = memory_mib(child.id(), "VmHWM").saturating_sub(before);
    drop(stdin);
    child.wait().expect("runner exits");
    assert_eq!(error["kind"], "server_error", "{error}");
    assert!(peak < 160, "the runner peaked {peak} MiB higher");
}

/// Every way to run out of memory reports it as such, at once. A run that went
/// quiet instead would hang here: these scripts are owed no reply.
#[test]
fn running_out_of_memory_is_reported_wherever_it_happens() {
    let fill = "for (;;) a = { a };";
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    for code in [
        format!("async () => {{ let a = {{}}; {fill} }}"),
        format!("async () => {{ await 1; let a = {{}}; {fill} }}"),
        format!("async () => {{ globalThis.a = {{}}; {fill} }}"),
        format!("async () => {{ let a = {{}}; await new Promise(() => {{ {fill} }}) }}"),
        format!(
            "async () => {{ let a = {{}}; queueMicrotask(() => {{ {fill} }}); \
             await null; await null }}"
        ),
        "async () => new ArrayBuffer(96 * 1024 * 1024)".to_string(),
        "async () => 'y'.repeat(50 * 1024 * 1024)".to_string(),
        "async () => { const a = []; for (let i = 0; ; i++) a.push('row ' + i) }".to_string(),
        "async () => { const a = []; for (let i = 0; ; i++) a.push(Symbol('s' + i)) }".to_string(),
        format!("async () => {{ return 1; {} }}", "a=>a;".repeat(250_000)),
        // At this size the engine of today ends with "Invalid error message".
        format!(
            "async () => {{ return 1; {}{} }}",
            "a=>a;".repeat(124_720),
            "/(a|b)*/;".repeat(3_000)
        ),
    ] {
        let label = &code[..code.len().min(90)];
        let error = run_to_error(&mut stdin, &mut stdout, &code);
        assert_eq!(error["kind"], "server_error", "{label}: {error}");
        let message = error["message"].as_str().expect("message");
        assert!(
            message.starts_with("Error: out of memory"),
            "{label}: {error}"
        );
    }
    let done = run_once(&mut stdin, &mut stdout, "async () => 7");
    assert_eq!(done["result"]["value"], json!(7));
    assert_eq!(done["reuse_ready"], json!(true));
    drop(stdin);
    child.wait().expect("runner exits");
}

/// A large but ordinary tool result: 50,000 rows, about 5.5 MB of JSON.
#[test]
fn a_large_tool_result_fits_in_the_heap() {
    let rows: Vec<Value> = (0..50_000)
        .map(|id| {
            json!({ "id": id, "title": format!("Issue number {id}"), "state": "open",
                "labels": ["bug", "ui"], "user": { "login": "abc", "id": 7 } })
        })
        .collect();
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    let code = "async () => (await callTool('demo::rows', {})).rows.length";
    writeln!(stdin, "{}", json!({ "type": "start", "code": code })).expect("write start");
    let call = read_protocol_line(&mut stdout);
    assert_eq!(call["type"], "tool_call", "{call}");
    let reply = json!({ "type": "tool_result", "seq": call["seq"], "result": { "rows": rows } });
    writeln!(stdin, "{reply}").expect("write result");
    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["result"]["value"], json!(50_000), "{done}");
    drop(stdin);
    child.wait().expect("runner exits");
}

/// The engine can blame something else once it was refused memory. The error
/// names both, and a structured error keeps its kind.
#[test]
fn a_run_that_ran_out_of_memory_says_so_whatever_error_ended_it() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    let recovered = "await new Promise(() => new ArrayBuffer(96 * 1024 * 1024)).catch(() => {});";
    for (code, kind, text) in [
        (
            format!("async () => {{ {recovered} throw new Error('mine') }}"),
            "server_error",
            "Error: mine",
        ),
        (
            format!("async () => {{ {recovered} throw new Error('a tool was out of memory') }}"),
            "server_error",
            "Error: a tool was out of memory",
        ),
        (
            format!(
                "async () => {{ {recovered} \
                 throw new Error(JSON.stringify({{ kind: 'not_found', message: 'gone' }})) }}"
            ),
            "not_found",
            "gone",
        ),
    ] {
        let error = run_to_error(&mut stdin, &mut stdout, &code);
        assert_eq!(error["kind"], kind, "{error}");
        let message = error["message"].as_str().expect("message");
        assert!(
            message.starts_with("Error: out of memory") && message.contains(text),
            "{error}"
        );
    }
    drop(stdin);
    child.wait().expect("runner exits");
}

/// The engine can damage its process when it is refused memory, so the next
/// caller must not get that process, even when the script recovered.
#[test]
fn a_runner_that_ran_out_of_memory_is_not_offered_for_reuse() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    let code = "async () => new Promise(() => new ArrayBuffer(96 * 1024 * 1024)).catch(() => 'ok')";
    let done = run_once(&mut stdin, &mut stdout, code);
    assert_eq!(done["result"]["value"], json!("ok"));
    assert_eq!(done["reuse_ready"], json!(false));
    drop(stdin);
    child.wait().expect("runner exits");
}

/// Mistakes in a script keep their own kinds and text.
#[test]
fn a_script_mistake_is_not_reported_as_running_out_of_memory() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    for (code, kind, text) in [
        ("async () => {", "invalid_param", "Error: unexpected token"),
        ("async () => { throw null }", "server_error", "null"),
        (
            "async () => 1n",
            "invalid_param",
            "Code Mode result must be JSON-serializable: Error: BigInt",
        ),
    ] {
        let error = run_to_error(&mut stdin, &mut stdout, code);
        assert_eq!(error["kind"], kind, "{code}: {error}");
        let message = error["message"].as_str().expect("message");
        assert!(message.starts_with(text), "{code}: {error}");
    }
    drop(stdin);
    child.wait().expect("runner exits");
}

/// CRITICAL state-isolation test. Run snippet A on a pooled runner that pollutes
/// the JS global scope and registers a pending tool call, then run snippet B on
/// the SAME reused process and assert B sees a pristine environment: no leaked
/// global, no leftover `__labPendingToolCalls`, and a fresh callTool seq counter
/// starting at 0. Proves the process is reused (same PID) while the QuickJS runtime
/// is rebuilt per execution.
#[test]
fn warm_pool_runner_isolates_js_state_between_executions_on_one_process() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    let pid = child.id();

    // Execution A: leak a global, leave a pending tool call registered, and
    // confirm the seq counter advanced past 0 for THIS run.
    let code_a = r#"async () => {
        globalThis.__leakedByA = "polluted";
        // Register a pending tool call without ever settling it, then return —
        // a deliberately abandoned entry in __labPendingToolCalls. We do NOT
        // await it (that would block the run), we just create the promise so the
        // map is non-empty during the run.
        callTool("never::settled", {});
        return {
            seenLeak: typeof globalThis.__leakedByA,
            pendingSize: globalThis.__labPendingToolCalls.size
        };
    }"#;
    // This snippet emits a tool_call (for never::settled) before returning, so
    // we cannot use run_once. Drive it manually: read the tool_call, then the
    // function returns without awaiting it → Done with pending entry left behind.
    writeln!(stdin, "{}", json!({ "type": "start", "code": code_a })).expect("write start A");
    let call = read_protocol_line(&mut stdout);
    assert_eq!(
        call["type"], "tool_call",
        "A should emit a tool_call: {call}"
    );
    assert_eq!(call["seq"], json!(0), "first run's seq must start at 0");
    let done_a = read_protocol_line(&mut stdout);
    assert_eq!(done_a["type"], "done", "A should complete: {done_a}");
    assert_eq!(done_a["result"]["value"]["seenLeak"], json!("string"));
    assert_eq!(done_a["result"]["value"]["pendingSize"], json!(1));

    // Execution B on the SAME process: a fresh runtime must show no leaked
    // global, an empty pending-call map, and a seq counter reset to 0.
    let code_b = r#"async () => {
        return {
            leakVisible: typeof globalThis.__leakedByA,
            pendingSize: globalThis.__labPendingToolCalls.size
        };
    }"#;
    // First, prove the seq reset: B's own callTool must be seq 0 again. Await it
    // so the runner parks waiting for our tool_result (rather than racing ahead
    // to Done and reading our settle line as the next Start).
    let code_b_seq = r#"async () => {
        await callTool("probe::seq", {});
        return null;
    }"#;
    writeln!(stdin, "{}", json!({ "type": "start", "code": code_b_seq }))
        .expect("write start B-seq");
    let b_call = read_protocol_line(&mut stdout);
    assert_eq!(b_call["type"], "tool_call");
    assert_eq!(
        b_call["seq"],
        json!(0),
        "the reused runner must reset its seq counter to 0 for a new execution"
    );
    // Settle B-seq's call so the run completes.
    writeln!(
        stdin,
        "{}",
        json!({ "type": "tool_result", "seq": 0, "result": {} })
    )
    .expect("settle B-seq");
    let b_seq_done = read_protocol_line(&mut stdout);
    assert_eq!(b_seq_done["type"], "done");

    // Now the pristine-environment assertions.
    let done_b = run_once(&mut stdin, &mut stdout, code_b);
    assert_eq!(
        done_b["result"]["value"]["leakVisible"],
        json!("undefined"),
        "a global set by a prior execution must NOT be visible to the next on the same runner"
    );
    assert_eq!(
        done_b["result"]["value"]["pendingSize"],
        json!(0),
        "a prior execution's pending tool calls must NOT survive into the next execution"
    );

    // Prove the process was actually reused, not freshly spawned.
    assert_eq!(
        child.id(),
        pid,
        "the same runner process must serve both executions"
    );

    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(
        status.success(),
        "runner exits cleanly on stdin close: {status}"
    );
}

/// A per-execution error on a pooled runner must NOT poison the process: after
/// emitting its error line the runner resets and serves the next Start normally.
#[test]
fn warm_pool_runner_recovers_after_execution_error_and_serves_next_start() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    let pid = child.id();

    // Execution A errors (non-JSON-serializable result → invalid_param).
    writeln!(
        stdin,
        "{}",
        json!({ "type": "start", "code": "async () => BigInt(1)" })
    )
    .expect("write start A");
    let err = read_protocol_line(&mut stdout);
    assert_eq!(err["type"], "error", "A must error: {err}");
    assert_eq!(err["kind"], "invalid_param");

    // Execution B on the SAME process must succeed — the error did not kill it.
    let done = run_once(&mut stdin, &mut stdout, "async () => ({ ok: true })");
    assert_eq!(done["result"]["value"], json!({ "ok": true }));
    assert_eq!(child.id(), pid, "process reused after an execution error");

    drop(stdin);
    let status = child.wait().expect("wait for runner");
    assert!(status.success(), "runner exits cleanly: {status}");
}

/// A reused Linux runner keeps its native process environment private.
#[test]
#[cfg(target_os = "linux")]
fn warm_runner_keeps_its_process_environment_private() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn runner");
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));

    // Warm the process with one execution first.
    drop(run_once(&mut stdin, &mut stdout, "async () => 1"));

    drop(run_once(&mut stdin, &mut stdout, "async () => 2"));
    if std::fs::metadata("/proc/self/environ").is_ok() {
        let error = std::fs::read(format!("/proc/{pid}/environ"))
            .expect_err("runner disables process dumps");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }

    drop(stdin);
    let status = child.wait().expect("wait");
    assert!(status.success(), "runner exits cleanly: {status}");
}

/// The per-execution cwd jail is reset between executions on a pooled runner: a
/// fresh empty working directory each run, never accumulating state. The JS
/// sandbox has no fs APIs, so we observe the effect indirectly — the runner must
/// keep functioning across many executions (the jail churn is non-fatal) and the
/// process is reused throughout.
#[test]
fn warm_pool_runner_serves_many_executions_on_one_process() {
    let (mut child, mut stdin, mut stdout) = spawn_pooled_runner();
    let pid = child.id();
    for i in 0..25 {
        let code = format!("async () => ({{ iter: {i} }})");
        let done = run_once(&mut stdin, &mut stdout, &code);
        assert_eq!(done["result"]["value"]["iter"], json!(i));
    }
    assert_eq!(child.id(), pid, "one process served all 25 executions");
    drop(stdin);
    let status = child.wait().expect("wait");
    assert!(status.success(), "runner exits cleanly: {status}");
}

// ── codemode.step durable primitive (real runner + JS bridge) ────────────────

/// Minimal proxy that wires `codemode.step` to the runner-side
/// `__labCodemodeStep` bridge (the same delegation `preamble.rs` generates), so
/// these tests exercise the real two-phase step JS without the full catalog.
const STEP_PROXY: &str = "globalThis.codemode = globalThis.codemode || {};\ncodemode.step = function(name, fn) { return globalThis.__labCodemodeStep(name, fn); };\n";

/// FIRST PASS: `codemode.step` runs `fn` exactly once, then journals its result.
/// The runner emits `StepBegin`; the parent replies "execute" (`replay: null`);
/// the runner runs `fn`, emits `StepResult` with the produced value, waits for
/// the `StepRecorded` ack, and returns the value. A side-effect counter (bumped
/// via a marker `callTool` inside `fn`) proves `fn` ran exactly once.
#[test]
fn codemode_step_executes_fn_once_and_journals_result_on_first_pass() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");
    let mut stdin = child.stdin.take().expect("runner stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("runner stdout"));

    // `fn` bumps a side-effect counter (a marker callTool) then returns 7.
    let code = r#"async () => {
        const v = await codemode.step("s", async () => {
          await callTool("spy::ran", {});
          return 7;
        });
        return { v: v };
    }"#;
    writeln!(
        stdin,
        "{}",
        json!({ "type": "start", "code": code, "proxy": STEP_PROXY })
    )
    .expect("write start");

    // 1) StepBegin — the host decides BEFORE fn runs. seq 0 (first request).
    let begin = read_protocol_line(&mut stdout);
    assert_eq!(begin["type"], "step_begin", "got: {begin}");
    assert_eq!(begin["seq"], json!(0));
    assert_eq!(begin["name"], json!("s"));
    // Reply "execute": no cached value ⇒ run fn.
    writeln!(
        stdin,
        "{}",
        json!({ "type": "step_decision", "seq": 0, "replay": Value::Null })
    )
    .expect("write step_decision execute");

    // 2) fn runs → its marker callTool fires (proof fn executed). seq 1.
    let spy = read_protocol_line(&mut stdout);
    assert_eq!(spy["type"], "tool_call", "fn must run its body: {spy}");
    assert_eq!(spy["id"], json!("spy::ran"));
    assert_eq!(spy["seq"], json!(1));
    writeln!(
        stdin,
        "{}",
        json!({ "type": "tool_result", "seq": 1, "result": {} })
    )
    .expect("write spy result");

    // 3) fn resolved to 7 → the runner journals it via StepResult (same seq 0 as
    //    the StepBegin — the host records at the journaled entry).
    let result = read_protocol_line(&mut stdout);
    assert_eq!(result["type"], "step_result", "got: {result}");
    assert_eq!(
        result["seq"],
        json!(0),
        "StepResult reuses the StepBegin seq"
    );
    assert_eq!(result["value"], json!(7));
    writeln!(stdin, "{}", json!({ "type": "step_recorded", "seq": 0 }))
        .expect("write step_recorded");

    // 4) step returns the value; the snippet returns { v: 7 }.
    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done", "got: {done}");
    assert_eq!(done_json_result(&done)["v"], json!(7));

    drop(stdin);
    assert!(child.wait().expect("wait").success());
}

/// RESUME/REPLAY: when the host decides "replay", `codemode.step` returns the
/// cached value WITHOUT running `fn`. The marker `callTool` inside `fn` must
/// never fire, and no `StepResult` is emitted (nothing to journal on replay).
#[test]
fn codemode_step_replays_cached_value_without_rerunning_fn() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");
    let mut stdin = child.stdin.take().expect("runner stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("runner stdout"));

    // The SAME snippet as the first-pass test. On replay, fn's `spy::ran` marker
    // must NOT fire — proving fn did not run.
    let code = r#"async () => {
        const v = await codemode.step("s", async () => {
          await callTool("spy::ran", {});
          return 7;
        });
        return { v: v };
    }"#;
    writeln!(
        stdin,
        "{}",
        json!({ "type": "start", "code": code, "proxy": STEP_PROXY })
    )
    .expect("write start");

    let begin = read_protocol_line(&mut stdout);
    assert_eq!(begin["type"], "step_begin", "got: {begin}");
    assert_eq!(begin["seq"], json!(0));
    // Reply "replay" with a cached value — fn must be skipped entirely.
    writeln!(
        stdin,
        "{}",
        json!({ "type": "step_decision", "seq": 0, "replay": 99 })
    )
    .expect("write step_decision replay");

    // The very next runner message must be Done (NOT a spy tool_call and NOT a
    // step_result) — fn never ran, nothing was re-journaled.
    let done = read_protocol_line(&mut stdout);
    assert_eq!(
        done["type"], "done",
        "replay must skip fn (no spy call, no step_result): {done}"
    );
    assert_eq!(
        done_json_result(&done)["v"],
        json!(99),
        "replay returns the cached value"
    );

    drop(stdin);
    assert!(child.wait().expect("wait").success());
}

/// A non-function `fn` argument rejects the step with a structured
/// `invalid_param` error (recoverable via `JSON.parse(e.message)`), matching the
/// callTool error contract — it does not silently proceed.
#[test]
fn codemode_step_rejects_non_function_fn() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_labby"))
        .args(["internal", "code-mode-runner"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn code mode runner");
    let mut stdin = child.stdin.take().expect("runner stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("runner stdout"));

    let code = r#"async () => {
        try {
          await codemode.step("s", 42);
          return { caught: false };
        } catch (e) {
          const err = JSON.parse(e.message);
          return { caught: true, kind: err.kind };
        }
    }"#;
    writeln!(
        stdin,
        "{}",
        json!({ "type": "start", "code": code, "proxy": STEP_PROXY })
    )
    .expect("write start");

    // No StepBegin is emitted — the guard rejects before any host round-trip.
    let done = read_protocol_line(&mut stdout);
    assert_eq!(done["type"], "done", "got: {done}");
    let value = done_json_result(&done);
    assert_eq!(value["caught"], json!(true));
    assert_eq!(value["kind"], json!("invalid_param"));

    drop(stdin);
    assert!(child.wait().expect("wait").success());
}
