//! MCP files extension for Code Mode: file arguments by handle.
//!
//! Code Mode is a generic executor, which the draft (SEP-3635) leaves open,
//! so a script does not build a `FileInput`. Where a tool's input schema
//! marks a parameter with `x-mcp-file`, the script passes a handle: the id of
//! an artifact it owns, as `{ artifact: "<id>" }` or the bare id, or the id of
//! a File Stash file it may read, as `{ stash: "<id>" }`. The host opens the
//! file, checks it against the parameter's `accept` and `maxSize`, puts the
//! `FileInput` in its place, and, when the upstream asks for an upload, sends
//! the bytes itself as the files-extension client (see
//! `upstream::pool::checked_call_input`). A file the tool returns is saved as
//! a new artifact, and the run gets its handle.
//!
//! Many tools take a file as a plain string instead (a base64 attachment, a
//! text body). There the script adds `as: "base64"` or `as: "text"` to the
//! handle, and the host puts the file's contents in its place as a string
//! (see [`inline_file_arguments`]).
//!
//! Either way the run never sees the bytes, the targets, or Labby's
//! credentials.

use labby_codemode::file_handles::{ArtifactFile, RunArtifacts, file_descriptor, is_artifact_id};
use labby_codemode::{CodeModeSurface, ToolScope};
use labby_runtime::error::ToolError;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use super::native::StashHandover;
use crate::gateway::manager::GatewayManager;

/// The file side of one Code Mode tool call.
#[derive(Debug, Clone, Default)]
pub(crate) struct CodeModeFiles {
    /// `FileInput.id` and the file each names, in argument order. A Stash
    /// file is listed like an artifact, with its temporary copy as the path.
    pub(crate) uploads: Vec<(String, ArtifactFile)>,
    /// The temporary copies of the Stash files in `uploads`. They are removed
    /// when the call's files are dropped.
    pub(crate) spools: Vec<Arc<tempfile::TempPath>>,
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

/// Why a Stash file was not opened.
#[derive(Debug)]
pub(crate) enum StashRefusal {
    /// This run may not use the Stash at all. The error says so as is: it
    /// depends on the run, not on any file.
    Run(ToolError),
    /// This file could not be opened. Whatever the reason, the script is told
    /// the same thing, so a handle never tells whether a file exists.
    File(ToolError),
}

/// Opens File Stash files for one tool call, as the run's caller.
pub(crate) trait StashOpener: Send + Sync {
    fn open<'a>(
        &'a self,
        file_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<StashHandover, StashRefusal>> + Send + 'a>>;
}

/// The File Stash as one Code Mode run reaches it: through Labby's own
/// `stash` service, and only where the run could call that service.
pub(crate) struct RunStash<'a> {
    pub(crate) manager: &'a GatewayManager,
    pub(crate) surface: CodeModeSurface,
    pub(crate) scope: &'a ToolScope,
}

impl StashOpener for RunStash<'_> {
    fn open<'a>(
        &'a self,
        file_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<StashHandover, StashRefusal>> + Send + 'a>> {
        Box::pin(async move {
            let (token, provider) =
                super::resources::stash_provider(self.manager, self.surface, self.scope)
                    .await
                    .map_err(StashRefusal::Run)?;
            provider
                .open_stash_file(token, file_id)
                .await
                .map_err(StashRefusal::File)
        })
    }
}

/// Where one call's file handles are opened from.
#[derive(Clone, Copy)]
pub(crate) struct FileSources<'a> {
    pub(crate) artifacts: Option<&'a RunArtifacts>,
    pub(crate) stash: Option<&'a dyn StashOpener>,
}

/// Which store a handle names a file in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Artifact,
    Stash,
}

/// A file handle as a script wrote it.
#[derive(Debug, PartialEq)]
struct Handle<'a> {
    source: Source,
    id: &'a str,
    /// The value of `as`, when the script asked for the contents as a string.
    convert: Option<&'a Value>,
}

