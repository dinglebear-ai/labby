//! Machine-login histories for the live list. Neither agent is asked to resume.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{AcpProviderRuntime, ChatStatus, StoredChat, StoredChats, redact, writers};
use crate::{AccountLaunch, AgentHistory, AgentHostError, ProviderKind, ProviderRuntime, Result};

impl AcpProviderRuntime {
    pub(crate) async fn outside(
        &self,
        provider: ProviderKind,
        account: &AccountLaunch,
        cursor: Option<&str>,
        limit: usize,
        archived: bool,
        id: Option<&str>,
    ) -> Result<StoredChats> {
        match self.history(provider, account) {
            Some(AgentHistory::Codex(home)) => {
                if let Some(id) = id {
                    let metadata = self
                        .codex_read(
                            &home,
                            "thread/read",
                            json!({"threadId":id,"includeTurns":false}),
                        )
                        .await?;
                    let row = &metadata["thread"];
                    let mut chat = thread(&home, row)
                        .ok_or_else(|| AgentHostError::NotFound("outside chat".into()))?;
                    chat.archived = row["path"].as_str().is_some_and(|path| {
                        Path::new(path).starts_with(home.join("archived_sessions"))
                    });
                    return Ok(StoredChats {
                        chats: vec![chat],
                        next_cursor: None,
                    });
                }
                let params = json!({
                    "archived":archived,"cursor": cursor, "limit": limit, "sortKey": "updated_at",
                    "modelProviders": [], "useStateDbOnly": true,
                    "sourceKinds": ["cli","vscode","exec","appServer","subAgent","subAgentReview",
                        "subAgentCompact","subAgentThreadSpawn","subAgentOther","unknown"]
                });
                let page = self.codex_read(&home, "thread/list", params).await?;
                let rows = page["data"].as_array().ok_or_else(|| {
                    AgentHostError::Provider("Codex returned no thread list".into())
                })?;
                Ok(StoredChats {
                    chats: rows
                        .iter()
                        .filter_map(|row| thread(&home, row))
                        .map(|chat| StoredChat { archived, ..chat })
                        .collect(),
                    next_cursor: page["nextCursor"].as_str().map(str::to_owned),
                })
            }
            Some(AgentHistory::Claude(config)) => {
                let skip = cursor
                    .unwrap_or("0")
                    .parse()
                    .map_err(|_| AgentHostError::InvalidRequest("invalid Claude cursor".into()))?;
                let id = id.map(str::to_owned);
                let headers = Arc::clone(&self.transcript_headers);
                tokio::task::spawn_blocking(move || {
                    claude(&config, skip, limit, id.as_deref(), &headers)
                })
                .await
                .map_err(std::io::Error::other)?
            }
            None => Err(AgentHostError::Unavailable(
                "no machine history for this agent".into(),
            )),
        }
    }

