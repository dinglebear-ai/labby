//! The plugins that clients bring to a session (AHP
//! `activeClients[].customizations`). The session lists them, and an agent that
//! takes plugins runs a copy of each one that is on: the host reads it from its
//! client with AHP's `resourceList` and `resourceRead`, since a client may make
//! one up under a URI of its own. Only Claude's adapter takes any.
//!
//! An agent reads plugins when it opens a session, so a change waits for the
//! session's next message, before which its agent opens the session again.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ahp_types::state::{Customization, SessionActiveClient, SessionState};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Core, action, to_value};
use crate::ProviderKind;
use crate::host::Dispatcher;

/// Where the copies are, in the folder for sessions' own ones.
pub(in crate::host) const FOLDER: &str = ".plugins";
/// Most plugins one client brings to a session.
const MAX_PLUGINS: usize = 64;
/// Most files and folders in one.
const MAX_FILES: usize = 512;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
/// How long a client may take over its plugins. The session's next message waits
/// for them.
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
    if client.customizations.iter().flatten().count() > MAX_PLUGINS {
        return Some(format!(
            "a client can bring at most {MAX_PLUGINS} customizations to a session"
        ));
    }
    let mut own = HashSet::new();
    let plugins = client.customizations.iter().flatten();
    let mut ids = plugins.map(|plugin| plugin.id.as_str());
    ids.find_map(|id| {
        let listed = session.and_then(|session| find(session, id));
        let other = listed.is_some_and(|listed| listed["clientId"] != client.client_id.as_str());
        // Those of the session's own servers and Labby's library begin as they do.
        let server = crate::host::dispatchable::server_name(id).is_some();
        let library = id.starts_with(super::library::PREFIX);
        (id.is_empty() || server || library || other || !own.insert(id))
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

pub(super) fn is_on(plugin: &Value) -> bool {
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
    /// Which offer of it this is.
    offer: u64,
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
        let mut offered = Vec::new();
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
                let failed_before =
                    (before.as_ref()).is_some_and(|one| one["load"]["kind"] == "error");
                // One that failed is worth another try.
                let known = same("uri")
                    && same("nonce")
                    && plugin["nonce"].is_string()
                    && !(takes && failed_before);
                if !known {
                    offered.push(plugin["id"].as_str().unwrap_or_default().to_owned());
                }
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
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry
                .plugins
                .retain(|id, _| wanted.iter().any(|one| one["id"] == id.as_str()));
            for id in offered {
                self.last_offer += 1;
                entry.plugin_offers.insert(id, self.last_offer);
            }
        }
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
                    offer: entry.plugin_offers.get(one["id"].as_str()?).copied()?,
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
        if let Ok((folder, _)) = &copied {
            self.copying.remove(folder);
        }
        let Some(entry) = self.sessions.get_mut(uri) else {
            return;
        };
        let Some(mut now) = find(&entry.state, &plugin.id) else {
            return;
        };
        if entry.plugin_offers.get(&plugin.id) != Some(&plugin.offer) || !is_new(&now) {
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

    /// The copies that agents have, or may get.
    fn plugins_in_use(&self) -> HashSet<PathBuf> {
        let entries = self.sessions.values();
        let kept = entries.flat_map(|one| one.plugins.values().chain(&one.plugins_given));
        kept.chain(&self.copying).cloned().collect()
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

/// Copy the session's plugins that are on and new into `root`, and delete the
/// copies there that no agent has any more. A second call waits for the first.
pub(in crate::host) async fn copy(dispatcher: &Dispatcher, uri: &str, root: Option<&Path>) {
    let turn = dispatcher
        .lock()
        .sessions
        .get(uri)
        .map(|one| Arc::clone(&one.copying_plugins));
    let _turn = match &turn {
        Some(turn) => Some(turn.lock().await),
        None => None,
    };
    let wanted = dispatcher.lock().plugins_to_copy(uri);
    let end = tokio::time::Instant::now() + LIMIT;
    for plugin in wanted {
        let copied = match root {
            Some(root) => copy_one(dispatcher, uri, &plugin, root, end).await,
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
    if let Some(root) = root {
        delete_unused(dispatcher, root).await;
    }
}

async fn copy_one(
    dispatcher: &Dispatcher,
    uri: &str,
    plugin: &Wanted,
    root: &Path,
    end: tokio::time::Instant,
) -> Result<(PathBuf, Vec<Value>), String> {
    let copy = root.join(uuid::Uuid::new_v4().to_string());
    dispatcher.lock().copying.insert(copy.clone());
    let reading = read_plugin(dispatcher, uri, plugin, &copy);
    let read = tokio::time::timeout_at(end, reading).await;
    let read = read.unwrap_or_else(|_| {
        Err(format!(
            "the client did not hand it over within {} s",
            LIMIT.as_secs()
        ))
    });
    if read.is_err() {
        dispatcher.lock().copying.remove(&copy);
    }
    read.map(|children| (copy, children))
}

/// Delete the copies that no agent of any session has or may get.
async fn delete_unused(dispatcher: &Dispatcher, root: &Path) {
    let Ok(mut listed) = tokio::fs::read_dir(root).await else {
        return;
    };
    let mut copies = Vec::new();
    while let Ok(Some(copy)) = listed.next_entry().await {
        copies.push(copy.path());
    }
    // Read after the folder: a copy is noted before it is there.
    let used = dispatcher.lock().plugins_in_use();
    for copy in copies.into_iter().filter(|copy| !used.contains(copy)) {
        if let Err(error) = crate::remove_tree(&copy).await
            && copy.exists()
        {
            tracing::warn!(surface = "agent_host", %error, "could not delete an old copy of a client's plugin");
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
    let mut seen = 0;
    while let Some((uri, path)) = folders.pop() {
        if path.components().count() >= MAX_DEPTH {
            return Err(format!(
                "it has more than {MAX_DEPTH} folders in each other"
            ));
        }
        make_folder(&copy.join(&path)).await?;
        let list = ask("resourceList", &uri).await?;
        for entry in list["entries"].as_array().into_iter().flatten() {
            seen += 1;
            if seen > MAX_FILES {
                return Err(format!("it has more than {MAX_FILES} files and folders"));
            }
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

/// AHP does not say which files are programs, and a plugin's hooks run some, so
/// every copy can be run. Nobody else reaches them.
async fn write_file(file: &Path, bytes: Vec<u8>) -> Result<(), String> {
    use tokio::io::AsyncWriteExt as _;
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o700);
    let mut file = options.open(file).await.map_err(unwritten)?;
    file.write_all(&bytes).await.map_err(unwritten)?;
    // A write to a tokio file can still be under way.
    file.flush().await.map_err(unwritten)
}
