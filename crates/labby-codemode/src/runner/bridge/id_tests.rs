use super::*;

#[test]
fn native_bridge_rejects_oversized_ids_before_protocol_emission() {
    let runtime = js::Runtime::new(js::Config::default()).expect("test runtime");
    runtime.context().with(|cx| -> rquickjs::Result<()> {
        cx.globals().set(
            "emit", rquickjs::Function::new(cx.clone(), js_emit_tool_call)?,
        )?;
        for id in [
            "x".repeat(crate::protocol::MAX_TOOL_ID_BYTES + 1),
            "é".repeat(crate::protocol::MAX_TOOL_ID_BYTES / 2 + 1),
        ] {
            cx.globals().set("id", id.clone())?;
            // No RUNNER_STATE is initialized: reaching emission would fail
            // differently. The ID guard must run before seq/params allocation.
            let message: String = cx.eval("(() => { try { emit(id, {}); return 'missing rejection'; } catch (error) { return error.message; } })()")?;
            let error: CodeModeCallError = serde_json::from_str(&message).expect("typed bridge error");
            assert_eq!(error.kind(), "budget_exceeded");
            assert_eq!(error.origin, crate::CodeModeErrorOrigin::Budget);
            assert!(error.tool.is_none());
            assert!(!message.contains(&id));
        }
        Ok(())
    }).expect("bridge validation");
}

#[test]
fn native_bridge_rejects_oversized_params_and_step_names_before_emission() {
    let runtime = js::Runtime::new(js::Config::default()).expect("test runtime");
    runtime.context().with(|cx| -> rquickjs::Result<()> {
        cx.globals().set(
            "emitCall", rquickjs::Function::new(cx.clone(), js_emit_tool_call)?,
        )?;
        cx.globals().set(
            "emitStep", rquickjs::Function::new(cx.clone(), js_emit_step_begin)?,
        )?;
        cx.globals().set("paramsLen", crate::protocol::MAX_TOOL_PARAMS_BYTES)?;
        cx.globals().set("stepName", "s".repeat(crate::protocol::MAX_STEP_NAME_BYTES + 1))?;
        // No RUNNER_STATE is initialized: reaching emission would fail
        // differently. Both guards must run before seq allocation.
        for script in [
            "(() => { try { emitCall('a::b', { x: 'x'.repeat(paramsLen) }); return 'missing rejection'; } catch (error) { return error.message; } })()",
            "(() => { try { emitStep(stepName); return 'missing rejection'; } catch (error) { return error.message; } })()",
        ] {
            let message: String = cx.eval(script)?;
            let error: CodeModeCallError =
                serde_json::from_str(&message).expect("typed bridge error");
            assert_eq!(error.kind(), "budget_exceeded");
            // Neither the params payload nor the step name is echoed back.
            assert!(!message.contains(&"x".repeat(64)), "params echoed: {message}");
            assert!(!message.contains(&"s".repeat(64)), "step name echoed: {message}");
        }
        Ok(())
    }).expect("bridge validation");
}

#[test]
fn half_an_emoji_is_accepted_as_an_argument() {
    let runtime = js::Runtime::new(js::Config::default()).expect("test runtime");
    runtime
        .context()
        .with(|cx| -> rquickjs::Result<()> {
            let globals = cx.globals();
            globals.set(
                "call",
                rquickjs::Function::new(cx.clone(), js_emit_tool_call)?,
            )?;
            globals.set(
                "snippet",
                rquickjs::Function::new(cx.clone(), js_emit_snippet_resolve)?,
            )?;
            globals.set(
                "step",
                rquickjs::Function::new(cx.clone(), js_emit_step_result)?,
            )?;
            for emit in ["call('a::b', cut)", "snippet('a', cut)", "step(1, cut)"] {
                let message: String = cx.eval(format!(
                    "(() => {{ const cut = {{ text: 'Party 🎉'.slice(0, 7) }};
                    try {{ {emit}; return ''; }} catch (error) {{ return error.message; }} }})()"
                ))?;
                // No RUNNER_STATE is initialized, so only emission itself fails.
                assert_eq!(message, "runner state is not initialized", "{emit}");
            }
            Ok(())
        })
        .expect("bridge emission");
}
