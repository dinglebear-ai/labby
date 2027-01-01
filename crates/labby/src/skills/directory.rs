//! Directory projection from already authorized, immutable skill manifests.

use super::facade::invalid_cursor;
use labby_runtime::error::ToolError;
use labby_runtime::skills::wire::SkillsListResult;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const PAGE_SIZE: usize = 128;
const MAX_CHILDREN: usize = 16_384;
const CURSOR_MESSAGE: &str = "skill directory cursor is invalid or stale";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectoryChild {
    pub uri: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DirectoryParams {
    pub uri: String,
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectoryPage {
    result_type: &'static str,
    pub resources: Vec<DirectoryChild>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    ttl_ms: u64,
    cache_scope: &'static str,
}

fn invalid(param: &str) -> ToolError {
    ToolError::InvalidParam {
        message: "unknown skill directory".into(),
        param: param.into(),
    }
}

pub(crate) fn directory_page(
    listing: &SkillsListResult,
    params: &DirectoryParams,
    visibility_key: &str,
) -> Result<DirectoryPage, ToolError> {
    labby_runtime::skills::parse_skill_uri(&params.uri).map_err(|_| invalid("uri"))?;
    let prefix = format!("{}/", params.uri);
    let mut children = BTreeMap::new();
    let mut digest = Sha256::new();
    digest.update(visibility_key.as_bytes());
    digest.update([0]);
    digest.update(params.uri.as_bytes());
    for skill in &listing.skills {
        digest.update(skill.uri.as_bytes());
        digest.update([0]);
        for resource in skill.resources.iter().flatten() {
            digest.update(resource.uri.as_bytes());
            digest.update([0]);
            digest.update(resource.digest.as_bytes());
            digest.update(resource.size.to_be_bytes());
        }
        // A connected server may leave out which files a skill has. Its
        // SKILL.md is known all the same.
        let files = match &skill.resources {
            Some(resources) => resources.iter().map(|file| file.uri.as_str()).collect(),
            None => vec![skill.uri.as_str()],
        };
        for file in files {
            if file == params.uri {
                return Err(invalid("uri"));
            }
            let Some(relative) = file.strip_prefix(&prefix) else {
                continue;
            };
            let (name, directory) = relative
                .split_once('/')
                .map_or((relative, false), |(name, _)| (name, true));
            let child = DirectoryChild {
                uri: format!("{prefix}{name}"),
                name: name.into(),
                mime_type: if directory {
                    Some("inode/directory".into())
                } else if name.ends_with(".md") {
                    Some("text/markdown".into())
                } else {
                    None
                },
            };
            if let Some(previous) = children.insert(child.uri.clone(), child.clone())
                && previous != child
            {
                return Err(invalid("uri"));
            }
            if children.len() > MAX_CHILDREN {
                return Err(ToolError::Sdk {
                    sdk_kind: "response_too_large".into(),
                    message: "skill directory exceeds the child count budget".into(),
                });
            }
        }
    }
    if children.is_empty() {
        return Err(invalid("uri"));
    }
    let digest = hex::encode(digest.finalize());
    let offset = match params.cursor.as_deref() {
        None => 0,
        Some(cursor) => {
            if cursor.len() > 128 {
                return Err(invalid_cursor(CURSOR_MESSAGE));
            }
            let offset = cursor
                .rsplit_once(':')
                .and_then(|(_, value)| value.parse::<usize>().ok())
                .filter(|&offset| cursor == format!("dir1:{digest}:{offset}"))
                .ok_or_else(|| invalid_cursor(CURSOR_MESSAGE))?;
            if offset == 0 || offset % PAGE_SIZE != 0 || offset >= children.len() {
                return Err(invalid_cursor(CURSOR_MESSAGE));
            }
            offset
        }
    };
    let end = (offset + PAGE_SIZE).min(children.len());
    let next_cursor = (end < children.len()).then(|| format!("dir1:{digest}:{end}"));
    Ok(DirectoryPage {
        result_type: "complete",
        resources: children
            .into_values()
            .skip(offset)
            .take(PAGE_SIZE)
            .collect(),
        next_cursor,
        ttl_ms: 0,
        cache_scope: "private",
    })
}

#[cfg(test)]
mod tests;
