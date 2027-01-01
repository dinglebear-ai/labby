//! Add or remove one `[[skills.sources]]` entry in `config.toml`.
//!
//! Edits go through the host config lock and `toml_edit`, so comments and
//! every other section survive byte for byte. The whole edited file is
//! validated exactly as at startup before it is written.

use std::collections::BTreeSet;
use std::path::Path;

use crate::chat_library::picks;
use crate::config::host_write::{HostConfigLock, HostWriteError};
use crate::config::skill_sources::{GitSkillSourceConfig, SkillsPreferences};
use crate::skills::git_sources::repository;

/// The key that lists the skills of one source that are turned off. An update
/// through [`upsert`] leaves it as it is.
const DISABLED: &str = "disabled_skills";

/// The key that lists the only skills of one source that are used.
const ONLY: &str = "only_skills";

/// Why a config edit was refused.
#[derive(Debug)]
pub(super) enum EditError {
    /// The edited file would not load.
    Invalid(String),
    /// `remove` named a source that is not configured.
    NotFound,
    /// A new source was to get the name of this one.
    Exists(String),
    /// A subagent was to be turned off that `pattern` still gives to chats.
    ByPattern { agent: String, pattern: String },
    /// The file could not be locked, read, or written.
    Host(HostWriteError),
}

impl From<HostWriteError> for EditError {
    fn from(error: HostWriteError) -> Self {
        Self::Host(error)
    }
}

fn sources_array(
    document: &mut toml_edit::DocumentMut,
) -> Result<&mut toml_edit::ArrayOfTables, EditError> {
    if document.get("skills").is_none() {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        document["skills"] = toml_edit::Item::Table(table);
    }
    let skills = document["skills"]
        .as_table_mut()
        .ok_or_else(|| EditError::Invalid("[skills] is not a table".into()))?;
    // `sources = []` and `sources = [{ name = .. }, ..]` are valid TOML that
    // load fine but parse as an inline array; convert them to
    // `[[skills.sources]]` so entries accepted at startup stay editable.
    match skills.get_mut("sources") {
        None => {
            skills["sources"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new());
        }
        Some(item) if item.is_array() => {
            let taken = std::mem::take(item);
            let empty = taken.as_array().is_some_and(toml_edit::Array::is_empty);
            *item = if empty {
                toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new())
            } else {
                match taken.into_array_of_tables() {
                    Ok(tables) => toml_edit::Item::ArrayOfTables(tables),
                    Err(original) => original,
                }
            };
        }
        Some(_) => {}
    }
    skills["sources"]
        .as_array_of_tables_mut()
        .ok_or_else(|| EditError::Invalid("skills.sources is not an array of tables".into()))
}

fn position(entries: &toml_edit::ArrayOfTables, name: &str) -> Option<usize> {
    entries
        .iter()
        .position(|entry| entry.get("name").and_then(toml_edit::Item::as_str) == Some(name))
}

fn fill(entry: &mut toml_edit::Table, source: &GitSkillSourceConfig) {
    entry["name"] = toml_edit::value(&source.name);
    entry["url"] = toml_edit::value(source.url.trim());
    for (key, value) in [
        ("ref", &source.git_ref),
        ("root", &source.root),
        ("path", &source.path),
    ] {
        match value {
            Some(value) => entry[key] = toml_edit::value(value),
            None => {
                entry.remove(key);
            }
        }
    }
    match source.interval_secs {
        Some(secs) => entry["interval_secs"] = toml_edit::value(secs as i64),
        None => {
            entry.remove("interval_secs");
        }
    }
    // What is exposed is chosen apart from where a source is, so an edit that
    // does not say keeps the choice.
    set_exposed(entry, "expose_skills", source.expose_skills.as_deref());
    set_exposed(entry, "expose_agents", source.expose_agents.as_deref());
    if let Some(only) = &source.only_skills {
        set_names(entry, ONLY, only);
    }
}

fn set_names(entry: &mut toml_edit::Table, key: &str, names: &BTreeSet<String>) {
    entry[key] = toml_edit::value(names.iter().collect::<toml_edit::Array>());
}

