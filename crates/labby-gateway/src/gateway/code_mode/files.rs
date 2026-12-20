//! MCP files extension for Code Mode: file arguments by artifact handle.
//!
//! Code Mode is a generic executor, which the draft (SEP-3635) leaves open,
//! so a script does not build a `FileInput`. Where a tool's input schema
//! marks a parameter with `x-mcp-file`, the script passes a handle, the id of
//! an artifact it owns, as `{ artifact: "<id>" }` or the bare id. The host
//! opens the artifact, checks it against the parameter's `accept` and
//! `maxSize`, puts the `FileInput` in its place, and, when the upstream asks
//! for an upload, sends the bytes itself as the files-extension client (see
//! `upstream::pool::checked_call_input`). A file the tool returns is saved as
//! a new artifact, and the run gets its handle.
//!
//! The run never sees the bytes, the targets, or Labby's credentials.

use labby_codemode::file_handles::{ArtifactFile, RunArtifacts};
use labby_runtime::error::ToolError;
use serde_json::{Map, Value, json};

/// The file side of one Code Mode tool call.
#[derive(Debug, Clone, Default)]
pub(crate) struct CodeModeFiles {
    /// `FileInput.id` and the artifact each names, in argument order.
    pub(crate) uploads: Vec<(String, ArtifactFile)>,
    /// Where downloads are saved, when this run may save them.
    pub(crate) artifacts: Option<RunArtifacts>,
}

impl CodeModeFiles {
    pub(crate) fn declares_upload(&self) -> bool {
        !self.uploads.is_empty()
    }

    pub(crate) fn declares_download(&self) -> bool {
        self.artifacts.as_ref().is_some_and(RunArtifacts::can_save)
    }

    /// The `io.modelcontextprotocol/files` settings this call declares.
    pub(crate) fn settings(&self) -> Option<Map<String, Value>> {
        let mut settings = Map::new();
        if self.declares_upload() {
            settings.insert("upload".into(), json!({}));
        }
        if self.declares_download() {
            settings.insert("download".into(), json!({}));
        }
        (!settings.is_empty()).then_some(settings)
    }

    pub(crate) fn upload_for(&self, file_id: &str) -> Option<&ArtifactFile> {
        self.uploads
            .iter()
            .find(|(id, _)| id == file_id)
            .map(|(_, file)| file)
    }
}

fn invalid(message: String, param: &str) -> ToolError {
    ToolError::InvalidParam {
        message,
        param: param.to_owned(),
    }
}

/// The artifact id a script passed for a file parameter, or `None` when the
/// value is not a handle (a `FileInput` the script built itself passes as is).
fn handle_id(value: &Value) -> Option<&str> {
    match value {
        Value::String(id) => Some(id.as_str()),
        Value::Object(object) if object.len() == 1 => object.get("artifact")?.as_str(),
        _ => None,
    }
}

/// Whether `mime_type` matches one `accept` entry: an exact type, `type/*`,
/// or `*/*`, compared without parameters and case-insensitively.
fn accepts(accept: &[Value], mime_type: &str) -> bool {
    let essence = mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let (kind, _) = essence.split_once('/').unwrap_or((essence.as_str(), ""));
    accept.iter().filter_map(Value::as_str).any(|pattern| {
        let pattern = pattern.trim().to_ascii_lowercase();
        pattern == "*/*"
            || pattern == essence
            || pattern
                .strip_suffix("/*")
                .is_some_and(|prefix| prefix == kind)
    })
}

