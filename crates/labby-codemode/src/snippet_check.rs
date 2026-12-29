//! Whether a snippet's JavaScript compiles.
//!
//! QuickJS can corrupt its own memory when an allocation is refused while it
//! parses, so the host never parses a snippet itself: a crafted one could take
//! the gateway down. A few runner processes do it, apart from the ones that run
//! scripts, and a crash there costs one check.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::error::ToolError;
use crate::js;
use crate::pool::RunnerSpawn;
use crate::protocol::{
    CODE_MODE_HEAP_SIZE_LIMIT, CodeModeRunnerInput, CodeModeRunnerOutput, RUNNER_PROTOCOL_VERSION,
    SnippetProblem,
};

/// Far above what a real snippet needs. Parsing nested closures takes time that
/// grows with the square of the source.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// Each check can hold a full engine heap.
const MAX_CHECKS_AT_ONCE: usize = 4;
/// Snippets remembered as good, so listing and running them asks no runner.
const MAX_KNOWN_GOOD: usize = 4096;
const MAX_MESSAGE_BYTES: usize = 1024;
/// Room for one reply, whose message is at most `MAX_MESSAGE_BYTES` unescaped.
const MAX_REPLY_BYTES: u64 = 64 * 1024;

static SERVES_RUNNER: OnceLock<()> = OnceLock::new();
static CHECKER_START_OBSERVER: OnceLock<fn()> = OnceLock::new();
static CHECKS: Mutex<Checks> = Mutex::new(Checks {
    running: 0,
    terminal_closed: false,
    idle: None,
    known_good: VecDeque::new(),
});
static CHECK_ENDED: Condvar = Condvar::new();
// A checker dropped through the normal cache/failure path has no joined
// relay receipt. Never erase this uncertainty in a later successful CLI check.
static CHECKER_EXIT_UNOBSERVED: AtomicBool = AtomicBool::new(false);

struct Checks {
    running: usize,
    terminal_closed: bool,
    /// Kept for the next check, so a listing starts one process and not one for
    /// each snippet.
    idle: Option<Checker>,
    /// The most recently used last.
    known_good: VecDeque<[u8; 32]>,
}

impl Checks {
    fn is_known_good(&mut self, digest: &[u8; 32]) -> bool {
        let Some(index) = self.known_good.iter().position(|known| known == digest) else {
            return false;
        };
        self.known_good.remove(index);
        self.known_good.push_back(*digest);
        true
    }

    fn remember_good(&mut self, digest: [u8; 32]) {
        // Another caller may have checked the same code meanwhile.
        if self.is_known_good(&digest) {
            return;
        }
        if self.known_good.len() == MAX_KNOWN_GOOD {
            self.known_good.pop_front();
        }
        self.known_good.push_back(digest);
    }
}

/// Tell this crate that the current executable serves `internal
/// code-mode-runner`. Every binary that does must call this before it handles a
/// snippet. Without it a debug build, such as a test binary, parses snippets in
/// process and a release build refuses to check them.
pub fn check_snippets_in_runner() {
    SERVES_RUNNER.get_or_init(|| ());
}

/// Host observer of an actual parser process start. Pure metadata lookup
/// and an existing idle checker do not invoke it.
pub fn set_snippet_checker_start_observer(observer: fn()) {
    let _ = CHECKER_START_OBSERVER.set(observer);
}

/// Explicit terminal operation for a completed, standalone local CLI store
/// command only. Do not call on a daemon: normal daemon checks intentionally
/// retain an idle parser. Fence new parser work, reap the exact idle child
/// and join its pipe relay. A busy/prior unobserved checker refuses proof.
pub fn finish_local_snippet_checks() -> bool {
    let idle = {
        let mut state = checks();
        if state.running != 0 || state.terminal_closed {
            return false;
        }
        state.terminal_closed = true;
        CHECK_ENDED.notify_all();
        state.idle.take()
    };
    let observed = idle.is_none_or(Checker::finish_for_receipt);
    observed && !CHECKER_EXIT_UNOBSERVED.load(Ordering::Acquire)
}

