//! A client's tool in a chat: the agent calls it over MCP, the client that lent
//! it runs it with the `chat/toolCall*` actions, and the agent gets the result
//! that the chat's state then has.

use ahp_types::state::{ChatState, ResponsePart, ToolCallState};
use serde_json::{Value, json};

use super::turns::{Lent, field, now_ms, text};
use super::{AcpMapper, run_apart, undelivered};
use crate::host::{Dispatcher, MapContext, tool_call_id_of};
use crate::provider::rpc_error_object;
use crate::{ProviderRuntime, SessionId, client_tools};

/// The tool a client lent under this name, for its call to show in the chat.
pub(super) fn lent(dispatcher: &Dispatcher, session: &SessionId, name: &str) -> Option<Lent> {
    let state = dispatcher.shown_session(session)?;
    let tools = client_tools::lent(&state);
    let lent = tools.into_iter().find(|lent| lent.name == name)?;
    let title = lent.tool.title.as_ref().unwrap_or(&lent.tool.name);
    Some(Lent {
        client_id: lent.client_id.to_owned(),
        name: lent.tool.name.clone(),
        title: title.clone(),
    })
}

/// A call in the chat's running turn, or in one that has ended.
pub(super) fn call_in<'a>(chat: &'a ChatState, id: &str) -> Option<&'a ToolCallState> {
    let active = chat.active_turn.iter().map(|turn| &turn.response_parts);
    let ended = chat.turns.iter().rev().map(|turn| &turn.response_parts);
    active.chain(ended).flatten().find_map(|part| match part {
        ResponsePart::ToolCall(part) if tool_call_id_of(&part.tool_call) == Some(id) => {
            Some(&part.tool_call)
        }
        _ => None,
    })
}

/// Whether the call is in the running turn and was refused or has ended.
pub(super) fn is_over(chat: &ChatState, id: &str) -> Option<()> {
    let parts = &chat.active_turn.as_ref()?.response_parts;
    let call = parts.iter().find_map(|part| match part {
        ResponsePart::ToolCall(part) if tool_call_id_of(&part.tool_call) == Some(id) => {
            Some(&part.tool_call)
        }
        _ => None,
    })?;
    matches!(
        call,
        ToolCallState::Cancelled(_) | ToolCallState::Completed(_)
    )
    .then_some(())
}

impl AcpMapper {
    /// The agent calls a client's tool (MCP's `tools/call`): show the call as
    /// running, which has the client run it.
    pub(super) async fn call_client_tool<P>(
        &self,
        context: &MapContext<'_, P>,
        request_id: Value,
        params: &Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let (dispatcher, session) = (context.dispatcher, context.session);
        let asked = field(params, "params");
        let name = text(asked, "name").unwrap_or_default();
        let Some(lent) = lent(dispatcher, session, name) else {
            // Its client may have left since the agent read the list.
            tracing::info!(surface = "agent_host", %session, "an agent called a tool that no client lends the session now");
            let error = rpc_error_object(-32602, "no client lends this session such a tool now");
            self.answer_tool(context, request_id, json!({"error": error}))
                .await;
            return;
        };
        let (client, tool) = (lent.client_id.clone(), lent.name.clone());
        let child = self.with(session, |live| live.child_of(params));
        let child = child.as_deref();
        let stopped = self.with(session, |live| {
            let root = child.is_none() && live.cancelled.is_some();
            root || live
                .lane(child)
                .is_none_or(|lane| lane.mapper().is_silenced())
        });
        if !stopped {
            self.open_for_request(dispatcher, session, child);
        }
        let input = asked.get("arguments").filter(|input| !input.is_null());
        let input = input.map(Value::to_string);
        let id = text(params, "toolCallId");
        let started = self.with(session, |live| {
            let lane = live.lane(child).filter(|_| !stopped);
            let lane = lane.ok_or("the turn was stopped before the tool could run")?;
            // One that still runs keeps its id.
            let new = id.filter(|id| lane.lent_calls.contains_key(*id));
            let new = new.map(|_| format!("client-tool-{}", uuid::Uuid::new_v4()));
            let id = new.as_deref().or(id);
            let (id, actions) = lane.mapper().client_call(id, lent, input, now_ms())?;
            lane.lent_calls.insert(id, request_id.clone());
            Ok::<_, &str>(actions)
        });
        let actions = match started {
            Ok(actions) => actions,
            Err(why) => {
                tracing::info!(surface = "agent_host", %session, why, "an agent's call of a client's tool did not run");
                let result = json!({"resultType": "complete", "isError": true,
                "content": [{"type": "text", "text": why}]});
                self.answer_tool(context, request_id, json!({"result": result}))
                    .await;
                return;
            }
        };
        tracing::info!(surface = "agent_host", %session, client, tool, "an agent called a client's tool");
        self.publish_in(dispatcher, session, child, actions);
        self.settle_client_tools(context).await;
    }

    /// Give the agent the results of those calls that have one.
    pub(super) async fn settle_client_tools<P>(&self, context: &MapContext<'_, P>)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let (dispatcher, session) = (context.dispatcher, context.session);
        let open = self.with(session, |live| {
            live.lanes()
                .flat_map(|(child, lane)| {
                    let calls = lane.lent_calls.keys().cloned();
                    calls.map(move |id| (child.clone(), id)).collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        });
        for (child, id) in open {
            let chat = self.chat_at(dispatcher, session, child.as_deref());
            let result = chat.and_then(|chat| {
                dispatcher.look_at(&chat, |chat| {
                    Some(client_tools::result(call_in(chat, &id)?))
                })
            });
            let result = match result {
                Some(result) => result,
                None => Some(json!({"resultType": "complete", "isError": true,
                    "content": [{"type": "text", "text": "the call is no longer in the chat"}]})),
            };
            let Some(result) = result else {
                continue;
            };
            let request = self.with(session, |live| {
                let lane = live.lane(child.as_deref())?;
                lane.mapper().client_call_over(&id);
                lane.lent_calls.remove(&id)
            });
            if let Some(request) = request {
                self.answer_tool(context, request, json!({"result": result}))
                    .await;
            }
        }
    }

    /// The agent waits no more for a client's tool, so the client need not go
    /// on with it.
    pub(super) fn client_tool_withdrawn(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        request_id: &Value,
    ) {
        let ended = self.with(session, |live| {
            live.lanes().find_map(|(child, lane)| {
                let mut calls = lane.lent_calls.iter();
                let id = calls.find(|(_, open)| *open == request_id)?.0.clone();
                lane.lent_calls.remove(&id);
                Some((child, lane.mapper().client_call_dropped(&id)?))
            })
        });
        if let Some((child, action)) = ended {
            self.publish_in(dispatcher, session, child.as_deref(), vec![action]);
        }
    }

    async fn answer_tool<P>(&self, context: &MapContext<'_, P>, request_id: Value, outcome: Value)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let (provider, session) = (context.provider.clone(), context.session.clone());
        // Every session's events wait behind this one.
        run_apart(async move {
            if let Err(error) = provider.respond(&session, request_id, Ok(outcome)).await {
                undelivered(&session, "the result of a client's tool", &error);
            }
        })
        .await;
    }
}
