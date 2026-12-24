use super::*;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::mem::size_of;
use std::time::Duration;

pub(super) type Metadata = (
    Option<String>,
    Vec<String>,
    BTreeMap<String, SnippetInputSpec>,
    Option<SnippetToolDeclarations>,
    String,
);
const MAX_ENTRIES: usize = 128;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = MAX_BYTES / 4;
/// How long a check that took too long is not tried again. Every Code Mode run
/// builds its catalog first, and would wait for that check each time.
const SLOW_CHECK_KEPT: Duration = Duration::from_mins(5);
/// The last field is when an answer that may change is to be asked for again.
type Entry = (
    String,
    String,
    bool,
    Result<Metadata, ToolError>,
    usize,
    Option<Instant>,
);
struct Cache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

impl Default for Cache {
    fn default() -> Self {
        let entries = VecDeque::with_capacity(MAX_ENTRIES);
        let bytes = entries.capacity() * size_of::<Entry>() + size_of::<Self>();
        Self { entries, bytes }
    }
}

// Conservatively charge an entire B-tree leaf per entry, including spare slots.
// This avoids depending on std/serde's private allocation layouts.
fn tree_entry_bytes<K, V>() -> usize {
    12 * (size_of::<K>() + size_of::<V>() + 4 * size_of::<usize>())
}
fn value_bytes(value: &Value) -> usize {
    match value {
        Value::String(value) => value.capacity(),
        Value::Array(values) => {
            values.capacity() * size_of::<Value>() + values.iter().map(value_bytes).sum::<usize>()
        }
        Value::Object(values) => values
            .iter()
            .map(|(key, value)| {
                tree_entry_bytes::<String, Value>() + key.capacity() + value_bytes(value)
            })
            .sum(),
        _ => 0,
    }
}
fn metadata_bytes(metadata: &Result<Metadata, ToolError>) -> usize {
    match metadata {
        Ok((description, tags, inputs, tools, digest)) => {
            description.as_ref().map_or(0, String::capacity)
                + digest.capacity()
                + tags.capacity() * size_of::<String>()
                + tags.iter().map(String::capacity).sum::<usize>()
                + inputs
                    .iter()
                    .map(|(key, spec)| {
                        tree_entry_bytes::<String, SnippetInputSpec>()
                            + key.capacity()
                            + spec.description.as_ref().map_or(0, String::capacity)
                            + spec.default.as_ref().map_or(0, value_bytes)
                    })
                    .sum::<usize>()
                + tools.as_ref().map_or(0, |tools| {
                    tools
                        .as_slice()
                        .iter()
                        .map(|tool| size_of::<String>() + tool.capacity())
                        .sum()
                })
        }
        // Cached failures originate only in local parsing/validation. Clone stores
        // exact-length strings; serialized additive fields cover any future variants.
        Err(error) => {
            error.user_message().len()
                + serde_json::to_vec(&error.extra_fields()).map_or(0, |bytes| bytes.len() * 12)
        }
    }
}
impl Cache {
    fn get(
        &mut self,
        name: &str,
        revision: &str,
        builtin: bool,
        now: Instant,
    ) -> Option<Result<Metadata, ToolError>> {
        let index = self.entries.iter().position(|entry| {
            entry.0 == name
                && entry.1 == revision
                && entry.2 == builtin
                && entry.5.is_none_or(|until| now < until)
        })?;
        let entry = self.entries.remove(index)?;
        let metadata = entry.3.clone();
        self.entries.push_back(entry);
        Some(metadata)
    }

    fn insert(
        &mut self,
        name: String,
        digest: String,
        builtin: bool,
        metadata: Result<Metadata, ToolError>,
    ) {
        let charge = name.capacity() + digest.capacity() + metadata_bytes(&metadata);
        // A changed revision of the same snippet replaces its previous charge.
        let previous = self
            .entries
            .iter()
            .position(|entry| entry.0 == name && entry.2 == builtin);
        if let Some(index) = previous {
            let old = self.entries.remove(index).expect("existing cache position");
            self.bytes -= old.4;
        }
        // Large metadata must not churn every other cached snippet.
        if charge > MAX_ENTRY_BYTES {
            return;
        }
        while self.entries.len() >= MAX_ENTRIES || self.bytes + charge > MAX_BYTES {
            if let Some(old) = self.entries.pop_front() {
                self.bytes -= old.4;
            } else {
                break;
            }
        }
        self.bytes += charge;
        let until = metadata
            .as_ref()
            .is_err_and(may_pass_next_time)
            .then(|| Instant::now() + SLOW_CHECK_KEPT);
        // Checking a slow one again costs every listing the full wait, so the
        // rest of the scan must not displace it.
        let keep = previous.is_some() || until.is_some();
        let entry = (name, digest, builtin, metadata, charge, until);
        if keep {
            self.entries.push_back(entry);
        } else {
            // Admit a first sighting at the eviction end. A catalog scan larger
            // than the cache cannot displace every previously reused entry.
            self.entries.push_front(entry);
        }
    }
}
pub(super) fn digest(body: &str) -> String {
    hex::encode(Sha256::digest(body.as_bytes()))
}
/// Whether reading or checking the snippet failed or took too long, and not the
/// snippet itself.
pub(super) fn may_pass_next_time(error: &ToolError) -> bool {
    !matches!(error, ToolError::InvalidParam { .. })
}
/// Whether a listing keeps this answer: not when another snippet, a busy host
/// or the runner is why there is none.
fn is_kept(metadata: &Result<Metadata, ToolError>) -> bool {
    metadata
        .as_ref()
        .err()
        .is_none_or(|error| !may_pass_next_time(error) || error.kind() == "invalid_param")
}
pub(super) fn metadata(
    name: &str,
    body: &str,
    source: SnippetSource,
    format: SnippetSourceFormat,
    start_deadline: Instant,
) -> Result<Metadata, ToolError> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let digest = digest(body);
    // The same bytes can be valid raw JavaScript but invalid Markdown. Source
    // representation therefore participates in cache identity independently
    // of the content digest returned to callers.
    let revision = format!("{format:?}:{digest}");
    let builtin = source == SnippetSource::Builtin;
    let cache = CACHE.get_or_init(|| Mutex::new(Cache::default()));
    let lock = || {
        cache
            .lock()
            .map_err(|_| ToolError::internal_message("snippet metadata cache poisoned"))
    };
    let kept = lock()?.get(name, &revision, builtin, Instant::now());
    if let Some(metadata) = kept {
        return metadata;
    }
    let metadata = (|| {
        if builtin && !has_frontmatter(body) {
            return Err(ToolError::InvalidParam {
                message: "built-in snippet requires frontmatter".into(),
                param: "body".into(),
            });
        }
        let resolved = resolve_inline_snippet(name, body, format)?;
        code_for_snippet_by(&resolved, start_deadline)?;
        Ok((
            resolved.description,
            resolved.tags,
            resolved.inputs,
            resolved.tools,
            digest.clone(),
        ))
    })();
    if is_kept(&metadata) {
        lock()?.insert(name.to_string(), revision, builtin, metadata.clone());
    }
    metadata
}
#[cfg(test)]
mod tests;
