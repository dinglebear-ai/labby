//! Explicit, ephemeral topic search over detached chats. The only provider
//! records consulted are known, owned sessions in one exact workspace.
use super::*;
use std::time::Duration;

const MAX_SESSIONS: usize = 16;
const MAX_QUERY: usize = 512;
const MAX_TEXT: usize = 1500;
const MAX_INPUTS: usize = 3;

pub(super) struct Search {
    endpoint: reqwest::Url,
    client: reqwest::Client,
}

impl Search {
    pub(super) fn new(base: &str) -> Option<Self> {
        let mut endpoint = reqwest::Url::parse(base).ok()?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return None;
        }
        endpoint
            .path_segments_mut()
            .ok()?
            .pop_if_empty()
            .push("embed");
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .ok()?;
        Some(Self { endpoint, client })
    }
    async fn embed(&self, texts: &[String]) -> Option<Vec<Vec<f32>>> {
        let mut response = self
            .client
            .post(self.endpoint.clone())
            .json(&json!({"inputs": texts, "truncate": true}))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let vectors: Vec<Vec<f32>> = serde_json::from_slice(&bytes).ok()?;
        let dims = vectors.first()?.len();
        if dims == 0
            || dims > 8192
            || vectors.len() != texts.len()
            || vectors
                .iter()
                .any(|v| v.len() != dims || v.iter().any(|x| !x.is_finite()))
        {
            return None;
        }
        Some(vectors)
    }
}

