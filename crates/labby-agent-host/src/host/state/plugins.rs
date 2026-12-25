//! The plugins that clients bring to a session (AHP
//! `activeClients[].customizations`). The session lists them, and an agent that
//! takes plugins runs a copy of each one that is on: the host reads it from its
//! client with AHP's `resourceList` and `resourceRead`, since a client may make
//! one up under a URI of its own. Only Claude's adapter takes any.
//!
//! An agent reads plugins when it opens a session, so a change waits for the
//! session's next message, before which its agent opens the session again.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ahp_types::state::{Customization, SessionActiveClient, SessionState};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Core, action, to_value};
use crate::ProviderKind;
use crate::host::Dispatcher;

const MAX_FILES: usize = 512;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
/// How long a client may take over one plugin. The session's next message waits
/// for it.
const LIMIT: Duration = Duration::from_secs(20);

/// Where an [Open Plugins](https://open-plugins.com/) manifest is, and where
/// Claude Code looks for its own.
const MANIFEST: &str = ".plugin/plugin.json";
const CLAUDE_MANIFEST: &str = ".claude-plugin/plugin.json";

/// Why a client's plugin cannot be listed, if it cannot.
pub(in crate::host) fn refusal(
    session: Option<&SessionState>,
    client: &SessionActiveClient,
) -> Option<String> {
    let mut own = std::collections::HashSet::new();
    let plugins = client.customizations.iter().flatten();
    let mut ids = plugins.map(|plugin| plugin.id.as_str());
    ids.find_map(|id| {
        let listed = session.and_then(|session| find(session, id));
        let other = listed.is_some_and(|listed| listed["clientId"] != client.client_id.as_str());
        (id.is_empty() || other || !own.insert(id))
            .then(|| format!("a customization needs an id of its own in the session, and {id:?} is empty or taken"))
    })
}

/// A listed customization that is not an MCP server of the session's own.
pub(in crate::host) fn find(session: &SessionState, id: &str) -> Option<Value> {
    let mut listed = session.customizations.iter().flatten();
    listed
        .find(|one| !matches!(one, Customization::McpServer(_)) && to_value(one)["id"] == id)
        .map(to_value)
}

fn is_on(plugin: &Value) -> bool {
    plugin["enablement"][0]["enabled"] != false
}

/// Whether the host has neither copied the plugin nor failed to.
fn is_new(plugin: &Value) -> bool {
    plugin["clientId"].is_string()
        && !matches!(plugin["load"]["kind"].as_str(), Some("loaded" | "error"))
}

/// A plugin to copy, and who has it.
struct Wanted {
    id: String,
    uri: String,
    client: String,
}

