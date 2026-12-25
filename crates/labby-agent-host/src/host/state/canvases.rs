//! Canvases (`ahp-canvas:`): the artifacts that a chat's agent shows beside it.
//!
//! An agent writes an artifact to a file in its session's folders and shows it
//! with [`TOOL`], which the host offers on the MCP server that also lends it the
//! tools of clients. The file is the only copy. Clients read it with
//! `resourceRead` at an address that means nothing to anyone else, is new for
//! each version, is never logged and ends with the host: canvases are not kept.
//! Labby never serves an artifact over HTTP, so none can run on its origin or
//! with its sign-in.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ahp_types::state::CanvasState;
use serde_json::{Value, json};

use super::{ConnId, Core, action};
use crate::OwnerId;
use crate::host::Dispatcher;
use crate::host::dispatchable::{file_uri, uri_path};
use crate::host::server::workspace_of;

/// The tool an agent shows an artifact with.
pub(in crate::host) const TOOL: &str = "show_artifact";
const PREFIX: &str = "ahp-canvas:/";
const ADDRESS_PREFIX: &str = "labby-artifact:/";
/// Most artifacts one chat shows. The oldest goes for a new one.
const MAX_SHOWN: usize = 16;
const MAX_TEXT: usize = 200;

pub(super) struct CanvasEntry {
    pub(super) inc: u64,
    pub(super) owner: OwnerId,
    chat: String,
    /// The file, as a URI.
    file: String,
    pub(super) state: CanvasState,
    pub(super) subs: HashSet<ConnId>,
}

/// What an agent asks to show.
struct Shown {
    file: String,
    title: String,
    status: Option<String>,
}

/// How [`TOOL`] is described to an agent.
pub(in crate::host) fn descriptor() -> Value {
    json!({
        "name": TOOL,
        "description": "Show the person an artifact beside this chat, such as a page, an image or a document. Write it to one file in your working directory first; it cannot load other files. Call this again after you change the file, so that the person sees the new version.",
        "inputSchema": {"type": "object", "required": ["path"], "properties": {
            "path": {"type": "string", "description": "The file, absolute or from your working directory"},
            "title": {"type": "string", "description": "A short title; the file's name if left out"},
            "status": {"type": "string", "description": "A few words on its state, such as Draft"},
        }},
        "annotations": {"readOnlyHint": true, "openWorldHint": false},
    })
}

pub(in crate::host) fn is_address(uri: &str) -> bool {
    uri.starts_with(ADDRESS_PREFIX)
}

/// Show what an agent asks for in its chat. The answer to its tool call.
pub(in crate::host) async fn show(
    dispatcher: &Dispatcher,
    session: &str,
    workspaces: Option<&Path>,
    asked: &Value,
) -> Value {
    let folders = {
        let core = dispatcher.lock();
        let own = core.agent_folders(session);
        let own: Vec<PathBuf> = own.iter().filter_map(|uri| uri_path(uri)).collect();
        let id = core.sessions.get(session).map(|entry| entry.id.clone());
        let made = || workspace_of(workspaces?, &id?);
        // A session with no folder has one of its own.
        if own.is_empty() {
            made().into_iter().collect()
        } else {
            own
        }
    };
    let asked = asked.clone();
    let found = tokio::task::spawn_blocking(move || find(&folders, &asked)).await;
    let shown = found
        .unwrap_or_else(|_| Err("Labby could not look at the file".to_owned()))
        .and_then(|shown| dispatcher.lock().show_canvas(session, shown));
    match &shown {
        Ok(()) => tracing::info!(
            surface = "agent_host",
            session,
            "an agent shows an artifact"
        ),
        // The reason can name a file.
        Err(_) => tracing::info!(
            surface = "agent_host",
            session,
            "an agent's artifact could not be shown; the agent was told why"
        ),
    }
    let failed = shown.is_err();
    let text = shown
        .err()
        .unwrap_or_else(|| "The person can see it beside this chat.".to_owned());
    json!({"resultType": "complete", "isError": failed, "content": [{"type": "text", "text": text}]})
}

/// Find the file in the folders of the agent, the first of which it runs in.
fn find(folders: &[PathBuf], asked: &Value) -> Result<Shown, String> {
    let text = |key: &str| {
        let text = asked["arguments"][key].as_str()?.trim();
        (!text.is_empty()).then(|| text.chars().take(MAX_TEXT).collect::<String>())
    };
    let path = asked["arguments"]["path"]
        .as_str()
        .filter(|path| !path.is_empty());
    let path = path.ok_or("path is required")?;
    let cwd = folders.first().ok_or("this session has no folder")?;
    let file = cwd.join(path);
    let real = std::fs::canonicalize(&file).map_err(|error| format!("{path}: {}", error.kind()))?;
    let own = folders.iter().find_map(|folder| {
        let inside = real
            .strip_prefix(std::fs::canonicalize(folder).ok()?)
            .ok()?;
        Some(folder.join(inside))
    });
    let own = own.ok_or_else(|| format!("{path} is not in a folder of this session"))?;
    if !real.is_file() {
        return Err(format!("{path} is not a file"));
    }
    let name = own
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    Ok(Shown {
        title: text("title").or(name).unwrap_or_default(),
        status: text("status"),
        file: file_uri(&own),
    })
}

