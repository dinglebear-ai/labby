//! Tool and data labels: what a tool is marked as, and the one question Labby
//! asks because of a mark.
//!
//! Implements the Tool Annotations Interest Group's experimental drafts (see
//! [`labby_codemode::labels`] for the answer side). The mark that matters most
//! here says a call is impossible to undo. In Code Mode, where the person sees
//! the script and not each call, Labby asks them before it sends such a call.
//!
//! This is deliberately not a gate on destructive tools. `destructiveHint`,
//! `consequential` and `requiresReview` never raise the question: only a mark
//! that says "cannot be undone", from the server or from Labby's settings,
//! does. A server's mark is a claim, so it can make Labby ask but can never
//! make it skip a question the settings call for.

use labby_codemode::labels::{
    BASIC_SCHEME, DATA_LABELS_KEY, LabelSource, RunLabels, envelope_schemes,
};
use labby_codemode::{
    CodeModeCallError, CodeModeErrorOrigin, CodeModeInputError, CodeModeInputRequests,
    CodeModeRecoveryAction, CodeModeRecoveryAdvice, CodeModeSameArgumentsRetry,
    CodeModeSideEffectRisk, RunInput,
};
use labby_runtime::mcp_extensions::LabelsPreferences;
use rmcp::model::Tool;
use serde_json::{Map, Value, json};

use crate::upstream::types::ToolPattern;

/// Labels on tool, resource and prompt definitions.
pub const PRIMITIVE_ANNOTATIONS_KEY: &str = "io.modelcontextprotocol/primitive-annotations";
/// What calling a tool does to the world.
pub const ACTION_METADATA_KEY: &str = "io.modelcontextprotocol/action-metadata";
/// How a call can be reversed. It has no way to say that it cannot.
pub const UNDO_COST_SCHEME: &str = "undo-cost.v1";
/// What a call does: `effectHint` is `none`, `modifies` or `consequential`.
pub const EFFECT_SCHEME: &str = "webmcp.tool-annotations.v1";
/// Labby's own scheme, for what [`UNDO_COST_SCHEME`] cannot say:
/// `{"undo": "impossible"}` or `{"undo": "possible"}`.
pub const UNDO_SCHEME: &str = "ai.dinglebear.labby.undo.v1";

/// Labby's own account of labels and where each came from. On a Code Mode
/// answer it covers the whole run; on a connected server's tool it holds what
/// Labby knows about that tool.
pub const LABELS_KEY: &str = "ai.dinglebear.labby/labels";

/// Most characters of a call's arguments shown in the question.
const MAX_SHOWN_ARGUMENTS: usize = 1500;
/// Answer field of the question.
const CONFIRM: &str = "confirm";

/// Labels the person who runs Labby puts on connected servers' tools, as
/// `server::tool` patterns where `*` stands for anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelRules {
    irreversible: Vec<ToolPattern>,
    reversible: Vec<ToolPattern>,
    sensitive: Vec<ToolPattern>,
}

impl LabelRules {
    /// The labels in force now, or `None` while the extension is off.
    #[must_use]
    pub fn current() -> Option<Self> {
        labby_runtime::mcp_extensions::labels().map(|settings| Self::new(&settings))
    }

    #[must_use]
    pub fn new(settings: &LabelsPreferences) -> Self {
        let compile = |patterns: &[String]| {
            patterns
                .iter()
                .map(|pattern| {
                    if pattern.contains('*') {
                        ToolPattern::Wildcard(pattern.clone())
                    } else {
                        ToolPattern::Exact(pattern.clone())
                    }
                })
                .collect()
        };
        Self {
            irreversible: compile(&settings.irreversible),
            reversible: compile(&settings.reversible),
            sensitive: compile(&settings.sensitive),
        }
    }

    /// Whether the settings call this tool's answers sensitive.
    #[must_use]
    pub fn sensitive(&self, server: &str, shown: &str, tool: &Tool) -> bool {
        matches(&self.sensitive, server, shown, tool)
    }
}

/// A tool behind a linked Labby has two names: the one scripts use (SHOWN) and
/// the one on the link (SERVER and the tool's own). A rule may use either.
fn matches(patterns: &[ToolPattern], server: &str, shown: &str, tool: &Tool) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let sent = format!("{server}::{}", tool.name);
    patterns
        .iter()
        .any(|pattern| pattern.matches(shown) || pattern.matches(&sent))
}

/// Whether a call can be taken back, as far as anyone has said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undo {
    Impossible,
    Possible,
}

/// A statement about undoing a tool's calls, where it was found, and whose it is.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoLabel {
    pub undo: Undo,
    /// The scheme or field it was written in.
    pub scheme: &'static str,
    pub value: Value,
    pub source: LabelSource,
}

