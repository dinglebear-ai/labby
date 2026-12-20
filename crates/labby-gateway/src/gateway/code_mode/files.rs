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

use labby_codemode::file_handles::{ArtifactFile, RunArtifacts, file_descriptor};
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
    let root = Value::Object(input_schema.clone());
    let mut files = CodeModeFiles {
        uploads: Vec::new(),
        artifacts: artifacts.cloned(),
    };
    if !params.is_object() {
        return Ok((params, None));
    }
    // Every file argument gets its own id, empty ones included, so no two
    // arguments share one.
    let mut next_id = 0_usize;
    let mut locations = Vec::new();
    // Start at the root so a root `$ref` or composition is followed too, as
    // the TypeScript signatures do. The arguments object itself is never a
    // file.
    file_locations(&root, &root, &params, "", 0, &mut locations);
    locations.retain(|(pointer, _)| !pointer.is_empty());
    let has_file_parameter = !locations.is_empty();
    for (pointer, descriptor) in locations {
        let param = pointer
            .split('/')
            .nth(1)
            .unwrap_or_default()
            .replace("~1", "/")
            .replace("~0", "~");
        if let Some(value) = params.pointer_mut(&pointer) {
            replace_handle(
                &param,
                value,
                &descriptor,
                artifacts,
                &mut files,
                &mut next_id,
            )
            .await?;
        }
    }
    if !has_file_parameter && !files.declares_download() {
        return Ok((params, None));
    }
    Ok((params, Some(files)))
}

/// Deepest a file argument may sit inside the arguments.
const MAX_FILE_DEPTH: usize = 16;

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Follow local `$ref`s (bounded) to the schema they name.
fn resolve<'a>(mut schema: &'a Value, root: &'a Value) -> &'a Value {
    for _ in 0..8 {
        let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
            break;
        };
        let Some(target) = reference
            .strip_prefix('#')
            .and_then(|pointer| root.pointer(pointer))
        else {
            break;
        };
        schema = target;
    }
    schema
}

