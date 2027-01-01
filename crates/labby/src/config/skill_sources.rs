//! `[skills]` configuration: git repositories whose skills Labby serves and
//! keeps in sync.
//!
//! ```toml
//! [[skills.sources]]
//! name = "team"
//! url = "https://github.com/acme/agent-skills.git"
//! ref = "main"          # optional; default is the remote's default branch
//! root = "plugins/kit"  # optional; use only this folder of the repository
//! path = "skills"       # optional; default is every folder that commonly holds skills
//! interval_secs = 300   # optional; how often to fetch
//! expose_skills = ["review-*"]     # optional; default is every skill
//! expose_agents = ["review-kit:*"] # optional; default is no subagent
//! disabled_skills = ["old-notes"]   # optional; skills in it that agents never see
//! only_skills = ["review-code"]     # optional; use no other skill of the repository
//! ```

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Default seconds between fetches of one git skill source.
pub const DEFAULT_SKILL_SOURCE_INTERVAL_SECS: u64 = 300;
/// Smallest accepted fetch interval, so a typo cannot hammer a git host.
pub const MIN_SKILL_SOURCE_INTERVAL_SECS: u64 = 30;
/// Most git skill sources one Labby keeps in sync.
pub const MAX_SKILL_SOURCES: usize = 128;
/// Most entries in one `expose_` list.
const MAX_EXPOSED: usize = 1024;
/// Most skills of one source that can be picked.
const MAX_ONLY_SKILLS: usize = 1024;
/// Most skills of one source that can be turned off.
pub const MAX_DISABLED_SKILLS: usize = 1024;

/// The `[skills]` table.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SkillsPreferences {
    /// Git repositories to ingest skills from, highest precedence first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<GitSkillSourceConfig>,
}

/// One `[[skills.sources]]` entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GitSkillSourceConfig {
    /// Stable local name: lowercase letters, digits, and `-`.
    pub name: String,
    /// Anything `git fetch` accepts: `https://`, `ssh://`, `git@host:path`, or
    /// a local path. Credentials come from the host's git configuration
    /// (credential helpers, SSH agent), never from this file.
    pub url: String,
    /// Branch, tag, or commit to follow. Omit to follow the remote's default branch.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// The folder of the repository to use, such as one plugin of many. Omit for
    /// the whole repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// Directory inside the repository, or its `root`, that holds one folder per
    /// skill, and
    /// the only one served. Omit to find the repository's skill folders; empty
    /// for its top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Seconds between fetches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    /// Skills that clients list, each a name or `plugin:name`, in which `*` stands
    /// for any text. Omit to list every skill. Only Code Mode finds the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expose_skills: Option<Vec<String>>,
    /// Subagents to give to the chats that Labby starts, in the same form. Omit
    /// to give none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expose_agents: Option<Vec<String>>,
    /// Skill folder names that are turned off: the source keeps syncing them,
    /// but Labby serves none of them. A name stays here when the repository
    /// drops the skill, so it is still off if the skill comes back.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled_skills: BTreeSet<String>,
    /// Skill folder names that are used. Omit to use every skill. An empty list
    /// keeps the repository only to look through: Labby neither lists nor serves
    /// a skill of it. Skills the repository adds later are left out too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_skills: Option<BTreeSet<String>>,
}

impl GitSkillSourceConfig {
    /// Effective fetch interval in seconds.
    pub fn interval_secs(&self) -> u64 {
        self.interval_secs
            .unwrap_or(DEFAULT_SKILL_SOURCE_INTERVAL_SECS)
    }

    /// Whether `other` differs from this source in nothing but its switches and
    /// what it exposes,
    /// so changing one into the other needs no fetch.
    pub fn same_except_switches(&self, other: &Self) -> bool {
        Self {
            disabled_skills: other.disabled_skills.clone(),
            only_skills: other.only_skills.clone(),
            expose_skills: other.expose_skills.clone(),
            expose_agents: other.expose_agents.clone(),
            ..self.clone()
        } == *other
    }
}

/// A name or `plugin:name`, with `*` for any text.
fn is_pattern(text: &str) -> bool {
    let plain =
        |part: &str| !part.is_empty() && part.trim() == part && !part.chars().any(char::is_control);
    text.len() <= 256
        && match text.split_once(':') {
            Some((plugin, name)) => plain(plugin) && plain(name) && !name.contains(':'),
            None => plain(text),
        }
}

