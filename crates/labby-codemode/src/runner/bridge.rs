//! Sandbox bridge emission and promise settlement.

use super::*;

pub(super) fn wrap_code_mode(code: &str, proxy: &str) -> String {
    // The execute wrapper body (assign → typeof check → invoke) has a single
    // source in `code_mode_main_invoker` so the contract cannot diverge.
    // It is interpolated as a named arg (`{invoker}`) so its literal JS braces
    // are substituted verbatim and need no `{{`/`}}` escaping.
    let invoker = code_mode_main_invoker(code);
    format!(
        r#"
globalThis.__labPendingToolCalls = new Map();
globalThis.__labSnippetResolveCount = 0;
globalThis.__labSnippetResolvedBytes = 0;
globalThis.__labSnippetMaxDepth = 8;
globalThis.__labSnippetMaxResolves = 32;
globalThis.__labSnippetMaxBytes = {snippet_max_bytes};
{codec}
globalThis.callTool = (id, params = {{}}, fullResult = false) => {{
  if (typeof id !== "string" || id.trim() === "") {{
    throw new TypeError("callTool id must be a non-empty string");
  }}
  if (params === null || typeof params !== "object" || Array.isArray(params)) {{
    throw new TypeError("callTool params must be a JSON object");
  }}
  return new Promise((resolve, reject) => {{
    const seq = globalThis.__labEmitToolCall(id, __labEncodeResult(params), fullResult === true);
    globalThis.__labPendingToolCalls.set(seq, {{ kind: "tool", resolve, reject }});
  }});
}};
globalThis.writeArtifact = (path, content, options = {{}}) => {{
  if (typeof path !== "string" || path.trim() === "") {{
    throw new TypeError("writeArtifact path must be a non-empty string");
  }}
  if (typeof content !== "string") {{
    throw new TypeError("writeArtifact content must be a string");
  }}
  if (options === null || typeof options !== "object" || Array.isArray(options)) {{
    throw new TypeError("writeArtifact options must be a JSON object");
  }}
  if (options.contentType !== undefined && typeof options.contentType !== "string") {{
    throw new TypeError("writeArtifact options.contentType must be a string");
  }}
  if (options.encoding !== undefined && options.encoding !== "utf8" && options.encoding !== "base64") {{
    throw new TypeError("writeArtifact options.encoding must be \"utf8\" or \"base64\"");
  }}
  const stash = options.stash;
  if (stash !== undefined && typeof stash !== "boolean" && (stash === null || typeof stash !== "object" || Array.isArray(stash))) {{
    throw new TypeError("writeArtifact options.stash must be true, false, or {{folder, expires_in_seconds}}");
  }}
  const contentType = options.contentType ?? null;
  const encoding = options.encoding === "base64" ? "base64" : null;
  return new Promise((resolve, reject) => {{
    const seq = globalThis.__labEmitArtifactWrite(path, content, contentType, encoding, stash === undefined ? null : __labEncodeResult(stash));
    globalThis.__labPendingToolCalls.set(seq, {{ kind: "artifact", resolve, reject }});
  }});
}};
// `stack` names the snippets that this one runs inside of, outermost first.
globalThis.__labRunSnippet = (name, input = {{}}, stack = []) => {{
  if (typeof name !== "string" || name.trim() === "") {{
    return Promise.reject(new Error(JSON.stringify({{kind: "bad_snippet_name", message: "codemode.run name must be a non-empty string"}})));
  }}
  if (input === null || typeof input !== "object" || Array.isArray(input)) {{
    return Promise.reject(new Error(JSON.stringify({{kind: "invalid_param", message: "codemode.run input must be a JSON object"}})));
  }}
  if (stack.indexOf(name) !== -1) {{
    return Promise.reject(new Error(JSON.stringify({{kind: "snippet_recursion_limit", message: "snippet recursion detected for `" + name + "`"}})));
  }}
  if (stack.length >= globalThis.__labSnippetMaxDepth) {{
    return Promise.reject(new Error(JSON.stringify({{kind: "snippet_depth_exceeded", message: "snippet depth limit exceeded"}})));
  }}
  if (globalThis.__labSnippetResolveCount >= globalThis.__labSnippetMaxResolves) {{
    return Promise.reject(new Error(JSON.stringify({{kind: "snippet_resolve_limit", message: "snippet resolve limit exceeded"}})));
  }}
  globalThis.__labSnippetResolveCount++;
  return new Promise((resolve, reject) => {{
    const seq = globalThis.__labEmitSnippetResolve(name, __labEncodeResult(input));
    globalThis.__labPendingToolCalls.set(seq, {{ kind: "snippet", stack: [...stack, name], resolve, reject }});
  }});
}};
// Snippets can run side by side, so each one gets a `codemode` of its own, whose
// `run` knows where it was called from.
globalThis.__labEvalSnippet = (code, stack) => {{
  const codemode = Object.defineProperties({{}}, Object.getOwnPropertyDescriptors(globalThis.codemode || {{}}));
  codemode.run = (name, input) => globalThis.__labRunSnippet(name, input == null ? {{}} : input, stack);
  // The code may end in a `//` comment.
  return eval("(" + code + "\n)");
}};
globalThis.__labCodemodeStep = (name, fn) => {{
  if (typeof fn !== "function") {{
    return Promise.reject(new Error(JSON.stringify({{kind: "invalid_param", message: "codemode.step requires a function"}})));
  }}
  if (typeof name !== "string" || name.trim() === "") {{
    return Promise.reject(new Error(JSON.stringify({{kind: "invalid_param", message: "codemode.step name must be a non-empty string"}})));
  }}
  // Phase 1: ask the host to decide replay-vs-execute BEFORE running fn.
  return new Promise((resolve, reject) => {{
    const seq = globalThis.__labEmitStepBegin(name);
    globalThis.__labPendingToolCalls.set(seq, {{ kind: "step_begin", name, fn, resolve, reject, __stepBeginSeq: seq }});
  }});
}};
globalThis.__labSettlePendingOperation = (message) => {{
  const input = JSON.parse(message);
  const pending = globalThis.__labPendingToolCalls.get(input.seq);
  if (!pending) {{
    throw new Error("runner received a response for an unknown pending operation");
  }}
  globalThis.__labPendingToolCalls.delete(input.seq);
  if (input.type === "step_decision") {{
    if (pending.kind !== "step_begin") {{
      throw new Error("runner received a step decision for a non-step operation");
    }}
    // Reserved future replay response: return the supplied value WITHOUT
    // running fn. The current host never sends this branch.
    if (Object.prototype.hasOwnProperty.call(input, "replay") && input.replay !== null && input.replay !== undefined) {{
      pending.resolve(__labDecodeResult(input.replay));
      return;
    }}
    // Current path: run fn, then offer its result for journal recording via a
    // StepResult round-trip.
    const beginSeq = pending.__stepBeginSeq;
    Promise.resolve().then(pending.fn).then((value) => {{
      const encoded = __labEncodeResult(value === undefined ? null : value);
      return new Promise((resolve, reject) => {{
        // StepResult reuses the StepBegin seq (the host records at that journal
        // entry). Key the ack on the same seq — the begin entry was already
        // deleted above, so there is no collision.
        globalThis.__labEmitStepResult(beginSeq, encoded);
        globalThis.__labPendingToolCalls.set(beginSeq, {{ kind: "step_result", value: value, resolve, reject }});
      }});
    }}).then(pending.resolve, (error) => {{
      globalThis.__labStepFailed(beginSeq);
      pending.reject(error);
    }});
    return;
  }}
  if (input.type === "step_recorded") {{
    if (pending.kind !== "step_result") {{
      throw new Error("runner received a step recorded ack for a non-step-result operation");
    }}
    pending.resolve(pending.value);
    return;
  }}
  if (input.type === "tool_result") {{
    pending.resolve(__labDecodeResult(input.result));
    return;
  }}
  if (input.type === "snippet_resolved") {{
    if (pending.kind !== "snippet") {{
      throw new Error("runner received snippet code for a non-snippet operation");
    }}
    if (typeof input.code !== "string") {{
      pending.reject(new Error(JSON.stringify({{kind: "invalid_snippet_resolution", message: "resolved snippet code must be a string"}})));
      return;
    }}
    globalThis.__labSnippetResolvedBytes += input.code.length;
    if (globalThis.__labSnippetResolvedBytes > globalThis.__labSnippetMaxBytes) {{
      pending.reject(new Error(JSON.stringify({{kind: "snippet_budget_exceeded", message: "resolved snippet code budget exceeded"}})));
      return;
    }}
    Promise.resolve()
      .then(() => globalThis.__labEvalSnippet(input.code, pending.stack)(__labDecodeResult(input.input)))
      .then(pending.resolve, pending.reject);
    return;
  }}
  if (input.type === "tool_error") {{
    // Reject with the complete model-facing error contract as pure JSON. Keep
    // transport-only fields (type/seq) out of Error.message so caught and
    // uncaught failures expose the same stable object to caller JavaScript.
    const error = {{}};
    for (const key of Object.keys(input)) {{
      if (key !== "type" && key !== "seq") error[key] = input[key];
    }}
    pending.reject(new Error(JSON.stringify(error)));
    return;
  }}
  throw new Error("runner received unexpected protocol message");
}};
globalThis.__labSettleToolCall = globalThis.__labSettlePendingOperation;
{proxy}
globalThis.__labMainPromise = (async () => {{
{invoker}}})();
"#,
        codec = CODE_MODE_VALUE_CODEC_JS,
        invoker = invoker,
        proxy = proxy,
        snippet_max_bytes = MAX_SNIPPET_RESOLVED_BYTES_PER_RUN,
    )
}

