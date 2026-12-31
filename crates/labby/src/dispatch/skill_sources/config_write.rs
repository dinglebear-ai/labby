//! Add or remove one `[[skills.sources]]` entry in `config.toml`.
//!
//! Edits go through the host config lock and `toml_edit`, so comments and
//! every other section survive byte for byte. The whole edited file is
//! validated exactly as at startup before it is written.

use std::path::Path;

use crate::config::host_write::{HostConfigLock, HostWriteError};
use crate::config::skill_sources::{GitSkillSourceConfig, SkillsPreferences};

/// The key that lists the skills of one source that are turned off. An update
/// through [`upsert`] leaves it as it is.
const DISABLED: &str = "disabled_skills";

/// Why a config edit was refused.
#[derive(Debug)]
pub(super) enum EditError {
    /// The edited file would not load.
    Invalid(String),
    /// `remove` named a source that is not configured.
    NotFound,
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
    for (key, value) in [("ref", &source.git_ref), ("path", &source.path)] {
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

/// Add `source`, or replace the entry with its name in place.
pub(super) fn upsert(
    config_path: &Path,
    source: &GitSkillSourceConfig,
) -> Result<SkillsPreferences, EditError> {
    let lock = HostConfigLock::acquire(config_path)?;
    let mut document = lock.read()?;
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
    fill(entry, source);
    commit(&lock, &document)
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
            path: None,
            interval_secs: Some(600),
            disabled_skills: Default::default(),
        }
    }

    #[test]
    fn adds_to_an_explicit_empty_sources_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[skills]\nsources = []\n").unwrap();
        let prefs = upsert(&path, &source("team")).unwrap();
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
        let prefs = upsert(&path, &source("team")).unwrap();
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

        let prefs = upsert(&path, &source("team")).unwrap();
        assert_eq!(prefs.sources, vec![source("team")]);
        let mut edited = source("team");
        edited.git_ref = None;
        upsert(&path, &edited).unwrap();
        let prefs = upsert(&path, &source("other")).unwrap();
        assert_eq!(prefs.sources, vec![edited, source("other")]);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            raw.starts_with("# keep me\n[log]\nfilter = \"info\"\n"),
            "{raw}"
        );

        assert!(matches!(remove(&path, "nope"), Err(EditError::NotFound)));
        remove(&path, "team").unwrap();
        let prefs = remove(&path, "other").unwrap();
        assert_eq!(prefs.sources, Vec::<GitSkillSourceConfig>::new());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("skills"), "{raw}");
    }

    #[test]
    fn an_invalid_source_is_refused_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "").unwrap();
        let mut bad = source("team");
        bad.url = "--upload-pack=touch /tmp/x".into();
        assert!(matches!(upsert(&path, &bad), Err(EditError::Invalid(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }
}
