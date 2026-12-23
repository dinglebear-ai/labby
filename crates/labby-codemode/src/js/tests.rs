//! What a Code Mode script can see and do. Except where a test says otherwise,
//! the literals were recorded from `javy` 7 (`rquickjs` 0.11), so an engine
//! upgrade that changes them fails here.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;

#[derive(Clone, Default)]
struct Sink(Rc<RefCell<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Sink {
    fn text(&self) -> String {
        String::from_utf8(self.0.borrow().clone()).expect("UTF-8 console output")
    }
}

fn runtime() -> Runtime {
    let mut config = Config::default();
    config.memory_limit(crate::protocol::CODE_MODE_HEAP_SIZE_LIMIT);
    Runtime::new(config).expect("runtime")
}

fn eval(runtime: &Runtime, source: &str) -> Result<String, String> {
    runtime
        .context()
        .with(|cx| match cx.eval::<Value<'_>, _>(source) {
            Ok(value) => Ok(val_to_string(&cx, value).expect("string")),
            Err(error) => Err(runtime.failure(&cx, error).message),
        })
}

/// `rquickjs` 0.15 added `AsyncDisposableStack`, `DisposableStack` and
/// `SuppressedError`; the rest is what `javy` had.
#[test]
fn scripts_see_the_same_globals() {
    let seen = eval(
        &runtime(),
        "Object.getOwnPropertyNames(globalThis).sort().join(' ')",
    );
    assert_eq!(
        seen.as_deref(),
        Ok(
            "AggregateError Array ArrayBuffer AsyncDisposableStack Atomics BigInt BigInt64Array \
             BigUint64Array Boolean DataView Date DisposableStack Error EvalError Float16Array \
             Float32Array Float64Array Function Infinity Int16Array Int32Array Int8Array \
             InternalError Iterator JSON Map Math NaN Number Object Promise Proxy RangeError \
             ReferenceError Reflect RegExp Set SharedArrayBuffer String SuppressedError Symbol \
             SyntaxError TypeError URIError Uint16Array Uint32Array Uint8Array Uint8ClampedArray \
             WeakMap WeakSet console decodeURI decodeURIComponent encodeURI encodeURIComponent \
             escape eval globalThis isFinite isNaN parseFloat parseInt queueMicrotask undefined \
             unescape"
        )
    );
}

#[test]
fn values_and_errors_read_the_same() {
    let runtime = runtime();
    for (source, expected) in [
        ("Symbol('a\\ud800')", "Symbol(a\u{fffd})"),
        ("Symbol()", "Symbol()"),
        ("'\\ud800x\\udfff\\ud800'", "\u{fffd}x\u{fffd}\u{fffd}"),
        ("'\\ud83d\\ude00\\ud7ff'", "\u{1f600}\u{d7ff}"),
        ("'a\\0b'", "a\0b"),
        ("[1,'two',,null]", "1,two,,"),
        ("({})", "[object Object]"),
        ("new Date(0).toISOString()", "1970-01-01T00:00:00.000Z"),
        // The rest of the text depends on the host's time zone.
        ("/ GMT[+-]\\d{4}$/.test(String(new Date(0)))", "true"),
    ] {
        assert_eq!(eval(&runtime, source).as_deref(), Ok(expected), "{source}");
    }
    for (source, expected) in [
        ("throw 5", "5"),
        ("throw new TypeError('boom')", "Error: boom\n"),
        ("null.x", "Error: cannot read property 'x' of null\n"),
        (
            "JSON.stringify([1n])",
            "Error: BigInt are forbidden in JSON.stringify\n",
        ),
    ] {
        let error = eval(&runtime, source).expect_err(source);
        assert!(error.starts_with(expected), "{source}: {error}");
    }
}

#[test]
fn runaway_recursion_is_a_catchable_error() {
    let source = "try { (function f() { return f() })() } catch (error) { `caught ${error}` }";
    assert_eq!(
        eval(&runtime(), source).as_deref(),
        Ok("caught RangeError: Maximum call stack size exceeded")
    );
}

/// New with `rquickjs` 0.15, where neither `catch` nor `finally` sees an
/// `InternalError`.
#[test]
fn a_large_allocation_that_fails_skips_try_and_catch() {
    let grow = "let a = []; while (true) a.push(new Array(1e5).fill(1));";
    let first = runtime();
    let failure = first
        .run(|cx| cx.eval::<(), _>(format!("try {{ {grow} }} catch {{}}")))
        .expect_err("allocation");
    assert!(failure.engine_gave_out, "{failure:?}");
    assert!(
        failure.message.starts_with("Error: out of memory\n"),
        "{failure:?}"
    );

    let second = runtime();
    second
        .run(|cx| {
            cx.eval::<(), _>(format!(
                "Promise.resolve().then(() => {{ {grow} }}).catch(() => {{}})"
            ))
        })
        .expect("queued");
    let error = second.resolve_pending_jobs().expect_err("allocation");
    assert!(
        error.message.starts_with("Error: out of memory\n"),
        "{error:?}"
    );
}