/// What is known about undoing calls of TOOL on SERVER, which scripts call
/// SHOWN. `None` means that
/// nobody has said anything, which is not a promise that it can be undone.
///
/// The settings decide over the server. Within each, "impossible" wins.
#[must_use]
pub fn undo_label(rules: &LabelRules, server: &str, shown: &str, tool: &Tool) -> Option<UndoLabel> {
    let from_settings = |undo, word| {
        Some(UndoLabel {
            undo,
            scheme: UNDO_SCHEME,
            value: json!({"undo": word}),
            source: LabelSource::Settings,
        })
    };
    if matches(&rules.irreversible, server, shown, tool) {
        return from_settings(Undo::Impossible, "impossible");
    }
    if matches(&rules.reversible, server, shown, tool) {
        return from_settings(Undo::Possible, "possible");
    }
    claimed_undo(tool).map(|(undo, scheme, value)| UndoLabel {
        undo,
        scheme,
        value,
        source: LabelSource::Server(server.to_owned()),
    })
}

fn claimed_undo(tool: &Tool) -> Option<(Undo, &'static str, Value)> {
    // The draft puts action metadata on `annotations`. An SDK that keeps only
    // the annotations it knows drops it there, so `_meta` is read as well.
    let annotations = tool
        .annotations
        .as_ref()
        .and_then(|annotations| serde_json::to_value(annotations).ok());
    let meta = tool.meta.as_ref().map(|meta| &meta.0);
    let outcome = annotations
        .as_ref()
        .and_then(|annotations| annotations.get(ACTION_METADATA_KEY))
        .into_iter()
        .chain(meta.and_then(|meta| meta.get(ACTION_METADATA_KEY)))
        .find(|action| action.get("outcome").and_then(Value::as_str) == Some("irreversible"));
    if outcome.is_some() {
        return Some((
            Undo::Impossible,
            ACTION_METADATA_KEY,
            json!({"outcome": "irreversible"}),
        ));
    }
    let scheme = |id: &str| {
        envelope_schemes(meta?, PRIMITIVE_ANNOTATIONS_KEY)
            .find(|(scheme, _)| *scheme == id)
            .map(|(_, value)| value)
    };
    let own = scheme(UNDO_SCHEME)
        .and_then(|value| value.get("undo"))
        .and_then(Value::as_str);
    match own {
        Some("impossible") => {
            return Some((Undo::Impossible, UNDO_SCHEME, json!({"undo": "impossible"})));
        }
        Some("possible") => {
            return Some((Undo::Possible, UNDO_SCHEME, json!({"undo": "possible"})));
        }
        _ => {}
    }
    scheme(UNDO_COST_SCHEME)
        .and_then(|value| value.get("undo"))
        .filter(|undo| undo.is_object())
        .map(|undo| (Undo::Possible, UNDO_COST_SCHEME, json!({"undo": undo})))
}

/// Other tool labels of a server's definition, for the run's report.
pub fn claimed_annotations(tool: &Tool) -> impl Iterator<Item = (&str, &Value)> {
    tool.meta
        .as_ref()
        .into_iter()
        .flat_map(|meta| envelope_schemes(&meta.0, PRIMITIVE_ANNOTATIONS_KEY))
        .filter(|(scheme, _)| *scheme != UNDO_SCHEME)
}

/// The `_meta` entries for the final answer of a run: its labels combined, and
/// where each one came from. Empty while the extension is off or when nothing
/// the run touched was labelled, which is no promise that the data is public.
#[must_use]
pub fn run_meta(run: &RunLabels) -> Map<String, Value> {
    let mut meta = Map::new();
    if LabelRules::current().is_none() {
        return meta;
    }
    if let Some(report) = run.report() {
        if !report.schemes.is_empty() {
            meta.insert(
                DATA_LABELS_KEY.to_owned(),
                json!({ "schemes": report.schemes }),
            );
        }
        let mut account = json!({ "labels": report.records });
        if report.omitted > 0 {
            account["omitted"] = json!(report.omitted);
        }
        meta.insert(LABELS_KEY.to_owned(), account);
    }
    meta
}

/// The [`LABELS_KEY`] entry for a tool of SERVER in Labby's own listing.
/// `None` when there is nothing to add to what the definition says itself.
#[must_use]
pub fn tool_meta(rules: &LabelRules, server: &str, tool: &Tool) -> Option<Value> {
    let shown = format!("{server}::{}", tool.name);
    let mut labels = Vec::new();
    if let Some(label) = undo_label(rules, server, &shown, tool) {
        labels.push(json!({
            "about": "tool", "scheme": label.scheme, "value": label.value, "source": label.source,
        }));
    }
    if rules.sensitive(server, &shown, tool) {
        labels.push(json!({
            "about": "answer", "scheme": BASIC_SCHEME, "value": {"sensitive": true},
            "source": LabelSource::Settings,
        }));
    }
    (!labels.is_empty()).then(|| json!({ "labels": labels }))
}