pub(super) enum JsMainPromiseState {
    Pending,
    /// The async function returned. `result` is the JSON-serialized return value,
    /// or None when the function returned undefined.
    Resolved(Option<Value>),
    Rejected(String),
}

pub(super) fn js_emit_tool_call<'js>(
    cx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<u64> {
    let id_value = args
        .0
        .first()
        .ok_or_else(|| js_type_error(cx.clone(), "callTool id must be a non-empty string"))?;
    let id = js::val_to_string(&cx, id_value.clone())?;
    if id.trim().is_empty() {
        return Err(js_type_error(
            cx.clone(),
            "callTool id must be a non-empty string",
        ));
    }

    if let Err(error) = crate::protocol::check_tool_id_bytes(&id) {
        return Err(call_error_to_js(&cx, &error));
    }

    let params_json = args
        .0
        .get(1)
        .map(|params| cx.json_stringify(params.clone()))
        .transpose()?
        .flatten()
        .map(|params| params.to_string())
        .transpose()?
        .unwrap_or_else(|| "{}".to_string());
    if let Err(error) = crate::protocol::check_tool_params_bytes(params_json.len()) {
        return Err(call_error_to_js(&cx, &error));
    }
    let params: Value = js::parse_json(&params_json).map_err(|err| {
        js_type_error(
            cx.clone(),
            format!("callTool params must be JSON-serializable: {err}"),
        )
    })?;
    if !params.is_object() {
        return Err(js_type_error(
            cx.clone(),
            "callTool params must be a JSON object",
        ));
    }

    let seq = next_runner_seq(&cx)?;

    let full_result = args
        .0
        .get(2)
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    runner_emit(CodeModeRunnerOutput::ToolCall {
        seq,
        id,
        params,
        full_result,
    })
    .map_err(|err| js_type_error(cx, err))?;
    Ok(seq)
}