pub(super) async fn command<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    method: &str,
    raw: &Value,
) -> Result<Value, RpcError>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let search = inner.history_search.get();
    if method == "_labby/historySearchInfo" {
        return Ok(json!({"available": cfg!(unix), "localOnly":cfg!(unix),
            "endpoint": search.map(|s| s.endpoint.as_str()),
            "limit": MAX_SESSIONS}));
    }
    let denied = || {
        rpc_error(
            rpc_codes::INVALID_PARAMS,
            "Select one workspace and use local search or approve the configured endpoint.",
        )
    };
    if !cfg!(unix) {
        return Err(denied());
    }
    let remote = match (&raw["localOnly"], raw["consentEndpoint"].as_str()) {
        (Value::Bool(true), None) if raw["consentEndpoint"].is_null() => None,
        (Value::Null | Value::Bool(false), Some(url)) => Some(
            search
                .filter(|s| s.endpoint.as_str() == url)
                .ok_or_else(denied)?,
        ),
        _ => return Err(denied()),
    };
    let query = raw["query"]
        .as_str()
        .map(str::trim)
        .filter(|q| !q.is_empty() && q.chars().count() <= MAX_QUERY)
        .ok_or_else(denied)?;
    let workspace = raw["workspace"]
        .as_str()
        .and_then(dispatchable::uri_path)
        .ok_or_else(denied)?;
    let owner = inner.dispatcher.lock().owner_of(conn).ok_or_else(denied)?;
    let _slot = inner.search_slot.try_acquire().map_err(|_| {
        rpc_error(
            rpc_codes::INTERNAL_ERROR,
            "Topic search is busy; try again.",
        )
    })?;
    let records = inner
        .dispatcher
        .lock()
        .searchable_sessions(conn, &workspace);
    let eligible = records.len();
    let offset = raw["offset"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0)
        .min(eligible);
    let next = (offset + MAX_SESSIONS < eligible).then_some(offset + MAX_SESSIONS);
    let mut texts = vec![query.to_owned()];
    let mut entries = Vec::new();
    for (uri, record) in records.into_iter().skip(offset).take(MAX_SESSIONS) {
        let Some(account) = record.account.as_ref() else {
            continue;
        };
        let Some(home) = inner
            .accounts
            .searchable_history_home(&owner, record.provider, account)
            .await
        else {
            continue;
        };
        let snapshot = record.clone();
        #[cfg(unix)]
        let snippets = tokio::task::spawn_blocking(move || transcript(&home, &snapshot))
            .await
            .unwrap_or_default();
        #[cfg(not(unix))]
        let snippets: Vec<String> = {
            let _ = (home, snapshot);
            Vec::new()
        };
        if snippets.is_empty() {
            continue;
        }
        // Revalidate immediately before putting an utterance in the outbound batch.
        if !inner
            .dispatcher
            .lock()
            .searchable_sessions(conn, &workspace)
            .iter()
            .any(|(u, r)| u == &uri && r == &record)
        {
            continue;
        }
        let start = texts.len();
        texts.extend(snippets);
        entries.push((uri, record, start..texts.len()));
    }
    if entries.is_empty() {
        return Ok(json!({"items": [], "eligible": eligible, "searched": 0, "nextOffset": next}));
    }
    let mut scores = Vec::new();
    let values = if let Some(search) = remote {
        // Small, bounded batches honor TEI deployments with modest request limits.
        let Some(query_vector) = search.embed(&texts[..1]).await.and_then(|mut v| v.pop()) else {
            return Err(rpc_error(
                rpc_codes::INTERNAL_ERROR,
                "Topic search endpoint unavailable.",
            ));
        };
        let mut values = vec![0.0];
        for chunk in texts[1..].chunks(8) {
            for (_, record, _) in &entries {
                let Some(account) = record.account.as_ref() else {
                    return Err(denied());
                };
                if inner
                    .accounts
                    .searchable_history_home(&owner, record.provider, account)
                    .await
                    .is_none()
                {
                    return Err(rpc_error(
                        rpc_codes::INTERNAL_ERROR,
                        "Chat access changed; search again.",
                    ));
                }
            }
            let current = inner
                .dispatcher
                .lock()
                .searchable_sessions(conn, &workspace);
            if entries
                .iter()
                .any(|(uri, record, _)| !current.iter().any(|(u, r)| u == uri && r == record))
            {
                return Err(rpc_error(
                    rpc_codes::INTERNAL_ERROR,
                    "Chat list changed; search again.",
                ));
            }
            let vectors = search.embed(chunk).await.ok_or_else(|| {
                rpc_error(
                    rpc_codes::INTERNAL_ERROR,
                    "Topic search endpoint unavailable.",
                )
            })?;
            for vector in vectors {
                values.push(cosine(&query_vector, &vector).ok_or_else(|| {
                    rpc_error(
                        rpc_codes::INTERNAL_ERROR,
                        "Topic search returned incompatible vectors.",
                    )
                })?);
            }
        }
        values
    } else {
        let host = Arc::clone(inner);
        tokio::task::spawn_blocking(move || {
            let model = host
                .topic_model
                .get_or_init(|| crate::topic_model::Model::installed(host.topic_root.get()?));
            let words = local_terms(&texts[0]);
            let vector = model.as_ref().map(|m| m.vector(&texts[0]));
            texts
                .iter()
                .map(|text| {
                    let words_score = local_score(&words, text);
                    if let (Some(m), Some(q)) = (model, vector.as_ref()) {
                        let semantic = m.similarity(q, text);
                        if semantic > 0.0 {
                            return words_score.max(0.85 * semantic);
                        }
                    }
                    words_score
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|_| rpc_error(rpc_codes::INTERNAL_ERROR, "Local ranking could not finish."))?
    };
    let mut searched = 0;
    let current = inner
        .dispatcher
        .lock()
        .searchable_sessions(conn, &workspace);
    for (uri, record, range) in entries {
        if current.iter().any(|(u, r)| *u == uri && *r == record) {
            let score = values[range].iter().copied().fold(-1.0f64, f64::max);
            searched += 1;
            if remote.is_some() || score > 0.0 {
                scores.push((uri, score));
            }
        }
    }
    scores.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(
        json!({"eligible": eligible, "searched": searched, "nextOffset": next,
        "items": scores.into_iter().map(|(uri, score)| json!({"session": uri, "score":score})).collect::<Vec<_>>()}),
    )
}

fn local_terms(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn local_score(words: &[String], text: &str) -> f64 {
    if words.is_empty() {
        return 0.0;
    }
    let tokens = local_terms(text);
    if tokens.windows(words.len()).any(|window| window == words) {
        return 1.0;
    }
    let unique: HashSet<_> = tokens.iter().collect();
    let hits = words.iter().filter(|w| unique.contains(*w)).count();
    0.9 * f64::from(u32::try_from(hits).unwrap_or_default())
        / f64::from(u32::try_from(words.len()).unwrap_or(u32::MAX))
}

fn cosine(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.len() != b.len() {
        return None;
    }
    let (dot, aa, bb) = a
        .iter()
        .zip(b)
        .fold((0.0, 0.0, 0.0), |(d, aa, bb), (x, y)| {
            let (x, y) = (f64::from(*x), f64::from(*y));
            (d + x * y, aa + x * x, bb + y * y)
        });
    let value = dot / (aa * bb).sqrt();
    value.is_finite().then_some(value)
}

#[cfg(unix)]
fn transcript(home: &Path, record: &SessionRecord) -> Vec<String> {
    use cap_fs_ext::{
        DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _, OpenOptionsSyncExt as _,
    };
    use cap_std::{
        ambient_authority,
        fs::{Dir, MetadataExt as _, OpenOptions},
    };
    use std::io::Read as _;
    let Some(id) = record
        .provider_session_id
        .as_deref()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
    else {
        return Vec::new();
    };
    // Open each component without symlinks, then stay under that directory
    // handle. Reject hardlinked transcripts as ownership cannot be established.
    let read = || -> Option<Vec<String>> {
        let mut root = Dir::open_ambient_dir("/", ambient_authority()).ok()?;
        if !home.is_absolute() {
            return None;
        }
        for part in home.components().skip(1) {
            let std::path::Component::Normal(name) = part else {
                return None;
            };
            root = root.open_dir_nofollow(name).ok()?;
        }
        let mut candidates = Vec::new();
        let mut dirs = Vec::new();
        match record.provider {
            ProviderKind::Claude => dirs.push((root.open_dir_nofollow("projects").ok()?, 1)),
            ProviderKind::Codex => {
                if let Ok(dir) = root.open_dir_nofollow("sessions") {
                    dirs.push((dir, 3));
                }
                if let Ok(dir) = root.open_dir_nofollow("archived_sessions") {
                    dirs.push((dir, 0));
                }
            }
            _ => return None,
        }
        let mut visits = 0;
        while let Some((dir, depth)) = dirs.pop() {
            for entry in dir.entries().ok()? {
                visits += 1;
                if visits > 30_000 {
                    return None;
                }
                let entry = entry.ok()?;
                let name = entry.file_name();
                let Some(n) = name.to_str() else { continue };
                if depth > 0 && entry.file_type().ok()?.is_dir() {
                    dirs.push((dir.open_dir_nofollow(&name).ok()?, depth - 1));
                } else if depth == 0
                    && entry.file_type().ok()?.is_file()
                    && match record.provider {
                        ProviderKind::Claude => n == format!("{id}.jsonl"),
                        ProviderKind::Codex => {
                            n.starts_with("rollout-") && n.ends_with(&format!("-{id}.jsonl"))
                        }
                        _ => false,
                    }
                {
                    candidates.push((dir.try_clone().ok()?, name));
                }
            }
        }
        if candidates.len() != 1 {
            return None;
        }
        let (dir, name) = candidates.pop()?;
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No).nonblock(true);
        let file = dir.open_with(name, &options).ok()?;
        let metadata = file.metadata().ok()?;
        const MAX_BYTES: u64 = 2 * 1024 * 1024;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return None;
        }
        let mut data = Vec::new();
        let mut file = file;
        (&mut file).take(MAX_BYTES).read_to_end(&mut data).ok()?;
        let after = file.metadata().ok()?;
        if after.len() != metadata.len()
            || after.modified().ok()? != metadata.modified().ok()?
            || data.len() as u64 != metadata.len().min(MAX_BYTES)
        {
            return None;
        }
        if metadata.len() > MAX_BYTES {
            // A long conversation can be indexed by its initial prompts, but
            // do not parse an incomplete JSON/UTF-8 record at the boundary.
            data.truncate(data.iter().rposition(|&c| c == b'\n')? + 1);
        }
        utterances(std::str::from_utf8(&data).ok()?, record)
    };
    read().unwrap_or_default()
}

fn utterances(data: &str, record: &SessionRecord) -> Option<Vec<String>> {
    let workspace = record.working_directories.first()?.to_str()?;
    let id = record.provider_session_id.as_deref()?;
    let mut items = Vec::new();
    let mut codex_scope = false;
    for line in data.lines() {
        let value: Value = serde_json::from_str(line).ok()?;
        let kind = value["type"].as_str()?;
        if record.provider == ProviderKind::Codex && kind == "session_meta" {
            if value["payload"]["cwd"].as_str() != Some(workspace)
                || value["payload"]["id"].as_str() != Some(id)
            {
                return None;
            }
            codex_scope = true;
        }
        // Codex response_item user messages also carry injected context.
        // Only the dedicated user_message event is an authored prompt.
        if record.provider == ProviderKind::Codex {
            if kind == "turn_context" && value["payload"]["cwd"].as_str() != Some(workspace) {
                codex_scope = false;
            }
            if codex_scope
                && kind == "event_msg"
                && value["payload"]["type"] == "user_message"
                && let Some(text) = value["payload"]["message"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
            {
                items.push(text.chars().take(MAX_TEXT).collect());
            }
            if items.len() >= MAX_INPUTS {
                break;
            }
            continue;
        }
        let parts = match record.provider {
            ProviderKind::Claude
                if kind == "user"
                    && value["message"]["role"] == "user"
                    && value["sessionId"].as_str() == Some(id)
                    && value["cwd"].as_str() == Some(workspace)
                    && value["isMeta"] != true
                    && value["isSidechain"] != true =>
            {
                &value["message"]["content"]
            }
            _ => continue,
        };
        let keep = |s: &str| s.chars().take(MAX_TEXT).collect::<String>();
        if let Some(s) = parts
            .as_str()
            .filter(|_| record.provider == ProviderKind::Claude)
        {
            if !s.trim().is_empty() {
                items.push(keep(s));
            }
        } else if let Some(blocks) = parts.as_array() {
            let typ = "text";
            for block in blocks.iter().filter(|b| b["type"] == typ) {
                if let Some(s) = block["text"].as_str().filter(|s| !s.trim().is_empty()) {
                    items.push(keep(s));
                }
            }
        }
        if items.len() >= MAX_INPUTS {
            break;
        }
    }
    items.truncate(MAX_INPUTS);
    Some(items)
}

#[cfg(test)]
#[path = "history_search_tests.rs"]
mod tests;
