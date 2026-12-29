//! Machine-login histories for the live list. Neither agent is asked to resume.
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{AcpProviderRuntime, ChatStatus, StoredChat, StoredChats, redact, writers};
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
                    chats: rows.iter().filter_map(|row| thread(&home, row)).collect(),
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

// A separate app server can report notLoaded even while exec writes.
// Codex creates this marker for the duration of its own exclusive writer.
pub(super) fn codex_busy(home: &Path, id: &str) -> bool {
    uuid::Uuid::try_parse(id).is_err()
        || home
            .join("thread-writer-locks")
            .join(format!("{id}.lock"))
            .try_exists()
            .unwrap_or(true)
}

fn thread(home: &Path, row: &Value) -> Option<StoredChat> {
    let state = &row["status"];
    let status = match state["type"].as_str() {
        Some("active")
            if state["activeFlags"].as_array().is_some_and(|flags| {
                flags
                    .iter()
                    .any(|v| v == "waitingOnApproval" || v == "waitingOnUserInput")
            }) =>
        {
            ChatStatus::Waiting
        }
        Some("active") => ChatStatus::Running,
        _ if codex_busy(home, row["id"].as_str()?) => ChatStatus::Running,
        Some("systemError") => ChatStatus::Failed,
        _ => ChatStatus::Unknown,
    };
    Some(StoredChat {
        status,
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
        .filter_map(|(at, id, path)| transcript(config, path, id, at))
        .collect();
    Ok(StoredChats { chats, next_cursor })
}

fn transcript(
    config: &Path,
    path: PathBuf,
    id: String,
    at: std::time::SystemTime,
) -> Option<StoredChat> {
    let mut file = File::open(path).ok()?;
    let input = BufReader::new((&mut file).take(256 << 10));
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
    let status = claude_status(config, &id, &mut file);
    Some(StoredChat {
        status,
        id,
        folder: folder?,
        title: name,
        updated_at: at.try_into().ok(),
        archived: false,
    })
}

fn claude_status(config: &Path, id: &str, file: &mut File) -> ChatStatus {
    if let Some(record) = writers::writer(config, id, None) {
        return match record["status"].as_str() {
            Some("waiting" | "waiting_for_input" | "waiting_for_permission") => ChatStatus::Waiting,
            _ => ChatStatus::Running,
        };
    }
    let mut tail = Vec::new();
    let start = file
        .metadata()
        .map_or(0, |m| m.len().saturating_sub(64 << 10));
    if file.seek(SeekFrom::Start(start)).is_err()
        || file.take(64 << 10).read_to_end(&mut tail).is_err()
    {
        return ChatStatus::Unknown;
    }
    for bytes in tail.rsplit(|b| *b == b'\n').filter(|s| !s.is_empty()) {
        let Ok(row) = serde_json::from_slice::<Value>(bytes) else {
            break;
        };
        if row["sessionId"] != id {
            continue;
        }
        match row["type"].as_str() {
            Some("result") if row["is_error"] == true => return ChatStatus::Failed,
            Some("result") if row["subtype"] == "success" => return ChatStatus::Done,
            Some("assistant") if row["isApiErrorMessage"] == true => return ChatStatus::Failed,
            Some("assistant") if row["message"]["stop_reason"] == "end_turn" => {
                return ChatStatus::Done;
            }
            Some("user" | "assistant" | "result") => break,
            _ => {}
        }
    }
    ChatStatus::Unknown
}

#[cfg(test)]
mod tests;