impl Core {
    /// List the plugins of the session's clients as they are now. One that a
    /// client brings again unchanged keeps what became of it.
    pub(super) fn list_plugins(&mut self, uri: &str) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let takes = entry.provider == ProviderKind::Claude;
        let agent = entry.provider.as_str();
        let mut wanted = Vec::new();
        for client in &entry.state.active_clients {
            for plugin in client.customizations.iter().flatten() {
                let mut plugin = to_value(plugin);
                plugin["type"] = json!("plugin");
                plugin["clientId"] = json!(client.client_id);
                let before = find(&entry.state, plugin["id"].as_str().unwrap_or_default());
                if let Some(before) = &before
                    && before["clientId"] == plugin["clientId"]
                {
                    // What a person turned off here stays off.
                    if let Some(enablement) = before.get("enablement") {
                        plugin["enablement"] = enablement.clone();
                    }
                }
                let same = |key: &str| before.as_ref().is_some_and(|one| one[key] == plugin[key]);
                let known = same("uri") && same("nonce") && plugin["nonce"].is_string();
                match before.as_ref().filter(|_| known) {
                    Some(before) => {
                        plugin["load"] = before["load"].clone();
                        plugin["children"] = before["children"].clone();
                    }
                    None if takes && is_on(&plugin) => plugin["load"] = json!({"kind": "loading"}),
                    None if takes => {}
                    None => {
                        plugin["load"] = failed(&format!(
                            "the {agent} agent takes no plugins; its adapter would have to"
                        ));
                    }
                }
                if let Some(fields) = plugin.as_object_mut() {
                    fields.retain(|_, value| !value.is_null());
                }
                wanted.push(plugin);
            }
        }
        let listed: Vec<Value> = (entry.state.customizations.iter().flatten())
            .map(to_value)
            .filter(|one| one["clientId"].is_string())
            .collect();
        let gone: Vec<&Value> = (listed.iter())
            .filter(|one| wanted.iter().all(|kept| kept["id"] != one["id"]))
            .collect();
        for one in gone {
            let removed = json!({"type": "session/customizationRemoved", "id": one["id"]});
            self.commit_internal(uri, action(removed));
        }
        for plugin in wanted.iter().filter(|one| !listed.contains(one)) {
            self.show_plugin(uri, plugin);
        }
    }

    fn show_plugin(&mut self, uri: &str, plugin: &Value) {
        let updated = json!({"type": "session/customizationUpdated", "customization": plugin});
        self.commit_internal(uri, action(updated));
    }

    /// The copies that an entry's agent is to have.
    pub(in crate::host) fn plugin_folders(&self, uri: &str) -> Vec<PathBuf> {
        let Some(shown) = self.sessions.get(&self.shown_in(uri)) else {
            return Vec::new();
        };
        let listed = shown.state.customizations.iter().flatten().map(to_value);
        listed
            .filter(|one| is_on(one) && one["load"]["kind"] == "loaded")
            .filter_map(|one| shown.plugins.get(one["id"].as_str()?).cloned())
            .collect()
    }

    /// Note the copies that the agent about to start has.
    pub(in crate::host) fn give_plugins(&mut self, uri: &str) -> Vec<PathBuf> {
        let folders = self.plugin_folders(uri);
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.plugins_given.clone_from(&folders);
        }
        folders
    }

    /// Whether the agent that runs has other plugins than it is to have.
    pub(in crate::host) fn misses_plugins(&self, uri: &str) -> bool {
        let entry = self.sessions.get(uri);
        entry.is_some_and(|entry| entry.attached && entry.plugins_given != self.plugin_folders(uri))
    }

    fn plugins_to_copy(&self, uri: &str) -> Vec<Wanted> {
        let Some(entry) = self.sessions.get(uri) else {
            return Vec::new();
        };
        let listed = entry.state.customizations.iter().flatten().map(to_value);
        listed
            .filter(|one| is_on(one) && is_new(one))
            .filter_map(|one| {
                let text = |key: &str| Some(one[key].as_str()?.to_owned());
                Some(Wanted {
                    id: text("id")?,
                    uri: text("uri")?,
                    client: text("clientId")?,
                })
            })
            .collect()
    }

    /// Say what became of a plugin, unless its client changed it meanwhile.
    fn plugin_copied(
        &mut self,
        uri: &str,
        plugin: &Wanted,
        copied: Result<(PathBuf, Vec<Value>), String>,
    ) {
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        let Some(mut now) = find(&entry.state, &plugin.id) else {
            return;
        };
        if now["uri"] != plugin.uri.as_str() || !is_new(&now) {
            return;
        }
        match copied {
            Ok((folder, children)) => {
                entry.plugins.insert(plugin.id.clone(), folder);
                now["load"] = json!({"kind": "loaded"});
                now["children"] = json!(children);
            }
            Err(why) => now["load"] = failed(&why),
        }
        self.show_plugin(uri, &now);
    }

    /// The copies that a session's agents have or are to have.
    fn plugins_in_use(&self, uri: &str) -> Vec<PathBuf> {
        let mut entries = self.children(uri);
        entries.push(uri.to_owned());
        let given = entries.iter().filter_map(|uri| self.sessions.get(uri));
        let given = given.flat_map(|entry| entry.plugins_given.iter().cloned());
        given.chain(self.plugin_folders(uri)).collect()
    }

    /// Ask a session's client for something, on the newest connection it has.
    fn ask_client(
        &mut self,
        session: &str,
        client: &str,
        method: &str,
        params: &Value,
    ) -> Option<oneshot::Receiver<Result<Value, String>>> {
        let owner = &self.sessions.get(session)?.owner;
        let conns = self.conns.iter();
        let (conn, _) = conns
            .filter(|(_, conn)| {
                conn.owner == *owner
                    && conn.client_id.as_deref() == Some(client)
                    && conn.tx.is_some()
            })
            .max_by_key(|(id, _)| **id)?;
        let conn = *conn;
        let id = format!("host-{}", uuid::Uuid::new_v4());
        let (answered, answer) = oneshot::channel();
        let asked = &mut self.conns.get_mut(&conn)?.asked;
        // Nobody waits any more for what took too long.
        asked.retain(|_, waiting| !waiting.is_closed());
        asked.insert(id.clone(), answered);
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(conn, request.to_string());
        Some(answer)
    }

    /// A client answered a request of the host's. One that comes too late is
    /// dropped.
    pub(in crate::host) fn answered(&mut self, conn: super::ConnId, message: &Value) {
        let waiting = message["id"]
            .as_str()
            .and_then(|id| self.conns.get_mut(&conn)?.asked.remove(id));
        if let Some(waiting) = waiting {
            let answer = match message.get("result") {
                Some(result) => Ok(result.clone()),
                None => Err(message["error"]["message"]
                    .as_str()
                    .unwrap_or("the client gave no reason")
                    .to_owned()),
            };
            drop(waiting.send(answer));
        }
    }
}

