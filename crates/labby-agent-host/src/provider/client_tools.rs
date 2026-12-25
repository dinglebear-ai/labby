//! The MCP server that hands an agent the tools clients lend its session, over
//! the ACP connection the agent already has ([MCP over ACP]): `mcp/message`
//! carries one MCP request of the stateless 2026-07-28 revision. This answers
//! what only needs the list, and leaves `tools/call` to the mapper.
//!
//! Each start of an agent session gets a server id of its own, which routes a
//! request to the session it was given to: agents list tools before they answer
//! `session/new`, when no session id exists yet.
//!
//! [MCP over ACP]: https://agentclientprotocol.com/rfds/mcp-over-acp

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

use super::rpc;
use crate::SessionId;
use crate::client_tools::SERVER;

pub(crate) const MESSAGE_METHOD: &str = "mcp/message";
/// An agent only gets a server of this transport when it advertises it.
pub(super) const CAPABILITY: &str = "/mcpCapabilities/acp";
const VERSION: &str = "2026-07-28";
const SUBSCRIPTION: &str = "io.modelcontextprotocol/subscriptionId";
/// Most `subscriptions/listen` requests one agent session may leave open.
const MAX_LISTENERS: usize = 8;

/// What the reader does with an `mcp/message` request.
pub(super) enum Taken {
    /// Send these lines.
    Answered(Vec<String>),
    /// A client of this session is to run a tool.
    Call(SessionId),
}

#[derive(Default)]
struct Served {
    tools: Vec<Value>,
    /// The id the running agent has for the server; `None` when it has none.
    server: Option<String>,
    /// The tools the agent last listed.
    listed: Option<Vec<Value>>,
    /// Its open `subscriptions/listen` requests: ACP's id and MCP's.
    listeners: Vec<(Value, String)>,
}

/// The tools of every session, for all agent processes.
#[derive(Default)]
pub(super) struct ClientTools(Mutex<HashMap<SessionId, Served>>);

impl ClientTools {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Served>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The server's declaration for a session that is about to start.
    pub(super) fn declare(&self, session: &SessionId) -> Value {
        let id = uuid::Uuid::new_v4().to_string();
        let mut sessions = self.lock();
        let served = sessions.entry(session.clone()).or_default();
        served.server = Some(id.clone());
        served.listed = None;
        served.listeners.clear();
        json!({"type": "acp", "name": SERVER, "serverId": id})
    }

    /// Change the tools; returns the lines that tell the agent.
    pub(super) fn set(&self, session: &SessionId, tools: Vec<Value>) -> Vec<String> {
        let mut sessions = self.lock();
        let served = sessions.entry(session.clone()).or_default();
        if served.tools == tools {
            return Vec::new();
        }
        served.tools = tools;
        let Some(server) = &served.server else {
            return Vec::new();
        };
        let told = served.listeners.iter().map(|(_, request)| {
            notice(
                server,
                request,
                "notifications/tools/list_changed",
                json!({}),
            )
        });
        told.collect()
    }

    /// Whether the running agent goes by an older list, and has not asked to
    /// hear of changes.
    pub(super) fn is_outdated(&self, session: &SessionId) -> bool {
        self.lock().get(session).is_some_and(|served| {
            served.server.is_some()
                && served.listeners.is_empty()
                && served
                    .listed
                    .as_ref()
                    .is_some_and(|listed| *listed != served.tools)
        })
    }

    /// The session's agent has stopped, or no longer has the session. Returns
    /// the answers to what it still listens for.
    pub(super) fn close(&self, session: &SessionId) -> Vec<String> {
        let served = self.lock().remove(session);
        let open = served.into_iter().flat_map(|served| served.listeners);
        open.map(|(id, _)| cancelled(&id)).collect()
    }

    /// Drop the tools of a session that no agent runs.
    pub(super) fn forget(&self, session: &SessionId) {
        let mut sessions = self.lock();
        if sessions
            .get(session)
            .is_some_and(|served| served.server.is_none())
        {
            sessions.remove(session);
        }
    }

    /// The agent no longer listens on this request (`$/cancel_request`).
    pub(super) fn stop_listening(&self, id: &Value) -> Option<String> {
        let mut sessions = self.lock();
        sessions.values_mut().find_map(|served| {
            let at = served.listeners.iter().position(|(open, _)| open == id)?;
            served.listeners.remove(at);
            Some(cancelled(id))
        })
    }

    /// Take an `mcp/message` request. `has` says whether the asking process runs
    /// the host session, under the agent session that the request names, if any.
    pub(super) fn take(
        &self,
        id: &Value,
        params: &Value,
        has: impl Fn(&SessionId, Option<&str>) -> bool,
    ) -> Taken {
        let refuse = |code: i64, why: &str| {
            let answer = Err(rpc::error_object(code, why));
            Taken::Answered(vec![rpc::response_line(id, &answer)])
        };
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        let (Some(server), Some(request), Some(method)) =
            (text("serverId"), text("requestId"), text("method"))
        else {
            return refuse(-32602, "serverId, requestId and method are required");
        };
        let mut sessions = self.lock();
        let known = sessions
            .iter_mut()
            .find(|(_, served)| served.server.as_deref() == Some(server));
        let Some((session, served)) = known else {
            return refuse(-32002, "no such MCP server");
        };
        let named = rpc::session_id_of(params);
        if named.is_some() && !has(session, named) {
            return refuse(-32602, "the session does not have this MCP server");
        }
        let answer = |outcome: Value| Taken::Answered(vec![rpc::response_line(id, &Ok(outcome))]);
        let failed =
            |code: i64, why: &str| answer(json!({"error": {"code": code, "message": why}}));
        match method {
            "server/discover" => answer(json!({"result": {
                "resultType": "complete", "supportedVersions": [VERSION],
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
                "ttlMs": 0, "cacheScope": "private"}})),
            "tools/list" => {
                served.listed = Some(served.tools.clone());
                answer(
                    json!({"result": {"resultType": "complete", "tools": served.tools,
                    "ttlMs": 0, "cacheScope": "private"}}),
                )
            }
            "tools/call" if !has(session, None) => {
                failed(-32600, "the session has not started yet")
            }
            "tools/call" => Taken::Call(session.clone()),
            "subscriptions/listen" => {
                if served.listeners.len() >= MAX_LISTENERS {
                    return refuse(-32004, "too many open subscriptions");
                }
                let wants = params.pointer("/params/notifications/toolsListChanged");
                let hears = if wants == Some(&json!(true)) {
                    served.listeners.push((id.clone(), request.to_owned()));
                    json!({"toolsListChanged": true})
                } else {
                    // Nothing else ever changes here.
                    json!({})
                };
                let acknowledged = notice(
                    server,
                    request,
                    "notifications/subscriptions/acknowledged",
                    json!({"notifications": hears}),
                );
                Taken::Answered(vec![acknowledged])
            }
            _ => failed(-32601, "Method not found"),
        }
    }
}

fn cancelled(id: &Value) -> String {
    let answer = super::cancelled_answer(MESSAGE_METHOD);
    rpc::response_line(id, &answer)
}

/// An MCP notification on the subscription that `request` opened.
fn notice(server: &str, request: &str, method: &str, mut params: Value) -> String {
    params["_meta"] = json!({SUBSCRIPTION: request});
    let message =
        json!({"serverId": server, "requestId": request, "method": method, "params": params});
    rpc::notification_line(MESSAGE_METHOD, &message)
}
