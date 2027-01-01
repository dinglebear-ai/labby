//! What Discover shows: servers, skills and plugins that could be added.
//!
//! It looks in the MCP Registry, in skills.sh, in the public Claude and Codex
//! marketplaces, and in the repositories that are in Stash. The same thing found
//! in several of them is shown once, with every place it was found in.
//!
//! Nothing here adds, runs or serves anything. [`crate::dispatch::discover`]
//! turns a [`Run`] or a part of a plugin into what the gateway and the skill
//! sources take, so an added thing goes through the same checks as any other.
//!
//! Everything read is a stranger's: names and texts are data, addresses that
//! lead into a private network are left out, and repositories are read through
//! [`crate::plugin_layout`], which follows no link out of a checkout.

use serde::Serialize;

pub(crate) mod have;
pub(crate) mod merge;
pub(crate) mod registry;
pub(crate) mod repos;
pub(crate) mod run;
pub(crate) mod safety;
pub(crate) mod skills_sh;
pub(crate) mod web;

pub(crate) use have::Have;
pub(crate) use run::{Need, Run};

/// Where the MCP Registry, skills.sh and the public marketplaces are, by id.
pub(crate) const REGISTRY: &str = "registry";
pub(crate) const SKILLS_SH: &str = "skills_sh";
pub(crate) const CLAUDE: &str = "claude";
pub(crate) const CODEX: &str = "codex";
/// A repository in Stash is `stash:<name of the skill source>`.
pub(crate) const STASH: &str = "stash:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Server,
    Skill,
    Plugin,
    Agent,
}

/// One place an item was found in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Place {
    pub(crate) source: String,
    /// Its name there.
    pub(crate) name: String,
}

/// How many parts a plugin has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Counts {
    pub(crate) servers: usize,
    pub(crate) skills: usize,
    pub(crate) agents: usize,
    /// Commands and hooks, which Labby has no use for.
    pub(crate) others: usize,
}

/// That an item is in Labby already.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Added {
    /// Whether agents can use it. For a plugin, whether they can use any part.
    pub(crate) on: bool,
    /// The upstream, or the source of a skill or plugin.
    pub(crate) name: String,
}

/// One thing that could be added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Item {
    /// What `discover.read` and `discover.add` take.
    pub(crate) id: String,
    pub(crate) kind: Kind,
    pub(crate) title: String,
    /// Its full name where it comes from.
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// Whether it is from the maker of the service it is for, as far as its
    /// address, its repository and the public marketplaces show.
    pub(crate) official: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) installs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<String>,
    /// Its repository or website.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) link: Option<String>,
    pub(crate) found_in: Vec<Place>,
    /// For a plugin whose files Labby has looked at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parts: Option<Counts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) added: Option<Added>,
    /// What makes another item the same one; see [`merge`].
    #[serde(skip)]
    pub(crate) keys: Vec<String>,
}

impl Item {
    pub(crate) fn new(id: String, kind: Kind, title: &str, source: &str, name: &str) -> Self {
        Self {
            id,
            kind,
            title: title.to_string(),
            name: name.to_string(),
            by: None,
            description: None,
            official: false,
            installs: None,
            version: None,
            link: None,
            found_in: vec![Place {
                source: source.to_string(),
                name: name.to_string(),
            }],
            parts: None,
            added: None,
            keys: Vec::new(),
        }
    }
}

/// An item that is not shown, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LeftOut {
    pub(crate) name: String,
    pub(crate) why: String,
}

/// One part of a plugin.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Part {
    /// What `discover.add` takes in `parts`, and after `#` in an id.
    pub(crate) id: String,
    pub(crate) kind: Kind,
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// For a server: how it runs and what it needs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) run: Option<Run>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) added: Option<Added>,
}

/// The text of a skill.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Text {
    pub(crate) skill_md: String,
    pub(crate) files: Vec<String>,
}

/// `owner/name` of a repository on GitHub, in the case it is written.
pub(crate) fn github(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|start| url.strip_prefix(start))?;
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    let name = name.split(['#', '?']).next().unwrap_or(name);
    let name = name.strip_suffix(".git").unwrap_or(name);
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (plain(owner) && plain(name)).then(|| format!("{owner}/{name}"))
}

/// Letters and digits only, in lower case, to compare the names of makers.
pub(crate) fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(all(test, unix))]
#[path = "discover/tests.rs"]
mod tests;
