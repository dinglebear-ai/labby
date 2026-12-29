//! The plugins of Labby's own library in a session: which its agent gets, and
//! how clients see them. They are `customizations` with no `clientId`.
//!
//! The list is made when the session's agent starts and stays until it starts
//! again. Clients can turn a plugin off for the session with
//! `session/customizationToggled`; the agent then opens the session again before
//! its next message, as for the plugins that clients bring.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::plugins::{find, is_on};
use super::{Core, action, to_value};
use crate::ProviderKind;
use crate::library::LibraryPlugin;

/// How the customization ids of the library begin. No client's may.
pub(super) const PREFIX: &str = "labby-library:";

/// What an agent about to start gets of the library.
#[derive(Default)]
pub(in crate::host) struct Given {
    /// Folders for an agent that takes plugins.
    pub(in crate::host) folders: Vec<PathBuf>,
    /// Options for one that takes only subagents.
    pub(in crate::host) options: Map<String, Value>,
}

fn is_library(one: &Value) -> bool {
    one["id"]
        .as_str()
        .is_some_and(|id| id.starts_with(PREFIX) && one["type"] == "plugin")
}

fn customization(id: &str, plugin: &LibraryPlugin) -> Value {
    let agents = plugin.agents.iter().map(|agent| {
        let mut shown = json!({
            "type": "agent",
            "id": format!("{id}/agent/{}", agent.name),
            "uri": agent.uri,
            "name": agent.name,
            "description": agent.description,
        });
        if let Some(model) = &agent.model {
            shown["model"] = json!(model);
        }
        if let Some(tools) = &agent.tools {
            shown["tools"] = json!(tools);
        }
        shown
    });
    let load = if plugin.notes.is_empty() {
        json!({"kind": "loaded"})
    } else {
        json!({"kind": "degraded", "message": plugin.notes.join(" ")})
    };
    json!({
        "type": "plugin",
        "id": id,
        "uri": plugin.uri,
        "name": plugin.name,
        "load": load,
        "children": agents.collect::<Vec<_>>(),
    })
}

/// Codex takes no plugin folder, but reads subagents from its configuration.
fn codex_options<'a>(plugins: impl Iterator<Item = &'a LibraryPlugin>) -> Map<String, Value> {
    let mut agents = Map::new();
    for agent in plugins.flat_map(|plugin| &plugin.agents) {
        if let Some(file) = &agent.codex_file {
            agents.insert(
                agent.name.clone(),
                json!({"description": agent.description, "config_file": file}),
            );
        }
    }
    if agents.is_empty() {
        return Map::new();
    }
    Map::from_iter([("agents".to_owned(), Value::Object(agents))])
}

impl Core {
    /// The plugins of the library that are off in the session.
    fn library_off(&self, uri: &str) -> BTreeSet<String> {
        let shown = self.sessions.get(&self.shown_in(uri));
        let listed = shown
            .iter()
            .flat_map(|shown| shown.state.customizations.iter().flatten());
        listed
            .map(to_value)
            .filter(|one| is_library(one) && !is_on(one))
            .filter_map(|one| Some(one["id"].as_str()?.to_owned()))
            .collect()
    }

    /// Whether clients turned a plugin of the library on or off since the agent
    /// that runs started.
    pub(in crate::host) fn misses_library(&self, uri: &str) -> bool {
        let entry = self.sessions.get(uri);
        entry.is_some_and(|entry| entry.attached && entry.library_off != self.library_off(uri))
    }

    /// Hand the library's plugins to the agent about to start, but for those
    /// that are off, and list them all in its session.
    pub(in crate::host) fn give_library(&mut self, uri: &str, offered: &[LibraryPlugin]) -> Given {
        let Some(provider) = self.sessions.get(uri).map(|entry| entry.provider) else {
            return Given::default();
        };
        let ids: Vec<String> = (offered.iter())
            .map(|plugin| format!("{PREFIX}{}", plugin.id))
            .collect();
        // A chat beside the first can run another agent, which gets other parts.
        if self.shown_in(uri) == uri {
            self.list_library(uri, &ids, offered);
        }
        let off = self.library_off(uri);
        let on = || {
            let all = ids.iter().zip(offered);
            all.filter(|(id, _)| !off.contains(*id))
                .map(|(_, plugin)| plugin)
        };
        let mut given = Given::default();
        match provider {
            ProviderKind::Claude => {
                given.folders = on().filter_map(|plugin| plugin.folder.clone()).collect();
            }
            ProviderKind::Codex => given.options = codex_options(on()),
            ProviderKind::Custom(_) => {}
        }
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.library_off = off;
            entry.library_options.clone_from(&given.options);
        }
        given
    }

    fn list_library(&mut self, uri: &str, ids: &[String], offered: &[LibraryPlugin]) {
        let Some(entry) = self.sessions.get(uri) else {
            return;
        };
        let listed: Vec<Value> = (entry.state.customizations.iter().flatten())
            .map(to_value)
            .filter(is_library)
            .collect();
        let kept: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let gone = listed
            .iter()
            .filter_map(|one| one["id"].as_str())
            .filter(|id| !kept.contains(id))
            .map(|id| json!({"type": "session/customizationRemoved", "id": id}));
        let mut changes: Vec<Value> = gone.collect();
        for (id, plugin) in ids.iter().zip(offered) {
            let mut plugin = customization(id, plugin);
            // What a person turned off here stays off.
            if let Some(enablement) = find(&entry.state, id)
                .as_ref()
                .and_then(|before| before.get("enablement"))
            {
                plugin["enablement"] = enablement.clone();
            }
            if !listed.contains(&plugin) {
                changes
                    .push(json!({"type": "session/customizationUpdated", "customization": plugin}));
            }
        }
        for change in changes {
            self.commit_internal(uri, action(change));
        }
    }
}