    pub(crate) async fn outside_history(
        &self,
        history: AgentHistory,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Value> {
        let (mut items, next, status) = match history {
            AgentHistory::Codex(home) => {
                let params = json!({"threadId":id,"cursor":cursor,"limit":20,"sortDirection":"desc","itemsView":"full"});
                let mut page = self.codex_read(&home, "thread/turns/list", params).await?;
                let turns = page["data"]
                    .as_array_mut()
                    .ok_or_else(|| AgentHostError::Provider("Codex returned no turns".into()))?;
                let status = if codex_busy(&home, id) {
                    ChatStatus::Running
                } else if cursor.is_some() {
                    ChatStatus::Unknown
                } else {
                    last_turn(turns.first())
                };
                turns.reverse();
                (page["data"].take(), page["nextCursor"].take(), status)
            }
            AgentHistory::Claude(config) => {
                let id = id.to_owned();
                let end = cursor
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| bad_cursor())?;
                tokio::task::spawn_blocking(move || claude_page(&config, &id, end))
                    .await
                    .map_err(std::io::Error::other)??
            }
        };
        redact::redact_value(&mut items, &[]);
        let reason = match status {
            ChatStatus::Running | ChatStatus::Waiting => {
                Some("Open in another process. Close it there before continuing here.")
            }
            ChatStatus::Unknown => Some("Labby cannot confirm the session has ended."),
            _ => None,
        };
        Ok(json!({"items":items,"next_cursor":next,"status":status,"read_only_reason":reason}))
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

fn last_turn(turn: Option<&Value>) -> ChatStatus {
    let Some(turn) = turn else {
        return ChatStatus::Unknown;
    };
    match turn["status"].as_str() {
        Some("inProgress") => ChatStatus::Running,
        Some("completed") => ChatStatus::Done,
        Some("failed") => ChatStatus::Failed,
        Some("interrupted") if turn["completedAt"].is_number() => ChatStatus::Failed,
        _ => ChatStatus::Unknown,
    }
}

fn bad_cursor() -> AgentHostError {
    AgentHostError::InvalidRequest("invalid history cursor".into())
}

// Read backwards from a record boundary. An append cannot shift earlier pages.
fn claude_page(config: &Path, id: &str, end: Option<u64>) -> Result<(Value, Value, ChatStatus)> {
    let files = claude_files(config, Some(id))?;
    let [(_, _, path)] = files.as_slice() else {
        return Err(AgentHostError::NotFound("chat".into()));
    };
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let end = end.unwrap_or(len);
    if end > len {
        return Err(bad_cursor());
    }
    // A single large message (e.g. a pasted image) can span the usual page.
    let mut start = end.saturating_sub(1 << 20);
    let mut bytes = Vec::new();
    let skip = loop {
        bytes.clear();
        file.seek(SeekFrom::Start(start))?;
        (&mut file).take(end - start).read_to_end(&mut bytes)?;
        if start == 0 {
            break 0;
        }
        if let Some(i) = bytes
            .iter()
            .position(|b| *b == b'\n')
            .filter(|i| *i + 1 < bytes.len())
        {
            break i + 1;
        }
        if end - start >= 7 << 20 {
            return Err(AgentHostError::Provider(
                "Claude record exceeds the device response limit".into(),
            ));
        }
        start = end.saturating_sub(7 << 20);
    };
    let next = (start > 0).then(|| (start + skip as u64).to_string());
    let mut items = Vec::new();
    for line in bytes[skip..].split(|b| *b == b'\n') {
        let Ok(mut row) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if row["sessionId"] == id
            && matches!(
                row["type"].as_str(),
                Some("user" | "assistant" | "system" | "result")
            )
        {
            items.push(json!({"id":row["uuid"],"type":row["type"],"timestamp":row["timestamp"],
                "message":row["message"].take(),"content":row["content"].take(),"result":row["result"].take()}));
        }
    }
    Ok((
        items.into(),
        next.into(),
        claude_writer(config, id).unwrap_or_else(|| claude_status(id, &mut file)),
    ))
}

fn title(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| redact::redact_text(&text[..text.floor_char_boundary(256)]))
}

// A separate app server can report notLoaded even while exec writes.
// Codex creates this marker for the duration of its own exclusive writer.
pub(super) fn codex_busy(home: &Path, id: &str) -> bool {
    if uuid::Uuid::try_parse(id).is_err() {
        return true;
    }
    let path = home.join("thread-writer-locks").join(format!("{id}.lock"));
    match File::open(path) {
        // A killed process may leave a file behind. Probe the existing
        // writer lock without waiting, creating a file or keeping it open.
        Ok(file) => file.try_lock_shared().is_err(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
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
        _ => last_turn(row["turns"].as_array().and_then(|turns| turns.first())),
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

fn claude_files(
    config: &Path,
    wanted: Option<&str>,
) -> Result<Vec<(std::time::SystemTime, String, PathBuf)>> {
    let root = config.join("projects");
    if !root.try_exists()? || root.symlink_metadata()?.is_symlink() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for project in fs::read_dir(root)?.flatten() {
        if !project.file_type()?.is_dir() {
            continue;
        }
        if let Some(id) = wanted {
            let path = project.path().join(format!("{id}.jsonl"));
            if let Ok(meta) = path.symlink_metadata()
                && meta.is_file()
            {
                files.push((meta.modified()?, id.to_owned(), path));
            }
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
    Ok(files)
}

fn claude(
    config: &Path,
    skip: usize,
    limit: usize,
    id: Option<&str>,
    headers: &Mutex<HashMap<PathBuf, StoredChat>>,
) -> Result<StoredChats> {
    let mut files = claude_files(config, id)?;
    files.sort_unstable_by(|a, b| b.cmp(a));
    let end = skip.saturating_add(limit);
    let next_cursor = (files.len() > end).then(|| end.to_string());
    let mut chats = Vec::new();
    let mut page = HashMap::new();
    for (at, session, path) in files.into_iter().skip(skip).take(limit) {
        let cached = super::lock(headers)
            .get(&path)
            .filter(|chat| id.is_none() && chat.updated_at == at.try_into().ok())
            .cloned();
        let Some(mut chat) = cached.or_else(|| transcript(&path, session, at)) else {
            continue;
        };
        page.insert(path, chat.clone());
        if let Some(status) = claude_writer(config, &chat.id) {
            chat.status = status;
        }
        chats.push(chat);
    }
    if id.is_none() && skip == 0 {
        *super::lock(headers) = page;
    }
    Ok(StoredChats { chats, next_cursor })
}

fn transcript(path: &Path, id: String, at: std::time::SystemTime) -> Option<StoredChat> {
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
    let status = claude_status(&id, &mut file);
    Some(StoredChat {
        status,
        id,
        folder: folder?,
        title: name,
        updated_at: at.try_into().ok(),
        archived: false,
    })
}

fn claude_writer(config: &Path, id: &str) -> Option<ChatStatus> {
    let record = writers::writer(config, id, None)?;
    Some(match record["status"].as_str() {
        Some("waiting" | "waiting_for_input" | "waiting_for_permission") => ChatStatus::Waiting,
        _ => ChatStatus::Running,
    })
}

fn claude_status(id: &str, file: &mut File) -> ChatStatus {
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
