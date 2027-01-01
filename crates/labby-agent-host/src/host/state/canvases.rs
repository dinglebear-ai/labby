//! Canvases (`ahp-canvas:`): the artifacts that a chat's agent shows beside it.
//!
//! An agent writes an artifact to a file in its session's folders and shows it
//! with [`TOOL`], which the host offers on the MCP server that also lends it the
//! tools of clients. What it saves as an artifact in Labby's Code Mode shows by
//! itself, if it is a page. A copy of each version goes to the
//! [keeper](crate::host::Keeper), if there is one; what a canvas shows is the
//! file itself. Clients read it with
//! `resourceRead` at an address that means nothing to anyone else, is new for
//! each version, is never logged and ends with the host: canvases are not kept.
//! Labby never serves an artifact over HTTP, so none can run on its origin or
//! with its sign-in.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ahp_types::state::CanvasState;
use serde_json::{Value, json};

use super::{ConnId, Core, action};
use crate::host::Dispatcher;
use crate::host::dispatchable::{file_uri, session_uri, uri_path};
use crate::host::keeping::{self, About, Content, Waiting};
use crate::host::server::workspace_of;
use crate::{OwnerId, SessionId};

/// The tool an agent shows an artifact with.
pub(in crate::host) const TOOL: &str = "show_artifact";
const PREFIX: &str = "ahp-canvas:/";
const ADDRESS_PREFIX: &str = "labby-artifact:/";
/// Most artifacts one chat shows. The oldest goes for a new one.
const MAX_SHOWN: usize = 16;
/// Most of those that the agent only saved.
const MAX_SAVED: usize = 8;
const MAX_TEXT: usize = 200;

pub(super) struct CanvasEntry {
    pub(super) inc: u64,
    /// When its latest version was shown; the lowest goes first.
    version: u64,
    pub(super) owner: OwnerId,
    chat: String,
    file: ShownFile,
    pub(super) state: CanvasState,
    pub(super) subs: HashSet<ConnId>,
}

/// Where an artifact is.
#[derive(Clone)]
pub(in crate::host) struct ShownFile {
    /// As a URI.
    pub(in crate::host) uri: String,
    pub(in crate::host) saved: Option<Saved>,
}

/// An artifact of Code Mode, which each run saves in a folder of its own.
#[derive(Clone)]
pub(in crate::host) struct Saved {
    /// The folder of the run.
    pub(in crate::host) folder: PathBuf,
    /// Its path there, which its next version has too.
    pub(in crate::host) path: String,
    pub(in crate::host) content_type: &'static str,
}

impl ShownFile {
    /// Whether `other` is a version of this artifact.
    fn is_same(&self, other: &Self) -> bool {
        match (&self.saved, &other.saved) {
            (Some(one), Some(other)) => one.path == other.path,
            (None, None) => self.uri == other.uri,
            _ => false,
        }
    }
}

/// What an agent shows.
struct Shown {
    file: ShownFile,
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
pub(crate) async fn show(
    dispatcher: &Dispatcher,
    session: &str,
    workspaces: Option<&Path>,
    asked: &Value,
) -> Value {
    let (folders, keeping) = {
        let core = dispatcher.lock();
        let own = core.agent_folders(session);
        let own: Vec<PathBuf> = own.iter().filter_map(|uri| uri_path(uri)).collect();
        let id = core.sessions.get(session).map(|entry| entry.id.clone());
        let made = || workspace_of(workspaces?, &id?);
        // A session with no folder has one of its own.
        let folders: Vec<PathBuf> = if own.is_empty() {
            made().into_iter().collect()
        } else {
            own
        };
        (folders, core.keeping.clone())
    };
    let asked = asked.clone();
    // Copied before the agent hears back, as it can change the file then.
    let found = tokio::task::spawn_blocking(move || {
        let shown = find(&folders, &asked)?;
        let copy = keeping.map(|keeping| keeping::copy(folders, &shown.file, keeping.max_bytes()));
        Ok((shown, copy))
    });
    let found = found.await;
    let shown = found
        .unwrap_or_else(|_| Err("Labby could not look at the file".to_owned()))
        .and_then(|(shown, copy)| {
            let mut core = dispatcher.lock();
            let about = core.about(session, &shown);
            core.show_canvas(session, shown)?;
            match copy {
                Some(Ok(copy)) => {
                    core.keep(about, copy);
                }
                Some(Err(why)) => keeping::not_kept(session, &why),
                None => {}
            }
            Ok(())
        });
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
        file: ShownFile {
            uri: file_uri(&own),
            saved: None,
        },
    })
}