impl SkillsPreferences {
    /// Whether no source is configured; keeps `[skills]` out of saved files.
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    /// Reject anything that could be mistaken for a git option, escape the
    /// checkout, or collide on disk. Messages name the source, never a URL,
    /// because URLs can carry credentials.
    pub fn validate(&self) -> Result<(), String> {
        if self.sources.len() > MAX_SKILL_SOURCES {
            return Err(format!(
                "at most {MAX_SKILL_SOURCES} skill sources are supported"
            ));
        }
        let mut names = BTreeSet::new();
        for source in &self.sources {
            let name = &source.name;
            if name.is_empty()
                || name.len() > 64
                || name.starts_with('-')
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err(format!(
                    "source name {name:?} must be 1-64 lowercase letters, digits, or '-', not starting with '-'"
                ));
            }
            if !names.insert(name.as_str()) {
                return Err(format!("source name {name:?} is used twice"));
            }
            let url = source.url.trim();
            if url.is_empty() || url.starts_with('-') || url.chars().any(char::is_control) {
                return Err(format!("source {name:?} has an invalid url"));
            }
            if url.starts_with("ext::") || url.contains("::") && !url.contains("://") {
                return Err(format!(
                    "source {name:?} uses a git remote helper, which is not allowed"
                ));
            }
            if let Some(git_ref) = &source.git_ref
                && (git_ref.is_empty()
                    || git_ref.starts_with('-')
                    || git_ref.contains("..")
                    || git_ref
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c)))
            {
                return Err(format!("source {name:?} has an invalid ref"));
            }
            for (key, path) in [("root", &source.root), ("path", &source.path)] {
                let Some(path) = path else { continue };
                let trimmed = path.trim_matches('/');
                if path.starts_with('/')
                    || path.contains('\\')
                    // A drive prefix such as `C:` would replace the checkout
                    // path on Windows instead of joining it.
                    || path.contains(':')
                    || trimmed
                        .split('/')
                        .any(|part| part == ".." || part == "." || part.starts_with('-'))
                {
                    return Err(format!(
                        "source {name:?} {key} must be a relative directory inside the repository"
                    ));
                }
            }
            if source.interval_secs() < MIN_SKILL_SOURCE_INTERVAL_SECS {
                return Err(format!(
                    "source {name:?} interval_secs must be at least {MIN_SKILL_SOURCE_INTERVAL_SECS}"
                ));
            }
            for (key, patterns) in [
                ("expose_skills", &source.expose_skills),
                ("expose_agents", &source.expose_agents),
            ] {
                let patterns = patterns.as_deref().unwrap_or_default();
                if patterns.len() > MAX_EXPOSED || !patterns.iter().all(|one| is_pattern(one)) {
                    return Err(format!(
                        "source {name:?} {key} must hold at most {MAX_EXPOSED} entries, each a name or plugin:name"
                    ));
                }
            }
            if source.disabled_skills.len() > MAX_DISABLED_SKILLS {
                return Err(format!(
                    "source {name:?} can turn off at most {MAX_DISABLED_SKILLS} skills"
                ));
            }
            let only = source.only_skills.iter().flatten();
            if only.clone().count() > MAX_ONLY_SKILLS
                || !only.into_iter().all(|skill| is_skill_folder_name(skill))
            {
                return Err(format!(
                    "source {name:?} only_skills must hold at most {MAX_ONLY_SKILLS} plain skill folder names"
                ));
            }
            if !source
                .disabled_skills
                .iter()
                .all(|skill| is_skill_folder_name(skill))
            {
                return Err(format!(
                    "source {name:?} disabled_skills must be plain skill folder names"
                ));
            }
        }
        Ok(())
    }
}

/// Whether `name` can be the folder of a skill directly under a source's root.
fn is_skill_folder_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(name: &str, url: &str) -> GitSkillSourceConfig {
        GitSkillSourceConfig {
            name: name.into(),
            url: url.into(),
            git_ref: None,
            root: None,
            path: None,
            interval_secs: None,
            expose_skills: None,
            expose_agents: None,
            disabled_skills: BTreeSet::new(),
            only_skills: None,
        }
    }

    fn check(sources: Vec<GitSkillSourceConfig>) -> Result<(), String> {
        SkillsPreferences { sources }.validate()
    }

    #[test]
    fn parses_the_documented_table() {
        let parsed: SkillsPreferences = toml::from_str(
            r#"
            [[sources]]
            name = "team"
            url = "https://github.com/acme/agent-skills.git"
            ref = "main"
            path = "skills"
            interval_secs = 120
            "#,
        )
        .unwrap();
        assert_eq!(parsed.sources[0].git_ref.as_deref(), Some("main"));
        assert_eq!(parsed.sources[0].interval_secs(), 120);
        parsed.validate().unwrap();
    }

    #[test]
    fn accepts_common_remote_forms() {
        for url in [
            "https://github.com/acme/skills.git",
            "ssh://git@github.com/acme/skills.git",
            "git@github.com:acme/skills.git",
            "/srv/git/skills",
        ] {
            check(vec![source("ok", url)]).unwrap_or_else(|e| panic!("{url}: {e}"));
        }
    }

    #[test]
    fn rejects_option_injection_helpers_traversal_and_duplicates() {
        assert!(check(vec![source("a", "--upload-pack=touch /tmp/x")]).is_err());
        assert!(check(vec![source("a", "ext::sh -c touch% /tmp/x")]).is_err());
        assert!(check(vec![source("a", "fd::17")]).is_err());
        assert!(check(vec![source("A", "https://x/y")]).is_err());
        assert!(check(vec![source("../a", "https://x/y")]).is_err());
        assert!(check(vec![source("a", "https://x/y"), source("a", "https://x/z")]).is_err());
        let mut bad_ref = source("a", "https://x/y");
        bad_ref.git_ref = Some("--output=/tmp/x".into());
        assert!(check(vec![bad_ref]).is_err());
        let mut bad_path = source("a", "https://x/y");
        bad_path.path = Some("../../etc".into());
        assert!(check(vec![bad_path]).is_err());
        let mut drive = source("a", "https://x/y");
        drive.path = Some("C:private-skills".into());
        assert!(check(vec![drive]).is_err());
        let mut bad_root = source("a", "https://x/y");
        bad_root.root = Some("plugins/../..".into());
        assert!(check(vec![bad_root]).is_err());
        let mut fast = source("a", "https://x/y");
        fast.interval_secs = Some(1);
        assert!(check(vec![fast]).is_err());
        for (pattern, good) in [
            ("*", true),
            ("review-kit:*", true),
            ("", false),
            (":x", false),
            ("a:b:c", false),
            ("a\nb", false),
        ] {
            let mut exposed = source("a", "https://x/y");
            exposed.expose_agents = Some(vec![pattern.into()]);
            assert_eq!(check(vec![exposed.clone()]).is_ok(), good, "{pattern:?}");
            exposed.expose_skills = exposed.expose_agents.take();
            assert_eq!(check(vec![exposed]).is_ok(), good, "{pattern:?}");
        }
    }
}