pub(super) fn js_emit_artifact_write<'js>(
    cx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<u64> {
    let path_value = args.0.first().ok_or_else(|| {
        js_type_error(cx.clone(), "writeArtifact path must be a non-empty string")
    })?;
    let path = js::val_to_string(&cx, path_value.clone())?;
    if path.trim().is_empty() {
        return Err(js_type_error(
            cx.clone(),
            "writeArtifact path must be a non-empty string",
        ));
    }

    let content_value = args
        .0
        .get(1)
        .ok_or_else(|| js_type_error(cx.clone(), "writeArtifact content must be a string"))?;
    let content = js::val_to_string(&cx, content_value.clone())?;

    let content_type = args
        .0
        .get(2)
        .filter(|value| !value.is_null() && !value.is_undefined())
        .map(|value| js::val_to_string(&cx, value.clone()))
        .transpose()?;

    let encoding = args
        .0
        .get(3)
        .filter(|value| !value.is_null() && !value.is_undefined())
        .map(|value| js::val_to_string(&cx, value.clone()))
        .transpose()?;

    let stash = args
        .0
        .get(4)
        .filter(|value| !value.is_null() && !value.is_undefined())
        .map(|value| cx.json_stringify(value.clone()))
        .transpose()?
        .flatten()
        .map(|stash| stash.to_string())
        .transpose()?
        .map(|stash| js::parse_json(&stash))
        .transpose()
        .map_err(|_| js_type_error(cx.clone(), "writeArtifact options.stash must be JSON"))?;

    let seq = next_runner_seq(&cx)?;

    runner_emit(CodeModeRunnerOutput::ArtifactWrite {
        seq,
        path,
        content,
        content_type,
        encoding,
        stash,
    })
    .map_err(|err| js_type_error(cx, err))?;
    Ok(seq)
}

