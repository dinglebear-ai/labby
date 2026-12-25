//! The tools a client lends a session (AHP `activeClients[].tools`), as the
//! agent has them: tools of one MCP server that the host serves over ACP
//! (`provider/client_tools.rs`). The client that lent a tool runs it, with the
//! `chat/toolCall*` actions (`map/client_tools.rs`).

use std::collections::HashSet;

use ahp_types::state::{SessionState, ToolCallState, ToolDefinition, ToolResultContent};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// The MCP server's name, which agents show and build a tool's name with.
pub(crate) const SERVER: &str = "client-tools";

/// A client's tool under the name the agent has for it.
pub(crate) struct LentTool<'a> {
    pub(crate) name: String,
    pub(crate) client_id: &'a str,
    pub(crate) tool: &'a ToolDefinition,
}

/// The tools of a session's active clients. A name says whose tool it is, and
/// stays so whoever comes and goes: agents keep what a person approved by name.
pub(crate) fn lent(session: &SessionState) -> Vec<LentTool<'_>> {
    let mut taken = HashSet::new();
    let clients = session.active_clients.iter();
    clients
        .flat_map(|client| client.tools.iter().map(move |tool| (client, tool)))
        .map(|(client, tool)| LentTool {
            name: agent_name(&client.client_id, &tool.name),
            client_id: &client.client_id,
            tool,
        })
        // An MCP server has each once, also when a client brings one twice.
        .filter(|lent| taken.insert(lent.name.clone()))
        .collect()
}

/// Longest start of a tool's own name in the agent's. With the hash and what
/// agents put in front (`mcp__client-tools__`) it has the 64 characters that
/// every model API takes.
const MAX_PLAIN: usize = 36;

/// The agent's name for a client's tool: its own, in the characters that model
/// APIs take, and a hash that is this client's tool's alone.
pub(crate) fn agent_name(client: &str, tool: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let named: String = tool
        .chars()
        .take(MAX_PLAIN)
        .map(|c| if plain(c) { c } else { '_' })
        .collect();
    let whose = Sha256::digest(json!([client, tool]).to_string());
    let whose: String = whose.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{named}-{whose}")
}

/// The MCP tool of each, for `tools/list`.
pub(crate) fn descriptors(session: &SessionState) -> Vec<Value> {
    let described = lent(session).into_iter().map(|lent| {
        let mut tool = serde_json::to_value(lent.tool).unwrap_or_default();
        tool["name"] = json!(lent.name);
        if !tool["inputSchema"].is_object() {
            // MCP has every tool say what it takes.
            tool["inputSchema"] = json!({"type": "object"});
        }
        tool
    });
    described.collect()
}

/// The name of a client's tool that an agent's report of a tool call is for:
/// Claude names it after the server, and Codex tells the server and the tool.
pub(crate) fn called(update: &Value) -> Option<&str> {
    let named = update.pointer("/_meta/claudeCode/toolName");
    let named = named.or_else(|| update.get("name")).and_then(Value::as_str);
    let of_server = |name: &'_ str| {
        let rest = name.strip_prefix("mcp__")?.strip_prefix(SERVER)?;
        rest.strip_prefix("__").map(str::len)
    };
    if let Some(name) = named
        && let Some(length) = of_server(name)
    {
        return name.get(name.len() - length..);
    }
    let input = update.get("rawInput")?;
    let codex = update.pointer("/_meta/is_mcp_tool_call") == Some(&json!(true));
    (codex && input["server"] == SERVER)
        .then(|| input["tool"].as_str())
        .flatten()
}

/// What the agent gets for a call that has ended, as MCP's `tools/call` answers
/// it. `None` while a client still runs it or looks at its result.
pub(crate) fn result(call: &ToolCallState) -> Option<Value> {
    let failed = |why: &str| json!({"resultType": "complete", "isError": true, "content": [{"type": "text", "text": why}]});
    match call {
        ToolCallState::Completed(done) => {
            let blocks = done.content.iter().flatten();
            let mut content: Vec<Value> = blocks.filter_map(mcp_content).collect();
            let error = done.error.as_ref();
            if let Some(why) = error.and_then(|error| error["message"].as_str()) {
                content.push(json!({"type": "text", "text": why}));
            }
            if content.is_empty() {
                let said = serde_json::to_value(&done.past_tense_message).unwrap_or_default();
                let said = said.as_str().or_else(|| said["markdown"].as_str());
                content.push(json!({"type": "text", "text": said.unwrap_or_default()}));
            }
            let mut result =
                json!({"resultType": "complete", "isError": !done.success, "content": content});
            if let Some(structured) = &done.structured_content {
                result["structuredContent"] = json!(structured);
            }
            Some(result)
        }
        ToolCallState::Cancelled(_) => Some(failed("the person refused this call or its result")),
        _ => None,
    }
}

