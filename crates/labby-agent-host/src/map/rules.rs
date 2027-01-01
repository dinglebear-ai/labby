//! Where the rules a person made (`approvals`) meet an agent's questions.
//!
//! A question is looked at once, when it comes. What the rules answer is
//! confirmed as `setting`; for the rest, the host's own "Always allow" stands
//! where the agent's would, if a rule could answer it from now on. Every app
//! shows that option, and none has to know of rules.

use std::path::PathBuf;

use ahp_types::state::ToolCallPendingConfirmationState;
use serde_json::{Value, json};

use super::turns::{field, text};
use super::{AcpMapper, config};
use crate::approvals::{Answer, Approvals, LASTING, NewRule, Question};
use crate::host::Dispatcher;
use crate::provider::MARK;
use crate::{OwnerId, ProviderKind, SessionId, summary};

/// The id of the host's own lasting yes.
const ALWAYS: &str = "labby:always-allow";

/// What the host knows of the session that a question came from.
pub(crate) struct Asker {
    pub(crate) owner: OwnerId,
    pub(crate) provider: ProviderKind,
    pub(crate) read_only: bool,
    /// The folder its agent runs in.
    pub(crate) folder: PathBuf,
}

/// What the rules say of a question.
#[derive(Debug, Default)]
pub(super) struct Ruled {
    pub(super) answer: Option<Answer>,
    /// The rule that would answer it from now on.
    pub(super) offer: Option<NewRule>,
}

/// What a card shows of a question beside what AHP has a place for.
#[derive(Debug, Default)]
pub(super) struct Request {
    pub(super) about: Value,
    pub(super) rule: Option<NewRule>,
}

/// Why the agent asks, in its own words. Only ACP v2 has them.
fn reason(params: &Value) -> Option<&str> {
    let said = text(params, "description").filter(|_| field(params, MARK).is_object())?;
    let said = said.strip_prefix("Reason:").unwrap_or(said).trim();
    (!said.is_empty()).then_some(said)
}

/// The tool, when everything in the question names the same.
fn tool(call: &Value) -> Option<&str> {
    let named = text(call, "name");
    let claudes = text(field(field(call, "_meta"), "claudeCode"), "toolName");
    match (named, claudes) {
        (Some(one), Some(other)) if one != other => None,
        (one, other) => one.or(other),
    }
}

impl AcpMapper {
    /// Hold a permission question against what its owner allowed for good.
    pub(super) fn rule(
        &self,
        dispatcher: &Dispatcher,
        approvals: &Approvals,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
    ) -> Option<Ruled> {
        let asker = dispatcher.asker(session)?;
        let call = field(params, "toolCall");
        let call_id = text(call, "toolCallId")?;
        let claudes = field(field(call, "_meta"), "claudeCode");
        // A client's change is there before the session's queue gets to it.
        let uri = dispatcher.session_uri(session);
        let shown = dispatcher.session_state(&uri)?.config?.values;
        let (modes, folder, fresh) = self.with(session, |live| {
            let mut modes = live.modes(&shown)?;
            let mut folder = None;
            match child {
                // The agent says its mode before the subagent's first tool.
                Some(child) => {
                    modes.push(live.children.get(child)?.mode.clone()?);
                    folder = live.children.folder(child).map(PathBuf::from);
                }
                // A subagent's that has no chat of its own: its mode is not
                // known.
                None if !field(claudes, "parentToolUseId").is_null() => return None,
                None => {}
            }
            let lane = live.lane(child)?;
            let fresh = !lane.parked.contains_key(call_id) && lane.mapper().is_unasked(call_id);
            Some((modes, folder, fresh))
        })?;
        let lent = crate::client_tools::called(call)
            .and_then(|name| super::client_tools::lent(dispatcher, session, name));
        let off_limits = asker.read_only
            || !fresh
            || lent.is_some()
            || field(field(params, MARK), "standalone") == true
            || self.is_over(dispatcher, session, child, call_id);
        let modes: Vec<&Value> = modes.iter().collect();
        let options = field(params, "options").as_array()?;
        let question = Question {
            provider: &asker.provider,
            modes: &modes,
            off_limits,
            cwd: folder.as_deref().unwrap_or(&asker.folder),
            tool: tool(call)?,
            input: field(call, "rawInput"),
            server: field(claudes, "mcpServer"),
            options,
            reason: reason(params),
        };
        let answer = approvals.answer(&asker.owner, &question);
        let taken = |option: &Value| text(option, "optionId") == Some(ALWAYS);
        let offer = (answer.is_none() && !options.iter().any(taken))
            .then(|| approvals.offer(&question))
            .flatten();
        Some(Ruled { answer, offer })
    }

