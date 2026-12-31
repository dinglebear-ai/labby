//! The QuickJS runtime behind Code Mode.
//!
//! A thin, safe layer over `rquickjs`. Labby used the `javy` crate for this
//! until RUSTSEC-2026-0709: every published `javy` pins an engine older than
//! the fixed `rquickjs-sys` 0.15.0. It keeps `javy`'s limits and its choice
//! of globals; the newer engine adds a few of its own.

use std::io::Write;

use labby_js_heap::{CappedHeap, HeapStatus};
use rquickjs::context::intrinsic;
use rquickjs::convert::Coerced;
use rquickjs::function::MutFn;
use rquickjs::prelude::Rest;
use rquickjs::{
    Context, Ctx, Error, Exception, FromJs, Function, Module, Object, String as JsString, Type,
    Value, WriteOptions,
};

/// Builtins beyond the ECMAScript base objects. `WeakRef` (which also brings
/// `FinalizationRegistry`), `Performance` and `DOMException` stay out: scripts
/// have never had them, and each one is more engine surface to trust.
type Intrinsics = (
    intrinsic::Date,
    intrinsic::Eval,
    intrinsic::RegExpCompiler,
    intrinsic::RegExp,
    intrinsic::Json,
    intrinsic::Proxy,
    intrinsic::MapSet,
    intrinsic::TypedArrays,
    intrinsic::Promise,
);

/// Limits and `console` destinations for one [`Runtime`].
pub(crate) struct Config {
    memory_limit: usize,
    max_stack_size: usize,
    log_stream: Box<dyn Write>,
    err_stream: Box<dyn Write>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            memory_limit: usize::MAX,
            max_stack_size: crate::protocol::CODE_MODE_STACK_SIZE_LIMIT,
            log_stream: Box::new(std::io::stdout()),
            err_stream: Box::new(std::io::stderr()),
        }
    }
}

impl Config {
    pub(crate) fn memory_limit(&mut self, bytes: usize) -> &mut Self {
        self.memory_limit = bytes;
        self
    }

    pub(crate) fn max_stack_size(&mut self, bytes: usize) -> &mut Self {
        self.max_stack_size = bytes;
        self
    }

    pub(crate) fn log_stream(&mut self, stream: Box<dyn Write>) -> &mut Self {
        self.log_stream = stream;
        self
    }

    pub(crate) fn err_stream(&mut self, stream: Box<dyn Write>) -> &mut Self {
        self.err_stream = stream;
        self
    }
}

/// Why a call into the engine failed.
#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) message: String,
    /// The engine threw an `InternalError`, or had no memory left to throw one.
    /// Running out of memory is the usual cause. `try` cannot catch an
    /// `InternalError`, though a promise executor turns it into a rejection.
    pub(crate) engine_gave_out: bool,
}

impl Failure {
    fn out_of_memory() -> Self {
        Self {
            message: OUT_OF_MEMORY.to_string(),
            engine_gave_out: true,
        }
    }
}

pub(crate) const OUT_OF_MEMORY: &str = "Error: out of memory";

/// One JavaScript engine instance with a single context, freed on drop.
pub(crate) struct Runtime {
    context: Context,
    heap: HeapStatus,
}

impl Runtime {
    pub(crate) fn new(config: Config) -> rquickjs::Result<Self> {
        let (heap, status) = CappedHeap::new(config.memory_limit);
        let runtime = rquickjs::Runtime::new_with_alloc(heap)?;
        // The heap limit bounds a run, so the cycle collector stays off until
        // the runtime is freed. Cyclic garbage counts against the limit.
        runtime.set_gc_threshold(usize::MAX);
        runtime.set_max_stack_size(config.max_stack_size);
        let context = Context::custom::<Intrinsics>(&runtime)?;
        context.with(|cx| install_console(&cx, config.log_stream, config.err_stream))?;
        Ok(Self {
            context,
            heap: status,
        })
    }

    /// For tests that look at engine values directly; use [`Runtime::run`].
    #[cfg(test)]
    pub(crate) fn context(&self) -> &Context {
        &self.context
    }

    /// Whether the engine was ever refused memory.
    pub(crate) fn ran_out_of_memory(&self) -> bool {
        self.heap.ran_out()
    }