/// A block of a client's result as MCP has it. A terminal or a chat is a client's
/// to look at, and says nothing to the agent.
fn mcp_content(block: &ToolResultContent) -> Option<Value> {
    Some(match block {
        ToolResultContent::Text(text) => json!({"type": "text", "text": text.text}),
        ToolResultContent::EmbeddedResource(file) => {
            let kind = file.content_type.split('/').next().unwrap_or_default();
            if matches!(kind, "image" | "audio") {
                json!({"type": kind, "data": file.data, "mimeType": file.content_type})
            } else {
                json!({"type": "resource", "resource": {
                    "uri": "client-tool:/result", "blob": file.data, "mimeType": file.content_type}})
            }
        }
        ToolResultContent::Resource(link) => {
            let name = link.uri.rsplit('/').next().unwrap_or(&link.uri);
            let mut block = json!({"type": "resource_link", "uri": link.uri, "name": name});
            if let Some(kind) = &link.content_type {
                block["mimeType"] = json!(kind);
            }
            block
        }
        ToolResultContent::FileEdit(edit) => {
            let side = edit.after.as_ref().or(edit.before.as_ref())?;
            json!({"type": "text", "text": format!("Changed {}", side.uri)})
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(clients: Value) -> SessionState {
        let state = json!({"provider": "claude", "title": "", "status": 1, "lifecycle": "ready",
            "activeClients": clients, "chats": []});
        serde_json::from_value(state).unwrap()
    }

    #[test]
    fn every_lent_tool_has_a_name_of_its_own() {
        let state = session(json!([
            {"clientId": "a", "tools": [{"name": "open.file"}, {"name": "open_file"}]},
            {"clientId": "b", "tools": [{"name": "open.file", "inputSchema": {"type": "object", "properties": {}}}]},
        ]));
        let names: Vec<_> = lent(&state)
            .iter()
            .map(|tool| (tool.client_id.to_owned(), tool.name.clone()))
            .collect();
        let name = |client: &str, tool: &str| (client.to_owned(), agent_name(client, tool));
        let all = [
            name("a", "open.file"),
            name("a", "open_file"),
            name("b", "open.file"),
        ];
        assert_eq!(names, all);
        let distinct: HashSet<_> = all.iter().map(|(_, name)| name).collect();
        assert_eq!(distinct.len(), 3);
        assert!(distinct.iter().all(|name| name.starts_with("open_file-")));
        let described = descriptors(&state);
        assert_eq!(described[0]["inputSchema"], json!({"type": "object"}));
        assert_eq!(described[2]["inputSchema"]["properties"], json!({}));
    }

    #[test]
    fn a_reported_call_names_its_tool() {
        let claude = json!({"_meta": {"claudeCode": {"toolName": "mcp__client-tools__open_file"}}});
        assert_eq!(called(&claude), Some("open_file"));
        let other = json!({"_meta": {"claudeCode": {"toolName": "mcp__client__open_file"}}});
        assert_eq!(called(&other), None);
        let mut codex = json!({"_meta": {"is_mcp_tool_call": true},
            "rawInput": {"server": "client-tools", "tool": "open_file", "arguments": {}}});
        assert_eq!(called(&codex), Some("open_file"));
        // A tool's own input may look like it.
        codex["_meta"] = json!({});
        assert_eq!(called(&codex), None);
    }

    #[test]
    fn a_result_reaches_the_agent_once_it_is_final() {
        let base = json!({"toolCallId": "1", "toolName": "t", "displayName": "T",
            "invocationMessage": "Running", "confirmed": "not-needed"});
        let state = |more: Value| -> ToolCallState {
            let mut state = base.clone();
            for (key, value) in more.as_object().unwrap() {
                state[key] = value.clone();
            }
            serde_json::from_value(state).unwrap()
        };
        assert_eq!(result(&state(json!({"status": "running"}))), None);
        let done = json!({"status": "completed", "success": true, "pastTenseMessage": "Ran it",
            "content": [{"type": "embeddedResource", "data": "AA==", "contentType": "image/png"}],
            "structuredContent": {"n": 1}});
        assert_eq!(
            result(&state(done)),
            Some(json!({"resultType": "complete", "isError": false,
                "content": [{"type": "image", "data": "AA==", "mimeType": "image/png"}],
                "structuredContent": {"n": 1}}))
        );
        let failed = json!({"status": "completed", "success": false, "pastTenseMessage": "Tried"});
        let failed = result(&state(failed)).unwrap();
        assert_eq!(failed["isError"], true);
        assert_eq!(failed["content"][0]["text"], "Tried");
        let denied = json!({"status": "cancelled", "reason": "result-denied"});
        assert_eq!(result(&state(denied)).unwrap()["isError"], true);
    }

    /// Claude's API takes names of up to 128 characters, OpenAI's of up to 64,
    /// and one that is too long fails every turn of the session.
    #[test]
    fn no_name_is_longer_than_model_apis_take() {
        let long = "x".repeat(200);
        let other = format!("{long}y");
        let state = session(json!([{"clientId": "a",
            "tools": [{"name": long}, {"name": other}, {"name": "é".repeat(200)}, {"name": ""}]}]));
        let names = lent(&state);
        assert_eq!(names.len(), 4);
        for lent in names {
            let name = format!("mcp__{SERVER}__{}", lent.name);
            assert!(name.len() <= 64, "{} characters", name.len());
        }
    }
}