    /// Confirm the call that a rule answers. Returns the agent's answer, or
    /// `None` when no chat shows the call.
    pub(super) fn allow_by_rule(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
        answer: &Answer,
    ) -> Option<Value> {
        let actions = self.with(session, |live| {
            let mapper = live.lane(child)?.mapper();
            mapper.active_turn_id()?;
            Some(mapper.approved_by_rule(field(params, "toolCall"), answer.by.shown()))
        })?;
        self.publish_in(dispatcher, session, child, actions)
            .then(|| json!({"outcome": {"outcome": "selected", "optionId": answer.option}}))
    }

    /// What to show of a question, and the options a person can pick: the
    /// agent's, with the host's lasting yes in place of its own where a rule
    /// can be made.
    pub(super) fn request(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
        rule: Option<NewRule>,
        options: &mut [Value],
    ) -> Request {
        let mut about = json!({});
        if let Some(reason) = reason(params) {
            about["reason"] = json!(reason);
        }
        if let Some(command) = text(field(field(params, "toolCall"), "rawInput"), "command") {
            about["command"] = json!(command);
        }
        let own = self.with(session, |live| {
            let folder = live.children.folder(child?)?;
            Some(PathBuf::from(folder))
        });
        let folder = own.or_else(|| Some(dispatcher.asker(session)?.folder));
        if let Some(folder) = folder {
            about["folder"] = json!(folder.to_string_lossy());
        }
        let lasting = options
            .iter_mut()
            .find(|option| text(option, "optionId") == Some(LASTING));
        let rule = rule.and_then(|rule| {
            *lasting? = json!({
                "optionId": ALWAYS,
                "kind": "allow_always",
                "name": format!("Always allow {} in every chat", rule.label()),
            });
            about["rule"] = json!({"tool": rule.tool, "match": rule.matches});
            Some(rule)
        });
        Request { about, rule }
    }

    /// Save the rule of a question that got the host's lasting yes. The call
    /// runs either way: the person allowed it.
    pub(super) async fn keep_rule(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        rule: NewRule,
    ) {
        let (Some(approvals), Some(asker)) = (dispatcher.approvals(), dispatcher.asker(session))
        else {
            return;
        };
        let label = rule.label();
        match approvals.add_rule(&asker.owner, rule).await {
            Ok(rule) => {
                tracing::info!(surface = "agent_host", %session, rule = rule.id,
                    "a person allowed a kind of call for good");
            }
            Err(error) => {
                tracing::warn!(surface = "agent_host", %session, kind = error.kind(), %error,
                    "an approval rule could not be saved");
                let text = format!(
                    "{label} was allowed this time only, because the rule could not be saved: {error}"
                );
                dispatcher.notify(
                    &dispatcher.session_uri(session),
                    &summary::notices::warning(text),
                );
            }
        }
    }
}

impl super::Live {
    /// Every mode the session's agent is in, goes to, or is shown to be in.
    /// `None` while the agent has not said which it is in.
    fn modes(&self, shown: &serde_json::Map<String, Value>) -> Option<Vec<Value>> {
        self.config.get(config::MODE_KEY)?;
        let changing = self
            .changing
            .iter()
            .map(|change| (&change.key, &change.value));
        let all = (self.config.iter())
            .chain(changing)
            .chain(self.overdue.values().map(|(key, value)| (key, value)))
            .chain(self.changes.iter().map(|(key, value)| (key, value)))
            .chain(shown)
            .filter(|(key, _)| *key == config::MODE_KEY)
            .map(|(_, value)| value)
            .chain(&self.early_mode);
        Some(all.cloned().collect())
    }
}

/// Put the host's own option in the `answer` a person picked back to the yes
/// for this time, which is all the agent hears. Says whether it was that one.
pub(super) fn is_lasting(answer: &mut Value, options: &[Value]) -> bool {
    let picked = &mut answer["outcome"]["optionId"];
    if *picked != ALWAYS {
        return false;
    }
    // Only a question that opens with one has the option.
    *picked = options
        .first()
        .map_or(Value::Null, |once| once["optionId"].clone());
    true
}

/// Whether `option` of a call's question makes a rule.
pub(crate) fn makes_rule(call: &ToolCallPendingConfirmationState, option: &str) -> bool {
    let labby = call.meta.as_ref().and_then(|meta| meta.get("labby"));
    let is_offered = labby.is_some_and(|labby| labby["request"]["rule"].is_object());
    let id = option.split_once('#').map_or(option, |(_, id)| id);
    is_offered && id == ALWAYS
}