/// The handle a script passed, or `None` when the value is not one: a
/// `FileInput` the script built itself, or any other object, passes as is.
/// A handle is a bare artifact id, or an object with exactly `artifact` or
/// `stash`, and at most `as` beside it.
fn parse_handle(value: &Value) -> Option<Handle<'_>> {
    match value {
        Value::String(id) => Some(Handle {
            source: Source::Artifact,
            id,
            convert: None,
        }),
        Value::Object(_) => object_handle(value),
        _ => None,
    }
}

/// [`parse_handle`] for the object spellings only. A bare string is a handle
/// only where the schema says the parameter is a file.
fn object_handle(value: &Value) -> Option<Handle<'_>> {
    let object = value.as_object()?;
    let convert = object.get("as");
    if object.len() != 1 + usize::from(convert.is_some()) {
        return None;
    }
    let (source, id) = match (object.get("artifact"), object.get("stash")) {
        (Some(id), None) => (Source::Artifact, id),
        (None, Some(id)) => (Source::Stash, id),
        _ => return None,
    };
    Some(Handle {
        source,
        id: id.as_str()?,
        convert,
    })
}

/// A handle's file, opened. `spool` keeps a Stash file's temporary copy.
struct Opened {
    file: ArtifactFile,
    spool: Option<Arc<tempfile::TempPath>>,
}

