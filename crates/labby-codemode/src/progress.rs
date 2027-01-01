//! What a Code Mode run is doing right now, for whoever is waiting on it.
//!
//! A surface installs one [`RunProgress`] on the [`crate::CodeModeBroker`] and
//! reads [`RunProgress::status`] when it wants to tell its caller something.
//! The run only ever updates this state in memory: reporting never blocks the
//! script, a slow reader never queues anything, and nothing here asks a
//! question (see [`crate::input`] for that direction).
//!
//! The text names the current `codemode.step`, the tool call most recently
//! heard from, and that server's own progress. It never includes call
//! arguments or results.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use labby_runtime::redact::{SANITIZE_TRUNCATION_MARKER, sanitize_error_text};

/// Longest step name, tool id or server message shown in a status.
const MAX_PART_CHARS: usize = 160;
/// Most of such a text that is looked at. A server may send megabytes, and its
/// connection carries other callers' answers too.
const MAX_INSPECTED_BYTES: usize = 4 * 1024;
/// Open steps named at once.
const MAX_STEPS_SHOWN: usize = 3;
/// A larger count is not shown; it would only print a wall of digits.
const MAX_COUNT: f64 = 1e15;

#[derive(Debug)]
struct ActiveCall {
    label: String,
    detail: Option<String>,
    /// Order of the last news about this call; the newest one is shown.
    heard: u64,
    asking: Option<Asker>,
}

/// Whose question a call waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asker {
    /// Labby itself, for example to sign in to a server.
    Labby,
    /// The server that the call went to.
    Server,
}

#[derive(Debug, Default)]
struct State {
    /// Open `codemode.step` boundaries by runner sequence number, so the
    /// outermost or oldest one comes first.
    steps: BTreeMap<u64, String>,
    calls: BTreeMap<u64, ActiveCall>,
    finished_calls: u64,
    clock: u64,
    /// The run this one reports for, see [`RunProgress::follow`].
    following: Option<RunProgress>,
}

/// Shared, cheaply cloned progress of one run.
#[derive(Debug, Clone, Default)]
pub struct RunProgress {
    state: Arc<Mutex<State>>,
}

impl RunProgress {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One line for a person: what the run is doing now.
    #[must_use]
    pub fn status(&self) -> String {
        let following = self.lock().following.clone();
        if let Some(run) = following {
            return run.status();
        }
        let state = self.lock();
        let mut parts = Vec::new();
        // A question holds the run up, so it goes before any other news.
        let shown = state
            .calls
            .values()
            .max_by_key(|call| (call.asking.is_some(), call.heard));
        if let Some((asker, label)) = shown.and_then(|call| Some((call.asking?, &call.label))) {
            parts.push(match asker {
                Asker::Labby => "Labby is waiting for your answer".to_owned(),
                Asker::Server => format!("{label} is waiting for your answer"),
            });
        }
        // The runner does not say which step a call belongs to, so all open
        // ones are named rather than pairing the call with a wrong one.
        if !state.steps.is_empty() {
            let named: Vec<_> = state
                .steps
                .values()
                .take(MAX_STEPS_SHOWN)
                .cloned()
                .collect();
            let mut steps = named.join(" + ");
            if state.steps.len() > MAX_STEPS_SHOWN {
                let _ = write!(steps, " + {} more", state.steps.len() - MAX_STEPS_SHOWN);
            }
            parts.push(steps);
        }
        if let Some(call) = shown.filter(|call| call.asking != Some(Asker::Server)) {
            parts.push(match &call.detail {
                Some(detail) => format!("{} {detail}", call.label),
                None => call.label.clone(),
            });
        }
        if parts.is_empty() {
            parts.push("Running the script".to_owned());
        }
        if state.calls.len() > 1 {
            parts.push(format!("{} more running", state.calls.len() - 1));
        }
        match state.finished_calls {
            0 => {}
            1 => parts.push("1 call done".to_owned()),
            done => parts.push(format!("{done} calls done")),
        }
        parts.join(" · ")
    }

    /// Report `run` instead of this one. A request that picks up a run
    /// started by another request reports that run.
    pub fn follow(&self, run: &Self) {
        if !Arc::ptr_eq(&self.state, &run.state) {
            self.lock().following = Some(run.clone());
        }
    }

    /// Report this run itself again after [`Self::follow`].
    pub fn unfollow(&self) {
        self.lock().following = None;
    }

    pub(crate) fn step_started(&self, seq: u64, name: &str) {
        self.lock().steps.insert(seq, one_line(name));
    }

    pub(crate) fn step_ended(&self, seq: u64) {
        self.lock().steps.remove(&seq);
    }

    /// Show `label` as running until the returned guard drops.
    pub(crate) fn call_started(&self, seq: u64, label: &str) -> ActiveCallGuard {
        let mut state = self.lock();
        state.clock += 1;
        let heard = state.clock;
        state.calls.insert(
            seq,
            ActiveCall {
                label: one_line(label),
                detail: None,
                heard,
                asking: None,
            },
        );
        drop(state);
        ActiveCallGuard(CallProgress {
            run: self.clone(),
            seq,
        })
    }
}