/// When a check asked for now gives up on its turn or on a runner that is ready.
pub(crate) fn start_deadline() -> Instant {
    Instant::now() + CHECK_TIMEOUT
}

/// Check that `code` compiles, without running it. Blocks until `start_deadline`
/// at most to get a runner, and then for up to [`CHECK_TIMEOUT`].
pub(crate) fn check(code: &str, start_deadline: Instant) -> Result<(), ToolError> {
    if SERVES_RUNNER.get().is_none() {
        if cfg!(debug_assertions) {
            return verdict(compile(code));
        }
        return Err(failed("is not set up in this program"));
    }
    let digest: [u8; 32] = Sha256::digest(code.as_bytes()).into();
    if checks().is_known_good(&digest) {
        return Ok(());
    }
    let problem = check_in_runner(code, start_deadline, RunnerSpawn::try_default)?;
    if problem.is_none() {
        checks().remember_good(digest);
    }
    verdict(problem)
}

fn check_in_runner(
    code: &str,
    start_deadline: Instant,
    spawn: impl FnOnce() -> Result<RunnerSpawn, ToolError>,
) -> Result<Option<SnippetProblem>, ToolError> {
    let _slot = Slot::take(start_deadline)?;
    let idle = checks().idle.take();
    let mut checker = match idle.and_then(Checker::if_running) {
        Some(checker) => checker,
        // A listing whose runners hang must not start one for each snippet.
        None if Instant::now() >= start_deadline => return Err(busy()),
        None => Checker::start(&spawn()?, start_deadline)?,
    };
    let problem = checker.check(code, CHECK_TIMEOUT)?;
    // Running out of memory may have damaged a runner that did not crash, so
    // that one is not used again.
    if !problem.as_ref().is_some_and(|it| it.engine_gave_out) {
        // Dropping a runner waits for its exit, which must not hold the lock.
        let spare = checks().idle.replace(checker);
        drop(spare);
    }
    Ok(problem)
}

fn busy() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "rate_limited".to_string(),
        message: "too many snippets are being checked; try again shortly".to_string(),
    }
}

/// Nothing panics while it holds this lock, and its state is valid throughout.
fn checks() -> MutexGuard<'static, Checks> {
    CHECKS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The right to run one check, given back on drop.
struct Slot;

impl Slot {
    fn take(deadline: Instant) -> Result<Self, ToolError> {
        let wait = deadline.saturating_duration_since(Instant::now());
        let (mut checks, wait) = CHECK_ENDED
            .wait_timeout_while(checks(), wait, |checks| {
                !checks.terminal_closed && checks.running == MAX_CHECKS_AT_ONCE
            })
            .unwrap_or_else(PoisonError::into_inner);
        if wait.timed_out() || checks.terminal_closed {
            return Err(busy());
        }
        checks.running += 1;
        Ok(Self)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        checks().running -= 1;
        CHECK_ENDED.notify_one();
    }
}

/// A runner process that only checks snippets, killed and reaped on drop.
struct Checker {
    runner: Child,
    requests: Option<Sender<Vec<u8>>>,
    /// Closed once the runner stopped answering.
    replies: Receiver<String>,
    relay: Option<std::thread::JoinHandle<()>>,
    terminal_cleanup_attempted: bool,
}

impl Checker {
    fn start(spawn: &RunnerSpawn, deadline: Instant) -> Result<Self, ToolError> {
        if let Some(observer) = CHECKER_START_OBSERVER.get() {
            observer();
        }
        let runner = Command::new(&spawn.program)
            .args(&spawn.args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| failed(&format!("could not start: {error}")))?;
        let (requests, request_queue) = mpsc::channel();
        let (reply_queue, replies) = mpsc::channel();
        let mut checker = Self {
            runner,
            requests: Some(requests),
            replies,
            relay: None,
            terminal_cleanup_attempted: false,
        };
        let (Some(stdin), Some(stdout)) =
            (checker.runner.stdin.take(), checker.runner.stdout.take())
        else {
            return Err(failed("has no pipes"));
        };
        // Pipes have no deadline of their own. Killing the runner ends this
        // thread, and so does dropping `requests`.
        checker.relay = Some(
            std::thread::Builder::new()
                .name("snippet-check".to_string())
                .spawn(move || relay(stdin, stdout, &request_queue, &reply_queue))
                .map_err(|error| failed(&format!("could not be read: {error}")))?,
        );
        let timeout = deadline.saturating_duration_since(Instant::now());
        match checker.ask(&CodeModeRunnerInput::ProtocolVersion, timeout)? {
            CodeModeRunnerOutput::ProtocolVersion {
                version: RUNNER_PROTOCOL_VERSION,
            } => Ok(checker),
            _ => Err(ToolError::Sdk {
                sdk_kind: "runner_version_mismatch".to_string(),
                message: format!(
                    "the snippet check's runner did not confirm wire protocol version \
                     {RUNNER_PROTOCOL_VERSION}"
                ),
            }),
        }
    }

