//! Skills from skills.sh, as its own command line tool finds them.

use serde_json::Value;

use super::{Item, Kind, SKILLS_SH, github, web};

const SEARCH: &str = "https://skills.sh/api/search";

/// The skills whose name or repository has `query`, most installed first.
pub(crate) async fn search(query: &str, limit: usize) -> Result<Vec<Item>, String> {
    // It refuses a single letter.
    if query.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let limit = limit.to_string();
    let answer = web::json(SEARCH, &[("q", query), ("limit", &limit)]).await?;
    Ok(items(&answer))
}

pub(super) fn items(answer: &Value) -> Vec<Item> {
    let skills = answer.get("skills").and_then(Value::as_array);
    skills.into_iter().flatten().filter_map(item).collect()
}

fn item(entry: &Value) -> Option<Item> {
    let text = |key: &str| entry.get(key)?.as_str().map(str::trim);
    let repo = github(&format!("https://github.com/{}", text("source")?))?;
    // `skillId` is the folder, `name` what the skill calls itself.
    let name = text("skillId").or_else(|| text("name"))?;
    if !is_skill_name(name) {
        return None;
    }
    let (owner, _) = repo.split_once('/')?;
    let mut item = Item::new(
        format!("skill:{repo}/{name}"),
        Kind::Skill,
        name,
        SKILLS_SH,
        &format!("{repo}/{name}"),
    );
    item.by = Some(owner.to_string());
    item.installs = entry.get("installs").and_then(Value::as_u64);
    item.link = Some(format!("https://github.com/{repo}"));
    item.keys = vec![key(owner, name)];
    Some(item)
}

/// A skill of one name from one owner is the same skill, in whichever of their
/// repositories it is.
pub(crate) fn key(owner: &str, name: &str) -> String {
    format!(
        "skill:{}:{}",
        owner.to_ascii_lowercase(),
        name.to_ascii_lowercase()
    )
}

/// Whether `name` can be one folder.
pub(crate) fn is_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '#'])
        && !name.chars().any(char::is_control)
}
