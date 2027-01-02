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

use labby_codemode::approval::PageAnswer;
pub use labby_codemode::labels::{ACTION_METADATA_KEY, UNDO_SCHEME};
use labby_codemode::labels::{
    BASIC_SCHEME, DATA_LABELS_KEY, LabelSource, LabelSubject, RunLabels, envelope_schemes,
    is_scheme_id, says_impossible,
};
use labby_codemode::{
    CodeModeCallError, CodeModeErrorOrigin, CodeModeInputError, CodeModeInputRequests,
    CodeModeRecoveryAction, CodeModeRecoveryAdvice, CodeModeSameArgumentsRetry,
    CodeModeSideEffectRisk, RunInput, namespace_alias_key,
};
use labby_runtime::mcp_extensions::LabelsPreferences;
use rmcp::model::{MetaObject, Tool};
use serde::Deserialize as _;
use serde_json::{Map, Value, json};

use crate::upstream::types::ToolPattern;

/// Labels on tool, resource and prompt definitions.
pub const PRIMITIVE_ANNOTATIONS_KEY: &str = "io.modelcontextprotocol/primitive-annotations";
/// How a call can be reversed. It has no way to say that it cannot.
pub const UNDO_COST_SCHEME: &str = "undo-cost.v1";
/// What a call does: `effectHint` is `none`, `modifies` or `consequential`.
pub const EFFECT_SCHEME: &str = "webmcp.tool-annotations.v1";

/// Labby's own account of labels and where each came from. On a Code Mode
/// answer it covers the whole run; on a connected server's tool it holds what
/// Labby knows about that tool.
pub const LABELS_KEY: &str = "ai.dinglebear.labby/labels";

/// Most characters of a call's arguments shown in the question.
const MAX_SHOWN_ARGUMENTS: usize = 4000;
/// Most characters shown of one text in them. The next one is tried while the
/// whole is too long, so that a long argument never pushes another out.
const MAX_SHOWN_TEXT: [usize; 3] = [2000, 500, 100];
/// Most names in one list of what is not shown.
const MAX_NAMED: usize = 10;
/// Most labels read from a linked Labby's account of one tool.
const MAX_LINKED_CLAIMS: usize = 16;
/// Answer field of the question.
const CONFIRM: &str = "confirm";

/// The label entries of META, to show beside an answer outside MCP.
pub fn label_entries(meta: Option<&MetaObject>) -> Map<String, Value> {
    [DATA_LABELS_KEY, LABELS_KEY]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), meta?.0.get(key)?.clone())))
        .collect()
}

/// A `server::tool` entry of the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    server: String,
    tool: ToolPattern,
}

impl Rule {
    fn new(entry: &str) -> Self {
        let (server, tool) = entry.split_once("::").unwrap_or((entry, "*"));
        Self {
            server: server.to_owned(),
            tool: pattern(tool),
        }
    }

    /// Whether the rule names TOOL of SERVER as written.
    fn names(&self, (server, tool): &(String, String)) -> bool {
        pattern(&self.server).matches(server) && self.tool.matches(tool)
    }

    /// The same, whichever way the server's name is spelled.
    fn covers(&self, (server, tool): &(String, String)) -> bool {
        pattern(&namespace_alias_key(&self.server)).matches(&namespace_alias_key(server))
            && self.tool.matches(tool)
    }
}

fn pattern(text: &str) -> ToolPattern {
    if text.contains('*') {
        ToolPattern::Wildcard(text.to_owned())
    } else {
        ToolPattern::Exact(text.to_owned())
    }
}

/// Labels the person who runs Labby puts on connected servers' tools, as
/// `server::tool` patterns where `*` stands for anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelRules {
    irreversible: Vec<Rule>,
    reversible: Vec<Rule>,
    sensitive: Vec<Rule>,
}