/// Handle a host uses to pass on a server's own progress for one call.
#[derive(Debug, Clone)]
pub struct CallProgress {
    run: RunProgress,
    seq: u64,
}

impl CallProgress {
    /// Record the server's latest progress. A report for a call that has
    /// already ended is ignored. `message` is the server's own text, so it is
    /// redacted, cut and kept to one line.
    pub fn report(&self, progress: f64, total: Option<f64>, message: Option<&str>) {
        let mut detail = match total.filter(|total| (0.1..MAX_COUNT).contains(total)) {
            Some(total) if progress.abs() < MAX_COUNT => {
                format!("{}/{}", number(progress), number(total))
            }
            _ => String::new(),
        };
        // It is shown in brackets, so it may not close them itself.
        let message = message
            .map(|message| one_line(message).replace('(', "[").replace(')', "]"))
            .filter(|message| !message.is_empty());
        if let Some(message) = message {
            if detail.is_empty() {
                let _ = write!(detail, "({message})");
            } else {
                let _ = write!(detail, " ({message})");
            }
        }
        let mut state = self.run.lock();
        state.clock += 1;
        let heard = state.clock;
        if let Some(call) = state.calls.get_mut(&self.seq) {
            call.heard = heard;
            if !detail.is_empty() {
                call.detail = Some(detail);
            }
        }
    }

    /// A call of `run` shown as `label` until the returned value drops, for a
    /// host's or surface's tests.
    #[doc(hidden)]
    #[must_use]
    pub fn for_test(run: &RunProgress, label: &str) -> (Self, impl Drop + Send + use<>) {
        let seq = run.lock().clock;
        let guard = run.call_started(seq, label);
        (guard.handle(), guard)
    }

    /// Say that this call waits for a person until the guard drops.
    pub(crate) fn waiting(&self, asker: Asker) -> WaitingGuard {
        self.set_asking(Some(asker));
        WaitingGuard(self.clone())
    }

    fn set_asking(&self, asking: Option<Asker>) {
        if let Some(call) = self.run.lock().calls.get_mut(&self.seq) {
            call.asking = asking;
        }
    }
}

/// Ends a call's entry when the call finishes or is dropped.
#[derive(Debug)]
pub(crate) struct ActiveCallGuard(CallProgress);

impl ActiveCallGuard {
    pub(crate) fn handle(&self) -> CallProgress {
        self.0.clone()
    }
}

impl Drop for ActiveCallGuard {
    fn drop(&mut self) {
        let mut state = self.0.run.lock();
        if state.calls.remove(&self.0.seq).is_some() {
            state.finished_calls += 1;
        }
    }
}

#[derive(Debug)]
pub(crate) struct WaitingGuard(CallProgress);

impl Drop for WaitingGuard {
    fn drop(&mut self) {
        self.0.set_asking(None);
    }
}

/// How a call of the runner's reserved bridge is shown: only the ones that
/// reach a server and can be slow.
pub(crate) fn internal_call_label(id: &str) -> Option<&'static str> {
    match id.split_once("::")?.1 {
        "read_resource" => Some("codemode.readResource"),
        "list_resources" => Some("codemode.listResources"),
        "get_prompt" => Some("codemode.getPrompt"),
        "read_skill" => Some("codemode.readSkill"),
        _ => None,
    }
}

/// `text` as one short line without secrets, invisible characters or anything
/// that looks like the `·` between the parts of a status.
fn one_line(text: &str) -> String {
    let mut head = &text[..text.floor_char_boundary(MAX_INSPECTED_BYTES)];
    let mut cut = head.len() < text.len();
    if cut {
        // Half a word could be half a secret, which redaction would miss.
        head = &head[..head.rfind(char::is_whitespace).unwrap_or(0)];
    }
    let clean: String = head
        .chars()
        .filter(|ch| !is_invisible(*ch))
        .map(|ch| match ch {
            '\u{00B7}' | '\u{0387}' | '\u{2022}' | '\u{2027}' | '\u{2219}' | '\u{22C5}'
            | '\u{30FB}' | '\u{FF65}' => '-',
            other => other,
        })
        .collect();
    let flat = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    // Redact all of it and only then shorten it, for the same reason.
    let redacted = sanitize_error_text(&flat, MAX_INSPECTED_BYTES);
    let mut rest = redacted.chars();
    let mut line: String = rest.by_ref().take(MAX_PART_CHARS).collect();
    cut |= rest.next().is_some();
    if cut {
        line.push_str(SANITIZE_TRUNCATION_MARKER);
    }
    line.trim_start().to_owned()
}

/// Characters that show nothing but that a model still reads, or that change
/// how the text around them is shown.
fn is_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2060}'..='\u{2064}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// At most one decimal, and none for a whole number.
fn number(value: f64) -> String {
    // Adding zero turns -0 into 0.
    let rounded = (value * 10.0).round() / 10.0 + 0.0;
    format!("{rounded}")
}

#[cfg(test)]
#[path = "progress_tests.rs"]
mod tests;