    /// Call into the engine, turning a thrown exception into its text.
    pub(crate) fn run<T>(
        &self,
        work: impl for<'js> FnOnce(Ctx<'js>) -> rquickjs::Result<T>,
    ) -> Result<T, Failure> {
        self.context
            .with(|cx| work(cx.clone()).map_err(|error| self.failure(&cx, error)))
    }

    /// Run queued promise jobs until none are left or one throws.
    pub(crate) fn resolve_pending_jobs(&self) -> Result<(), Failure> {
        self.context.with(|cx| {
            cx.drain_jobs().map_err(|job| match job.into_value(&cx) {
                Ok(thrown) => self.describe(&cx, thrown),
                Err(error) => self.failure(&cx, error),
            })
        })
    }

    /// [`Runtime::run`] for work that parses. A parser that is refused memory can
    /// carry on and blame the source for the result.
    pub(crate) fn parse<T>(
        &self,
        work: impl for<'js> FnOnce(Ctx<'js>) -> rquickjs::Result<T>,
    ) -> Result<T, Failure> {
        self.run(work).map_err(|failure| {
            if self.ran_out_of_memory() && !failure.engine_gave_out {
                Failure::out_of_memory()
            } else {
                failure
            }
        })
    }

    /// Parse `source` as a module without evaluating it.
    pub(crate) fn check_module_syntax(&self, name: &str, source: &str) -> Result<(), Failure> {
        self.parse(|cx| {
            Module::declare(cx, name, source)?.write(WriteOptions::default())?;
            Ok(())
        })?;
        if self.ran_out_of_memory() {
            return Err(Failure::out_of_memory());
        }
        Ok(())
    }

    /// Describe an engine error, taking the pending exception if there is one.
    pub(crate) fn failure(&self, cx: &Ctx<'_>, error: Error) -> Failure {
        if error.is_exception() {
            self.describe(cx, cx.catch())
        } else {
            Failure {
                message: error.to_string(),
                engine_gave_out: false,
            }
        }
    }

    fn describe<'js>(&self, cx: &Ctx<'js>, thrown: Value<'js>) -> Failure {
        let engine_gave_out = thrown.is_uncatchable_error();
        let message = match thrown.clone().into_exception() {
            Some(exception) => exception.to_string(),
            None => {
                val_to_string(cx, thrown.clone()).unwrap_or_else(|_| "Internal error".to_string())
            }
        };
        // What the engine throws when it has no room left for the error or for its
        // message. A script that recovered from a refusal and then throws `null`
        // itself looks the same.
        let no_room = thrown.is_null()
            || thrown.type_of() == Type::Uninitialized
            || engine_gave_out
                && matches!(
                    message.lines().next().unwrap_or_default().trim_end(),
                    "Error:" | "Error: Invalid error message"
                );
        if self.ran_out_of_memory() && no_room {
            return Failure::out_of_memory();
        }
        Failure {
            message,
            engine_gave_out,
        }
    }
}

fn install_console(
    cx: &Ctx<'_>,
    log_stream: Box<dyn Write>,
    err_stream: Box<dyn Write>,
) -> rquickjs::Result<()> {
    let console = Object::new(cx.clone())?;
    for (name, stream) in [("log", log_stream), ("error", err_stream)] {
        let print = MutFn::new(console_printer(stream));
        console.set(name, Function::new(cx.clone(), print)?)?;
    }
    cx.globals().set("console", console)
}

/// A named return type, because a closure cannot tie both arguments to one `'js`.
fn console_printer(
    mut stream: Box<dyn Write>,
) -> impl for<'js> FnMut(Ctx<'js>, Rest<Value<'js>>) -> rquickjs::Result<()> {
    move |cx, args| write_line(&cx, args, &mut stream)
}

/// Written one argument at a time, so a line of many large values never exists
/// in memory at once: only the stream decides how much to keep.
fn write_line<'js>(
    cx: &Ctx<'js>,
    args: Rest<Value<'js>>,
    stream: &mut dyn Write,
) -> rquickjs::Result<()> {
    let mut write = |text: &str| {
        stream
            .write_all(text.as_bytes())
            .map_err(|error| throw(cx, &error.to_string()))
    };
    for (index, value) in args.into_inner().into_iter().enumerate() {
        if index != 0 {
            write(" ")?;
        }
        write(&val_to_string(cx, value)?)?;
    }
    write("\n")
}

/// Read JSON that the engine wrote. It writes half of a surrogate pair, which a
/// script gets by cutting an emoji in two, as an escape that names no character.
/// Those become U+FFFD, as they do in [`val_to_string`].
pub(crate) fn parse_json(text: &str) -> serde_json::Result<serde_json::Value> {
    serde_json::from_str(text).or_else(|error| {
        let replaced = replace_lone_surrogates(text);
        serde_json::from_str(&replaced).map_err(|_| error)
    })
}

/// The engine escapes only the halves that stand alone.
fn replace_lone_surrogates(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut rest = json;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let len = match rest.as_bytes() {
            [
                _,
                b'u',
                b'd' | b'D',
                b'8'..=b'9' | b'a'..=b'f' | b'A'..=b'F',
                _,
                _,
                ..,
            ] => {
                out.push('\u{FFFD}');
                6
            }
            _ => {
                let len = 2.min(rest.len());
                out.push_str(&rest[..len]);
                len
            }
        };
        rest = &rest[len..];
    }
    out + rest
}

/// JavaScript's `String(value)`. Lone surrogates become U+FFFD.
pub(crate) fn val_to_string<'js>(cx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<String> {
    if let Some(symbol) = value.as_symbol() {
        let description = match symbol.description()?.into_string() {
            Some(text) => to_string_lossy(text)?,
            None => String::new(),
        };
        return Ok(format!("Symbol({description})"));
    }
    to_string_lossy(Coerced::<JsString<'js>>::from_js(cx, value)?.0)
}

/// rquickjs's own `to_string_lossy` writes three U+FFFD for one lone surrogate,
/// one for each of its bytes. Only `0xED` starts one, so count that byte alone.
fn to_string_lossy(text: JsString<'_>) -> rquickjs::Result<String> {
    let text = text.to_cstring()?;
    let mut out = String::with_capacity(text.as_bytes().len());
    for chunk in text.as_bytes().utf8_chunks() {
        out.push_str(chunk.valid());
        if chunk.invalid().first() == Some(&0xED) {
            out.push(char::REPLACEMENT_CHARACTER);
        }
    }
    Ok(out)
}

/// Throw `Error(message)` into the running script.
pub(crate) fn throw(cx: &Ctx<'_>, message: &str) -> Error {
    match Exception::from_message(cx.clone(), message) {
        Ok(exception) => cx.throw(exception.into_value()),
        Err(error) => error,
    }
}

#[cfg(test)]
#[path = "js/tests.rs"]
mod tests;
