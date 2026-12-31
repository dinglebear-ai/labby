use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

mod cache;
mod types;
pub use types::*;
mod inputs;
mod listing;
pub use listing::{list_snippets, list_snippets_with_diagnostics};
mod validation;
pub use inputs::merge_snippet_input;
use inputs::parse_inputs_block;
pub use validation::{frontmatter, validate_snippet_body, validate_snippet_code};
use validation::{
    has_frontmatter, render_user_snippet_body, snippet_metadata_fields,
    validate_snippet_source_structure,
};
mod publication;
mod switches;
pub use switches::{resolve_snippet_for_agent, set_snippet_access};
#[cfg(test)]
mod publication_tests;
#[cfg(test)]
mod reliability_tests;
#[cfg(test)]
mod switches_tests;

use serde_json::{Map, Value};

use super::tool_declarations::{self, SnippetToolDeclarations};
use crate::error::ToolError;

#[cfg(test)]
mod tool_declaration_tests;

const SNIPPET_EXTENSIONS: &[&str] = &["md", "js"];

/// Hard storage ceiling for a snippet's *executable* code — the extracted
/// ```js block, or the whole file for bare `.js` snippets. Keep this aligned
/// with Code Mode's hard source ceiling instead of a smaller snippet-only
/// legacy cap. Hosts may still configure a lower `code_mode.max_source_bytes`,
/// which is enforced when the snippet executes.
const MAX_SNIPPET_CODE_BYTES: usize = crate::config::MAX_SOURCE_BYTES;

/// Upper bound on the whole snippet markdown file (frontmatter + prose + fenced
/// code). Snippets often front-load substantial agent context in prose that
/// never executes, so give that context a full extra Code Mode source budget
/// while still rejecting pathological files before parsing.
const MAX_SNIPPET_FILE_BYTES: usize = 2 * crate::config::MAX_SOURCE_BYTES;

/// Apply the same source ceiling to saved-snippet invocations on live and
/// fixture surfaces. Parameters count because they become part of the source.
pub fn wrap_snippet_with_input_bounded(
    code: &str,
    input: &Value,
    max_source_bytes: usize,
) -> Result<String, ToolError> {
    let input = serde_json::to_string(input).map_err(|e| ToolError::InvalidParam {
        message: format!("snippet params must be JSON-serializable: {e}"),
        param: "params".to_string(),
    })?;
    // JSON object literals give __proto__ special prototype-setting semantics.
    // Parse quoted JSON instead so every caller key remains ordinary data.
    let input = serde_json::to_string(&input).map_err(|e| ToolError::InvalidParam {
        message: format!("snippet params must be JSON-serializable: {e}"),
        param: "params".to_string(),
    })?;
    let wrapped = format!(
        "async () => {{\n  const __labSnippetInput = JSON.parse({input});\n  return await (\n{code}\n)(__labSnippetInput);\n}}"
    );
    if wrapped.len() > max_source_bytes {
        return Err(ToolError::InvalidParam {
            message: format!(
                "saved snippet invocation exceeds Code Mode source limit {max_source_bytes} bytes after serializing params ({} bytes)",
                wrapped.len()
            ),
            param: "params".to_string(),
        });
    }
    Ok(wrapped)
}

/// Return the per-user snippet directory under the Labby home.
#[must_use]
pub fn user_snippet_dir(lab_home: &Path) -> PathBuf {
    lab_home.join("snippets")
}

const BUILTIN_DIRECTORY: &str = "labby-builtin-snippets:";
const BUILTIN_FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/snippet_assets.rs"));

/// Return the logical directory of snippets embedded in the binary.
#[must_use]
pub fn builtin_snippet_dir() -> PathBuf {
    PathBuf::from(BUILTIN_DIRECTORY)
}

/// Read a shipped snippet or fixture by its logical path.
#[must_use]
pub fn builtin_snippet_asset(path: &Path) -> Option<&'static [u8]> {
    if path.parent()? != Path::new(BUILTIN_DIRECTORY) {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let index = BUILTIN_FILES
        .binary_search_by_key(&name, |(entry, _)| entry)
        .ok()?;
    Some(BUILTIN_FILES[index].1)
}