    /// Close only this exact idle checker. The parser never evaluates the
    /// snippet body. Closing its request pipe wakes an idle relay; reaping the
    /// actual child closes its response pipe. A missing/late relay is unknown.
    fn finish_for_receipt(mut self) -> bool {
        // Unlike ordinary failure cleanup, this follows already completed
        // user work, so it must never block indefinitely on child exit.
        self.terminal_cleanup_attempted = true;
        drop(self.requests.take());
        self.runner.kill().ok();
        let deadline = Instant::now() + Duration::from_secs(2);
        let observed = poll_until(deadline, || match self.runner.try_wait() {
            Ok(Some(_)) => Some(true),
            Ok(None) => None,
            Err(_) => Some(false),
        }) && self.relay.take().is_some_and(|relay| {
            poll_until(deadline, || relay.is_finished().then_some(true)) && relay.join().is_ok()
        });
        if !observed {
            // Drop must not fall back to an unbounded wait. The durable
            // direct owner stays unresolved and no terminal receipt is made.
            CHECKER_EXIT_UNOBSERVED.store(true, Ordering::Release);
        }
        observed
    }

    /// One that died while it was idle says nothing about the next snippet.
    fn if_running(mut self) -> Option<Self> {
        matches!(self.runner.try_wait(), Ok(None)).then_some(self)
    }

    fn check(
        &mut self,
        code: &str,
        timeout: Duration,
    ) -> Result<Option<SnippetProblem>, ToolError> {
        let request = CodeModeRunnerInput::Check {
            code: code.to_string(),
        };
        match self.ask(&request, timeout) {
            Ok(CodeModeRunnerOutput::Checked { problem }) => Ok(problem),
            Ok(_) => Err(failed("sent an unexpected reply")),
            Err(error) if error.kind() == "timeout" => Err(took_too_long(timeout)),
            Err(error) => Err(error),
        }
    }

    fn ask(
        &mut self,
        request: &CodeModeRunnerInput,
        timeout: Duration,
    ) -> Result<CodeModeRunnerOutput, ToolError> {
        let mut request =
            serde_json::to_vec(request).map_err(|error| failed(&error.to_string()))?;
        request.push(b'\n');
        // A closed queue means the runner died, which the missing reply says.
        let Some(requests) = self.requests.as_ref() else {
            return Err(failed("is closing"));
        };
        requests.send(request).ok();
        match self.replies.recv_timeout(timeout) {
            Ok(reply) => {
                serde_json::from_str(&reply).map_err(|_| failed("sent an unexpected reply"))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(ToolError::Sdk {
                sdk_kind: "timeout".to_string(),
                message: "the snippet check's runner did not answer in time".to_string(),
            }),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.runner.kill().ok();
                Err(failed(&match self.runner.wait() {
                    Ok(status) => format!("stopped without a reply ({status})"),
                    Err(error) => format!("stopped without a reply: {error}"),
                }))
            }
        }
    }
}