/// A tool under every name that a rule may use for it.
#[derive(Debug, Clone)]
pub struct CalledTool {
    /// The upstream that the call goes to.
    pub server: String,
    /// The id scripts use.
    pub shown: String,
    /// Names that can mean only this tool.
    own: Vec<(String, String)>,
    /// Names that a person may well mean it by, but that can also be another
    /// tool's: what a linked Labby itself calls it.
    other: Vec<(String, String)>,
    /// What else its linked Labby calls it is not known now, so a rule for a
    /// tool of this name may mean it, whatever server the rule names.
    pub(crate) unlisted: bool,
}

impl CalledTool {
    /// TOOL is the name SERVER takes it by. A linked Labby takes a tool behind
    /// it as `<namespace>::<tool>`.
    #[must_use]
    pub fn new(server: &str, shown: &str, tool: &str) -> Self {
        let mut called = Self {
            server: server.to_owned(),
            shown: shown.to_owned(),
            own: vec![(server.to_owned(), tool.to_owned())],
            other: Vec::new(),
            unlisted: false,
        };
        called.own.extend(split(shown));
        if let Some((namespace, tool)) = split(tool) {
            called
                .own
                .push((format!("{server}.{namespace}"), tool.clone()));
            called.also(&namespace, &tool);
        }
        called
    }

    /// The linked Labby calls it TOOL of NAMESPACE. Behind a further link that
    /// name starts with the link's.
    pub(crate) fn also(&mut self, namespace: &str, tool: &str) {
        let inner = namespace
            .match_indices('.')
            .map(|(dot, _)| &namespace[dot + 1..]);
        for name in std::iter::once(namespace).chain(inner) {
            self.other.push((name.to_owned(), tool.to_owned()));
        }
    }
}

fn split(id: &str) -> Option<(String, String)> {
    id.split_once("::")
        .map(|(server, tool)| (server.to_owned(), tool.to_owned()))
}

impl LabelRules {
    /// The labels in force now, or `None` while the extension is off.
    #[must_use]
    pub fn current() -> Option<Self> {
        labby_runtime::mcp_extensions::labels().map(|settings| Self::new(&settings))
    }

    #[must_use]
    pub fn new(settings: &LabelsPreferences) -> Self {
        let compile = |entries: &[String]| entries.iter().map(|entry| Rule::new(entry)).collect();
        Self {
            irreversible: compile(&settings.irreversible),
            reversible: compile(&settings.reversible),
            sensitive: compile(&settings.sensitive),
        }
    }

    /// What the settings say about undoing a call. "Impossible" wins. It also
    /// counts for a name that only might mean this tool, while "possible", which
    /// takes a question away, needs the tool's own name.
    #[must_use]
    pub fn undo(&self, tool: &CalledTool) -> Option<UndoLabel> {
        let may_mean = may_cover(&self.irreversible, tool);
        let possible = tool
            .own
            .iter()
            .any(|name| self.reversible.iter().any(|rule| rule.names(name)));
        let (undo, word) = if covered(&self.irreversible, tool) {
            (Undo::Impossible, "impossible")
        } else if possible {
            (Undo::Possible, "possible")
        } else if may_mean {
            (Undo::Impossible, "impossible")
        } else {
            return None;
        };
        Some(UndoLabel {
            undo,
            scheme: UNDO_SCHEME,
            value: json!({"undo": word}),
            source: LabelSource::Settings,
            reaches: Reach::Itself,
        })
    }

    /// Whether a rule could gain from more names of a tool.
    pub(crate) fn cover_any(&self) -> bool {
        !self.irreversible.is_empty() || !self.sensitive.is_empty()
    }

    /// The first entry of `irreversible`, as what code somewhere else can reach.
    pub(crate) fn first_irreversible(&self) -> Option<UndoLabel> {
        let rule = self.irreversible.first()?;
        Some(UndoLabel {
            undo: Undo::Impossible,
            scheme: UNDO_SCHEME,
            value: json!({"undo": "impossible"}),
            source: LabelSource::Settings,
            reaches: Reach::Tool(format!("{}::{}", rule.server, rule.tool.as_str())),
        })
    }