fn failed(why: &str) -> Value {
    json!({"kind": "error", "message": why})
}

/// Copy the plugins that are on and new into `folder`, the session's own for
/// them, and delete the copies that no agent has any more.
pub(in crate::host) async fn copy(dispatcher: &Dispatcher, uri: &str, folder: Option<&Path>) {
    let wanted = dispatcher.lock().plugins_to_copy(uri);
    for plugin in wanted {
        let copied = match folder {
            Some(folder) => {
                let copy = folder.join(uuid::Uuid::new_v4().to_string());
                let reading = read_plugin(dispatcher, uri, &plugin, &copy);
                let late = || {
                    Err(format!(
                        "the client did not hand it over within {} s",
                        LIMIT.as_secs()
                    ))
                };
                let read = tokio::time::timeout(LIMIT, reading).await;
                read.unwrap_or_else(|_| late())
                    .map(|children| (copy, children))
            }
            None => Err("this host keeps no files for sessions".to_owned()),
        };
        match &copied {
            Ok((_, children)) => tracing::info!(
                surface = "agent_host",
                session = uri,
                client = plugin.client,
                parts = children.len(),
                "copied a client's plugin for the agent"
            ),
            Err(_) => tracing::warn!(
                surface = "agent_host",
                session = uri,
                client = plugin.client,
                "could not copy a client's plugin; the session's customization says why"
            ),
        }
        dispatcher.lock().plugin_copied(uri, &plugin, copied);
    }
    let Some(folder) = folder else {
        return;
    };
    let used = dispatcher.lock().plugins_in_use(uri);
    let Ok(mut copies) = tokio::fs::read_dir(folder).await else {
        return;
    };
    while let Ok(Some(copy)) = copies.next_entry().await {
        if !used.contains(&copy.path())
            && let Err(error) = crate::remove_tree(&copy.path()).await
        {
            tracing::warn!(surface = "agent_host", session = uri, %error, "could not delete an old copy of a client's plugin");
        }
    }
}