impl Dispatcher {
    /// Show an artifact in the chat of the agent that saved it with Code Mode,
    /// at `path` in the `folder` of its run, if it is one that a page can show.
    /// Returns the ID it is kept by, when the keeper gets it. Without
    /// `may_keep` it is only shown.
    pub fn show_saved(
        &self,
        session: &SessionId,
        folder: &Path,
        path: &str,
        declared: &str,
        may_keep: bool,
    ) -> Option<String> {
        // Clients read an artifact with file requests, which need Unix.
        if !cfg!(unix) {
            return None;
        }
        let uri = session_uri(session.as_str());
        let Some(content_type) = page_type(path, declared) else {
            self.lock().saved_no_page(&uri, path);
            return None;
        };
        let name = path.rsplit('/').next().unwrap_or(path);
        let shown = Shown {
            title: name.chars().take(MAX_TEXT).collect(),
            status: None,
            file: ShownFile {
                uri: file_uri(&folder.join(path)),
                saved: Some(Saved {
                    folder: folder.to_owned(),
                    path: path.to_owned(),
                    content_type,
                }),
            },
        };
        // Opened now, as the run can be deleted while others wait to be kept.
        let keeping = self.lock().keeping.clone().filter(|_| may_keep);
        let opened = keeping.map(|keeping| keeping::open(&shown.file, keeping.max_bytes()));
        let (kept, shown) = {
            let mut core = self.lock();
            // Also when the chat has no room to show it.
            let kept = match opened {
                Some(Ok(content)) => {
                    let about = core.about(&uri, &shown);
                    let id = about.as_ref().map(|about| about.id.clone());
                    id.filter(|_| core.keep(about, content))
                }
                Some(Err(why)) => {
                    keeping::not_kept(&uri, &why);
                    None
                }
                None => None,
            };
            (kept, core.show_canvas(&uri, shown))
        };
        tracing::info!(
            surface = "agent_host",
            %session,
            error = shown.err(),
            "an agent saved an artifact that its chat can show"
        );
        kept
    }
}

fn new_address() -> String {
    format!("{ADDRESS_PREFIX}{}", uuid::Uuid::new_v4())
}

impl Core {
    /// What a keeper hears of an artifact that a session's agent shows.
    fn about(&self, session: &str, shown: &Shown) -> Option<About> {
        self.keeping.as_ref()?;
        let entry = self.sessions.get(session)?;
        let path = match &shown.file.saved {
            Some(saved) => PathBuf::from(&saved.path),
            None => uri_path(&shown.file.uri)?,
        };
        Some(About {
            owner: entry.owner.clone(),
            id: keeping::id_of(session, &shown.file),
            session: entry.parent.clone().unwrap_or_else(|| session.to_owned()),
            chat: entry.state.default_chat.clone()?,
            agent: entry.provider.as_str(),
            title: shown.title.clone(),
            name: path.file_name()?.to_string_lossy().into_owned(),
            content_type: match &shown.file.saved {
                Some(saved) => Some(saved.content_type),
                None => content_type(&shown.file.uri),
            },
        })
    }

