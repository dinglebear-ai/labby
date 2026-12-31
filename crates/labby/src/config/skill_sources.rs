//! `[skills]` configuration: git repositories whose skills Labby serves and
//! keeps in sync.
//!
//! ```toml
//! [[skills.sources]]
//! name = "team"
//! url = "https://github.com/acme/agent-skills.git"
//! ref = "main"          # optional; default is the remote's default branch
//! path = "skills"       # optional; default is `skills/` when present, else the repo root
//! interval_secs = 300   # optional; how often to fetch
//! disabled_skills = ["old-notes"]   # optional; skills in it that agents never see
//! ```

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Default seconds between fetches of one git skill source.
pub const DEFAULT_SKILL_SOURCE_INTERVAL_SECS: u64 = 300;
/// Smallest accepted fetch interval, so a typo cannot hammer a git host.
pub const MIN_SKILL_SOURCE_INTERVAL_SECS: u64 = 30;
/// Most git skill sources one Labby keeps in sync.
pub const MAX_SKILL_SOURCES: usize = 32;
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
    /// Directory inside the repository that holds one folder per skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Seconds between fetches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    /// Skill folder names that are turned off: the source keeps syncing them,
    /// but Labby serves none of them. A name stays here when the repository
    /// drops the skill, so it is still off if the skill comes back.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled_skills: BTreeSet<String>,
}

impl GitSkillSourceConfig {
    /// Effective fetch interval in seconds.
    pub fn interval_secs(&self) -> u64 {
        self.interval_secs
            .unwrap_or(DEFAULT_SKILL_SOURCE_INTERVAL_SECS)
    }

    /// Whether `other` differs from this source in nothing but its switches,
    /// so changing one into the other needs no fetch.
    pub fn same_except_switches(&self, other: &Self) -> bool {
        Self {
            disabled_skills: other.disabled_skills.clone(),
            ..self.clone()
        } == *other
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
            if let Some(path) = &source.path {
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
                        "source {name:?} path must be a relative directory inside the repository"
                    ));
                }
            }
            if source.interval_secs() < MIN_SKILL_SOURCE_INTERVAL_SECS {
                return Err(format!(
                    "source {name:?} interval_secs must be at least {MIN_SKILL_SOURCE_INTERVAL_SECS}"
                ));
            }
            if source.disabled_skills.len() > MAX_DISABLED_SKILLS {
                return Err(format!(
                    "source {name:?} can turn off at most {MAX_DISABLED_SKILLS} skills"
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
            path: None,
            interval_secs: None,
            disabled_skills: BTreeSet::new(),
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
        let mut fast = source("a", "https://x/y");
        fast.interval_secs = Some(1);
        assert!(check(vec![fast]).is_err());
    }
}
