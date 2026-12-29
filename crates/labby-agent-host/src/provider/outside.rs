//! Machine-login histories for the live list. Neither agent is asked to resume.
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{AcpProviderRuntime, StoredChat, StoredChats, redact};
use crate::{AccountLaunch, AgentHistory, AgentHostError, ProviderKind, ProviderRuntime, Result};

impl AcpProviderRuntime {
    pub(super) async fn outside(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<StoredChats> {
        match self.history(provider, account) {
            Some(AgentHistory::Codex(home)) => {
                let params = json!({
                    "cursor": cursor, "limit": limit, "sortKey": "updated_at",
                    "modelProviders": [], "useStateDbOnly": true,
                    "sourceKinds": ["cli","vscode","exec","appServer","subAgent","subAgentReview",
                        "subAgentCompact","subAgentThreadSpawn","subAgentOther","unknown"]
                });
                let page = self.codex_read(&home, "thread/list", params).await?;
                let rows = page["data"].as_array().ok_or_else(|| {
                    AgentHostError::Provider("Codex returned no thread list".into())
                })?;
                Ok(StoredChats {
                    chats: rows.iter().filter_map(thread).collect(),
                    next_cursor: page["nextCursor"].as_str().map(str::to_owned),
                })
            }
            Some(AgentHistory::Claude(config)) => {
                let skip = cursor
                    .unwrap_or("0")
                    .parse()
                    .map_err(|_| AgentHostError::InvalidRequest("invalid Claude cursor".into()))?;
                tokio::task::spawn_blocking(move || claude(&config, skip, limit))
                    .await
                    .map_err(std::io::Error::other)?
            }
            None => Err(AgentHostError::Unavailable(
                "no machine history for this agent".into(),
            )),
        }
    }

    async fn codex_read(&self, home: &Path, method: &str, params: Value) -> Result<Value> {
        let program = self
            .accounts
            .as_ref()
            .map_or(Path::new("codex"), |a| a.codex_program.as_path());
        crate::accounts::ask_codex(program, home, method, params, 8 << 20)
            .await?
            .map_err(|_| AgentHostError::Provider(format!("Codex refused {method}")))
    }
}

fn title(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| redact::redact_text(&text[..text.floor_char_boundary(256)]))
}

fn thread(row: &Value) -> Option<StoredChat> {
    Some(StoredChat {
        id: row["id"].as_str()?.to_owned(),
        folder: row["cwd"].as_str()?.into(),
        title: row["name"]
            .as_str()
            .or_else(|| row["preview"].as_str())
            .and_then(title),
        updated_at: jiff::Timestamp::from_second(row["updatedAt"].as_i64()?).ok(),
        archived: false,
    })
}

fn claude(config: &Path, skip: usize, limit: usize) -> Result<StoredChats> {
    let root = config.join("projects");
    if !root.try_exists()? || root.symlink_metadata()?.is_symlink() {
        return Ok(StoredChats::default());
    }
    let mut files = Vec::new();
    for project in fs::read_dir(root)?.flatten() {
        if !project.file_type()?.is_dir() {
            continue;
        }
        for file in fs::read_dir(project.path())?.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") || !file.file_type()?.is_file() {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if uuid::Uuid::try_parse(id).is_err() {
                continue;
            }
            if let Ok(at) = file.metadata().and_then(|m| m.modified()) {
                files.push((at, id.to_owned(), path));
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let end = skip.saturating_add(limit);
    let next_cursor = (files.len() > end).then(|| end.to_string());
    let chats = files
        .into_iter()
        .skip(skip)
        .take(limit)
        .filter_map(|(at, id, path)| transcript(path, id, at))
        .collect();
    Ok(StoredChats { chats, next_cursor })
}

fn transcript(path: PathBuf, id: String, at: std::time::SystemTime) -> Option<StoredChat> {
    let input = BufReader::new(File::open(path).ok()?.take(256 << 10));
    let mut folder = None;
    let mut name = None;
    for line in input.split(b'\n').map_while(std::result::Result::ok) {
        let Ok(row) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if row["sessionId"] != id {
            continue;
        }
        if let Some(cwd) = row["cwd"].as_str() {
            folder = Some(PathBuf::from(cwd));
        }
        if row["type"] == "user"
            && let Some(text) = row["message"]["content"].as_str()
        {
            name = title(text);
            if folder.is_some() {
                break;
            }
        }
    }
    Some(StoredChat {
        id,
        folder: folder?,
        title: name,
        updated_at: at.try_into().ok(),
        archived: false,
    })
}

#[cfg(test)]
mod tests;