fn set_exposed(entry: &mut toml_edit::Table, key: &str, patterns: Option<&[String]>) {
    if let Some(patterns) = patterns {
        entry[key] = toml_edit::value(patterns.iter().collect::<toml_edit::Array>());
    }
}

/// Validate, then write `document`; returns the resulting `[skills]` table.
fn commit(
    lock: &HostConfigLock,
    document: &toml_edit::DocumentMut,
) -> Result<SkillsPreferences, EditError> {
    let raw = document.to_string();
    let config = crate::config::parse_snapshot(&raw)
        .and_then(|config| {
            config.validate()?;
            Ok(config)
        })
        .map_err(|error| EditError::Invalid(error.to_string()))?;
    lock.write(&raw)?;
    Ok(config.skills)
}

/// Add `source`, or replace the entry with its name in place unless `create`.
pub(super) fn upsert(
    config_path: &Path,
    source: &GitSkillSourceConfig,
    create: bool,
) -> Result<SkillsPreferences, EditError> {
    let lock = HostConfigLock::acquire(config_path)?;
    let mut document = lock.read()?;
    let entries = sources_array(&mut document)?;
    let index = match position(entries, &source.name) {
        Some(_) if create => return Err(EditError::Exists(source.name.clone())),
        Some(index) => index,
        None => {
            entries.push(toml_edit::Table::new());
            entries.len() - 1
        }
    };
    let entry = entries
        .get_mut(index)
        .ok_or_else(|| EditError::Invalid("skills.sources entry vanished".into()))?;
    fill(entry, source);
    commit(&lock, &document)
}

/// A change to one `expose_` list: `None` leaves it, `Some(None)` removes it, so
/// that the default holds again.
pub(super) type Exposure = Option<Option<Vec<String>>>;

/// Change what the source named `name` exposes.
pub(super) fn expose(
    config_path: &Path,
    name: &str,
    skills: Exposure,
    agents: Exposure,
) -> Result<SkillsPreferences, EditError> {
    let lock = HostConfigLock::acquire(config_path)?;
    let mut document = lock.read()?;
    let entries = sources_array(&mut document)?;
    let index = position(entries, name).ok_or(EditError::NotFound)?;
    let entry = entries.get_mut(index).ok_or(EditError::NotFound)?;
    for (key, change) in [("expose_skills", skills), ("expose_agents", agents)] {
        match change {
            Some(Some(patterns)) => set_exposed(entry, key, Some(&patterns)),
            Some(None) => {
                entry.remove(key);
            }
            None => {}
        }
    }
    commit(&lock, &document)
}

/// What [`pick`] changes of a source.
#[derive(Debug, Clone, Default)]
pub(crate) struct Picked {
    /// Skill folders to use, besides the ones in use.
    pub(crate) skills: BTreeSet<String>,
    /// Subagents to give to chats, each `plugin:name`, or to stop giving.
    pub(crate) agents: BTreeSet<String>,
    /// Whether all of these are turned on or off.
    pub(crate) on: bool,
}

/// One of `wanted` that a pattern among `exposed` gives to chats, and that
/// pattern. No pattern can leave one out, so it would go on being given.
fn by_pattern(exposed: &[String], wanted: &BTreeSet<String>) -> Option<(String, String)> {
    wanted.iter().find_map(|agent| {
        let gives = |pattern: &&String| match agent.split_once(':') {
            Some((plugin, name)) => picks(std::slice::from_ref(*pattern), plugin, name),
            // Of a source that is one plugin, whatever that is called.
            None => {
                let item = pattern.split_once(':').map_or(pattern.as_str(), |it| it.1);
                picks(&[item.to_string()], "", agent)
            }
        };
        let pattern = exposed.iter().find(gives)?;
        Some((agent.clone(), pattern.clone()))
    })
}

/// Whether two sources take their files from the same place.
fn is_same_place(one: &GitSkillSourceConfig, other: &GitSkillSourceConfig) -> bool {
    let place = |source: &GitSkillSourceConfig| {
        let root = source.root.as_deref().unwrap_or_default();
        (
            repository(&source.url),
            source.git_ref.clone(),
            root.trim_matches('/').to_string(),
        )
    };
    place(one) == place(other)
}