/// Validate a stable lowercase snippet identifier.
pub fn validate_snippet_name(name: &str) -> Result<(), ToolError> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return invalid_name(name);
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return invalid_name(name);
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return invalid_name(name);
    }
    Ok(())
}

fn invalid_name(name: &str) -> Result<(), ToolError> {
    Err(ToolError::InvalidParam {
        message: format!(
            "invalid snippet name `{name}`; use lowercase letters, digits, hyphens, and underscores"
        ),
        param: "name".to_string(),
    })
}

/// Extract the first fenced JavaScript block from a Markdown snippet.
pub fn extract_javascript_block(source: &str) -> Result<String, ToolError> {
    let mut in_fence = false;
    let mut wanted = false;
    let mut body = Vec::new();

    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(info) = trimmed.strip_prefix("```") {
            if in_fence {
                if wanted {
                    return Ok(body.join("\n").trim().to_string());
                }
                in_fence = false;
                wanted = false;
                body.clear();
                continue;
            }

            let language = info.split_whitespace().next().unwrap_or_default();
            in_fence = true;
            wanted = matches!(language, "js" | "javascript");
            body.clear();
            continue;
        }

        if in_fence && wanted {
            body.push(line);
        }
    }

    Err(ToolError::InvalidParam {
        message: "snippet markdown must contain a fenced ```js or ```javascript block".to_string(),
        param: "body".to_string(),
    })
}

/// Resolve and validate the executable JavaScript source for a snippet.
pub fn code_for_snippet(snippet: &ResolvedSnippet) -> Result<String, ToolError> {
    code_for_snippet_by(snippet, crate::snippet_check::start_deadline())
}

/// [`code_for_snippet`], waiting until `start_deadline` for its turn to be checked.
fn code_for_snippet_by(
    snippet: &ResolvedSnippet,
    start_deadline: Instant,
) -> Result<String, ToolError> {
    let code = if has_frontmatter(&snippet.body) {
        extract_javascript_block(&snippet.body)?
    } else if snippet
        .path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext == "js")
    {
        snippet.body.clone()
    } else if snippet.body.contains("```") {
        extract_javascript_block(&snippet.body)?
    } else {
        snippet.body.trim().to_string()
    };
    let code = normalize_snippet_code(&code).to_string();
    validation::validate_snippet_code_by(&code, start_deadline)?;
    Ok(code)
}

/// [`code_for_snippet`] for async callers. Its check can block for seconds.
pub async fn load_code_for_snippet(
    snippet: ResolvedSnippet,
) -> Result<(ResolvedSnippet, String), ToolError> {
    tokio::task::spawn_blocking(move || {
        let code = code_for_snippet(&snippet)?;
        Ok((snippet, code))
    })
    .await
    .map_err(|error| ToolError::internal_message(format!("snippet check failed: {error}")))?
}

fn normalize_snippet_code(code: &str) -> &str {
    let code = code.trim();
    code.strip_suffix(';').map_or(code, str::trim_end)
}

/// Validate and atomically create or replace a user Markdown snippet.
pub fn create_user_snippet(
    lab_home: &Path,
    name: &str,
    body: &str,
    description: Option<&str>,
    force: bool,
) -> Result<SnippetInfo, ToolError> {
    create_user_snippet_checked(lab_home, name, body, description, force, None)
}

/// Create or replace a snippet, optionally requiring the previous source digest.
/// The digest is checked under the same cross-process lock as publication.
pub fn create_user_snippet_checked(
    lab_home: &Path,
    name: &str,
    body: &str,
    description: Option<&str>,
    force: bool,
    expected_digest: Option<&str>,
) -> Result<SnippetInfo, ToolError> {
    validate_snippet_name(name)?;
    validate_snippet_body(name, body)?;
    let dir = user_snippet_dir(lab_home);
    fs::create_dir_all(&dir).map_err(|e| io_error("create snippets directory", &dir, e))?;
    let body = render_user_snippet_body(name, body, description)?;
    let path = publication::publish(&dir, name, &body, force, expected_digest)?;
    let (description, tags, inputs, tools) = snippet_metadata_fields(frontmatter(&body)?);
    // A replaced snippet keeps its switch.
    let agent_access = switches::switched_off(lab_home).is_ok_and(|off| !off.contains(name));
    Ok(SnippetInfo {
        agent_access,
        content_digest: Some(cache::digest(&body)),
        tools,
        name: name.to_string(),
        description,
        tags,
        inputs,
        source: SnippetSource::User,
        path,
        shadowed: false,
    })
}

