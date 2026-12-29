//! What the chats that Labby starts get from it: subagents from the git skill
//! sources, and a way to the skills it serves.
//!
//! A repository can hold subagents as Markdown files, alone or in plugins. A
//! source's `expose_agents` picks the ones that chats get; none is given out
//! before that. Claude Code gets the Markdown without inline hooks.
//! Codex gets a converted copy, or the repository's own Codex version when it has
//! one.
//!
//! Skills are either looked up through Code Mode, which [`skills`] tells the agent
//! to do first, or listed by the agent itself, from files written for it.
//!
//! [`scan`] finds the files in a checkout, [`markdown`] reads and converts one,
//! and [`shelf`] writes the exposed ones to a folder of Labby's that no later
//! fetch changes, so an agent that is running keeps its files.
//!
//! A repository controls its own tree. Nothing here follows a symlink, and
//! only Claude receives plugin hooks, after explicit approval of that revision.
//! The library never runs hooks or starts plugin servers.

use labby_agent_host::ProviderKind;
use labby_agent_host::library::{Library, LibraryOffer, LibraryUser};
use serde::Serialize;

use crate::config::ChatSkills;

mod markdown;
mod scan;
mod shelf;
mod skills;
mod store;

pub(crate) use scan::{PluginNames, plugin_name};
pub(crate) use shelf::{Checkout, current, prune, refresh};
pub(crate) use store::{Hash, write, write_new};

/// What a plugin writes for its own folder. Claude Code replaces it when it
/// loads a subagent; Codex does not know it.
const PLUGIN_ROOT: &str = "${CLAUDE_PLUGIN_ROOT}";

/// The library that the agent host asks: always what is given out at that moment.
pub(crate) struct ChatLibrary {
    /// How Claude's and Codex's chats find skills.
    pub(crate) claude: ChatSkills,
    pub(crate) codex: ChatSkills,
}

impl Library for ChatLibrary {
    fn offer(&self, user: LibraryUser<'_>) -> LibraryOffer {
        let skills = match user.provider {
            ProviderKind::Claude => self.claude,
            ProviderKind::Codex => self.codex,
            ProviderKind::Custom(_) => return LibraryOffer::default(),
        };
        let local = current();
        let linked = if user.linked_agents.is_empty() {
            None
        } else {
            local
                .with_linked(&labby_runtime::lab_home(), user.linked_agents)
                .inspect_err(|error| tracing::warn!(%error, "could not prepare linked subagents"))
                .ok()
        };
        let mut plugins = linked.as_ref().unwrap_or(&local).library(user);
        let mut instructions = None;
        match skills {
            ChatSkills::Search if crate::config::process_code_mode_enabled() => {
                instructions = Some(skills::SEARCH_FIRST.to_owned());
            }
            ChatSkills::List => {
                plugins.extend(skills::plugin(&labby_runtime::lab_home(), user.provider));
            }
            ChatSkills::Search | ChatSkills::Off => {}
        }
        LibraryOffer {
            plugins,
            instructions,
        }
    }
}

/// What Claude would load for one plugin. A hidden definition cannot be approved.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SourceHooks {
    pub(crate) plugin: String,
    pub(crate) revision: String,
    pub(crate) definition: Option<serde_json::Value>,
    pub(crate) enabled: bool,
    #[serde(skip)]
    dir: String,
}

/// One subagent of a source, as reported to operators.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct SourceAgent {
    pub(crate) name: String,
    /// The plugin it is in. A repository that is none has its source's name.
    pub(crate) plugin: String,
    /// Its file in the repository.
    pub(crate) path: String,
    pub(crate) description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    /// The only tools it may use, when it names some.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tools: Option<Vec<String>>,
    /// `exposed`, `off` (not in `expose_agents`), or `shadowed` (an earlier
    /// source gives the same subagent of the same plugin).
    pub(crate) status: &'static str,
    /// Its name in Codex, when Codex chats get it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) codex_name: Option<String>,
    /// Whether the repository has its own Codex version, which is used as it is.
    pub(crate) codex_native: bool,
    /// Fields that Codex has no place for, so a converted copy lacks them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) codex_lost: Vec<String>,
    /// What chats do not get as the repository has it, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) notes: Vec<String>,
}

/// Whether `patterns` pick the item `name` of `plugin`. A pattern is a name or
/// `plugin:name`, in which `*` stands for any text.
pub(crate) fn picks(patterns: &[String], plugin: &str, name: &str) -> bool {
    patterns
        .iter()
        .any(|pattern| match pattern.split_once(':') {
            Some((of, item)) => matches(of, plugin) && matches(item, name),
            None => matches(pattern, name),
        })
}

fn matches(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    // `split` gives at least one part.
    let Some(mut rest) = parts.next().and_then(|first| text.strip_prefix(first)) else {
        return false;
    };
    let mut parts = parts.peekable();
    if parts.peek().is_none() {
        return rest.is_empty();
    }
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests;