    /// Whether the settings call this tool's answers sensitive.
    #[must_use]
    pub fn sensitive(&self, tool: &CalledTool) -> bool {
        covered(&self.sensitive, tool) || may_cover(&self.sensitive, tool)
    }
}

/// Whether ACTION of the `snippets` service runs code.
#[must_use]
pub fn snippet_action_runs_code(action: &str) -> bool {
    matches!(
        action,
        "snippets.exec" | "snippets.test" | "snippets.replay" | "snippets.preview"
    )
}

fn covered(rules: &[Rule], tool: &CalledTool) -> bool {
    tool.own
        .iter()
        .chain(&tool.other)
        .any(|name| rules.iter().any(|rule| rule.covers(name)))
}

/// Whether RULES may mean TOOL by a name that is not known now.
fn may_cover(rules: &[Rule], tool: &CalledTool) -> bool {
    tool.unlisted
        && rules
            .iter()
            .any(|rule| tool.own.iter().any(|(_, name)| rule.tool.matches(name)))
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
    pub reaches: Reach,
}

/// Which tool an [`UndoLabel`] is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// The one that is called.
    Itself,
    /// This other one, which the code that the call runs on a linked Labby can
    /// use.
    Tool(String),
    /// The call runs code there too, and nobody knows what it can use.
    Unlisted,
}

