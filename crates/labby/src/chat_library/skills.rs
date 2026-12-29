//! The served skills, for chats that list them instead of searching.
//!
//! They are the skills every client of Labby sees: its own, those in the skills
//! directory, and what the git skill sources expose. Skills of one person's
//! library stay with that person and are found through Code Mode.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use labby_agent_host::ProviderKind;
use labby_agent_host::library::{LibraryPlugin, LibrarySkill};

use labby_runtime::skills::first_party_skill_uri;

use crate::plugin_layout::{real_dir, relative};
use crate::skills::providers::SharedSkill;
use crate::skills::registry::first_party_generation_manager;

use super::store::{Hash, LIBRARY_DIR, write, write_new};

/// The plugin they are in, so Claude Code calls one `labby:<skill>`.
const PLUGIN: &str = "labby";

/// What an agent is told when its skills are not listed. The wording was picked
/// by trying it: a shorter one was followed less, by Claude and by Codex.
pub(super) const SEARCH_FIRST: &str = "ALWAYS CODEMODE SKILLS FIRST. On any task, including questions about the user's code or systems, your first tool call is Labby's codemode: run codemode.search({ query: \"<the kind of work, then its subject>\", kinds: [\"skill\"], limit: 5 }), then codemode.readSkill(uri) on each one that fits, and follow them. Pick by the work to be done, like design, tests or writing, not only by the subject. Do this before you read files, run commands, write or answer. Skip it only for small talk, arithmetic, general knowledge and one-line edits. If no skill fits, carry on without one.";

/// The folder of the skills published last, by their generation.
static WRITTEN: Mutex<Option<(u64, PathBuf)>> = Mutex::new(None);

/// The served skills as one plugin. Blocking.
pub(super) fn plugin(home: &Path, provider: ProviderKind) -> Option<LibraryPlugin> {
    let generation = first_party_generation_manager().generation();
    let skills = generation.providers.shared_skills();
    if skills.is_empty() {
        return None;
    }
    let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    let known = written
        .as_ref()
        .filter(|(id, folder)| *id == generation.id && real_dir(folder));
    let folder = match known {
        Some((_, folder)) => folder.clone(),
        None => match put_away(home, &skills) {
            Ok(folder) => {
                *written = Some((generation.id, folder.clone()));
                folder
            }
            Err(error) => {
                tracing::warn!(
                    subsystem = "skills",
                    action = "skills.list",
                    %error,
                    "a chat lists no skills, because their files could not be written"
                );
                return None;
            }
        },
    };
    drop(written);
    let claude = provider == ProviderKind::Claude;
    Some(LibraryPlugin {
        id: PLUGIN.to_owned(),
        uri: "skill://labby".to_owned(),
        name: PLUGIN.to_owned(),
        folder: claude.then(|| folder.join("claude")),
        agents: Vec::new(),
        skills: skills
            .iter()
            .map(|skill| LibrarySkill {
                name: if claude {
                    format!("{PLUGIN}:{}", skill.name)
                } else {
                    skill.name.clone()
                },
                uri: skill.uri.clone(),
                description: skill.description.clone(),
            })
            .collect(),
        skills_folder: (!claude).then(|| folder.join("codex")),
        notes: Vec::new(),
    })
}

fn put_away(home: &Path, skills: &[SharedSkill]) -> std::io::Result<PathBuf> {
    let mut hash = Hash::new("skills-without-hooks");
    for skill in skills {
        hash.add(skill.name.as_bytes());
        hash.add(&(skill.files.len() as u64).to_le_bytes());
        for (uri, bytes) in skill.files.iter() {
            hash.add(uri.as_bytes());
            hash.add(bytes);
        }
    }
    let folder = home.join(LIBRARY_DIR).join(hash.name());
    if real_dir(&folder) {
        return Ok(folder);
    }
    write_new(&folder, |staging| {
        let manifest = serde_json::json!({
            "name": PLUGIN,
            "description": "The skills that Labby serves",
        });
        write(
            &staging.join("claude/.claude-plugin/plugin.json"),
            manifest.to_string().as_bytes(),
        )?;
        for skill in skills {
            let own = first_party_skill_uri(&skill.name, "");
            for (uri, bytes) in skill.files.iter() {
                let path = uri.strip_prefix(&own);
                let Some(path) = path.and_then(|path| relative(&skill.name, path)) else {
                    return Err(std::io::Error::other(format!("{uri} is no file of {own}")));
                };
                let clean = if path.ends_with("/SKILL.md") {
                    std::str::from_utf8(bytes)
                        .ok()
                        .and_then(super::markdown::without_hooks)
                } else {
                    None
                };
                let claude = clean
                    .as_ref()
                    .map_or(bytes.as_slice(), |text| text.as_bytes());
                write(&staging.join("claude/skills").join(&path), claude)?;
                write(&staging.join("codex/.agents/skills").join(&path), bytes)?;
            }
        }
        Ok(())
    })?;
    Ok(folder)
}

#[cfg(all(test, unix))]
mod tests;