/// Open the file a handle names. An artifact or Stash file that cannot be
/// opened, for whatever reason, gets one answer per store.
async fn open_handle(
    param: &str,
    source: Source,
    id: &str,
    sources: FileSources<'_>,
) -> Result<Opened, ToolError> {
    match source {
        Source::Artifact => {
            let artifacts = sources.artifacts.ok_or_else(|| {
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
            Ok(Opened { file, spool: None })
        }
        Source::Stash => {
            let stash = sources.stash.ok_or_else(|| {
                invalid(
                    format!(
                        "`{param}` names a stash file, but this run has no File Stash to send from"
                    ),
                    param,
                )
            })?;
            let handover = match stash.open(id).await {
                Ok(handover) => handover,
                Err(StashRefusal::Run(error)) => return Err(error),
                // Only a caller who may read the file gets as far as its size.
                Err(StashRefusal::File(error)) if error.kind() == "quota_exceeded" => {
                    return Err(invalid(
                        format!(
                            "`{param}` names a stash file that is larger than Labby hands to a tool (the File Stash MCP read limit)"
                        ),
                        param,
                    ));
                }
                Err(StashRefusal::File(_)) => {
                    return Err(invalid(
                        format!("`{param}` names a stash file this run cannot open"),
                        param,
                    ));
                }
            };
            let file = ArtifactFile {
                artifact_id: id.to_owned(),
                path: handover.spool.to_path_buf(),
                name: handover.name,
                content_type: handover.content_type,
                size: handover.size,
                sha256: handover.sha256,
            };
            Ok(Opened {
                file,
                spool: Some(Arc::new(handover.spool)),
            })
        }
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
/// `invalid_param` for a handle the caller cannot open, a file the
/// parameter does not accept, or a handle where its store is not available;
/// `forbidden` for a Stash handle in a run that may not use the Stash.
pub(crate) async fn prepare_file_arguments(
    mut params: Value,
    input_schema: &Map<String, Value>,
    sources: FileSources<'_>,
) -> Result<(Value, Option<CodeModeFiles>), ToolError> {
    let root = Value::Object(input_schema.clone());
    let mut files = CodeModeFiles {
        uploads: Vec::new(),
        spools: Vec::new(),
        artifacts: sources.artifacts.cloned(),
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
    let file_pointers: HashSet<String> = locations
        .iter()
        .map(|(pointer, _)| pointer.clone())
        .collect();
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
                sources,
                &mut files,
                &mut next_id,
            )
            .await?;
        }
    }
    inline_file_arguments(&mut params, &root, &file_pointers, sources).await?;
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
            // A handle that asks for the file's contents as a string (`as`) is
            // text too: it stands for the string it becomes.
            let contents = Value::String(String::new());
            let text = if object_handle(value).is_some_and(|handle| handle.convert.is_some()) {
                &contents
            } else {
                value
            };
            let plain_text = keyword != "allOf"
                && text.as_str().is_some_and(|text| !is_artifact_id(text))
                && branches.iter().any(|branch| {
                    file_descriptor(branch, search.root).is_none()
                        && branch_may_apply(branch, search.root, text)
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
    sources: FileSources<'_>,
    files: &mut CodeModeFiles,
    next_id: &mut usize,
) -> Result<(), ToolError> {
    let Some(handle) = parse_handle(value) else {
        return Ok(());
    };
    if handle.convert.is_some() {
        return Err(invalid(
            format!(
                "`{param}` takes a file, which Labby sends itself; pass the handle without `as`"
            ),
            param,
        ));
    }
    let Opened { file, spool } = open_handle(param, handle.source, handle.id, sources).await?;
    if let Some(max) = descriptor.get("maxSize").and_then(Value::as_u64)
        && file.size > max
    {
        return Err(invalid(
            format!(
                "`{param}` accepts files up to {max} bytes; the file is {} bytes",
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
        files.spools.extend(spool);
    }
    Ok(())
}

/// Most bytes of file contents one call may carry as strings, counted after
/// encoding. It matches the cap on a tool call's parameters.
const MAX_INLINE_BYTES: u64 = 8 * 1024 * 1024;

/// Most values of one call's arguments searched for handles to turn into
/// strings.
const MAX_INLINE_VISITS: usize = 65_536;

/// Most handles one call may have turned into strings.
const MAX_INLINE_HANDLES: usize = 64;

/// One step from a value to a value inside it.
#[derive(Debug, Clone)]
enum Step {
    Key(String),
    Index(usize),
}

fn pointer_of(path: &[Step]) -> String {
    path.iter().fold(String::new(), |mut pointer, step| {
        pointer.push('/');
        match step {
            Step::Key(key) => pointer.push_str(&escape_pointer(key)),
            Step::Index(index) => pointer.push_str(&index.to_string()),
        }
        pointer
    })
}

/// The search of a call's arguments for objects spelled as file handles,
/// wherever they sit. The schema is not consulted here: a parameter that is
/// not marked as a file is exactly where these handles matter.
struct HandleScan {
    budget: usize,
    found: Vec<Vec<Step>>,
}

impl HandleScan {
    fn walk(&mut self, value: &Value, path: &mut Vec<Step>) {
        if path.len() > MAX_FILE_DEPTH || self.budget == 0 {
            return;
        }
        self.budget -= 1;
        // The arguments object itself is never a handle.
        if !path.is_empty() && object_handle(value).is_some() {
            self.found.push(path.clone());
            return;
        }
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    path.push(Step::Key(key.clone()));
                    self.walk(child, path);
                    path.pop();
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    path.push(Step::Index(index));
                    self.walk(item, path);
                    path.pop();
                }
            }
            _ => {}
        }
    }
}

/// What the tool's schema says about one place in the arguments: every
/// schema that may describe the value there, with compositions and local
/// `$ref`s flattened. It errs on the side of admitting a value, because the
/// arguments are validated against the schema afterwards anyway.
struct Position<'a> {
    schemas: Vec<&'a Value>,
    /// Some applicable schema leaves the value unconstrained.
    open: bool,
}

/// Most schemas kept for one place, and most composition levels followed.
const MAX_POSITION_SCHEMAS: usize = 64;
const MAX_POSITION_DEPTH: usize = 8;

fn type_names(schema: &Value) -> Option<Vec<&str>> {
    match schema.get("type")? {
        Value::String(name) => Some(vec![name.as_str()]),
        Value::Array(names) => Some(names.iter().filter_map(Value::as_str).collect()),
        _ => None,
    }
}

/// Whether a schema's `type`, if it has one, includes `name`.
fn may_be(schema: &Value, name: &str) -> bool {
    type_names(schema).is_none_or(|names| names.contains(&name))
}

impl<'a> Position<'a> {
    fn closed() -> Self {
        Self {
            schemas: Vec::new(),
            open: false,
        }
    }

    fn add(&mut self, schema: &'a Value, root: &'a Value, depth: usize) {
        if depth > MAX_POSITION_DEPTH || self.schemas.len() >= MAX_POSITION_SCHEMAS {
            // Too large to tell: assume the value is admitted.
            self.open = true;
            return;
        }
        let schema = resolve(schema, root);
        let Some(object) = schema.as_object() else {
            // `true` admits anything, `false` nothing.
            self.open |= schema.as_bool() != Some(false);
            return;
        };
        let mut composed = false;
        for keyword in ["anyOf", "oneOf", "allOf"] {
            if let Some(branches) = object.get(keyword).and_then(Value::as_array) {
                composed = true;
                for branch in branches {
                    self.add(branch, root, depth + 1);
                }
            }
        }
        if !composed
            && !object.contains_key("type")
            && !object.contains_key("enum")
            && !object.contains_key("const")
        {
            self.open = true;
        }
        self.schemas.push(schema);
    }

    /// The place one step further in.
    fn child(&self, step: &Step, root: &'a Value) -> Self {
        let kind = match step {
            Step::Key(_) => "object",
            Step::Index(_) => "array",
        };
        let mut child = Self::closed();
        let mut described = false;
        for &schema in &self.schemas {
            if !may_be(schema, kind) {
                continue;
            }
            described = true;
            let next = match step {
                Step::Key(key) => schema
                    .get("properties")
                    .and_then(|properties| properties.get(key))
                    .or_else(|| schema.get("additionalProperties")),
                Step::Index(index) => match (schema.get("prefixItems"), schema.get("items")) {
                    (Some(Value::Array(prefix)), rest) => prefix.get(*index).or(rest),
                    (_, Some(Value::Array(prefix))) => {
                        prefix.get(*index).or_else(|| schema.get("additionalItems"))
                    }
                    (_, rest) => rest,
                },
            };
            match next {
                Some(next) => child.add(next, root, 0),
                None => child.open = true,
            }
        }
        if !described {
            child.open = self.open;
        }
        child
    }

    fn admits(&self, name: &str) -> bool {
        self.open
            || self
                .schemas
                .iter()
                .any(|schema| type_names(schema).is_some_and(|names| names.contains(&name)))
    }

    /// Whether the schema says the string here is base64: JSON Schema's
    /// `contentEncoding`, or the `format: "byte"` that Google's tools use.
    fn wants_base64(&self) -> bool {
        self.schemas.iter().any(|schema| {
            may_be(schema, "string")
                && (schema
                    .get("contentEncoding")
                    .and_then(Value::as_str)
                    .is_some_and(|encoding| encoding.eq_ignore_ascii_case("base64"))
                    || schema.get("format").and_then(Value::as_str) == Some("byte"))
        })
    }
}

/// How a file's contents become a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Base64,
    Text,
}

/// Decide what a handle outside a file parameter turns into: `Some` to put
/// the file's contents there, `None` to leave the object alone as plain data.
fn inline_encoding(
    param: &str,
    handle: &Handle<'_>,
    position: &Position<'_>,
) -> Result<Option<Encoding>, ToolError> {
    let string_only = position.admits("string") && !position.admits("object");
    match handle.convert {
        Some(convert) => {
            let encoding = match convert.as_str() {
                Some("base64") => Encoding::Base64,
                Some("text") => Encoding::Text,
                // Some other object with these two keys, unless only a string
                // could go here.
                _ if string_only => {
                    return Err(invalid(
                        format!("`{param}`: `as` must be \"base64\" or \"text\""),
                        param,
                    ));
                }
                _ => return Ok(None),
            };
            if !position.admits("string") {
                return Err(invalid(
                    format!(
                        "`{param}` does not take a string here, so a file cannot be passed with `as`"
                    ),
                    param,
                ));
            }
            Ok(Some(encoding))
        }
        None if position.wants_base64() => Ok(Some(Encoding::Base64)),
        None if string_only => Err(invalid(
            format!(
                "`{param}` takes a string, not a file; add `as: \"base64\"` or `as: \"text\"` to the handle to pass the file's contents"
            ),
            param,
        )),
        None => Ok(None),
    }
}

/// Put file contents in place of handles that ask for them as a string:
/// `{ stash: id, as: "base64" | "text" }` and the same with `artifact`,
/// anywhere in the arguments the schema admits a string, and a bare
/// `{ stash: id }` or `{ artifact: id }` where the schema says the string is
/// base64. `text` must be valid UTF-8; `base64` is the standard alphabet with
/// padding. Places in `file_pointers` are file parameters, already handled.
///
/// Nothing here is uploaded: the contents travel inside the arguments, so
/// they count against [`MAX_INLINE_BYTES`] per call.
async fn inline_file_arguments(
    params: &mut Value,
    root: &Value,
    file_pointers: &HashSet<String>,
    sources: FileSources<'_>,
) -> Result<(), ToolError> {
    let mut scan = HandleScan {
        budget: MAX_INLINE_VISITS,
        found: Vec::new(),
    };
    scan.walk(params, &mut Vec::new());
    if scan.found.is_empty() {
        return Ok(());
    }
    if scan.budget == 0 {
        // An incomplete search could leave a handle unconverted.
        return Err(invalid(
            format!(
                "these arguments are too large to search for file handles (more than \
                 {MAX_INLINE_VISITS} values); pass fewer values in the call that carries a file"
            ),
            "arguments",
        ));
    }
    let mut inlined = 0_u64;
    let mut converted = 0_usize;
    for path in scan.found {
        let pointer = pointer_of(&path);
        if file_pointers.contains(&pointer) {
            continue;
        }
        let param = match path.first() {
            Some(Step::Key(key)) => key.as_str(),
            _ => "arguments",
        };
        // A tool without a schema leaves every place unconstrained.
        let mut position = Position::closed();
        position.add(root, root, 0);
        for step in &path {
            position = position.child(step, root);
        }
        let Some(value) = params.pointer_mut(&pointer) else {
            continue;
        };
        let Some(handle) = object_handle(value) else {
            continue;
        };
        let Some(encoding) = inline_encoding(param, &handle, &position)? else {
            continue;
        };
        converted += 1;
        if converted > MAX_INLINE_HANDLES {
            return Err(invalid(
                format!("one call may pass {MAX_INLINE_HANDLES} files as strings"),
                param,
            ));
        }
        let opened = open_handle(param, handle.source, handle.id, sources).await?;
        let encoded = match encoding {
            Encoding::Base64 => opened.file.size.div_ceil(3).saturating_mul(4),
            Encoding::Text => opened.file.size,
        };
        inlined = inlined.saturating_add(encoded);
        if inlined > MAX_INLINE_BYTES {
            return Err(invalid(
                format!(
                    "`{param}`: files passed as strings may total {MAX_INLINE_BYTES} bytes per call after encoding; send a smaller file, or use a tool that takes a file"
                ),
                param,
            ));
        }
        let unreadable = || {
            invalid(
                format!("`{param}` names a file this run cannot open"),
                param,
            )
        };
        let bytes = tokio::fs::read(&opened.file.path)
            .await
            .map_err(|_| unreadable())?;
        if bytes.len() as u64 != opened.file.size {
            return Err(unreadable());
        }
        let content = match encoding {
            Encoding::Base64 => {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD.encode(bytes)
            }
            Encoding::Text => String::from_utf8(bytes).map_err(|_| {
                invalid(
                    format!(
                        "`{param}`: the file is not UTF-8 text, so it cannot be passed with `as: \"text\"`; use `as: \"base64\"`"
                    ),
                    param,
                )
            })?,
        };
        *value = Value::String(content);
    }
    Ok(())
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