pub(super) fn js_emit_snippet_resolve<'js>(
    cx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<u64> {
    let name_value = args
        .0
        .first()
        .ok_or_else(|| js_type_error(cx.clone(), "snippet name must be a non-empty string"))?;
    let name = js::val_to_string(&cx, name_value.clone())?;
    if name.trim().is_empty() {
        return Err(js_type_error(
            cx.clone(),
            "snippet name must be a non-empty string",
        ));
    }

    let input_json = args
        .0
        .get(1)
        .map(|input| cx.json_stringify(input.clone()))
        .transpose()?
        .flatten()
        .map(|input| input.to_string())
        .transpose()?
        .unwrap_or_else(|| "{}".to_string());
    let input: Value = js::parse_json(&input_json).map_err(|err| {
        js_type_error(
            cx.clone(),
            format!("snippet input must be JSON-serializable: {err}"),
        )
    })?;
    if !input.is_object() {
        return Err(js_type_error(
            cx.clone(),
            "snippet input must be a JSON object",
        ));
    }

    let seq = next_runner_seq(&cx)?;

    runner_emit(CodeModeRunnerOutput::SnippetResolve { seq, name, input })
        .map_err(|err| js_type_error(cx, err))?;
    Ok(seq)
}

pub(super) fn js_emit_step_begin<'js>(
    cx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<u64> {
    let name_value = args.0.first().ok_or_else(|| {
        js_type_error(cx.clone(), "codemode.step name must be a non-empty string")
    })?;
    let name = js::val_to_string(&cx, name_value.clone())?;
    if name.trim().is_empty() {
        return Err(js_type_error(
            cx.clone(),
            "codemode.step name must be a non-empty string",
        ));
    }
    if let Err(error) = crate::protocol::check_step_name_bytes(&name) {
        return Err(call_error_to_js(&cx, &error));
    }

    let seq = next_runner_seq(&cx)?;

    runner_emit(CodeModeRunnerOutput::StepBegin { seq, name })
        .map_err(|err| js_type_error(cx, err))?;
    Ok(seq)
}

/// Failed steps kept for one idle frame. A run may start only
/// 256 steps, so this only bounds a script that calls the native directly.
const MAX_FAILED_STEPS: usize = 256;