/// Refuse a user snippet name that matches a built-in unless the caller asked
/// to shadow it, so a user file can never silently resolve in place of a
/// trusted built-in. Returns whether the name shadows a built-in.
fn check_builtin_shadowing(
    builtin_dir: &Path,
    name: &str,
    shadow_builtin: bool,
) -> Result<bool, ToolError> {
    let shadows_builtin = find_snippet_file(builtin_dir, name).is_some();
    if shadows_builtin && !shadow_builtin {
        return Err(ToolError::Sdk {
            sdk_kind: "confirmation_required".to_string(),
            message: format!(
                "snippet `{name}` matches a built-in snippet; pass shadow_builtin:true to create a user override"
            ),
        });
    }
    Ok(shadows_builtin)
}

/// [`create_user_snippet_checked`] that also enforces the built-in shadowing
/// policy, for caller-facing create surfaces.
#[allow(clippy::too_many_arguments)]
pub fn create_user_snippet_guarded(
    lab_home: &Path,
    builtin_dir: &Path,
    name: &str,
    body: &str,
    description: Option<&str>,
    force: bool,
    expected_digest: Option<&str>,
    shadow_builtin: bool,
) -> Result<SnippetInfo, ToolError> {
    validate_snippet_name(name)?;
    let shadows_builtin = check_builtin_shadowing(builtin_dir, name, shadow_builtin)?;
    let info =
        create_user_snippet_checked(lab_home, name, body, description, force, expected_digest)?;
    Ok(SnippetInfo {
        shadowed: shadows_builtin,
        ..info
    })
}

/// Create a user snippet from promoted execution source, enforcing built-in shadowing policy.
pub fn create_promoted_user_snippet(
    lab_home: &Path,
    builtin_dir: &Path,
    name: &str,
    code: &str,
    description: Option<&str>,
    force: bool,
    shadow_builtin: bool,
) -> Result<SnippetInfo, ToolError> {
    validate_snippet_name(name)?;
    validate_snippet_code(code)?;
    let shadows_builtin = check_builtin_shadowing(builtin_dir, name, shadow_builtin)?;
    let info = create_user_snippet(lab_home, name, code, description, force)?;
    Ok(SnippetInfo {
        shadowed: shadows_builtin,
        ..info
    })
}

/// Resolve a snippet by name, preferring a user override over the built-in copy.
pub fn resolve_snippet(
    lab_home: &Path,
    builtin_dir: &Path,
    name: &str,
) -> Result<ResolvedSnippet, ToolError> {
    validate_snippet_name(name)?;
    let user_dir = user_snippet_dir(lab_home);
    if let Some(path) = find_snippet_file(&user_dir, name) {
        return read_resolved(name, SnippetSource::User, path);
    }
    if let Some(path) = find_snippet_file(builtin_dir, name) {
        return read_resolved(name, SnippetSource::Builtin, path);
    }
    tracing::debug!(
        snippet = %name,
        user_dir = %user_dir.display(),
        builtin_dir = %builtin_dir.display(),
        "saved snippet was not found in configured authorities"
    );
    Err(not_found(name))
}

fn not_found(name: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "not_found".to_string(),
        message: format!("snippet `{name}` not found"),
    }
}

/// Remove a user snippet while refusing deletion of built-in snippets.
pub fn remove_user_snippet(
    lab_home: &Path,
    builtin_dir: &Path,
    name: &str,
) -> Result<SnippetRemoveResult, ToolError> {
    validate_snippet_name(name)?;
    let user_dir = user_snippet_dir(lab_home);
    let _lock = if user_dir.exists() {
        Some(publication::lock(&user_dir)?)
    } else {
        None
    };
    if let Some(path) = find_snippet_file(&user_dir, name) {
        fs::remove_file(&path).map_err(|e| io_error("remove snippet", &path, e))?;
        // A built-in that comes back into view keeps the switch of its name.
        if find_snippet_file(builtin_dir, name).is_none()
            && let Err(error) = switches::forget(lab_home, name)
        {
            tracing::warn!(snippet = %name, error = %error, "could not forget the switch of a removed snippet");
        }
        return Ok(SnippetRemoveResult {
            name: name.to_string(),
            removed: true,
        });
    }
    if find_snippet_file(builtin_dir, name).is_some() {
        return Err(ToolError::InvalidParam {
            message: format!("snippet `{name}` is built in; only user snippets can be removed"),
            param: "name".to_string(),
        });
    }
    Err(ToolError::Sdk {
        sdk_kind: "not_found".to_string(),
        message: format!("user snippet `{name}` not found"),
    })
}

