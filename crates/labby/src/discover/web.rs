//! Reading JSON from the public lists, with a limit on time and size, and a
//! short memory so that typing does not ask the same thing twice.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 4 * 1024 * 1024;
const REMEMBER: Duration = Duration::from_mins(5);
const MAX_REMEMBERED: usize = 128;

pub(crate) const TURNED_OFF: &str = "LABBY_DISCOVER_OFFLINE keeps Labby from looking on the web";

/// Whether Discover may only show what is in Stash already.
pub(crate) fn offline() -> bool {
    std::env::var("LABBY_DISCOVER_OFFLINE").is_ok_and(|value| matches!(value.trim(), "1" | "true"))
}

type Memory = Mutex<HashMap<String, (Instant, Value)>>;
static MEMORY: LazyLock<Memory> = LazyLock::new(Memory::default);

/// The JSON at `url`, which is one of the addresses this module's callers name.
/// The error is for a person and names no address.
pub(crate) async fn json(url: &str, query: &[(&str, &str)]) -> Result<Value, String> {
    if offline() {
        return Err(TURNED_OFF.to_string());
    }
    let url = url::Url::parse_with_params(url, query)
        .or_else(|_| url::Url::parse(url))
        .map_err(|_| "its address is not valid".to_string())?;
    let key = url.to_string();
    {
        let memory = MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, value)) = memory.get(&key)
            && at.elapsed() < REMEMBER
        {
            return Ok(value.clone());
        }
    }
    let value = tokio::time::timeout(TIMEOUT, fetch(url))
        .await
        .map_err(|_| "it took too long to answer".to_string())??;
    let mut memory = MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
    memory.retain(|_, (at, _)| at.elapsed() < REMEMBER);
    if memory.len() < MAX_REMEMBERED {
        memory.insert(key, (Instant::now(), value.clone()));
    }
    Ok(value)
}

async fn fetch(url: url::Url) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("labby")
        .build()
        .map_err(|_| "Labby could not open a connection".to_string())?;
    let mut response = client.get(url).send().await.map_err(|error| {
        tracing::debug!(
            subsystem = "discover",
            error = %error.without_url(),
            "a public list could not be reached"
        );
        "it could not be reached".to_string()
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("it answered with {status}"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "its answer broke off".to_string())?
    {
        if body.len() + chunk.len() > MAX_BYTES {
            return Err("its answer is too long".to_string());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "its answer could not be read".to_string())
}