/// What is known about undoing calls of TOOL, which is called CALLED. `None`
/// means that nobody has said anything, which is not a promise that it can be
/// undone.
///
/// The settings decide over the server. Within each, "impossible" wins.
#[must_use]
pub fn undo_label(rules: &LabelRules, called: &CalledTool, tool: &Tool) -> Option<UndoLabel> {
    if let Some(label) = rules.undo(called) {
        return Some(label);
    }
    claimed_undo(tool).map(|(undo, scheme, value)| UndoLabel {
        undo,
        scheme,
        value,
        source: LabelSource::Server(called.server.clone()),
        reaches: Reach::Itself,
    })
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

/// Prepare a connected server's tool for a listing of Labby's. Its own labels stay as they are, and a [`LABELS_KEY`] entry says what Labby knows
/// and from whom. That replaces one the server wrote, which could otherwise pass
/// for your settings. While the extension is off, annotations Labby does not
/// know are left out, as they always were.
pub fn label_listed_tool(called: &CalledTool, tool: &mut Tool) {
    let Some(rules) = LabelRules::current() else {
        if let Some(annotations) = tool.annotations.as_mut() {
            annotations.extra.clear();
        }
        return;
    };
    let account = tool_meta(&rules, called, tool);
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
fn tool_meta(rules: &LabelRules, called: &CalledTool, tool: &Tool) -> Option<Value> {
    let mut labels = Vec::new();
    if let Some(label) = undo_label(rules, called, tool) {
        labels.push(json!({
            "about": "tool", "scheme": label.scheme, "value": label.value, "source": label.source,
        }));
    }
    for claim in tool_claims(tool) {
        if claim.about == LabelSubject::Answer {
            labels.push(json!({
                "about": "answer", "scheme": claim.scheme, "value": claim.value,
                "source": LabelSource::Server(called.server.clone()),
            }));
        }
    }
    if rules.sensitive(called) {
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
/// in the run. Anything but a clear yes refuses the call, and RUN remembers a no.
/// When the app cannot show the question, or closes it unseen, the person can
/// answer it on the run's approval page.
pub(crate) async fn ask_before_irreversible(
    id: &str,
    arguments: &Map<String, Value>,
    label: &UndoLabel,
    input: Option<&RunInput>,
    key: &str,
    run: &RunLabels,
) -> Result<(), Box<CodeModeCallError>> {
    let text = question(id, arguments, label);
    let call = json!({"tool": id, "arguments": arguments});
    let page = run.page();
    let why = why(id, label);
    if run.refused(&call) {
        return Err(declined(id, &why));
    }
    let refuse = || {
        run.refuse(&call);
        declined(id, &why)
    };
    let by_page = || {
        page.map(|page| match page.ask(&text, &call) {
            PageAnswer::Approved => Ok(()),
            PageAnswer::Declined => Err(refuse()),
            waiting => Err(not_yet(id, &why, waiting)),
        })
    };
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
                "{why}, so Labby asks the user before a script calls it, and this app or run cannot show the question. The call was not sent."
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
                format!("{why}. It was not sent: {error}."),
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
        Err(refuse())
    }
}

/// Why Labby asks about a call of ID.
fn why(id: &str, label: &UndoLabel) -> String {
    match &label.reaches {
        Reach::Itself => format!("`{id}` is marked as impossible to undo"),
        Reach::Tool(other) => format!(
            "`{id}` runs code on a linked Labby that can call `{other}`, which is marked as impossible to undo"
        ),
        Reach::Unlisted => format!(
            "`{id}` runs code on a linked Labby, and this Labby cannot tell whether that code can do something that is impossible to undo"
        ),
    }
}

/// The error while the person has yet to answer on the page.
fn not_yet(id: &str, why: &str, answer: PageAnswer) -> Box<CodeModeCallError> {
    let mut error = match answer {
        PageAnswer::Waiting { address, seconds } => Box::new(
            not_sent(
                id,
                "confirmation_required",
                format!(
                    "{why}, and Labby got no answer from the user in this app. The call was not sent. Give them this address to sign in and approve: {address} . Once they say they did, make this call again with the same arguments."
                ),
                CodeModeRecoveryAction::Confirm,
                "Give the user `approval_url`. After they approve there, make this same call again, and leave out the calls of this script that already went through.",
            )
            .with_diagnostic("approval_url", address)
            .with_diagnostic("expires_in_seconds", seconds),
        ),
        _ => not_sent(
            id,
            "rate_limited",
            format!(
                "{why}, and too many questions already wait for the user. The call was not sent."
            ),
            CodeModeRecoveryAction::Confirm,
            "Ask the user to answer a waiting question first, or try again after it expires.",
        ),
    };
    error.recovery.same_arguments = CodeModeSameArgumentsRetry::Conditional;
    error
}

fn declined(id: &str, why: &str) -> Box<CodeModeCallError> {
    not_sent(
        id,
        "confirmation_required",
        format!("{why}, and the user did not agree to it. The call was not sent."),
        CodeModeRecoveryAction::DoNotRetry,
        "The user was asked and said no. Do not repeat the call, change it a little, or reach the same result another way unless they ask you to.",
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
    let id = plain(id);
    let what = match &label.reaches {
        Reach::Itself => format!("A script wants to call `{id}`, which cannot be undone."),
        Reach::Unlisted => format!(
            "A script wants to run code on a linked Labby with `{id}`. This Labby could not list what that code can call, so it may do something that cannot be undone."
        ),
        Reach::Tool(other) => format!(
            "A script wants to run code on a linked Labby with `{id}`. That code can call `{}`, which cannot be undone, and this Labby does not see which calls it makes.",
            plain(other)
        ),
    };
    let who = if label.reaches == Reach::Unlisted {
        String::new()
    } else {
        format!(" {who}")
    };
    format!("{what}{who}\n\n{notice}It would send:\n{shown}")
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

/// ARGUMENTS for a person to read, and a notice to put before them that names
/// what is not all there: a cut or a hidden value must never look like the whole.
fn shown_arguments(arguments: &Map<String, Value>) -> (String, String) {
    let whole = Value::Object(arguments.clone());
    let mut shown = (String::new(), NotShown::default());
    for limit in MAX_SHOWN_TEXT {
        let mut missing = NotShown::default();
        let value = for_person("", "", &whole, limit, &mut missing);
        let text = visible(&serde_json::to_string_pretty(&value).unwrap_or_default());
        shown = (text, missing);
        if shown.0.chars().count() <= MAX_SHOWN_ARGUMENTS {
            break;
        }
    }
    let (mut text, mut missing) = shown;
    if text.chars().count() > MAX_SHOWN_ARGUMENTS {
        // Too many small values: give every argument an equal share.
        let share = (MAX_SHOWN_ARGUMENTS / arguments.len().max(1)).max(MAX_SHOWN_TEXT[2]);
        let mut left = MAX_SHOWN_ARGUMENTS;
        text = String::new();
        for (key, value) in arguments {
            let value = for_person(key, key, value, MAX_SHOWN_TEXT[2], &mut missing);
            let line = visible(&format!("{}: {value}", Value::from(key.as_str())));
            let short = shortened(&line, share);
            let size = short.as_ref().unwrap_or(&line).chars().count() + 1;
            if short.is_some() || size > left {
                missing.cut.push(key.clone());
            }
            if size <= left {
                left -= size;
                text.push_str(&short.unwrap_or(line));
                text.push('\n');
            }
        }
    }
    (text, missing.notice())
}

/// Where the arguments that a person reads differ from the ones sent.
#[derive(Default)]
struct NotShown {
    cut: Vec<String>,
    hidden: Vec<String>,
}

impl NotShown {
    fn notice(self) -> String {
        let list = |mut names: Vec<String>| {
            names.dedup();
            let more = names.len().saturating_sub(MAX_NAMED);
            let mut text = names
                .iter()
                .take(MAX_NAMED)
                .map(|name| format!("`{}`", plain(&name.chars().take(60).collect::<String>())))
                .collect::<Vec<_>>()
                .join(", ");
            if more > 0 {
                text.push_str(&format!(" and {more} more"));
            }
            text
        };
        let mut notice = String::new();
        if !self.cut.is_empty() {
            notice.push_str(&format!(
                "WARNING: this is long, and not all of it is shown: {}.\n",
                list(self.cut)
            ));
        }
        if !self.hidden.is_empty() {
            notice.push_str(&format!(
                "Hidden because it looks like a secret: {}.\n",
                list(self.hidden)
            ));
        }
        if !notice.is_empty() {
            notice.push('\n');
        }
        notice
    }
}

/// The start and the end of TEXT when it has more than LIMIT characters.
fn shortened(text: &str, limit: usize) -> Option<String> {
    let count = text.chars().count();
    if count <= limit {
        return None;
    }
    let end = limit / 4;
    let start = limit - end;
    let first: String = text.chars().take(start).collect();
    let last: String = text.chars().skip(count - end).collect();
    Some(format!(
        "{first} [... {} characters not shown ...] {last}",
        count - limit
    ))
}

/// VALUE, which is at PATH under KEY, without secrets and with long texts
/// shortened to LIMIT.
fn for_person(key: &str, path: &str, value: &Value, limit: usize, missing: &mut NotShown) -> Value {
    match value {
        Value::Null | Value::Bool(_) => value.clone(),
        _ if labby_runtime::redact::is_sensitive_key(key) => {
            missing.hidden.push(path.to_owned());
            "[hidden]".into()
        }
        Value::String(text) => {
            let text = labby_runtime::redact::redact_known_secrets(text);
            if value.as_str() != Some(text.as_str()) {
                missing.hidden.push(path.to_owned());
            }
            if let Some(short) = shortened(&text, limit) {
                missing.cut.push(path.to_owned());
                return short.into();
            }
            text.into()
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| for_person(key, &format!("{path}[{index}]"), item, limit, missing))
            .collect(),
        Value::Object(fields) => {
            let mut shown = Map::new();
            for (key, value) in fields {
                let path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                let value = for_person(key, &path, value, limit, missing);
                let name = match shortened(key, limit) {
                    Some(short) => {
                        missing.cut.push(path);
                        // Two long names can have the same ends.
                        format!("{short} #{}", shown.len() + 1)
                    }
                    None => key.clone(),
                };
                shown.insert(name, value);
            }
            shown.into()
        }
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