/// Where the arguments hold a file, at any depth the schema's `properties`
/// and `items` reach, as the TypeScript signatures render it.
fn file_locations(
    schema: &Value,
    root: &Value,
    value: &Value,
    pointer: &str,
    depth: usize,
    out: &mut Vec<(String, Map<String, Value>)>,
) {
    if depth > MAX_FILE_DEPTH {
        return;
    }
    if let Some(descriptor) = file_descriptor(schema, root) {
        // Each argument location is converted once, whichever branch of a
        // composed schema found it first.
        if !out.iter().any(|(seen, _)| seen == pointer) {
            out.push((pointer.to_owned(), descriptor.clone()));
        }
        return;
    }
    let schema = resolve(schema, root);
    // Composed schemas (`anyOf`, `oneOf`, `allOf`) apply to the same value,
    // as the TypeScript signatures render them.
    for keyword in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = schema.get(keyword).and_then(Value::as_array) {
            for branch in branches {
                // `allOf` always applies; an alternative applies only when the
                // value does not plainly rule it out, so a text variant's
                // string is never opened as an artifact.
                if keyword == "allOf" || branch_may_apply(branch, root, value) {
                    file_locations(branch, root, value, pointer, depth + 1, out);
                }
            }
        }
    }
    match value {
        Value::Object(object) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            // Keys the schema names follow their own schema; any other key
            // follows a schema-valued `additionalProperties`, as the
            // TypeScript signatures render a dictionary of files.
            let additional = schema
                .get("additionalProperties")
                .filter(|additional| additional.is_object());
            for (key, child) in object {
                let child_schema = properties
                    .and_then(|properties| properties.get(key))
                    .or(additional);
                if let Some(child_schema) = child_schema {
                    let child_pointer = format!("{pointer}/{}", escape_pointer(key));
                    file_locations(child_schema, root, child, &child_pointer, depth + 1, out);
                }
            }
        }
        Value::Array(items) => {
            // Tuples: `prefixItems` (or a legacy array-valued `items`) give
            // the leading positions their own schemas; an object-valued
            // `items` covers the rest, as the TypeScript signatures render it.
            let (positional, rest) = match schema.get("prefixItems").and_then(Value::as_array) {
                Some(prefix) => (Some(prefix), schema.get("items")),
                None => match schema.get("items") {
                    Some(Value::Array(prefix)) => (Some(prefix), schema.get("additionalItems")),
                    other => (None, other),
                },
            };
            let rest = rest.filter(|rest| rest.is_object());
            for (index, item) in items.iter().enumerate() {
                let item_schema = positional
                    .and_then(|positional| positional.get(index))
                    .or(rest);
                if let Some(item_schema) = item_schema {
                    let child_pointer = format!("{pointer}/{index}");
                    file_locations(item_schema, root, item, &child_pointer, depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

/// Whether an `anyOf`/`oneOf` alternative can describe `value`: its
/// discriminating `const`/`enum` properties match, and a non-file branch's
/// `type` admits the value. A file branch takes a handle of any shape.
fn branch_may_apply(branch: &Value, root: &Value, value: &Value) -> bool {
    if file_descriptor(branch, root).is_some() {
        return true;
    }
    let branch = resolve(branch, root);
    if let Some(types) = branch.get("type") {
        let admits = |name: &str| match name {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "number" => value.is_number(),
            "integer" => value.is_i64() || value.is_u64(),
            "boolean" => value.is_boolean(),
            "null" => value.is_null(),
            _ => true,
        };
        let admitted = match types {
            Value::String(name) => admits(name),
            Value::Array(names) => names.iter().filter_map(Value::as_str).any(admits),
            _ => true,
        };
        if !admitted {
            return false;
        }
    }
    let (Some(object), Some(properties)) = (
        value.as_object(),
        branch.get("properties").and_then(Value::as_object),
    ) else {
        return true;
    };
    properties.iter().all(|(key, property)| {
        let property = resolve(property, root);
        let Some(given) = object.get(key) else {
            return true;
        };
        if let Some(expected) = property.get("const") {
            return given == expected;
        }
        if let Some(allowed) = property.get("enum").and_then(Value::as_array) {
            return allowed.contains(given);
        }
        true
    })
}

async fn replace_handle(
    param: &str,
    value: &mut Value,
    descriptor: &Map<String, Value>,
    artifacts: Option<&RunArtifacts>,
    files: &mut CodeModeFiles,
    next_id: &mut usize,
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
    *next_id += 1;
    let file_id = format!("f{next_id}");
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

    #[tokio::test]
    async fn every_file_argument_gets_its_own_id_and_refs_are_followed() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let empty = artifacts
            .save(Some("empty.txt"), "text/plain", b"")
            .await
            .unwrap();
        let full = artifacts
            .save(Some("full.txt"), "text/plain", b"abc")
            .await
            .unwrap();
        let schema = json!({
            "properties": {
                "a": {"$ref": "#/$defs/file"},
                "b": {"$ref": "#/$defs/file"},
                "c": {"type": "array", "items": {"$ref": "#/$defs/file"}}
            },
            "$defs": {"file": {"type": "object", "x-mcp-file": {}}}
        });
        let (params, files) = prepare_file_arguments(
            json!({
                "a": empty.artifact_id.clone().unwrap(),
                "b": {"artifact": full.artifact_id.clone().unwrap()},
                "c": [empty.artifact_id.unwrap(), full.artifact_id.unwrap()]
            }),
            schema.as_object().unwrap(),
            Some(&artifacts),
        )
        .await
        .unwrap();
        let ids = [
            &params["a"]["id"],
            &params["b"]["id"],
            &params["c"][0]["id"],
            &params["c"][1]["id"],
        ];
        let unique: std::collections::HashSet<_> =
            ids.iter().map(|id| id.as_str().unwrap()).collect();
        assert_eq!(unique.len(), 4, "ids must not repeat: {params}");
        let files = files.expect("files declared");
        assert_eq!(files.uploads.len(), 2, "only non-empty files are uploaded");
        assert_eq!(params["a"]["size"], 0);
    }

    #[tokio::test]
    async fn nested_file_arguments_are_converted_too() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("a.txt"), "text/plain", b"abc")
            .await
            .unwrap();
        let id = saved.artifact_id.unwrap();
        let schema = json!({
            "properties": {
                "job": {"type": "object", "properties": {
                    "input": {"$ref": "#/$defs/file"},
                    "extras": {"type": "array", "items": {"type": "object", "properties": {
                        "attachment": {"$ref": "#/$defs/file"}
                    }}}
                }}
            },
            "$defs": {"file": {"type": "object", "x-mcp-file": {}}}
        });
        let (params, files) = prepare_file_arguments(
            json!({"job": {"input": id.clone(), "extras": [{"attachment": {"artifact": id}}]}}),
            schema.as_object().unwrap(),
            Some(&artifacts),
        )
        .await
        .unwrap();
        assert_eq!(params["job"]["input"]["mimeType"], "text/plain");
        assert_eq!(params["job"]["extras"][0]["attachment"]["size"], 3);
        assert_eq!(files.expect("declared").uploads.len(), 2);
    }

    #[tokio::test]
    async fn file_arguments_inside_composed_schemas_are_converted_once() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("a.txt"), "text/plain", b"abc")
            .await
            .unwrap();
        let schema = json!({
            "properties": {
                "maybe": {"anyOf": [{"$ref": "#/$defs/file"}, {"type": "null"}]},
                "both": {"allOf": [{"$ref": "#/$defs/file"}, {"$ref": "#/$defs/file"}]}
            },
            "$defs": {"file": {"type": "object", "x-mcp-file": {}}}
        });
        let id = saved.artifact_id.unwrap();
        let (params, files) = prepare_file_arguments(
            json!({"maybe": {"artifact": id.clone()}, "both": id}),
            schema.as_object().unwrap(),
            Some(&artifacts),
        )
        .await
        .unwrap();
        assert_eq!(params["maybe"]["size"], 3);
        assert_eq!(params["both"]["size"], 3);
        assert_eq!(
            files.expect("declared").uploads.len(),
            2,
            "once per location"
        );

        let (params, _) = prepare_file_arguments(
            json!({"maybe": null}),
            schema.as_object().unwrap(),
            Some(&artifacts),
        )
        .await
        .unwrap();
        assert_eq!(params["maybe"], Value::Null);
    }

    #[tokio::test]
    async fn file_arguments_behind_a_root_ref_or_all_of_are_converted() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("a.txt"), "text/plain", b"abc")
            .await
            .unwrap();
        let id = saved.artifact_id.unwrap();
        for schema in [
            json!({"$ref": "#/$defs/input", "$defs": {
                "input": {"type": "object", "properties": {"doc": {"$ref": "#/$defs/file"}}},
                "file": {"type": "object", "x-mcp-file": {}}}}),
            json!({"allOf": [{"type": "object", "properties": {"doc": {"$ref": "#/$defs/file"}}}],
                "$defs": {"file": {"type": "object", "x-mcp-file": {}}}}),
        ] {
            let (params, files) = prepare_file_arguments(
                json!({"doc": id.clone()}),
                schema.as_object().unwrap(),
                Some(&artifacts),
            )
            .await
            .unwrap();
            assert_eq!(params["doc"]["size"], 3, "{schema}");
            assert_eq!(files.expect("declared").uploads.len(), 1);
        }
    }

    #[tokio::test]
    async fn a_dictionary_of_files_is_converted() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("a.txt"), "text/plain", b"abc")
            .await
            .unwrap();
        let id = saved.artifact_id.unwrap();
        let schema = json!({"properties": {"attachments": {
            "type": "object",
            "properties": {"note": {"type": "string"}},
            "additionalProperties": {"type": "object", "x-mcp-file": {}}
        }}});
        let (params, files) = prepare_file_arguments(
            json!({"attachments": {"note": "hi", "a": id.clone(), "b": id}}),
            schema.as_object().unwrap(),
            Some(&artifacts),
        )
        .await
        .unwrap();
        assert_eq!(params["attachments"]["note"], "hi");
        assert_eq!(params["attachments"]["a"]["size"], 3);
        assert_eq!(params["attachments"]["b"]["size"], 3);
        assert_eq!(files.expect("declared").uploads.len(), 2);
    }

    #[tokio::test]
    async fn file_handles_in_tuple_positions_are_converted() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("a.txt"), "text/plain", b"abc")
            .await
            .unwrap();
        let id = saved.artifact_id.unwrap();
        let file = json!({"type": "object", "x-mcp-file": {}});
        for pair in [
            json!({"type": "array", "prefixItems": [{"type": "string"}, file.clone()], "items": file.clone()}),
            json!({"type": "array", "items": [{"type": "string"}, file.clone()], "additionalItems": file.clone()}),
        ] {
            let schema = json!({"properties": {"pair": pair}});
            let (params, files) = prepare_file_arguments(
                json!({"pair": ["label", id.clone(), id.clone()]}),
                schema.as_object().unwrap(),
                Some(&artifacts),
            )
            .await
            .unwrap();
            assert_eq!(params["pair"][0], "label");
            assert_eq!(params["pair"][1]["size"], 3, "{schema}");
            assert_eq!(params["pair"][2]["size"], 3, "{schema}");
            assert_eq!(files.expect("declared").uploads.len(), 2);
        }
    }

    #[tokio::test]
    async fn only_the_alternative_that_matches_the_value_is_converted() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            labby_codemode::CodeModeCaller::TrustedLocal,
            labby_codemode::ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("a.txt"), "text/plain", b"abc")
            .await
            .unwrap();
        let id = saved.artifact_id.unwrap();
        let schema = json!({"properties": {"part": {"oneOf": [
            {"type": "object", "properties": {"kind": {"const": "text"}, "value": {"type": "string"}}},
            {"type": "object", "properties": {"kind": {"const": "file"},
                "value": {"type": "object", "x-mcp-file": {}}}}
        ]}}});
        let (params, files) = prepare_file_arguments(
            json!({"part": {"kind": "text", "value": "hello"}}),
            schema.as_object().unwrap(),
            Some(&artifacts),
        )
        .await
        .unwrap();
        assert_eq!(params["part"]["value"], "hello");
        assert!(files.is_none_or(|files| files.uploads.is_empty()));
        let (params, _) = prepare_file_arguments(
            json!({"part": {"kind": "file", "value": id}}),
            schema.as_object().unwrap(),
            Some(&artifacts),
        )
        .await
        .unwrap();
        assert_eq!(params["part"]["value"]["size"], 3);
    }
}
