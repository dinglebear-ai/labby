//! What Labby itself hands to the agents it starts: the plugins of its own
//! library, beside those that a session's clients bring.
//!
//! The host asks a [`Library`] each time it starts an agent, so a change reaches
//! a chat with its agent's next start. Where the plugins come from, and what
//! Codex gets in place of a Claude plugin, belongs to the product crate: this
//! crate gives them to the agent and lists them to the session's clients.

use std::path::{Path, PathBuf};

use crate::ProviderKind;

/// Instructions lent to one linked session. No paths or executable plugin configuration.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkedAgent {
    pub plugin: String,
    pub name: String,
    pub description: String,
    pub tools: Option<Vec<String>>,
    pub claude: Option<String>,
    pub codex: Option<String>,
}

/// Who a [`Library`] is asked for.
#[derive(Debug, Clone, Copy)]
pub struct LibraryUser<'a> {
    /// The agent that starts.
    pub provider: ProviderKind,
    /// Agents brought by the gateway that opened this chat.
    pub linked_agents: &'a [LinkedAgent],
    /// The `CODEX_HOME` a Codex agent starts with, if its account sets one.
    pub codex_home: Option<&'a Path>,
    /// The session's folders, its working directory first.
    pub directories: &'a [PathBuf],
}

/// One plugin of the library, as one agent gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPlugin {
    /// The same each time, and no other plugin's.
    pub id: String,
    /// Where it is from. Clients see it, so it holds no secret.
    pub uri: String,
    /// The plugin's name.
    pub name: String,
    /// The plugin as Claude Code reads one, for an agent that takes plugins.
    pub folder: Option<PathBuf>,
    /// The subagents in it that this agent gets.
    pub agents: Vec<LibraryAgent>,
    /// The skills in it that this agent lists.
    pub skills: Vec<LibrarySkill>,
    /// A folder whose `.agents/skills` holds them, for Codex, which takes no
    /// plugin folder. It is one more folder of the session.
    pub skills_folder: Option<PathBuf>,
    /// What this agent does not get as the plugin has it, for its clients.
    pub notes: Vec<String>,
}

/// One subagent of a [`LibraryPlugin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryAgent {
    /// The name the agent knows it by.
    pub name: String,
    /// Where it is from, as in [`LibraryPlugin::uri`].
    pub uri: String,
    /// When to use it.
    pub description: String,
    /// The model it asks for, when it names one that this agent has.
    pub model: Option<String>,
    /// The only tools it may use, when this agent keeps to that.
    pub tools: Option<Vec<String>>,
    /// The file Codex reads it from.
    pub codex_file: Option<PathBuf>,
}

/// One skill of a [`LibraryPlugin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySkill {
    pub name: String,
    /// Where it is from, as in [`LibraryPlugin::uri`].
    pub uri: String,
    /// When to use it.
    pub description: String,
}

/// All that one agent gets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryOffer {
    pub plugins: Vec<LibraryPlugin>,
    /// Said to the agent behind its own system prompt, when it has Labby's MCP
    /// server. Left out when a client replaced that prompt.
    pub instructions: Option<String>,
}

/// What Labby gives every session.
pub trait Library: Send + Sync {
    /// What an agent about to start gets. It may read files, so it is not
    /// called on a thread that must not wait. The files stay as they are while
    /// Labby runs.
    fn offer(&self, user: LibraryUser<'_>) -> LibraryOffer;
}
