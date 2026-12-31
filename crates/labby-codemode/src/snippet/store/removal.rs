//! Removing user snippets.

use super::*;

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
        // Whatever comes back into view, a built-in or a file with the other
        // extension, keeps the switch of its name.
        if find_snippet_file(&user_dir, name).is_none()
            && find_snippet_file(builtin_dir, name).is_none()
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
