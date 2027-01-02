//! Optional local System One reranking. Only reorder the visible shortlist;
//! never accept tool IDs or executable content from the inference endpoint.
use super::CatalogDescriptor;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, sync::LazyLock, time::Duration};

const LIMIT: usize = 20;
const NONE: &str = "Z";
static CLIENT: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(300))
        .build()
        .ok()
});
static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub(crate) fn port() -> Option<u16> {
    static PORT: LazyLock<Option<u16>> = LazyLock::new(|| {
        std::env::var("LABBY_CODE_MODE_D1_PORT")
            .ok()?
            .parse()
            .ok()
            .filter(|value| *value != 0)
    });
    *PORT
}

fn label(entry: &CatalogDescriptor) -> String {
    let name: String = entry.discovery_path().chars().take(128).collect();
    let description: String = entry.description.chars().take(280).collect();
    format!("{}: {description}", name.replace('_', " "))
}

pub(crate) fn document(entry: &CatalogDescriptor) -> Cow<'_, str> {
    if port().is_some() {
        Cow::Owned(label(entry))
    } else {
        Cow::Borrowed(&entry.description)
    }
}

pub(super) fn query_text(query: &str) -> String {
    if port().is_some() {
        format!(
            "Instruct: Given a user request, retrieve API tools that can perform the requested operation.\nQuery: {query}"
        )
    } else {
        query.to_owned()
    }
}

/// Never use a hidden catalog entry to decide whether to skip inference.
pub(super) fn exact_visible_tool(
    query: &str,
    entries: &[CatalogDescriptor],
    allowed: &std::collections::BTreeSet<&str>,
) -> bool {
    let q = query.trim();
    let qualified = q.contains('.');
    entries.iter().any(|entry| {
        entry.kind == labby_codemode::CodeModeCatalogKind::Tool
            && allowed.contains(entry.id.as_str())
            && (q.eq_ignore_ascii_case(&entry.name)
                || (qualified && q.eq_ignore_ascii_case(&entry.discovery_path())))
    })
}

fn payload(query: &str, entries: &[CatalogDescriptor], rows: &[(String, f32)]) -> Option<Value> {
    if !(2..=LIMIT).contains(&rows.len()) || query.len() > 2048 {
        return None;
    }
    let mut options = BTreeMap::new();
    for (i, (id, _)) in rows.iter().enumerate() {
        let entry = entries.iter().find(|x| x.id == *id)?;
        options.insert(
            char::from(b'A' + u8::try_from(i).ok()?).to_string(),
            label(entry),
        );
    }
    options.insert(NONE.to_owned(), "No listed tool is relevant.".into());
    Some(json!({"state":query,"questions":{"tool":{
        "type":"choice","instructions":"Which tool is most relevant to the user request? Favor exact actions on the requested services, including partial matches to multi-part requests. Avoid changes for read-only questions.",
        "criteria":options
    }}}))
}

fn apply(reply: &Value, rows: &mut [(String, f32)]) -> Option<()> {
    let p = reply.pointer("/answers/tool/probabilities")?.as_object()?;
    if p.len() != rows.len() + 1 {
        return None;
    }
    let probability = |key: &str| p.get(key)?.as_f64().filter(|n| (0.0..=1.0).contains(n));
    let none = probability(NONE)?;
    let mut scores = Vec::with_capacity(rows.len());
    for (i, (id, _)) in rows.iter().enumerate() {
        let key = char::from(b'A' + u8::try_from(i).ok()?).to_string();
        scores.push((id.clone(), probability(&key)?));
    }
    scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    if scores.first()?.1 <= none {
        return None;
    }
    // Preserve the cosine score distribution used by the lexical blend.
    for (row, (id, _)) in rows.iter_mut().zip(scores) {
        row.0 = id;
    }
    Some(())
}

pub(super) async fn rerank(
    port: u16,
    query: &str,
    entries: &[CatalogDescriptor],
    ranked: &mut [(String, f32)],
) {
    let Ok(_slot) = SLOT.try_acquire() else {
        return;
    };
    let n = ranked.len().min(LIMIT);
    let rows = &mut ranked[..n];
    let Some(body) = payload(query, entries, rows) else {
        return;
    };
    let Some(client) = CLIENT.as_ref() else {
        return;
    };
    let result = async {
        let response = client
            .post(format!("http://127.0.0.1:{port}/v1/systemone"))
            .json(&body)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let bytes = super::embeddings::read_tei_body_capped_with_limit(response, 64 * 1024)
            .await
            .ok()?;
        let reply = serde_json::from_slice(&bytes).ok()?;
        apply(&reply, rows)
    }
    .await;
    tracing::debug!(
        reranked = result.is_some(),
        candidates = n,
        "Local Code Mode shortlist"
    );
}

#[cfg(test)]
#[path = "decision_tests.rs"]
mod tests;