/// Bounded terminal observation: unknown or timed-out work never qualifies.
fn poll_until(deadline: Instant, mut observe: impl FnMut() -> Option<bool>) -> bool {
    loop {
        if let Some(observed) = observe() {
            return observed;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

impl Drop for Checker {
    fn drop(&mut self) {
        if !self.terminal_cleanup_attempted {
            // Preserve the ordinary checker cache/failure cleanup behavior;
            // it is not a joined relay receipt and can never qualify a
            // later standalone terminal observation.
            CHECKER_EXIT_UNOBSERVED.store(true, Ordering::Release);
            self.runner.kill().ok();
            self.runner.wait().ok();
        }
    }
}

/// Pass each request to the runner and its one-line answer back, until either
/// side is gone.
fn relay(
    mut stdin: ChildStdin,
    stdout: ChildStdout,
    requests: &Receiver<Vec<u8>>,
    replies: &Sender<String>,
) {
    let mut stdout = BufReader::new(stdout);
    while let Ok(request) = requests.recv() {
        let mut reply = String::new();
        if stdin.write_all(&request).is_err()
            || !matches!(
                stdout.by_ref().take(MAX_REPLY_BYTES).read_line(&mut reply),
                Ok(1..)
            )
            || replies.send(reply).is_err()
        {
            return;
        }
    }
}

/// Parse `code` with the engine and the limits that run it, never evaluating it.
pub(crate) fn compile(code: &str) -> Option<SnippetProblem> {
    let mut config = js::Config::default();
    config.memory_limit(CODE_MODE_HEAP_SIZE_LIMIT);
    let runtime = match js::Runtime::new(config) {
        Ok(runtime) => runtime,
        Err(error) => {
            return Some(SnippetProblem {
                message: error.to_string(),
                engine_gave_out: true,
            });
        }
    };
    // Keep generated delimiters on their own lines. A valid snippet may end
    // in a // comment, which must not consume the validator's closing `);`.
    let source = format!("export default (\n{code}\n);");
    let failure = runtime
        .check_module_syntax("snippet-validation.js", &source)
        .err()?;
    let mut message = failure.message;
    if message.len() > MAX_MESSAGE_BYTES {
        message.truncate(message.floor_char_boundary(MAX_MESSAGE_BYTES));
        message.push_str("...");
    }
    // A `RangeError`, which a parser only throws for source nested too deeply.
    let too_deep = message.starts_with("Error: Maximum call stack size exceeded");
    Some(SnippetProblem {
        message,
        engine_gave_out: failure.engine_gave_out || too_deep,
    })
}

/// The runner was ready, so the time most likely went into this snippet, and the
/// caller sees an `invalid_param` as for any other fault in it. But a busy or
/// suspended host looks the same, so it is not a [`ToolError::InvalidParam`],
/// which a listing would remember for good as the snippet's own fault.
pub(crate) fn took_too_long(timeout: Duration) -> ToolError {
    let message = format!(
        "snippet takes longer than {} seconds to check; if the server is busy, try again",
        timeout.as_secs()
    );
    let extra = serde_json::Map::from_iter([("param".to_string(), "body".into())]);
    ToolError::contract("invalid_param", message, extra, None, None, None)
}

fn verdict(problem: Option<SnippetProblem>) -> Result<(), ToolError> {
    let Some(problem) = problem else {
        return Ok(());
    };
    let summary = if problem.engine_gave_out {
        "snippet is too large or nested too deeply to check"
    } else {
        "snippet JavaScript is invalid"
    };
    Err(ToolError::InvalidParam {
        message: format!("{summary}: {}", problem.message),
        param: "body".to_string(),
    })
}

fn failed(reason: &str) -> ToolError {
    ToolError::internal_message(format!("the snippet check's runner {reason}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> RunnerSpawn {
        RunnerSpawn {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
        }
    }

    /// A stand-in runner that confirms the protocol version, then runs `then`.
    fn stand_in(then: &str) -> RunnerSpawn {
        shell(&format!(
            r#"read -r _; echo '{{"type":"protocol_version","version":{RUNNER_PROTOCOL_VERSION}}}'; {then}"#
        ))
    }

    fn checker(then: &str) -> Checker {
        Checker::start(&stand_in(then), start_deadline()).expect("the stand-in starts")
    }

    #[test]
    fn a_runner_that_never_answers_is_given_up_on_and_reaped() {
        let mut checker = checker("exec sleep 60");
        let error = checker
            .check("async () => 1", Duration::from_secs(1))
            .expect_err("no answer");
        assert_eq!(error.kind(), "invalid_param");
        assert_eq!(
            error.to_string(),
            took_too_long(Duration::from_secs(1)).to_string()
        );
        assert!(!matches!(error, ToolError::InvalidParam { .. }));
        assert!(
            error
                .to_string()
                .contains("snippet takes longer than 1 seconds to check"),
            "{error}"
        );
        let pid = nix::unistd::Pid::from_raw(checker.runner.id().try_into().expect("a pid"));
        assert!(nix::sys::signal::kill(pid, None).is_ok(), "still running");
        drop(checker);
        assert!(
            nix::sys::signal::kill(pid, None).is_err(),
            "gone, no zombie"
        );
    }

    /// One test, because it owns the idle runner all checks share.
    #[test]
    fn an_idle_runner_is_reused_unless_it_died() {
        let good = r#"while read -r _; do echo '{"type":"checked","problem":null}'; done"#;
        let start = || Ok(stand_in(good));
        let no_start = || Err(failed("was not to be started"));

        let mut dead = checker("exec sleep 60");
        dead.runner.kill().expect("killed");
        dead.runner.wait().expect("reaped");
        checks().idle = Some(dead);
        let found = check_in_runner("async () => 1", start_deadline(), start);
        assert!(found.expect("a new runner answers").is_none());

        let found = check_in_runner("async () => 2", start_deadline(), no_start);
        assert!(found.expect("that runner answers again").is_none());

        // Past the deadline a runner that is ready still serves, and none is started.
        let found = check_in_runner("async () => 3", Instant::now(), no_start);
        assert!(found.expect("it is ready").is_none());
        drop(checks().idle.take());
        let error = check_in_runner("async () => 4", Instant::now(), no_start)
            .expect_err("nothing is ready");
        assert_eq!(error.kind(), "rate_limited");
        assert_eq!(checks().running, 0);
    }

    #[test]
    fn a_runner_that_never_gets_ready_is_given_up_on() {
        let deadline = Instant::now() + Duration::from_millis(200);
        let error = Checker::start(&shell("exec sleep 60"), deadline)
            .err()
            .expect("not ready");
        assert_eq!(error.kind(), "timeout");
    }

    #[test]
    fn the_list_of_good_snippets_forgets_the_least_recently_used() {
        let digest = |n: usize| {
            let mut digest = [0; 32];
            digest[..8].copy_from_slice(&n.to_le_bytes());
            digest
        };
        let mut checks = Checks {
            running: 0,
            terminal_closed: false,
            idle: None,
            known_good: VecDeque::new(),
        };
        for n in 0..MAX_KNOWN_GOOD {
            checks.remember_good(digest(n));
        }
        checks.remember_good(digest(0));
        assert_eq!(checks.known_good.len(), MAX_KNOWN_GOOD, "no duplicate");
        checks.remember_good(digest(MAX_KNOWN_GOOD));
        assert_eq!(checks.known_good.len(), MAX_KNOWN_GOOD);
        assert!(checks.is_known_good(&digest(0)));
        assert!(!checks.is_known_good(&digest(1)));
    }

    #[test]
    fn a_runner_that_dies_says_how() {
        let error = checker("read -r _; exit 7")
            .check("async () => 1", CHECK_TIMEOUT)
            .expect_err("no answer");
        assert_eq!(error.kind(), "internal_error");
        assert!(
            error
                .to_string()
                .contains("the snippet check's runner stopped without a reply (exit status: 7)"),
            "{error}"
        );
    }

    #[test]
    fn a_runner_from_another_version_is_refused() {
        let spawn =
            shell(r#"read -r _; echo '{"type":"protocol_version","version":1}'; exec sleep 60"#);
        let error = Checker::start(&spawn, start_deadline())
            .err()
            .expect("version 1 lacks checks");
        assert_eq!(error.kind(), "runner_version_mismatch");
    }
}

#[cfg(all(test, unix))]
#[path = "snippet_check_local_receipt_tests.rs"]
mod local_receipt_tests;
