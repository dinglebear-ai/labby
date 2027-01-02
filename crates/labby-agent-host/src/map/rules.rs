//! Where the rules a person made (`approvals`) meet an agent's questions.
//!
//! A question is looked at once, when it comes. What the rules answer is
//! confirmed as `setting`; for the rest, the host's own "Always allow" stands
//! where the agent's would, if a rule could answer it from now on. Every app
//! shows that option, and none has to know of rules.

use std::path::PathBuf;
use std::time::Duration;

use ahp_types::state::ToolCallPendingConfirmationState;
use serde_json::{Value, json};

use super::turns::{field, text};
use super::{AcpMapper, config};
use crate::approvals::{Answer, Approvals, LASTING, NewRule, Question};
use crate::host::Dispatcher;
use crate::provider::MARK;
use crate::{AgentHostError, OwnerId, ProviderKind, SessionId, summary};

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

/// The longest a question waits for the rules before the person is asked.
const JUDGE_LIMIT: Duration = Duration::from_secs(2);

/// What a question's conversation is like.
#[derive(Debug, Clone, PartialEq)]
struct Facts {
    modes: Vec<Value>,
    /// A subagent's own folder.
    folder: Option<PathBuf>,
    off_limits: bool,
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

/// Whether an update is of a call that moves Claude to another folder.
pub(super) fn is_going_to_worktree(update: &Value) -> bool {
    tool(update) == Some("EnterWorktree")
}

impl AcpMapper {
    /// Hold a permission question against what its owner allowed for good.
    pub(super) async fn rule(
        &self,
        dispatcher: &Dispatcher,
        approvals: Approvals,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
    ) -> Option<Ruled> {
        if approvals.rests() {
            return None;
        }
        let hung = approvals.clone();
        let asker = dispatcher.asker(session)?;
        // A command's rule goes by the folder it runs in.
        let moved = self.with(session, |live| live.in_worktree);
        if moved && tool(field(params, "toolCall")) == Some("Bash") {
            return None;
        }
        let facts = self.facts(dispatcher, session, child, params)?;
        let (owner, provider, folder) = (asker.owner, asker.provider, asker.folder);
        let (known, asked) = (facts.clone(), params.clone());
        // It reads the disk, and a path can be on one that hangs.
        let judged = tokio::task::spawn_blocking(move || {
            let call = field(&asked, "toolCall");
            let modes: Vec<&Value> = known.modes.iter().collect();
            let options = field(&asked, "options").as_array()?;
            let question = Question {
                provider: &provider,
                modes: &modes,
                off_limits: known.off_limits,
                cwd: known.folder.as_deref().unwrap_or(&folder),
                tool: tool(call)?,
                input: field(call, "rawInput"),
                server: field(field(field(call, "_meta"), "claudeCode"), "mcpServer"),
                options,
                reason: reason(&asked),
            };
            let answer = approvals.answer(&owner, &question);
            let taken = |option: &Value| text(option, "optionId") == Some(ALWAYS);
            let offer = (answer.is_none() && !options.iter().any(taken))
                .then(|| approvals.offer(&question))
                .flatten();
            Some(Ruled { answer, offer })
        });
        let Ok(judged) = tokio::time::timeout(JUDGE_LIMIT, judged).await else {
            tracing::warn!(surface = "agent_host", %session,
                "the approval rules took too long to look at, so people are asked for a minute");
            hung.rest();
            return None;
        };
        // The person can have changed the mode meanwhile.
        let same = self.facts(dispatcher, session, child, params)? == facts;
        judged.ok()?.filter(|_| same)
    }

    /// What the host knows of a question and the conversation it came in.
    /// `None` where that says too little for a rule.
    fn facts(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
    ) -> Option<Facts> {
        let call = field(params, "toolCall");
        let call_id = text(call, "toolCallId")?;
        let parent = field(field(field(call, "_meta"), "claudeCode"), "parentToolUseId");
        // A client's change is there before the session's queue gets to it.
        let uri = dispatcher.session_uri(session);
        let shown = dispatcher.session_state(&uri)?.config?.values;
        let (modes, folder, fresh) = self.with(session, |live| {
            let mut modes = live.modes(&shown)?;
            let folder = if let Some(child) = child {
                // The agent says its mode before the subagent's first tool.
                modes.push(live.children.get(child)?.mode.clone()?);
                live.children.folder(child).map(PathBuf::from)
            } else {
                None
            };
            let lane = live.lane(child)?;
            // The agent streams a call of its own before it asks. A subagent's
            // that is not announced, or a workflow's, is only reported for the
            // question. Nobody knows the mode of those.
            let own = child.is_some() || (parent.is_null() && lane.mapper().is_own(call_id));
            let fresh = !lane.parked.contains_key(call_id) && lane.mapper().is_unasked(call_id);
            own.then_some((modes, folder, fresh))
        })?;
        let lent = crate::client_tools::called(call)
            .and_then(|name| super::client_tools::lent(dispatcher, session, name));
        let off_limits = dispatcher.asker(session)?.read_only
            || !fresh
            || lent.is_some()
            || field(field(params, MARK), "standalone") == true
            || self.is_over(dispatcher, session, child, call_id);
        Some(Facts {
            modes,
            folder,
            off_limits,
        })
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
        // The agent waits for its answer, and Stop behind it.
        let saving = tokio::time::timeout(JUDGE_LIMIT, approvals.add_rule(&asker.owner, rule));
        let saved = saving.await.unwrap_or_else(|_| {
            approvals.rest();
            Err(AgentHostError::Unavailable(
                "the disk did not answer in time; see Settings \u{203a} Approvals for whether it was saved after all".into(),
            ))
        });
        match saved {
            Ok(rule) => {
                tracing::info!(surface = "agent_host", %session, rule = rule.id,
                    "a person allowed a kind of call for good");
            }
            Err(error) => {
                tracing::warn!(surface = "agent_host", %session, kind = error.kind(), %error,
                    "an approval rule could not be saved");
                let text = format!(
                    "{label} was allowed this time. The rule for it could not be saved: {error}"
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
