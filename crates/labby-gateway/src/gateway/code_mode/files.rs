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

use labby_codemode::file_handles::{ArtifactFile, RunArtifacts, file_descriptor, is_artifact_id};
use labby_runtime::error::ToolError;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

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
/// tool's `input_schema` marks with `x-mcp-file`, at any depth
/// [`file_locations`] reaches. Checks `accept` and `maxSize` before anything is sent.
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
    // Start at the root so a root `$ref` or composition is followed too, as
    // the TypeScript signatures do. The arguments object itself is never a
    // file.
    let mut search = FileSearch::new(&root);
    if search.may_hold_file(&root) {
        file_locations(&mut search, &root, &params, "", 0);
        if search.budget == 0 {
            // An incomplete search could leave a handle unconverted; say so
            // rather than send the call on half prepared.
            return Err(invalid(
                format!(
                    "these arguments are too large to search for file arguments (more than \
                     {MAX_FILE_VISITS} values); pass fewer values or call the tool without \
                     artifact handles"
                ),
                "arguments",
            ));
        }
    }
    let mut locations = search.found;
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

/// Most schema/value pairs one call's file search visits, whatever the
/// schema's shape, so a compact schema cannot stall the worker.
const MAX_FILE_VISITS: usize = 4_096;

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

/// Whether any part of `schema` (following local `$ref`s) is marked
/// `x-mcp-file`, so values under a schema that cannot hold one are skipped.
fn may_hold_file(schema: &Value, root: &Value) -> bool {
    fn walk<'a>(
        node: &'a Value,
        root: &'a Value,
        seen: &mut Vec<&'a str>,
        steps: &mut usize,
    ) -> bool {
        if *steps == 0 {
            // Too large to tell: assume it may hold one.
            return true;
        }
        *steps -= 1;
        match node {
            Value::Object(object) => {
                if object.contains_key("x-mcp-file") {
                    return true;
                }
                if let Some(reference) = object.get("$ref").and_then(Value::as_str)
                    && !seen.contains(&reference)
                {
                    seen.push(reference);
                    if let Some(target) = reference
                        .strip_prefix('#')
                        .and_then(|pointer| root.pointer(pointer))
                        && walk(target, root, seen, steps)
                    {
                        return true;
                    }
                }
                // `$defs` and `definitions` are not skipped: here they may as
                // well be the names of two parameters.
                object.values().any(|child| walk(child, root, seen, steps))
            }
            Value::Array(items) => items.iter().any(|item| walk(item, root, seen, steps)),
            _ => false,
        }
    }
    let mut steps = MAX_FILE_VISITS;
    walk(schema, root, &mut Vec::new(), &mut steps)
}

/// One search of a call's arguments for the places that hold a file.
struct FileSearch<'a> {
    root: &'a Value,
    /// Each place's JSON pointer and its `x-mcp-file` descriptor.
    found: Vec<(String, Map<String, Value>)>,
    /// One shared budget bounds the whole search: `$ref`s reused across
    /// composition branches would otherwise expand along every path.
    budget: usize,
    /// Whether a schema may hold a file, by its address in `root`. Decided once
    /// per schema, not once per value that uses it.
    decided: HashMap<usize, bool>,
    #[cfg(test)]
    walks: usize,
}

impl<'a> FileSearch<'a> {
    fn new(root: &'a Value) -> Self {
        Self {
            root,
            found: Vec::new(),
            budget: MAX_FILE_VISITS,
            decided: HashMap::new(),
            #[cfg(test)]
            walks: 0,
        }
    }

    fn may_hold_file(&mut self, schema: &'a Value) -> bool {
        let address = std::ptr::from_ref(schema).addr();
        if let Some(decided) = self.decided.get(&address) {
            return *decided;
        }
        #[cfg(test)]
        {
            self.walks += 1;
        }
        let decided = may_hold_file(schema, self.root);
        self.decided.insert(address, decided);
        decided
    }
}

/// Where the arguments hold a file, at any depth the schema's `properties`
/// and `items` reach, as the TypeScript signatures render it.
fn file_locations<'a>(
    search: &mut FileSearch<'a>,
    schema: &'a Value,
    value: &Value,
    pointer: &str,
    depth: usize,
) {
    if depth > MAX_FILE_DEPTH || search.budget == 0 {
        return;
    }
    search.budget -= 1;
    if let Some(descriptor) = file_descriptor(schema, search.root) {
        // Each argument location is converted once, whichever branch of a
        // composed schema found it first.
        if !search.found.iter().any(|(seen, _)| seen == pointer) {
            search.found.push((pointer.to_owned(), descriptor.clone()));
        }
        return;
    }
    let schema = resolve(schema, search.root);
    // Composed schemas (`anyOf`, `oneOf`, `allOf`) apply to the same value,
    // as the TypeScript signatures render them.
    for keyword in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = schema.get(keyword).and_then(Value::as_array) {
            // Plain text belongs to an alternative that takes text, if there is
            // one; only an artifact id names a file.
            let plain_text = keyword != "allOf"
                && value.as_str().is_some_and(|text| !is_artifact_id(text))
                && branches.iter().any(|branch| {
                    file_descriptor(branch, search.root).is_none()
                        && branch_may_apply(branch, search.root, value)
                });
            for branch in branches {
                if plain_text && file_descriptor(branch, search.root).is_some() {
                    continue;
                }
                // `allOf` always applies; an alternative applies only when the
                // value does not plainly rule it out, so a text variant's
                // string is never opened as an artifact.
                if keyword == "allOf" || branch_may_apply(branch, search.root, value) {
                    file_locations(search, branch, value, pointer, depth + 1);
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
                .filter(|additional| additional.is_object() && search.may_hold_file(additional));
            for (key, child) in object {
                let child_schema = match properties.and_then(|properties| properties.get(key)) {
                    Some(named) => Some(named).filter(|named| search.may_hold_file(named)),
                    None => additional,
                };
                if let Some(child_schema) = child_schema {
                    let child_pointer = format!("{pointer}/{}", escape_pointer(key));
                    file_locations(search, child_schema, child, &child_pointer, depth + 1);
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
            let rest = rest.filter(|rest| rest.is_object() && search.may_hold_file(rest));
            for (index, item) in items.iter().enumerate() {
                let item_schema = match positional.and_then(|positional| positional.get(index)) {
                    Some(position) => {
                        Some(position).filter(|position| search.may_hold_file(position))
                    }
                    None => rest,
                };
                if let Some(item_schema) = item_schema {
                    let child_pointer = format!("{pointer}/{index}");
                    file_locations(search, item_schema, item, &child_pointer, depth + 1);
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
#[path = "files_tests.rs"]
mod tests;
