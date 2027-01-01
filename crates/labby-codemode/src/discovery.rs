//! Bounded, surface-neutral lexical discovery over an already-rendered catalog.

use serde::Serialize;

use crate::error::ToolError;
use crate::{
    CatalogDescriptor, CodeModeCatalogKind, CodeModeToolSafety, ToolScope, discovery_entry_visible,
};

pub const QUERY_MAX_BYTES: usize = 1_024;
pub const TARGET_MAX_BYTES: usize = 4_096;
pub const DESCRIPTION_MAX_BYTES: usize = 4 * 1_024;
pub const SIGNATURE_MAX_BYTES: usize = 8 * 1_024;
pub const TAGS_MAX: usize = 32;
pub const TAG_MAX_BYTES: usize = 256;
pub const DTS_MAX_BYTES: usize = 64 * 1_024;
const INPUT_SCHEMA_MAX_BYTES: usize = 64 * 1_024;
pub const SEARCH_RESPONSE_MAX_BYTES: usize = 256 * 1_024;
pub const DESCRIBE_RESPONSE_MAX_BYTES: usize = 128 * 1_024;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CodeModeSearchHit {
    pub path: String,
    pub id: String,
    pub kind: CodeModeCatalogKind,
    pub namespace: String,
    pub name: String,
    pub description: String,
    pub signature: String,
    pub tags: Vec<String>,
    pub score: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety: Option<CodeModeToolSafety>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CodeModeSearchResponse {
    pub results: Vec<CodeModeSearchHit>,
    pub total: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CodeModeDescribeResponse {
    pub path: String,
    pub id: String,
    pub kind: CodeModeCatalogKind,
    pub namespace: String,
    pub name: String,
    pub description: String,
    pub helper: String,
    pub signature: String,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety: Option<CodeModeToolSafety>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typescript: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typescript_omitted: Option<&'static str>,
    /// Visible tool's authoritative input schema, when it fits the response budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_schema_omitted: Option<&'static str>,
    /// Visible tool's actual output schema, when it fits the response budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema_omitted: Option<&'static str>,
}

#[derive(Debug)]
struct Candidate {
    path: String,
    index: usize,
    score: u32,
}

#[derive(Serialize)]
struct SearchResponseRef<'a> {
    results: &'a [CodeModeSearchHit],
    total: usize,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'static str>,
}

pub fn search_visible_catalog(
    entries: &[CatalogDescriptor],
    scope: &ToolScope,
    query: &str,
    limit: usize,
) -> Result<CodeModeSearchResponse, ToolError> {
    search_visible_catalog_with_kinds(entries, scope, query, limit, &[])
}

pub fn search_visible_catalog_with_kinds(
    entries: &[CatalogDescriptor],
    scope: &ToolScope,
    query: &str,
    limit: usize,
    kinds: &[CodeModeCatalogKind],
) -> Result<CodeModeSearchResponse, ToolError> {
    validate_bytes("query", query, QUERY_MAX_BYTES)?;
    let tokens = tokens(query);
    let limit = limit.clamp(1, 50);
    // The response contract caps this collection at 50 entries. Reserve the
    // fixed contract maximum instead of propagating the caller-derived value
    // into an allocation, even after clamping.
    let mut candidates = Vec::<Candidate>::with_capacity(50);
    let mut total = 0_usize;
    for (index, entry) in entries.iter().enumerate() {
        if (!kinds.is_empty() && !kinds.contains(&entry.kind))
            || !discovery_entry_visible(entry, scope)
        {
            continue;
        }
        let path = entry.discovery_path();
        let fields = [
            (normalize(&path), 12_u32),
            (normalize(&entry.name), 10),
            (normalize(&entry.namespace), 8),
            (normalize(&entry.description), 5),
            (normalize(&entry.tags.join(" ")), 7),
        ];
        let mut covered = 0_usize;
        let mut score = 0_u32;
        for token in &tokens {
            let token_score = fields
                .iter()
                .filter(|(field, _)| field.contains(token))
                .map(|(_, weight)| *weight)
                .max()
                .unwrap_or(0);
            if token_score > 0 {
                covered += 1;
                score += token_score;
            }
        }
        let required = if tokens.len() <= 2 {
            tokens.len()
        } else {
            (tokens.len() * 3).div_ceil(5)
        };
        if covered >= required {
            total += 1;
            let position = candidates.partition_point(|candidate| {
                candidate.score > score || (candidate.score == score && candidate.path <= path)
            });
            if position < limit {
                if candidates.len() == limit {
                    candidates.pop();
                }
                candidates.insert(position, Candidate { path, index, score });
            }
        }
    }
    let mut results = candidates
        .into_iter()
        .map(|candidate| hit(&entries[candidate.index], candidate.score))
        .collect::<Vec<_>>();
    while serialized_len(&SearchResponseRef {
        results: &results,
        total,
        truncated: total > results.len(),
        hint: None,
    })? > SEARCH_RESPONSE_MAX_BYTES
    {
        if results.pop().is_none() {
            break;
        }
    }
    Ok(CodeModeSearchResponse {
        truncated: total > results.len(),
        results,
        total,
        hint: None,
    })
}

pub fn describe_visible_catalog(
    entries: &[CatalogDescriptor],
    scope: &ToolScope,
    target: &str,
) -> Result<CodeModeDescribeResponse, ToolError> {
    describe_entries(entries.iter(), scope, target)
}

fn describe_entries<'a>(
    entries: impl Iterator<Item = &'a CatalogDescriptor>,
    scope: &ToolScope,
    target: &str,
) -> Result<CodeModeDescribeResponse, ToolError> {
    validate_bytes("target", target, TARGET_MAX_BYTES)?;
    let target = target.trim();
    if target.is_empty() {
        return Err(invalid("target", "target must not be blank"));
    }
    let visible = entries
        .filter(|entry| discovery_entry_visible(entry, scope))
        .collect::<Vec<_>>();
    let mut exact = visible
        .iter()
        .copied()
        .filter(|entry| {
            target == entry.id
                || target == entry.discovery_path()
                || target == entry.discovery_helper()
        })
        .collect::<Vec<_>>();
    if exact.is_empty() {
        let bare = visible
            .iter()
            .copied()
            .filter(|entry| target == entry.name)
            .collect::<Vec<_>>();
        if bare.len() == 1 {
            exact = bare;
        } else if bare.len() > 1 {
            let mut valid = bare
                .into_iter()
                .map(CatalogDescriptor::discovery_path)
                .collect::<Vec<_>>();
            valid.sort();
            return Err(ToolError::AmbiguousTool {
                message: "tool target is ambiguous".into(),
                valid,
            });
        }
    }
    let Some(entry) = exact.first().copied() else {
        return Err(unknown());
    };
    if exact.len() > 1 {
        return Err(unknown());
    }
    let helper_keys = crate::preamble::HelperKeys::of(visible.iter().copied());
    let (typescript, typescript_omitted) = if entry.kind != CodeModeCatalogKind::Tool {
        (None, None)
    } else if entry.dts.len() <= DTS_MAX_BYTES {
        (Some(entry.dts.clone()), None)
    } else {
        (None, Some("size_limit"))
    };
    let (input_schema, input_schema_omitted) = match &entry.schema {
        Some(schema) if serialized_len(schema)? <= INPUT_SCHEMA_MAX_BYTES => {
            (Some(schema.clone()), None)
        }
        Some(_) => (None, Some("size_limit")),
        None => (None, None),
    };
    let mut response = CodeModeDescribeResponse {
        path: entry.discovery_path(),
        id: entry.id.clone(),
        kind: entry.kind,
        namespace: entry.namespace.clone(),
        name: entry.name.clone(),
        description: truncate(&entry.description, DESCRIPTION_MAX_BYTES),
        helper: helper_keys.helper_of(entry),
        signature: truncate(&entry.signature, SIGNATURE_MAX_BYTES),
        tags: bounded_tags(&entry.tags),
        safety: entry.safety,
        typescript,
        typescript_omitted,
        input_schema,
        input_schema_omitted,
        output_schema: entry
            .output_schema
            .as_ref()
            .filter(|schema| {
                serialized_len(schema).is_ok_and(|size| size <= INPUT_SCHEMA_MAX_BYTES)
            })
            .cloned(),
        output_schema_omitted: entry
            .output_schema
            .as_ref()
            .filter(|schema| serialized_len(schema).is_ok_and(|size| size > INPUT_SCHEMA_MAX_BYTES))
            .map(|_| "size_limit"),
    };
    if serialized_len(&response)? > DESCRIBE_RESPONSE_MAX_BYTES && response.output_schema.is_some()
    {
        response.output_schema = None;
        response.output_schema_omitted = Some("size_limit");
    }
    if serialized_len(&response)? > DESCRIBE_RESPONSE_MAX_BYTES && response.input_schema.is_some() {
        response.input_schema = None;
        response.input_schema_omitted = Some("size_limit");
    }
    if serialized_len(&response)? > DESCRIBE_RESPONSE_MAX_BYTES {
        return Err(ToolError::Sdk {
            sdk_kind: "response_too_large".into(),
            message: "tool description exceeds response budget".into(),
        });
    }
    Ok(response)
}