/// Turn file handles in `params` into `FileInput`s, for the parameters the
/// tool's `input_schema` marks with `x-mcp-file` (top level, or the items of
/// a top-level array). Checks `accept` and `maxSize` before anything is sent.
///
/// # Errors
///
/// `invalid_param` for a handle the caller does not own, a file the
/// parameter does not accept, or a handle where no artifacts are available.
pub(crate) async fn prepare_file_arguments(
    mut params: Value,
    input_schema: &Map<String, Value>,
    artifacts: Option<&RunArtifacts>,
) -> Result<(Value, Option<CodeModeFiles>), ToolError> {
    let properties = input_schema.get("properties").and_then(Value::as_object);
    let mut files = CodeModeFiles {
        uploads: Vec::new(),
        artifacts: artifacts.cloned(),
    };
    let Some(arguments) = params.as_object_mut() else {
        return Ok((params, None));
    };
    let mut has_file_parameter = false;
    if let Some(properties) = properties {
        for (name, schema) in properties {
            let Some(value) = arguments.get_mut(name) else {
                continue;
            };
            if let Some(descriptor) = schema.get("x-mcp-file").and_then(Value::as_object) {
                has_file_parameter = true;
                replace_handle(name, value, descriptor, artifacts, &mut files).await?;
            } else if let (Some(descriptor), Some(items)) = (
                schema
                    .get("items")
                    .and_then(|items| items.get("x-mcp-file"))
                    .and_then(Value::as_object),
                value.as_array_mut(),
            ) {
                has_file_parameter = true;
                for item in items {
                    replace_handle(name, item, descriptor, artifacts, &mut files).await?;
                }
            }
        }
    }
    if !has_file_parameter && !files.declares_download() {
        return Ok((params, None));
    }
    Ok((params, Some(files)))
}

async fn replace_handle(
    param: &str,
    value: &mut Value,
    descriptor: &Map<String, Value>,
    artifacts: Option<&RunArtifacts>,
    files: &mut CodeModeFiles,
) -> Result<(), ToolError> {
    let Some(id) = handle_id(value) else {
        return Ok(());
    };
    let artifacts = artifacts.ok_or_else(|| {
        invalid(
            format!("`{param}` takes a file, but this run has no artifacts to send from"),
            param,
        )
    })?;
    let file = artifacts.open(id).await.map_err(|_| {
        invalid(
            format!("`{param}` names an artifact this run cannot open"),
            param,
        )
    })?;
    if let Some(max) = descriptor.get("maxSize").and_then(Value::as_u64)
        && file.size > max
    {
        return Err(invalid(
            format!(
                "`{param}` accepts files up to {max} bytes; the artifact is {} bytes",
                file.size
            ),
            param,
        ));
    }
    if let Some(accept) = descriptor.get("accept").and_then(Value::as_array)
        && !accepts(accept, &file.content_type)
    {
        return Err(invalid(
            format!("`{param}` does not accept `{}` files", file.content_type),
            param,
        ));
    }
    let file_id = format!("f{}", files.uploads.len() + 1);
    let mut input = json!({
        "id": file_id,
        "name": file.name,
        "mimeType": file.content_type,
        "size": file.size,
    });
    if file.size > 0 {
        input["digest"] = json!({"algorithm": "sha-256", "value": file.sha256});
    }
    *value = input;
    if file.size > 0 {
        files.uploads.push((file_id, file));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_ids_or_single_key_objects() {
        assert_eq!(handle_id(&json!("A:B")), Some("A:B"));
        assert_eq!(handle_id(&json!({"artifact": "A:B"})), Some("A:B"));
        assert_eq!(handle_id(&json!({"artifact": "A:B", "id": "x"})), None);
        assert_eq!(
            handle_id(&json!({"id": "f", "mimeType": "text/plain", "size": 1})),
            None
        );
        assert_eq!(handle_id(&json!(3)), None);
    }

    #[test]
    fn accept_patterns_follow_media_ranges() {
        let accept = [json!("text/plain"), json!("image/*")];
        assert!(accepts(&accept, "text/plain; charset=utf-8"));
        assert!(accepts(&accept, "IMAGE/PNG"));
        assert!(!accepts(&accept, "application/pdf"));
        assert!(accepts(&[json!("*/*")], "application/pdf"));
    }

    #[tokio::test]
    async fn a_handle_without_artifacts_fails_closed_and_plain_values_pass() {
        let schema = json!({"properties": {
            "file": {"type": "object", "x-mcp-file": {}},
            "note": {"type": "string"}
        }});
        let schema = schema.as_object().unwrap();
        let error = prepare_file_arguments(json!({"file": "A:B"}), schema, None)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param");

        let (params, files) = prepare_file_arguments(json!({"note": "A:B"}), schema, None)
            .await
            .unwrap();
        assert_eq!(params, json!({"note": "A:B"}));
        assert!(
            files.is_none(),
            "no file parameter in use, nothing declared"
        );
    }
}