/// Use more of the source `source.name`, adding it as it is given when there is
/// none of that name, and answer with its name. An entry that is there keeps
/// everything else it says. The name was chosen before the file was locked, so
/// when it went to another place meanwhile, the next free one is taken.
pub(super) fn pick(
    config_path: &Path,
    source: &GitSkillSourceConfig,
    picked: &Picked,
) -> Result<(SkillsPreferences, String), EditError> {
    let lock = HostConfigLock::acquire(config_path)?;
    let mut document = lock.read()?;
    // What the entries say now, read as at startup.
    let all = crate::config::parse_snapshot(&document.to_string())
        .map_err(|error| EditError::Invalid(error.to_string()))?
        .skills
        .sources;
    let mut source = source.clone();
    let wanted = source.name.clone();
    let mut number = 2;
    let taken = |source: &GitSkillSourceConfig| {
        let mut named = all.iter().filter(|known| known.name == source.name);
        named.any(|known| !is_same_place(known, source))
    };
    while taken(&source) {
        source.name = format!("{wanted}-{number}");
        number += 1;
    }
    let known = all.into_iter().find(|known| known.name == source.name);
    let entries = sources_array(&mut document)?;
    let index = match position(entries, &source.name) {
        Some(index) => index,
        None => {
            entries.push(toml_edit::Table::new());
            entries.len() - 1
        }
    };
    let entry = entries
        .get_mut(index)
        .ok_or_else(|| EditError::Invalid("skills.sources entry vanished".into()))?;
    if known.is_none() {
        fill(entry, &source);
    }
    let name = source.name.clone();
    let mut next = known.unwrap_or(source);
    // A source without the list uses every skill already.
    if let Some(only) = &mut next.only_skills {
        only.extend(picked.skills.iter().cloned());
        set_names(entry, ONLY, only);
    }
    let mut agents = next.expose_agents.unwrap_or_default();
    agents.retain(|known| !picked.agents.contains(known));
    if !picked.on
        && let Some((agent, pattern)) = by_pattern(&agents, &picked.agents)
    {
        return Err(EditError::ByPattern { agent, pattern });
    }
    if picked.on {
        next.disabled_skills
            .retain(|skill| !picked.skills.contains(skill));
        agents.extend(picked.agents.iter().cloned());
    } else {
        next.disabled_skills.extend(picked.skills.iter().cloned());
    }
    if next.disabled_skills.is_empty() {
        entry.remove(DISABLED);
    } else {
        set_names(entry, DISABLED, &next.disabled_skills);
    }
    if !picked.agents.is_empty() {
        set_exposed(entry, "expose_agents", Some(&agents));
    }
    Ok((commit(&lock, &document)?, name))
}

/// Turn the skill folder `skill` of the source `name` on or off.
pub(super) fn switch_skill(
    config_path: &Path,
    name: &str,
    skill: &str,
    allowed: bool,
) -> Result<SkillsPreferences, EditError> {
    let lock = HostConfigLock::acquire(config_path)?;
    let mut document = lock.read()?;
    let entries = sources_array(&mut document)?;
    let index = position(entries, name).ok_or(EditError::NotFound)?;
    let entry = entries.get_mut(index).ok_or(EditError::NotFound)?;
    if entry.get(DISABLED).is_none() {
        entry[DISABLED] = toml_edit::value(toml_edit::Array::new());
    }
    let disabled = entry[DISABLED]
        .as_array_mut()
        .ok_or_else(|| EditError::Invalid(format!("skills.sources.{DISABLED} is not an array")))?;
    disabled.retain(|item| item.as_str() != Some(skill));
    if !allowed {
        disabled.push(skill);
    }
    if disabled.is_empty() {
        entry.remove(DISABLED);
    }
    commit(&lock, &document)
}

/// Remove the source named `name`.
pub(super) fn remove(config_path: &Path, name: &str) -> Result<SkillsPreferences, EditError> {
    let lock = HostConfigLock::acquire(config_path)?;
    let mut document = lock.read()?;
    let entries = sources_array(&mut document)?;
    let index = position(entries, name).ok_or(EditError::NotFound)?;
    entries.remove(index);
    if entries.is_empty() {
        if let Some(skills) = document["skills"].as_table_mut() {
            skills.remove("sources");
            if skills.is_empty() {
                document.remove("skills");
            }
        }
    }
    // A blank file beside a last good copy counts as a failed save, so removing
    // the only entry must not leave one.
    if document.to_string().trim().is_empty() {
        document["config_version"] =
            toml_edit::value(i64::from(crate::config::CURRENT_CONFIG_VERSION));
    }
    commit(&lock, &document)
}