fn new_address() -> String {
    format!("{ADDRESS_PREFIX}{}", uuid::Uuid::new_v4())
}

impl Core {
    /// Show a file in the chat of a session's agent, or its new version.
    fn show_canvas(&mut self, session: &str, shown: Shown) -> Result<(), String> {
        let entry = self.sessions.get(session).ok_or("the session is gone")?;
        let chat = entry
            .state
            .default_chat
            .clone()
            .ok_or("the chat is closed")?;
        let owner = entry.owner.clone();
        let known = self.canvases.iter();
        let known = known.filter(|(_, canvas)| canvas.chat == chat && canvas.file == shown.file);
        let known = known
            .map(|(uri, canvas)| (uri.clone(), canvas.state.clone()))
            .next();
        if let Some((uri, mut state)) = known {
            state.title = Some(shown.title);
            state.status = shown.status;
            state.uri = Some(new_address());
            self.change_canvas(&uri, &state);
            return Ok(());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let uri = format!("{PREFIX}{id}");
        let state = json!({"instanceId": id, "extensionId": "labby", "extensionName": "Labby",
            "canvasId": "artifact", "title": shown.title, "status": shown.status,
            "uri": new_address()});
        let canvas = CanvasEntry {
            inc: self.next_inc(),
            owner,
            chat: chat.clone(),
            file: shown.file,
            state: serde_json::from_value(state).map_err(|error| error.to_string())?,
            subs: HashSet::new(),
        };
        self.canvases.insert(uri.clone(), canvas);
        let mut listed = self.canvases_of(&chat);
        listed.push(uri);
        let over = listed.len().saturating_sub(MAX_SHOWN);
        for old in listed.drain(..over) {
            self.drop_canvas(&old);
        }
        let listed: Vec<Value> = listed.iter().map(|uri| json!({"resource": uri})).collect();
        let news = json!({"type": "chat/canvasesChanged", "canvases": listed});
        self.commit_internal(&chat, action(news));
        Ok(())
    }

    fn change_canvas(&mut self, uri: &str, state: &CanvasState) {
        let news = json!({"type": "canvas/stateChanged", "canvas": state});
        self.commit_internal(uri, action(news));
    }

    fn canvases_of(&self, chat: &str) -> Vec<String> {
        let listed = self
            .chats
            .get(chat)
            .and_then(|chat| chat.state.canvases.as_ref());
        listed
            .into_iter()
            .flatten()
            .map(|one| one.resource.clone())
            .collect()
    }

    fn drop_canvas(&mut self, uri: &str) {
        if let Some(canvas) = self.canvases.remove(uri) {
            for conn in canvas.subs {
                if let Some(conn) = self.conns.get_mut(&conn) {
                    conn.forget(uri);
                }
            }
        }
    }

    /// A chat is gone, and what its agent showed goes with it.
    pub(super) fn drop_canvases_of(&mut self, chat: &str) {
        for uri in self.canvases_of(chat) {
            self.drop_canvas(&uri);
        }
    }

    /// The file at an artifact's address, for a client that may see the canvas.
    pub(in crate::host) fn artifact_at(&self, conn: ConnId, address: &str) -> Option<String> {
        let owner = self.owner_of(conn)?;
        let mut canvases = self.canvases.values();
        let at = |canvas: &&CanvasEntry| canvas.state.uri.as_deref() == Some(address);
        let canvas = canvases.find(at).filter(|canvas| canvas.owner == owner)?;
        Some(canvas.file.clone())
    }

    /// The file at an artifact's address cannot be read any more.
    pub(in crate::host) fn artifact_gone(&mut self, address: &str) {
        let mut canvases = self.canvases.iter();
        let gone = canvases.find(|(_, canvas)| canvas.state.uri.as_deref() == Some(address));
        if let Some((uri, mut state)) = gone.map(|(uri, one)| (uri.clone(), one.state.clone())) {
            state.uri = None;
            self.change_canvas(&uri, &state);
        }
    }

    #[cfg(test)]
    pub(in crate::host) fn canvas_state(&self, uri: &str) -> Option<CanvasState> {
        self.canvases.get(uri).map(|canvas| canvas.state.clone())
    }

    #[cfg(test)]
    pub(super) fn seed_canvas_for_test(&mut self, uri: &str, owner: OwnerId, state: CanvasState) {
        let canvas = CanvasEntry {
            inc: self.next_inc(),
            owner,
            chat: String::new(),
            file: String::new(),
            state,
            subs: HashSet::new(),
        };
        self.canvases.insert(uri.to_owned(), canvas);
    }
}

/// The media type of an artifact, by its file's name.
pub(in crate::host) fn content_type(file: &str) -> Option<&'static str> {
    let (_, ending) = file.rsplit_once('.')?;
    Some(match ending.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}