/// Ask the person whether to send a call marked as impossible to undo.
///
/// ID and ARGUMENTS must be exactly what is sent afterwards. KEY must be unique
/// in the run. Anything but a clear yes refuses the call, and so does an app
/// that cannot show the question.
pub(crate) async fn ask_before_irreversible(
    id: &str,
    arguments: &Map<String, Value>,
    label: &UndoLabel,
    input: Option<&RunInput>,
    key: &str,
) -> Result<(), CodeModeCallError> {
    let Some(input) = input else {
        return Err(not_sent(
            id,
            "input_required_unsupported",
            format!(
                "`{id}` is marked as impossible to undo, so Labby asks the user before a script calls it, and this app or run cannot show the question. The call was not sent."
            ),
            CodeModeRecoveryAction::Confirm,
            "Tell the user that this step needs their yes in an app that can show MCP questions (MCP 2026-07-28 form elicitation), such as Claude Code or claude.ai. They can also change the tool's label in Labby's settings. Do not look for another way to make the same change.",
        ));
    };
    let mut requests = CodeModeInputRequests::new();
    requests.insert(key.to_owned(), question(id, arguments, label));
    let answers = input.request(requests).await.map_err(|error| {
        let (kind, guidance) = match &error {
            CodeModeInputError::Cancelled => ("cancelled", "Do not retry unless the user asks."),
            CodeModeInputError::TimedOut => (
                "input_timeout",
                "Ask the user whether they are ready to answer before you run this again.",
            ),
            CodeModeInputError::Unavailable(_) => (
                "input_required_unsupported",
                "Tell the user that this step needs their answer and could not be shown.",
            ),
        };
        not_sent(
            id,
            kind,
            format!("`{id}` is marked as impossible to undo and was not sent: {error}."),
            CodeModeRecoveryAction::Confirm,
            guidance,
        )
    })?;
    let answer = answers.get(key);
    let accepted = answer
        .and_then(|answer| answer.get("action"))
        .and_then(Value::as_str)
        == Some("accept")
        && answer
            .and_then(|answer| answer.get("content"))
            .and_then(|content| content.get(CONFIRM))
            .and_then(Value::as_bool)
            == Some(true);
    if accepted {
        return Ok(());
    }
    Err(not_sent(
        id,
        "confirmation_required",
        format!(
            "The user did not agree to `{id}`, which is marked as impossible to undo. The call was not sent."
        ),
        CodeModeRecoveryAction::DoNotRetry,
        "The user saw this exact call and did not approve it. Do not repeat it or reach the same result another way unless they ask you to.",
    ))
}

fn not_sent(
    id: &str,
    kind: &str,
    message: String,
    action: CodeModeRecoveryAction,
    guidance: &str,
) -> CodeModeCallError {
    CodeModeCallError::new(kind, message)
        .with_tool(id)
        .with_origin(CodeModeErrorOrigin::Policy)
        .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
        .with_recovery(CodeModeRecoveryAdvice {
            action,
            same_arguments: CodeModeSameArgumentsRetry::Never,
            guidance: guidance.to_owned(),
            retry_after_ms: None,
        })
}

fn question(id: &str, arguments: &Map<String, Value>, label: &UndoLabel) -> Value {
    let who = match &label.source {
        LabelSource::Server(server) => {
            format!("The server `{server}` says so itself; Labby has not checked it.")
        }
        LabelSource::Labby => "Labby says so.".to_owned(),
        LabelSource::Settings => "Your Labby settings say so.".to_owned(),
    };
    json!({
        "method": "elicitation/create",
        "params": {
            "mode": "form",
            "message": format!(
                "A script wants to call `{id}`, which cannot be undone. {who}\n\nIt would send:\n{}",
                shown_arguments(arguments)
            ),
            "requestedSchema": {
                "type": "object",
                "properties": {
                    CONFIRM: {
                        "type": "boolean",
                        "title": "Make this call",
                        "description": "Nothing is sent unless you turn this on.",
                        "default": false
                    }
                }
            }
        }
    })
}

/// ARGUMENTS for a person to read: secrets hidden, and cut with a note when
/// long, so that a cut never looks like the whole.
fn shown_arguments(arguments: &Map<String, Value>) -> String {
    let whole = Value::Object(arguments.clone());
    let shown = labby_runtime::redact::redact_trace_value(&whole, usize::MAX);
    let text = serde_json::to_string_pretty(&shown).unwrap_or_default();
    let count = text.chars().count();
    if count <= MAX_SHOWN_ARGUMENTS {
        return text;
    }
    let cut: String = text.chars().take(MAX_SHOWN_ARGUMENTS).collect();
    format!(
        "{cut}…\n(Shortened: {} more characters are not shown.)",
        count - MAX_SHOWN_ARGUMENTS
    )
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;
