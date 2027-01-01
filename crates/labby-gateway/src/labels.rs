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

use labby_codemode::approval::{ApprovalPage, PageAnswer};
use labby_codemode::labels::{
    BASIC_SCHEME, DATA_LABELS_KEY, LabelSource, LabelSubject, RunLabels, envelope_schemes,
    is_scheme_id,
};
use labby_codemode::{
    CodeModeCallError, CodeModeErrorOrigin, CodeModeInputError, CodeModeInputRequests,
    CodeModeRecoveryAction, CodeModeRecoveryAdvice, CodeModeSameArgumentsRetry,
    CodeModeSideEffectRisk, RunInput,
};
use labby_runtime::mcp_extensions::LabelsPreferences;
use rmcp::model::{MetaObject, Tool};
use serde::Deserialize as _;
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
const MAX_SHOWN_ARGUMENTS: usize = 4000;
/// Most labels read from a linked Labby's account of one tool.
const MAX_LINKED_CLAIMS: usize = 16;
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

    /// What the settings say about undoing a call. "Impossible" wins.
    #[must_use]
    pub fn undo(&self, server: &str, shown: &str, tool: &str) -> Option<UndoLabel> {
        let (undo, word) = if matches(&self.irreversible, server, shown, tool) {
            (Undo::Impossible, "impossible")
        } else if matches(&self.reversible, server, shown, tool) {
            (Undo::Possible, "possible")
        } else {
            return None;
        };
        Some(UndoLabel {
            undo,
            scheme: UNDO_SCHEME,
            value: json!({"undo": word}),
            source: LabelSource::Settings,
        })
    }

    /// Whether the settings call this tool's answers sensitive.
    #[must_use]
    pub fn sensitive(&self, server: &str, shown: &str, tool: &str) -> bool {
        matches(&self.sensitive, server, shown, tool)
    }
}

/// A tool behind a linked Labby has two names: the one scripts use (SHOWN) and
/// the one on the link (SERVER and the tool's own). A rule may use either.
fn matches(patterns: &[ToolPattern], server: &str, shown: &str, tool: &str) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let sent = format!("{server}::{tool}");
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
    if let Some(label) = rules.undo(server, shown, &tool.name) {
        return Some(label);
    }
    claimed_undo(tool).map(|(undo, scheme, value)| UndoLabel {
        undo,
        scheme,
        value,
        source: LabelSource::Server(server.to_owned()),
    })
}

/// Whether a claim says that a call cannot be undone.
fn says_impossible(scheme: &str, value: &Value) -> bool {
    match scheme {
        ACTION_METADATA_KEY => value.get("outcome").and_then(Value::as_str) == Some("irreversible"),
        UNDO_SCHEME => value.get("undo").and_then(Value::as_str) == Some("impossible"),
        _ => false,
    }
}

fn claimed_undo(tool: &Tool) -> Option<(Undo, &'static str, Value)> {
    let claims = tool_claims(tool);
    for known in [ACTION_METADATA_KEY, UNDO_SCHEME] {
        if let Some(claim) = claims
            .iter()
            .filter(|claim| claim.about == LabelSubject::Tool && claim.scheme == known)
            .find(|claim| says_impossible(known, &claim.value))
        {
            return Some((Undo::Impossible, known, claim.value.clone()));
        }
    }
    let own = |claim: &&ToolClaim| {
        claim.scheme == UNDO_SCHEME
            && claim.value.get("undo").and_then(Value::as_str) == Some("possible")
    };
    let cost = |claim: &&ToolClaim| {
        claim.scheme == UNDO_COST_SCHEME && claim.value.get("undo").is_some_and(Value::is_object)
    };
    if let Some(claim) = claims.iter().find(own) {
        return Some((Undo::Possible, UNDO_SCHEME, claim.value.clone()));
    }
    claims
        .iter()
        .find(cost)
        .map(|claim| (Undo::Possible, UNDO_COST_SCHEME, claim.value.clone()))
}

/// One label in a server's definition of a tool.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolClaim {
    pub about: LabelSubject,
    pub scheme: String,
    pub value: Value,
}