fn find_snippet_file(dir: &Path, name: &str) -> Option<PathBuf> {
    SNIPPET_EXTENSIONS
        .iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .find(|path| {
            if dir == Path::new(BUILTIN_DIRECTORY) {
                builtin_snippet_asset(path).is_some()
            } else {
                path.is_file()
            }
        })
}

fn has_snippet_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| SNIPPET_EXTENSIONS.contains(&ext))
}

fn read_snippet_body(path: &Path) -> Result<String, ToolError> {
    let mut bytes = Vec::new();
    if path.parent() == Some(Path::new(BUILTIN_DIRECTORY)) {
        bytes.extend_from_slice(
            builtin_snippet_asset(path)
                .ok_or_else(|| ToolError::internal_message("built-in snippet asset is missing"))?,
        );
    } else {
        fs::File::open(path)
            .map_err(|e| io_error("open snippet", path, e))?
            .take((MAX_SNIPPET_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| io_error("read snippet", path, e))?;
    }
    if bytes.len() > MAX_SNIPPET_FILE_BYTES {
        return Err(ToolError::InvalidParam {
            message: format!("snippet file exceeds {MAX_SNIPPET_FILE_BYTES} bytes"),
            param: "body".to_string(),
        });
    }
    String::from_utf8(bytes).map_err(|_| ToolError::InvalidParam {
        message: "snippet file must contain valid UTF-8".to_string(),
        param: "body".to_string(),
    })
}

fn read_resolved(
    name: &str,
    source: SnippetSource,
    path: PathBuf,
) -> Result<ResolvedSnippet, ToolError> {
    let body = read_snippet_body(&path)?;
    let format = if path.extension().and_then(|extension| extension.to_str()) == Some("js") {
        SnippetSourceFormat::JavaScript
    } else {
        SnippetSourceFormat::Markdown
    };
    resolved_from_body(name, source, path, body, format)
}

/// Resolve inline source without reading or publishing any file. Resolution
/// checks metadata and byte limits; `code_for_snippet` performs the single
/// authoritative JavaScript parse before execution, just as for saved files.
pub fn resolve_inline_snippet(
    name: &str,
    body: &str,
    format: SnippetSourceFormat,
) -> Result<ResolvedSnippet, ToolError> {
    validate_snippet_name(name)?;
    let extension = match format {
        SnippetSourceFormat::Markdown => "md",
        SnippetSourceFormat::JavaScript => "js",
    };
    resolved_from_body(
        name,
        SnippetSource::User,
        PathBuf::from(format!("{name}.{extension}")),
        body.to_owned(),
        format,
    )
}

fn resolved_from_body(
    name: &str,
    source: SnippetSource,
    path: PathBuf,
    body: String,
    format: SnippetSourceFormat,
) -> Result<ResolvedSnippet, ToolError> {
    // Resolution is a host-side lookup, not a second execution validator. Keep
    // the file/frontmatter/size contract here, then let code_for_snippet() do
    // the single authoritative QuickJS parse immediately before execution (or an
    // explicit existing-snippet validation). This avoids compiling the same
    // saved program twice per invocation.
    let metadata = validate_snippet_source_structure(name, &body, format)?;
    let (description, tags, inputs, tools) = snippet_metadata_fields(metadata);
    Ok(ResolvedSnippet {
        content_digest: Some(cache::digest(&body)),
        tools,
        name: name.to_string(),
        description,
        tags,
        inputs,
        source,
        path,
        body,
    })
}

fn io_error(action: &str, path: &Path, error: std::io::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("{action} `{}` failed: {error}", path.display()),
    }
}

#[cfg(test)]
mod tests;