/// Copy one plugin to `copy`, and tell what is in it.
async fn read_plugin(
    dispatcher: &Dispatcher,
    session: &str,
    plugin: &Wanted,
    copy: &Path,
) -> Result<Vec<Value>, String> {
    let ask = async |method: &str, uri: &str| {
        let params = json!({"channel": ahp_types::common::ROOT_RESOURCE_URI, "uri": uri});
        let answer = dispatcher
            .lock()
            .ask_client(session, &plugin.client, method, &params);
        let answer = answer.ok_or("its client is not connected")?;
        answer
            .await
            .unwrap_or_else(|_| Err("its client disconnected".to_owned()))
    };
    let mut folders = vec![(plugin.uri.trim_end_matches('/').to_owned(), PathBuf::new())];
    let mut files: Vec<PathBuf> = Vec::new();
    let mut size = 0;
    while let Some((uri, path)) = folders.pop() {
        if path.components().count() >= MAX_DEPTH {
            return Err(format!(
                "it has more than {MAX_DEPTH} folders in each other"
            ));
        }
        make_folder(&copy.join(&path)).await?;
        let list = ask("resourceList", &uri).await?;
        for entry in list["entries"].as_array().into_iter().flatten() {
            let name = entry["name"].as_str().unwrap_or_default();
            if !is_plain(name) {
                return Err("it has a file with a name that is no file name".to_owned());
            }
            let (uri, path) = (format!("{uri}/{}", encoded(name)), path.join(name));
            if entry["type"] == "directory" {
                folders.push((uri, path));
            } else {
                files.push(path.clone());
                let read = ask("resourceRead", &uri).await?;
                let bytes = decoded(&read).ok_or("its client sent a file that cannot be read")?;
                size += bytes.len();
                if size > MAX_BYTES {
                    return Err(format!("it is larger than {} MiB", MAX_BYTES >> 20));
                }
                write_file(&copy.join(&path), bytes).await?;
            }
            if files.len() + folders.len() > MAX_FILES {
                return Err(format!("it has more than {MAX_FILES} files"));
            }
        }
    }
    let (open, own) = (Path::new(MANIFEST), Path::new(CLAUDE_MANIFEST));
    let has = |path: &Path| files.iter().any(|file| file == path);
    if has(open) && !has(own) {
        let manifest = tokio::fs::read(copy.join(open)).await.map_err(unwritten)?;
        make_folder(&copy.join(".claude-plugin")).await?;
        write_file(&copy.join(own), manifest).await?;
    }
    files.sort();
    Ok(files.iter().filter_map(|file| part(plugin, file)).collect())
}

/// The part of the plugin that a file is, by where Open Plugins has them.
fn part(plugin: &Wanted, file: &Path) -> Option<Value> {
    let names: Vec<&str> = file
        .iter()
        .map(|name| name.to_str())
        .collect::<Option<_>>()?;
    let (kind, name) = match names.as_slice() {
        ["skills", name, "SKILL.md"] => ("skill", *name),
        ["agents", name] => ("agent", name.strip_suffix(".md")?),
        ["commands", name] => ("prompt", name.strip_suffix(".md")?),
        ["rules", name] => ("rule", name.split('.').next()?),
        ["hooks", "hooks.json"] => ("hook", "hooks"),
        _ => return None,
    };
    let path: Vec<String> = names.iter().map(|name| encoded(name)).collect();
    let uri = format!("{}/{}", plugin.uri.trim_end_matches('/'), path.join("/"));
    Some(
        json!({"type": kind, "id": format!("{}/{kind}/{name}", plugin.id), "uri": uri, "name": name}),
    )
}

/// Whether a name from a client stays in the folder it is put in.
fn is_plain(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', ':', '\0'])
}

fn encoded(name: &str) -> String {
    let uri = crate::host::file_uri(Path::new(&format!("/{name}")));
    uri.trim_start_matches("file:///").to_owned()
}

fn decoded(read: &Value) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let data = read["data"].as_str()?;
    if read["encoding"] == "base64" {
        return base64::engine::general_purpose::STANDARD.decode(data).ok();
    }
    Some(data.as_bytes().to_vec())
}

fn unwritten(error: std::io::Error) -> String {
    format!("Labby could not write its copy: {}", error.kind())
}

async fn make_folder(folder: &Path) -> Result<(), String> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(folder).await.map_err(unwritten)
}

async fn write_file(file: &Path, bytes: Vec<u8>) -> Result<(), String> {
    tokio::fs::write(file, bytes).await.map_err(unwritten)
}