/// With no room left for an error object the engine throws `null`, both when a
/// script fills the heap with small objects and when its source does not fit.
#[test]
fn a_completely_full_heap_is_reported_as_out_of_memory() {
    let source = format!(
        "(async () => {{ return 1; {} }})()",
        "a=>a;".repeat(200_000)
    );
    for source in ["let a = {}; for (;;) a = { a }", &source] {
        let failure = runtime()
            .run(|cx| cx.eval::<(), _>(source))
            .expect_err("allocation");
        assert!(failure.engine_gave_out, "{failure:?}");
        assert!(
            failure.message.starts_with("Error: out of memory"),
            "{failure:?}"
        );
    }
}

#[test]
fn cyclic_garbage_counts_against_the_heap_limit() {
    let failure = runtime()
        .run(|cx| cx.eval::<(), _>("for (let i = 0; i < 2e6; i++) { const a = {}; a.a = a }"))
        .expect_err("allocation");
    assert!(failure.engine_gave_out, "{failure:?}");
}

#[test]
fn the_configured_stack_size_decides_how_deep_a_script_can_recurse() {
    let depth = |bytes: usize| -> u32 {
        let mut config = Config::default();
        config.max_stack_size(bytes);
        let source = "let n = 0; try { (function f() { n++; f() })() } catch {} n";
        Runtime::new(config)
            .expect("runtime")
            .run(|cx| cx.eval::<u32, _>(source))
            .expect("depth")
    };
    let (small, large) = (depth(64 * 1024), depth(256 * 1024));
    assert!(large > small * 2, "{small} then {large}");
}

#[test]
fn a_script_mistake_is_not_the_engine_giving_out() {
    for source in ["async () => {", "throw new Error('mine')", "null.x"] {
        let failure = runtime()
            .run(|cx| cx.eval::<(), _>(source))
            .expect_err(source);
        assert!(!failure.engine_gave_out, "{source}: {failure:?}");
    }
}

#[test]
fn console_streams_stay_separate_and_a_throwing_argument_reaches_the_script() {
    let (log, err) = (Sink::default(), Sink::default());
    let mut config = Config::default();
    config
        .log_stream(Box::new(log.clone()))
        .err_stream(Box::new(err.clone()));
    let runtime = Runtime::new(config).expect("runtime");
    let caught = eval(
        &runtime,
        "console.log(2.3, true, { foo: 1 }, null, undefined, Symbol('s')); console.log();
         console.error('bad\\ud800');
         try { console.log('lost', { toString() { throw new Error('mine') } }); 'no throw' }
         catch (error) { error.message }",
    );
    assert_eq!(caught.as_deref(), Ok("mine"));
    assert_eq!(
        log.text(),
        "2.3 true [object Object] null undefined Symbol(s)\n\nlost "
    );
    assert_eq!(err.text(), "bad\u{fffd}\n");
}

/// Records the size of each write.
struct Widths(Rc<RefCell<Vec<usize>>>);

impl Write for Widths {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().push(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn console_hands_over_one_argument_at_a_time() {
    let widths = Rc::new(RefCell::new(Vec::new()));
    let mut config = Config::default();
    config.log_stream(Box::new(Widths(widths.clone())));
    Runtime::new(config)
        .expect("runtime")
        .run(|cx| cx.eval::<(), _>("const s = 'x'.repeat(1000); console.log(s, s, s)"))
        .expect("log");
    assert_eq!(*widths.borrow(), [1000, 1, 1000, 1, 1000, 1]);
}

#[test]
fn pending_jobs_run_past_an_unhandled_rejection() {
    let runtime = runtime();
    let source = "globalThis.ran = 0;
        Promise.resolve().then(() => { throw new Error('q') });
        Promise.resolve().then(() => { globalThis.ran += 1 }); 0";
    assert_eq!(eval(&runtime, source).as_deref(), Ok("0"));
    runtime.resolve_pending_jobs().expect("jobs");
    assert_eq!(eval(&runtime, "ran").as_deref(), Ok("1"));
}

/// `javy` said only "Job raised an exception".
#[test]
fn a_throwing_microtask_reports_its_message() {
    let runtime = runtime();
    let source = "queueMicrotask(() => { throw new Error('job') }); 0";
    assert_eq!(eval(&runtime, source).as_deref(), Ok("0"));
    let error = runtime.resolve_pending_jobs().expect_err("job error");
    assert!(error.message.starts_with("Error: job\n"), "{error:?}");
}

#[test]
fn syntax_check_reports_errors_and_never_evaluates() {
    let runtime = runtime();
    runtime
        .check_module_syntax("s.js", "globalThis.evaluated = true; export default 1;")
        .expect("valid module");
    assert_eq!(
        eval(&runtime, "typeof evaluated").as_deref(),
        Ok("undefined")
    );
    let error = runtime
        .check_module_syntax("s.js", "export default (\nasync () => {\n);")
        .expect_err("invalid module")
        .message;
    assert!(
        error.starts_with("Error: unexpected token in expression: ')'\n    at s.js:3:"),
        "{error}"
    );
}