    /// Whether the keeper will get it.
    fn keep(&self, about: Option<About>, content: Content) -> bool {
        if let (Some(keeping), Some(about)) = (&self.keeping, about) {
            return keeping.hand_over(Waiting { about, content });
        }
        false
    }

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
        let known =
            known.filter(|(_, canvas)| canvas.chat == chat && canvas.file.is_same(&shown.file));
        let known = known
            .map(|(uri, canvas)| (uri.clone(), canvas.state.clone()))
            .next();
        if let Some((uri, mut state)) = known {
            state.title = Some(shown.title);
            state.status = shown.status;
            state.uri = Some(new_address());
            let version = self.next_inc();
            if let Some(canvas) = self.canvases.get_mut(&uri) {
                canvas.version = version;
                canvas.file = shown.file;
            }
            self.change_canvas(&uri, &state);
            return Ok(());
        }
        // What it only saved makes room first, and never for more of its kind
        // than its share.
        let mut listed = self.canvases_of(&chat);
        let is_saved = |uri: &&String| {
            let canvas = self.canvases.get(*uri);
            canvas.is_some_and(|canvas| canvas.file.saved.is_some())
        };
        let age = |uri: &&String| self.canvases.get(*uri).map(|canvas| canvas.version);
        let saved = listed.iter().filter(is_saved).count();
        let old = if (shown.file.saved.is_some() && saved >= MAX_SAVED)
            || (listed.len() >= MAX_SHOWN && saved > 0)
        {
            listed.iter().filter(is_saved).min_by_key(age).cloned()
        } else if listed.len() < MAX_SHOWN {
            None
        } else if shown.file.saved.is_some() {
            return Err("the chat shows as many as it can".to_owned());
        } else {
            listed.iter().min_by_key(age).cloned()
        };
        let id = uuid::Uuid::new_v4().to_string();
        let uri = format!("{PREFIX}{id}");
        let artifact = keeping::id_of(session, &shown.file);
        let state = json!({"instanceId": artifact, "extensionId": "labby", "extensionName": "Labby",
            "canvasId": "artifact", "title": shown.title, "status": shown.status,
            "uri": new_address()});
        let canvas = CanvasEntry {
            inc: self.next_inc(),
            version: self.next_inc(),
            owner,
            chat: chat.clone(),
            file: shown.file,
            state: serde_json::from_value(state).map_err(|error| error.to_string())?,
            subs: HashSet::new(),
        };
        self.canvases.insert(uri.clone(), canvas);
        listed.push(uri);
        if let Some(old) = old {
            listed.retain(|uri| *uri != old);
            self.drop_canvas(&old);
        }
        let listed: Vec<Value> = listed.iter().map(|uri| json!({"resource": uri})).collect();
        let news = json!({"type": "chat/canvasesChanged", "canvases": listed});
        self.commit_internal(&chat, action(news));
        Ok(())
    }

    /// An agent saved something at `path` that no page can show. The page that it
    /// saved there before is over.
    fn saved_no_page(&mut self, session: &str, path: &str) {
        let entry = self.sessions.get(session);
        let Some(chat) = entry.and_then(|entry| entry.state.default_chat.clone()) else {
            return;
        };
        let before = self.canvases.values().find(|canvas| {
            let saved = canvas.file.saved.as_ref();
            canvas.chat == chat && saved.is_some_and(|saved| saved.path == path)
        });
        if let Some(address) = before.and_then(|canvas| canvas.state.uri.clone()) {
            self.artifact_gone(&address);
        }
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
    pub(in crate::host) fn artifact_at(&self, conn: ConnId, address: &str) -> Option<ShownFile> {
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
            version: 0,
            owner,
            chat: String::new(),
            file: ShownFile {
                uri: String::new(),
                saved: None,
            },
            state,
            subs: HashSet::new(),
        };
        self.canvases.insert(uri.to_owned(), canvas);
    }
}

/// The media type of an artifact that a page can show: by its file's name, or
/// else as its agent declares it.
fn page_type(path: &str, declared: &str) -> Option<&'static str> {
    const PAGES: [&str; 7] = [
        "text/html",
        "text/markdown",
        "image/svg+xml",
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
    ];
    let declared = declared.split(';').next().unwrap_or_default().trim();
    let kind = content_type(path).unwrap_or(declared);
    PAGES
        .into_iter()
        .find(|page| page.eq_ignore_ascii_case(kind))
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
