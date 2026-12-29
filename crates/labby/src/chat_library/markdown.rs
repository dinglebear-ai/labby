//! Read a subagent written as Markdown for Claude Code, and write it for Codex.
//!
//! The conversion follows the Agent Package Manager
//! (<https://github.com/microsoft/apm>): the name and description stay, the
//! Markdown body becomes `developer_instructions`, and fields that Codex has no
//! place for are left out and reported. One rule differs. The package manager
//! copies a Claude model name, with a warning; Codex cannot run it, so here it is
//! left out and the subagent runs on the chat's own model.

use serde_json::{Map, Value};

/// One subagent file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AgentDoc {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) model: Option<String>,
    /// Codex's own setting, which some files carry.
    effort: Option<String>,
    /// The only tools it may use, when it names some.
    pub(super) tools: Option<Vec<String>>,
    /// What the file sets that Codex has no place for.
    pub(super) lost: Vec<String>,
    pub(super) body: String,
}

/// Fields that say nothing about how the subagent works.
const COSMETIC: [&str; 3] = ["color", "version", "license"];

/// The frontmatter block and the text after it.
fn split(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((&rest[..at], &rest[at + line.len()..]));
        }
        at += line.len();
    }
    None
}

/// Top-level `key: value` lines, each value as it is written. Claude Code reads
/// files whose descriptions hold `: ` or examples that are not valid YAML, and
/// many published ones do.
fn loose(block: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    for line in block.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        if key.is_empty() || !key.bytes().all(plain) {
            continue;
        }
        let value = value.trim();
        let quoted = ['"', '\'']
            .iter()
            .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote));
        fields.insert(key.to_owned(), Value::from(quoted.unwrap_or(value)));
    }
    fields
}

/// A list that is written as one, or as text with commas.
fn list(value: &Value) -> Vec<String> {
    let trimmed = |item: &str| {
        let item = item.trim();
        (!item.is_empty()).then(|| item.to_owned())
    };
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .filter_map(trimmed)
            .collect(),
        Value::String(text) => {
            // `Bash(git add, git commit)` is one tool.
            let mut depth = 0_usize;
            let split = text.split(|c: char| {
                match c {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                c == ',' && depth == 0
            });
            split.filter_map(trimmed).collect()
        }
        _ => Vec::new(),
    }
}

/// Whether a model name is one of Claude's, which Codex cannot run.
fn is_claude_model(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let alias = name.split('[').next().unwrap_or_default();
    matches!(
        alias,
        "opus" | "sonnet" | "haiku" | "fable" | "opusplan" | "best" | "default"
    ) || name.contains("claude")
}

/// A skill or subagent selection never grants permission for inline Claude hooks.
pub(super) fn without_hooks(text: &str) -> Option<String> {
    let (block, body) = split(text)?;
    let mut fields =
        labby_runtime::skills::parse_skill_md_frontmatter(text).unwrap_or_else(|_| loose(block));
    fields.remove("hooks")?;
    Some(format!("---\n{}\n---\n{body}", Value::Object(fields)))
}

/// Read a file. `None` when it is no subagent: a README beside some, or a file
/// with no description, which Claude Code does not load either.
pub(super) fn parse(text: &str, file_name: &str) -> Option<AgentDoc> {
    let (block, body) = split(text)?;
    let fields = labby_runtime::skills::parse_skill_md_frontmatter(text)
        .ok()
        .filter(|fields| fields.get("description").is_some_and(Value::is_string))
        .unwrap_or_else(|| loose(block));
    let string = |key: &str| {
        let value = fields.get(key)?.as_str()?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    let description = string("description")?;
    let model = string("model").filter(|model| model != "inherit");
    let tools = fields.get("tools").map(list);
    // A list of everything limits nothing.
    let tools = tools.filter(|tools| !tools.is_empty() && !tools.iter().any(|tool| tool == "*"));
    let effort = string("model_reasoning_effort");
    let mut lost: Vec<String> = Vec::new();
    for (key, value) in &fields {
        let kept = match key.as_str() {
            "name" | "description" => true,
            "model_reasoning_effort" => effort.is_some(),
            "tools" => tools.is_none(),
            "model" => !model.as_deref().is_some_and(is_claude_model),
            key => COSMETIC.contains(&key) || value.is_null(),
        };
        if !kept {
            lost.push(key.clone());
        }
    }
    lost.sort();
    Some(AgentDoc {
        name: string("name").unwrap_or_else(|| file_name.to_owned()),
        description,
        model,
        effort,
        tools,
        lost,
        body: body.trim().to_owned(),
    })
}

impl AgentDoc {
    /// Whether Codex can load it: it needs instructions.
    pub(super) fn has_body(&self) -> bool {
        !self.body.is_empty()
    }

    /// The model a Codex subagent gets.
    pub(super) fn codex_model(&self) -> Option<&str> {
        self.model
            .as_deref()
            .filter(|model| !is_claude_model(model))
    }

    /// The file for Codex, under `name`. `root` stands for the plugin's folder.
    pub(super) fn codex_toml(&self, name: &str, root: &str) -> String {
        let mut file = toml::Table::new();
        let mut set = |key: &str, value: &str| {
            file.insert(key.to_owned(), toml::Value::from(value));
        };
        set("name", name);
        set("description", &self.description);
        if let Some(model) = self.codex_model() {
            set("model", model);
        }
        if let Some(effort) = &self.effort {
            set("model_reasoning_effort", effort);
        }
        let body = self.body.replace(super::PLUGIN_ROOT, root);
        set("developer_instructions", &body);
        file.to_string()
    }
}

/// A subagent written for Codex: its name and description. `Err` says why Codex
/// would not load it.
pub(super) fn parse_codex(text: &str) -> Result<(String, String), &'static str> {
    let file: toml::Table = text.parse().map_err(|_| "it is not valid TOML")?;
    let field = |key: &str| {
        let value = file.get(key).and_then(toml::Value::as_str).map(str::trim);
        value.filter(|value| !value.is_empty()).map(str::to_owned)
    };
    let name = field("name").ok_or("it has no name")?;
    let description = field("description").ok_or("it has no description")?;
    field("developer_instructions").ok_or("it has no developer_instructions")?;
    Ok((name, description))
}

#[cfg(test)]
mod tests;
