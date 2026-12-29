//! Portable loadouts contain public references and static A2UI, never connection specs.
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::redact::redact_secret_like_segments;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadoutFile {
    pub name: String,
    pub app: LoadoutApp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadoutApp {
    icon: String,
    theme: String,
    pub servers: Vec<LoadoutServer>,
    skills: Vec<String>,
    agents: Vec<String>,
    pages: Vec<Page>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadoutServer {
    pub id: String,
    connect: Connection,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Connection {
    Plugin,
    Bearer,
    Oauth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Page {
    tools: Vec<String>,
    a2ui: [Message; 1],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Message {
    version: String,
    create_surface: Surface,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Surface {
    surface_id: String,
    catalog_id: String,
    components: Vec<Component>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "component", deny_unknown_fields)]
enum Component {
    Stack { id: String, children: Vec<String> },
    Row { id: String, children: Vec<String> },
    Text { id: String, text: String },
}

fn label(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        && redact_secret_like_segments(value) == value
}

fn public_text(value: &str) -> bool {
    // Keep dots inside host names and addresses out of shareable text.
    (1..=128).contains(&value.len())
        && redact_secret_like_segments(value) == value
        && value.split(' ').all(|word| {
            word.trim_end_matches('.')
                .split(['!', '?', ',', '\''])
                .filter(|part| !part.is_empty())
                .all(label)
        })
}

fn identifier(value: &str) -> bool {
    value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value.is_ascii()
        && !value.contains(' ')
        && label(value)
}

impl LoadoutFile {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !label(&self.name) {
            return Err("use a short public loadout name");
        }
        self.app.validate()
    }
}

impl LoadoutApp {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !identifier(&self.icon)
            || !identifier(&self.theme)
            || !self
                .skills
                .iter()
                .chain(&self.agents)
                .all(|s| identifier(s))
        {
            return Err("use public identifiers for icon, theme, skills and agents");
        }
        let mut servers = BTreeSet::new();
        for server in &self.servers {
            let valid_source = match (&server.connect, &server.source, &server.plugin) {
                (Connection::Plugin, Some(source), Some(plugin)) => {
                    identifier(source) && identifier(plugin)
                }
                (Connection::Bearer | Connection::Oauth, None, None) => true,
                _ => false,
            };
            if !valid_source || !identifier(&server.id) || !servers.insert(server.id.as_str()) {
                return Err(
                    "use unique server IDs and specify source and plugin only for plugin servers",
                );
            }
        }
        let mut pages = BTreeSet::new();
        for page in &self.pages {
            if !page.tools.iter().all(|tool| {
                tool.split_once("::").is_some_and(|(id, name)| {
                    servers.contains(id) && name.len() <= 128 && name.split('.').all(identifier)
                })
            }) {
                return Err("page tools must be declared-server::tool names");
            }
            let [message] = &page.a2ui;
            let surface = &message.create_surface;
            if message.version != "1.0"
                || surface.catalog_id != "urn:labby:desktop:v1"
                || !identifier(&surface.surface_id)
                || !pages.insert(&surface.surface_id)
                || !surface.valid_tree()
            {
                return Err(
                    "expected a unique desktop A2UI 1.0 surface with a static tree rooted at root",
                );
            }
        }
        Ok(())
    }
}

impl Surface {
    fn valid_tree(&self) -> bool {
        if self.components.len() > 256 {
            return false;
        }
        let mut nodes = BTreeMap::new();
        for component in &self.components {
            let (id, children) = match component {
                Component::Text { id, text } if public_text(text) => (id, &[][..]),
                Component::Text { .. } => return false,
                Component::Stack { id, children } | Component::Row { id, children } => {
                    (id, children.as_slice())
                }
            };
            if !identifier(id) || nodes.insert(id.as_str(), children).is_some() {
                return false;
            }
        }
        // Removing visited nodes rejects cycles, shared children and missing IDs.
        let mut pending = vec!["root"];
        while let Some(id) = pending.pop() {
            let Some(children) = nodes.remove(id) else {
                return false;
            };
            pending.extend(children.iter().map(String::as_str));
        }
        nodes.is_empty()
    }
}

// Validate even when the file preview was bypassed (direct CRUD or config
// reload). Never echo unknown input values from serde in an action error.
pub(super) fn deserialize_app<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<LoadoutApp>, D::Error> {
    use serde::de::Error;
    let app = Option::<LoadoutApp>::deserialize(deserializer)
        .map_err(|_| D::Error::custom("invalid app or unsupported page content"))?;
    if let Some(app) = &app {
        app.validate().map_err(D::Error::custom)?;
    }
    Ok(app)
}