#[cfg(test)]
#[path = "config_write"]
mod tests {
    mod regressions;

    use super::*;

    fn source(name: &str) -> GitSkillSourceConfig {
        GitSkillSourceConfig {
            name: name.into(),
            url: "https://github.com/acme/skills.git".into(),
            git_ref: Some("main".into()),
            root: None,
            path: None,
            interval_secs: Some(600),
            expose_skills: None,
            expose_agents: None,
            disabled_skills: Default::default(),
            only_skills: None,
        }
    }

    #[test]
    fn adds_to_an_explicit_empty_sources_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[skills]\nsources = []\n").unwrap();
        let prefs = upsert(&path, &source("team"), false).unwrap();
        assert_eq!(prefs.sources, vec![source("team")]);
    }

    #[test]
    fn edits_a_populated_inline_sources_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[skills]\nsources = [{ name = \"old\", url = \"https://github.com/acme/old.git\" }]\n",
        )
        .unwrap();
        let prefs = upsert(&path, &source("team"), false).unwrap();
        let names: Vec<_> = prefs.sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["old", "team"]);
        let prefs = remove(&path, "old").unwrap();
        assert_eq!(prefs.sources, vec![source("team")]);
    }

    #[test]
    fn adds_updates_and_removes_entries_preserving_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# keep me\n[log]\nfilter = \"info\"\n").unwrap();

        let prefs = upsert(&path, &source("team"), false).unwrap();
        assert_eq!(prefs.sources, vec![source("team")]);
        let mut edited = source("team");
        edited.git_ref = None;
        upsert(&path, &edited, false).unwrap();
        let prefs = upsert(&path, &source("other"), false).unwrap();
        assert_eq!(prefs.sources, vec![edited, source("other")]);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            raw.starts_with("# keep me\n[log]\nfilter = \"info\"\n"),
            "{raw}"
        );

        assert!(matches!(
            upsert(&path, &source("other"), true),
            Err(EditError::Exists(name)) if name == "other"
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);

        assert!(matches!(remove(&path, "nope"), Err(EditError::NotFound)));
        remove(&path, "team").unwrap();
        let prefs = remove(&path, "other").unwrap();
        assert_eq!(prefs.sources, Vec::<GitSkillSourceConfig>::new());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("skills"), "{raw}");
    }

    #[test]
    fn what_is_exposed_changes_alone_and_outlasts_an_edit_of_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "").unwrap();
        upsert(&path, &source("team"), false).unwrap();
        let agents = Some(Some(vec!["review-kit:*".to_string()]));
        let prefs = expose(&path, "team", Some(Some(Vec::new())), agents.clone()).unwrap();
        let mut wanted = source("team");
        wanted.expose_skills = Some(Vec::new());
        wanted.expose_agents = agents.flatten();
        assert_eq!(prefs.sources, vec![wanted.clone()]);

        let prefs = upsert(&path, &source("team"), false).unwrap();
        assert_eq!(prefs.sources, vec![wanted.clone()]);
        let prefs = expose(&path, "team", Some(None), None).unwrap();
        wanted.expose_skills = None;
        assert_eq!(prefs.sources, vec![wanted.clone()]);

        let bad = Some(Some(vec!["a:b:c".to_string()]));
        assert!(matches!(
            expose(&path, "team", None, bad),
            Err(EditError::Invalid(_))
        ));
        assert!(matches!(
            expose(&path, "nope", None, None),
            Err(EditError::NotFound)
        ));
        assert_eq!(
            upsert(&path, &source("team"), false).unwrap().sources,
            [wanted]
        );
    }

    #[test]
    fn an_invalid_source_is_refused_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "").unwrap();
        let mut bad = source("team");
        bad.url = "--upload-pack=touch /tmp/x".into();
        assert!(matches!(
            upsert(&path, &bad, false),
            Err(EditError::Invalid(_))
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }
}