fn hit(entry: &CatalogDescriptor, score: u32) -> CodeModeSearchHit {
    CodeModeSearchHit {
        path: entry.discovery_path(),
        id: entry.id.clone(),
        kind: entry.kind,
        namespace: entry.namespace.clone(),
        name: entry.name.clone(),
        description: truncate(&entry.description, DESCRIPTION_MAX_BYTES),
        signature: truncate(&entry.signature, SIGNATURE_MAX_BYTES),
        tags: bounded_tags(&entry.tags),
        score,
        safety: entry.safety,
    }
}
/// Backward-compatible tool-only search wrapper. Existing callers keep the
/// pre-catalog behavior while new callers use the source-neutral APIs above.
pub fn search_visible_tools(
    entries: &[CatalogDescriptor],
    scope: &ToolScope,
    query: &str,
    limit: usize,
) -> Result<CodeModeSearchResponse, ToolError> {
    search_visible_catalog_with_kinds(entries, scope, query, limit, &[CodeModeCatalogKind::Tool])
}

/// Backward-compatible tool-only describe wrapper.
pub fn describe_visible_tool(
    entries: &[CatalogDescriptor],
    scope: &ToolScope,
    target: &str,
) -> Result<CodeModeDescribeResponse, ToolError> {
    describe_entries(
        entries
            .iter()
            .filter(|entry| entry.kind == CodeModeCatalogKind::Tool),
        scope,
        target,
    )
}
fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn tokens(value: &str) -> Vec<String> {
    normalize(value)
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}
fn truncate(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_owned();
    }
    let mut end = max;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}
fn bounded_tags(tags: &[String]) -> Vec<String> {
    tags.iter()
        .take(TAGS_MAX)
        .map(|tag| truncate(tag, TAG_MAX_BYTES))
        .collect()
}
fn validate_bytes(param: &str, value: &str, max: usize) -> Result<(), ToolError> {
    if value.len() > max {
        Err(invalid(param, format!("{param} exceeds {max} UTF-8 bytes")))
    } else {
        Ok(())
    }
}
fn invalid(param: &str, message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        message: message.into(),
        param: param.into(),
    }
}
fn unknown() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "unknown_tool".into(),
        message: "No visible Code Mode tool matched the requested target".into(),
    }
}
fn serialized_len(value: &impl Serialize) -> Result<usize, ToolError> {
    serde_json::to_vec(value)
        .map(|v| v.len())
        .map_err(|e| ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: e.to_string(),
        })
}