/// Every label in a server's definition of TOOL. A linked Labby says in
/// [`LABELS_KEY`] what its own settings and servers say. Here that is one more
/// claim of that server, so its sources are not repeated.
pub fn tool_claims(tool: &Tool) -> Vec<ToolClaim> {
    // The draft puts action metadata on `annotations`. Some servers can only
    // write `_meta`, so it is read there as well.
    let annotated = tool
        .annotations
        .as_ref()
        .and_then(|annotations| annotations.extra.get(ACTION_METADATA_KEY));
    let meta = tool.meta.as_ref().map(|meta| &meta.0);
    let action = annotated
        .into_iter()
        .chain(meta.and_then(|meta| meta.get(ACTION_METADATA_KEY)))
        .filter(|action| action.is_object())
        .map(|action| (LabelSubject::Tool, ACTION_METADATA_KEY, action));
    let schemes = meta
        .into_iter()
        .flat_map(|meta| envelope_schemes(meta, PRIMITIVE_ANNOTATIONS_KEY))
        .map(|(scheme, value)| (LabelSubject::Tool, scheme, value));
    let linked = meta
        .and_then(|meta| meta.get(LABELS_KEY)?.get("labels")?.as_array())
        .into_iter()
        .flatten()
        .take(MAX_LINKED_CLAIMS)
        .filter_map(|label| {
            let about = LabelSubject::deserialize(label.get("about")?).ok()?;
            let scheme = label.get("scheme")?.as_str()?;
            is_scheme_id(scheme).then_some((about, scheme, label.get("value")?))
        });
    let mut claims: Vec<ToolClaim> = Vec::new();
    for (about, scheme, value) in action.chain(schemes).chain(linked) {
        if !claims
            .iter()
            .any(|claim| claim.about == about && claim.scheme == scheme && claim.value == *value)
        {
            claims.push(ToolClaim {
                about,
                scheme: scheme.to_owned(),
                value: value.clone(),
            });
        }
    }
    claims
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

/// Prepare a tool of SERVER, called SHOWN here, for a listing of Labby's. Its
/// own labels stay as they are, and a [`LABELS_KEY`] entry says what Labby knows
/// and from whom. That replaces one the server wrote, which could otherwise pass
/// for your settings. While the extension is off, annotations Labby does not
/// know are left out, as they always were.
pub fn label_listed_tool(server: &str, shown: &str, tool: &mut Tool) {
    let Some(rules) = LabelRules::current() else {
        if let Some(annotations) = tool.annotations.as_mut() {
            annotations.extra.clear();
        }
        return;
    };
    let account = tool_meta(&rules, server, shown, tool);
    if let Some(meta) = tool.meta.as_mut() {
        meta.0.remove(LABELS_KEY);
    }
    if let Some(account) = account {
        tool.meta
            .get_or_insert_with(|| MetaObject(Map::new()))
            .0
            .insert(LABELS_KEY.to_owned(), account);
    }
}

/// The [`LABELS_KEY`] entry, or `None` when there is nothing to add to what the
/// definition says itself.
fn tool_meta(rules: &LabelRules, server: &str, shown: &str, tool: &Tool) -> Option<Value> {
    let mut labels = Vec::new();
    if let Some(label) = undo_label(rules, server, shown, tool) {
        labels.push(json!({
            "about": "tool", "scheme": label.scheme, "value": label.value, "source": label.source,
        }));
    }
    for claim in tool_claims(tool) {
        if claim.about == LabelSubject::Answer {
            labels.push(json!({
                "about": "answer", "scheme": claim.scheme, "value": claim.value,
                "source": LabelSource::Server(server.to_owned()),
            }));
        }
    }
    if rules.sensitive(server, shown, &tool.name) {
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
/// in the run. Anything but a clear yes refuses the call. When the app cannot
/// show the question, or closes it unseen, the person can answer it on PAGE.
pub(crate) async fn ask_before_irreversible(
    id: &str,
    arguments: &Map<String, Value>,
    label: &UndoLabel,
    input: Option<&RunInput>,
    key: &str,
    page: Option<&dyn ApprovalPage>,
) -> Result<(), Box<CodeModeCallError>> {
    let text = question(id, arguments, label);
    let call = json!({"tool": id, "arguments": arguments});
    let by_page = || page.map(|page| ask_by_page(id, page, &text, &call));
    // Someone who answered on the page is not asked again in the app.
    if page.is_some_and(|page| page.answered(&text, &call))
        && let Some(answer) = by_page()
    {
        return answer;
    }
    let Some(input) = input else {
        return by_page().unwrap_or_else(|| Err(not_sent(
            id,
            "input_required_unsupported",
            format!(
                "`{id}` is marked as impossible to undo, so Labby asks the user before a script calls it, and this app or run cannot show the question. The call was not sent."
            ),
            CodeModeRecoveryAction::Confirm,
            "Tell the user that this step needs their yes in an app that can show MCP questions (MCP 2026-07-28 form elicitation), such as Claude Code or claude.ai. They can also change the tool's label in Labby's settings. Do not look for another way to make the same change.",
        )));
    };
    let mut requests = CodeModeInputRequests::new();
    requests.insert(key.to_owned(), form(&text));
    let answers = match input.request(requests).await {
        Ok(answers) => answers,
        Err(error) => {
            let (kind, guidance) = match &error {
                CodeModeInputError::Cancelled => {
                    ("cancelled", "Do not retry unless the user asks.")
                }
                CodeModeInputError::TimedOut => (
                    "input_timeout",
                    "Ask the user whether they are ready to answer before you run this again.",
                ),
                CodeModeInputError::Unavailable(_) => {
                    if let Some(answer) = by_page() {
                        return answer;
                    }
                    (
                        "input_required_unsupported",
                        "Tell the user that this step needs their answer and could not be shown.",
                    )
                }
            };
            return Err(not_sent(
                id,
                kind,
                format!("`{id}` is marked as impossible to undo and was not sent: {error}."),
                CodeModeRecoveryAction::Confirm,
                guidance,
            ));
        }
    };
    let answer = answers.get(key);
    let action = answer
        .and_then(|answer| answer.get("action"))
        .and_then(Value::as_str);
    let confirmed = answer
        .and_then(|answer| answer.get("content"))
        .and_then(|content| content.get(CONFIRM))
        .and_then(Value::as_bool)
        == Some(true);
    // Some apps close a question that nobody saw.
    if action == Some("cancel")
        && let Some(answer) = by_page()
    {
        return answer;
    }
    // A link from an earlier try must not hold a second yes.
    if let Some(page) = page {
        page.withdraw(&text, &call);
    }
    if action == Some("accept") && confirmed {
        Ok(())
    } else {
        Err(declined(id))
    }
}

fn ask_by_page(
    id: &str,
    page: &dyn ApprovalPage,
    text: &str,
    call: &Value,
) -> Result<(), Box<CodeModeCallError>> {
    match page.ask(text, call) {
        PageAnswer::Approved => Ok(()),
        PageAnswer::Declined => Err(declined(id)),
        PageAnswer::Full => {
            let mut error = not_sent(
                id,
                "rate_limited",
                format!(
                    "`{id}` is marked as impossible to undo, and too many questions already wait for the user. The call was not sent."
                ),
                CodeModeRecoveryAction::Confirm,
                "Ask the user to answer a waiting question first, or try again after it expires.",
            );
            error.recovery.same_arguments = CodeModeSameArgumentsRetry::Conditional;
            Err(error)
        }
        PageAnswer::Waiting { address, seconds } => {
            let mut error = not_sent(
                id,
                "confirmation_required",
                format!(
                    "`{id}` is marked as impossible to undo, and Labby got no answer from the user in this app. The call was not sent. Give them this address to sign in and approve: {address} . Once they say they did, make this call again with the same arguments."
                ),
                CodeModeRecoveryAction::Confirm,
                "Give the user `approval_url`. After they approve there, make this same call again, and leave out the calls of this script that already went through.",
            )
            .with_diagnostic("approval_url", address)
            .with_diagnostic("expires_in_seconds", seconds);
            error.recovery.same_arguments = CodeModeSameArgumentsRetry::Conditional;
            Err(Box::new(error))
        }
    }
}

fn declined(id: &str) -> Box<CodeModeCallError> {
    not_sent(
        id,
        "confirmation_required",
        format!(
            "The user did not agree to `{id}`, which is marked as impossible to undo. The call was not sent."
        ),
        CodeModeRecoveryAction::DoNotRetry,
        "The user was asked about this call and did not approve it. Do not repeat it or reach the same result another way unless they ask you to.",
    )
}

fn not_sent(
    id: &str,
    kind: &str,
    message: String,
    action: CodeModeRecoveryAction,
    guidance: &str,
) -> Box<CodeModeCallError> {
    let error = CodeModeCallError::new(kind, message)
        .with_tool(id)
        .with_origin(CodeModeErrorOrigin::Policy)
        .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
        .with_recovery(CodeModeRecoveryAdvice {
            action,
            same_arguments: CodeModeSameArgumentsRetry::Never,
            guidance: guidance.to_owned(),
            retry_after_ms: None,
        });
    Box::new(error)
}

/// What the person reads, in their app or on the page.
fn question(id: &str, arguments: &Map<String, Value>, label: &UndoLabel) -> String {
    let who = match &label.source {
        LabelSource::Server(server) => format!(
            "The server `{}` says so itself; Labby has not checked it.",
            plain(server)
        ),
        LabelSource::Labby => "Labby says so.".to_owned(),
        LabelSource::Settings => "Your Labby settings say so.".to_owned(),
        LabelSource::Unknown => "A connected server says so.".to_owned(),
    };
    let (shown, notice) = shown_arguments(arguments);
    format!(
        "A script wants to call `{}`, which cannot be undone. {who}\n\n{notice}It would send:\n{shown}",
        plain(id)
    )
}

fn form(text: &str) -> Value {
    json!({
        "method": "elicitation/create",
        "params": {
            "mode": "form",
            "message": text,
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

/// ARGUMENTS for a person to read, and a notice to put before them when they
/// are not all there: a cut or a hidden value must never look like the whole.
fn shown_arguments(arguments: &Map<String, Value>) -> (String, String) {
    let mut hidden = 0_usize;
    let shown = Value::Object(
        arguments
            .iter()
            .map(|(key, value)| (key.clone(), without_secrets(key, value, &mut hidden)))
            .collect(),
    );
    let text = visible(&serde_json::to_string_pretty(&shown).unwrap_or_default());
    let count = text.chars().count();
    let mut notice = String::new();
    if count > MAX_SHOWN_ARGUMENTS {
        notice.push_str(&format!(
            "WARNING: this is long. The last {} of {count} characters are not shown.\n",
            count - MAX_SHOWN_ARGUMENTS
        ));
    }
    if hidden > 0 {
        notice.push_str(&format!(
            "{hidden} value(s) that look like secrets are hidden below.\n"
        ));
    }
    if !notice.is_empty() {
        notice.push('\n');
    }
    (text.chars().take(MAX_SHOWN_ARGUMENTS).collect(), notice)
}

fn without_secrets(key: &str, value: &Value, hidden: &mut usize) -> Value {
    const HIDDEN: &str = "[hidden]";
    match value {
        Value::Null | Value::Bool(_) => value.clone(),
        _ if labby_runtime::redact::is_sensitive_key(key) => {
            *hidden += 1;
            HIDDEN.into()
        }
        Value::String(text) => {
            let redacted = labby_runtime::redact::redact_secret_like_segments(text);
            // The helper also evens out spaces, which hides nothing.
            if redacted.split_whitespace().eq(text.split_whitespace()) {
                return value.clone();
            }
            *hidden += 1;
            redacted.into()
        }
        Value::Array(items) => items
            .iter()
            .map(|item| without_secrets(key, item, hidden))
            .collect(),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| (key.clone(), without_secrets(key, value, hidden)))
            .collect::<Map<_, _>>()
            .into(),
        Value::Number(_) => value.clone(),
    }
}

/// TEXT with characters that a person cannot see, or that reorder what they
/// see, written out.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for char in text.chars() {
        let unseen = (char.is_control() && char != '\n')
            || matches!(char,
                '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}');
        if unseen {
            out.extend(char.escape_unicode());
        } else {
            out.push(char);
        }
    }
    out
}

/// A name on one line that cannot close the quotes around it.
fn plain(name: &str) -> String {
    let name: String = name.chars().take(200).collect();
    visible(&name.replace('\n', "\\n").replace('`', "'"))
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;