thread_local! {
    static FAILED_STEPS: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Remember that a step's function threw, for the next idle frame.
pub(super) fn js_step_failed(seq: f64) {
    FAILED_STEPS.with_borrow_mut(|failed| {
        if failed.len() < MAX_FAILED_STEPS {
            failed.push(seq as u64);
        }
    });
}

/// Take the steps that failed since the last call.
pub(super) fn take_failed_steps() -> Vec<u64> {
    FAILED_STEPS.take()
}

pub(super) fn js_emit_step_result<'js>(
    cx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<u64> {
    // The StepResult targets the SAME seq the StepBegin was journaled under — the
    // host records the step value at that log-entry seq. This is NOT a fresh seq
    // allocation (unlike tool calls / step begins): recording the result must land
    // on the already-journaled step entry, so the caller passes the begin seq back.
    let seq_value = args
        .0
        .first()
        .ok_or_else(|| js_type_error(cx.clone(), "codemode.step result requires a seq"))?;
    let seq_f = seq_value
        .as_number()
        .ok_or_else(|| js_type_error(cx.clone(), "codemode.step result seq must be a number"))?;
    // seq originates from `next_runner_seq` (a u64 cast to a JS number), so it is
    // a non-negative integer well within the f64-exact range.
    let seq = seq_f as u64;

    let value_json = args
        .0
        .get(1)
        .map(|value| cx.json_stringify(value.clone()))
        .transpose()?
        .flatten()
        .map(|value| value.to_string())
        .transpose()?
        .unwrap_or_else(|| "null".to_string());
    let value: Value = js::parse_json(&value_json).map_err(|err| {
        js_type_error(
            cx.clone(),
            format!("codemode.step result must be JSON-serializable: {err}"),
        )
    })?;

    runner_emit(CodeModeRunnerOutput::StepResult { seq, value })
        .map_err(|err| js_type_error(cx, err))?;
    Ok(seq)
}

pub(super) fn js_settle_tool_promise(
    runtime: &js::Runtime,
    input: &CodeModeRunnerInput,
) -> Result<(), String> {
    let message = serde_json::to_string(input).map_err(|err| err.to_string())?;
    runtime
        .run(|cx| {
            let settle: rquickjs::Function<'_> = cx.globals().get("__labSettlePendingOperation")?;
            settle.call::<_, ()>((message,))?;
            Ok(())
        })
        .map_err(|failure| failure.message)?;
    runtime
        .resolve_pending_jobs()
        .map_err(|failure| failure.message)
}

pub(super) fn js_main_promise_state(runtime: &js::Runtime) -> Result<JsMainPromiseState, String> {
    runtime
        .run(|cx| {
            let promise: rquickjs::Promise<'_> = cx.globals().get("__labMainPromise")?;
            match promise.result::<rquickjs::Value<'_>>() {
                None => Ok(JsMainPromiseState::Pending),
                Some(Ok(val)) => {
                    // Serialize the resolved value to JSON via cx.json_stringify.
                    // undefined cannot be stringified and maps to None (no result).
                    // null is a real JSON value and must round-trip as Some(Null).
                    let result = if val.is_undefined() {
                        None
                    } else {
                        match cx.json_stringify(val) {
                            Ok(Some(json_str)) => {
                                let json_text = json_str.to_string()?;
                                let value: Value = match js::parse_json(&json_text) {
                                    Ok(value) => value,
                                    Err(err) => {
                                        return Ok(JsMainPromiseState::Rejected(format!(
                                            "Code Mode result must be JSON-serializable: {err}"
                                        )));
                                    }
                                };
                                Some(value)
                            }
                            Ok(None) => {
                                return Ok(JsMainPromiseState::Rejected(
                                    "Code Mode result must be JSON-serializable".to_string(),
                                ));
                            }
                            Err(err) => {
                                let failure = runtime.failure(&cx, err);
                                // The value may be fine and only too large.
                                let message = if failure.engine_gave_out {
                                    failure.message
                                } else {
                                    format!(
                                        "Code Mode result must be JSON-serializable: {}",
                                        failure.message
                                    )
                                };
                                return Ok(JsMainPromiseState::Rejected(message));
                            }
                        }
                    };
                    Ok(JsMainPromiseState::Resolved(result))
                }
                Some(Err(err)) => {
                    // Capture a debug representation before `failure` consumes
                    // `err`; used as a fallback when the stringified JS error
                    // is empty (lab-4uele).
                    let debug_fallback = format!("{err:?}");
                    let message = runtime.failure(&cx, err).message;
                    let message = if message.is_empty() {
                        debug_fallback
                    } else {
                        message
                    };
                    Ok(JsMainPromiseState::Rejected(message))
                }
            }
        })
        .map_err(|failure| failure.message)
}

/// Throw a structured call error the sandbox can catch and classify by kind.
fn call_error_to_js(cx: &Ctx<'_>, error: &CodeModeCallError) -> rquickjs::Error {
    match serde_json::to_string(error) {
        Ok(message) => js_type_error(cx.clone(), message),
        Err(error) => js_type_error(cx.clone(), error.to_string()),
    }
}

pub(super) fn js_type_error(
    message_context: Ctx<'_>,
    message: impl Into<String>,
) -> rquickjs::Error {
    js::throw(&message_context, &message.into())
}

pub(super) fn next_runner_seq(cx: &Ctx<'_>) -> rquickjs::Result<u64> {
    RUNNER_STATE
        .with(|state| {
            let mut state = state.borrow_mut();
            let state = state
                .as_mut()
                .ok_or_else(|| "runner state is not initialized".to_string())?;
            let seq = state.next_seq;
            state.next_seq = state.next_seq.saturating_add(1);
            Ok::<_, String>(seq)
        })
        .map_err(|err| js_type_error(cx.clone(), err))
}

#[cfg(test)]
mod wrapper_tests;

#[cfg(test)]
mod id_tests;
