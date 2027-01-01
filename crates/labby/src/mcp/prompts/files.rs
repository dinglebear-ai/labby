//! Stash files as a prompt, and suggestions of their names.

use rmcp::model::{CompletionInfo, GetPromptResult, Prompt, PromptArgument};
use serde_json::{Map, Value};

use super::{
    Arguments, Door, Reach, USE_FILE, argument, catalog, invalid, no_suggestions, user_message,
};
use crate::access::FileStashOwnerAuthorization;
use crate::dispatch::error::ToolError;
use crate::dispatch::file_stash::{FileStashService, FileView, parse_stash_uri};
use crate::file_stash::name_key;

pub(crate) const FILE_ID_ARGUMENT: &str = "file_id";
const RECENT: usize = 20;
/// How many of the newest matches suggestions are taken from.
const MAX_SUGGESTED: usize = 200;
/// How many matches are checked for the file that was asked for by name.
const MAX_LOOKUP: usize = 2000;

pub(crate) fn is_file_template(uri: &str) -> bool {
    uri == crate::mcp::file_stash::TEMPLATE_URI
}

pub(super) fn prompt() -> Prompt {
    Prompt::new(
        USE_FILE,
        Some("Work with a file from your Stash. Leave the file out to choose from the newest."),
        Some(vec![
            PromptArgument::new("file")
                .with_description("Name or path of the file. Leave it out to see the newest")
                .with_required(false),
            PromptArgument::new("task")
                .with_description("What to do with it")
                .with_required(false),
        ]),
    )
    .with_title("Use a Stash file")
}

/// The caller's own view of the Stash.
struct Files {
    service: FileStashService,
    principal: FileStashOwnerAuthorization,
    max_query_bytes: usize,
}

impl Files {
    async fn open(reach: &Reach<'_>) -> Result<Self, ToolError> {
        let server = reach.server;
        let principal = server
            .file_stash_principal(reach.context, Some(&reach.context.meta))
            .await?;
        principal
            .validate_before_commit()
            .await
            .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
        Ok(Self {
            service: server.file_stash_service(),
            principal,
            max_query_bytes: server.file_stash_runtime.max_query_bytes(),
        })
    }

    /// Up to `most` files, newest first, whose name contains `query`.
    async fn find(
        &self,
        query: Option<&str>,
        folder: Option<&str>,
        most: usize,
    ) -> Result<Vec<FileView>, ToolError> {
        // A file name can be longer than a search may be.
        let query = query.map(|query| &query[..query.floor_char_boundary(self.max_query_bytes)]);
        let mut files = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .service
                .list_in_folder(&self.principal, query, cursor.as_deref(), None, folder)
                .await?;
            files.extend(page.files);
            cursor = page.next_cursor;
            if files.len() >= most || cursor.is_none() {
                files.truncate(most);
                return Ok(files);
            }
        }
    }
}

/// Whether the caller has a Stash at all: not before Labby's setup is finished.
pub(super) async fn ready(reach: &Reach<'_>) -> bool {
    Files::open(reach).await.is_ok()
}

fn path(file: &FileView) -> String {
    if file.folder.is_empty() {
        file.display_name.clone()
    } else {
        format!("{}/{}", file.folder, file.display_name)
    }
}

/// `reports/january.pdf` is the file `january.pdf` in the folder `reports`.
fn split_path(text: &str) -> (Option<&str>, &str) {
    match text.rsplit_once('/') {
        Some((folder, name)) => (Some(folder), name),
        None => (None, text),
    }
}

/// What to fill in for each file: its path, with its ID where that alone does
/// not say which file is meant.
fn labels(files: &[FileView]) -> Vec<String> {
    let paths: Vec<String> = files.iter().map(path).collect();
    files
        .iter()
        .zip(&paths)
        .map(|(file, path)| {
            let several = paths.iter().filter(|other| *other == path).count() > 1;
            if several || !file.owned {
                format!("{path} [{}]", file.file_id)
            } else {
                path.clone()
            }
        })
        .collect()
}

pub(super) async fn suggest(reach: &Reach<'_>, typed: &str) -> CompletionInfo {
    let typed = typed.trim();
    let (folder, name) = split_path(typed);
    let files = match matching(reach, folder, name).await {
        Ok(files) => files,
        Err(error) => {
            tracing::debug!(kind = error.kind(), "no Stash file suggestions");
            return no_suggestions();
        }
    };
    // The search already matched the names, without regard to case or accents.
    // Keep its order, newest first, within each half.
    let name = name_key(name);
    let (first, rest): (Vec<_>, Vec<_>) = files
        .iter()
        .zip(labels(&files))
        .partition(|(file, _)| name_key(&file.display_name).starts_with(&name));
    crate::mcp::completion::completion_info(
        first
            .into_iter()
            .chain(rest)
            .map(|(_, label)| label)
            .collect(),
    )
}

async fn matching(
    reach: &Reach<'_>,
    folder: Option<&str>,
    name: &str,
) -> Result<Vec<FileView>, ToolError> {
    let query = (!name.is_empty()).then_some(name);
    Files::open(reach)
        .await?
        .find(query, folder, MAX_SUGGESTED)
        .await
}

/// The template takes only an ID, so a name that is typed turns into the IDs of
/// the files that have it, newest first.
pub(super) async fn suggest_ids(reach: &Reach<'_>, typed: &str) -> CompletionInfo {
    let typed = typed.trim();
    let Ok(files) = Files::open(reach).await else {
        return no_suggestions();
    };
    let (folder, name) = split_path(typed);
    let query = (!name.is_empty()).then_some(name);
    let mut found = files
        .find(query, folder, MAX_SUGGESTED)
        .await
        .unwrap_or_default();
    let id_like = typed.len() >= 2 && typed.chars().all(|c| c.is_ascii_alphanumeric());
    if id_like {
        let prefix = typed.to_ascii_uppercase();
        let by_id = files
            .find(None, None, MAX_SUGGESTED)
            .await
            .unwrap_or_default();
        found.extend(
            by_id
                .into_iter()
                .filter(|file| file.file_id.starts_with(&prefix)),
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    crate::mcp::completion::completion_info(
        found
            .into_iter()
            .map(|file| file.file_id)
            .filter(|id| seen.insert(id.clone()))
            .collect(),
    )
}

/// The ID in `name [ID]`, a `stash://` address, or a bare ID.
fn file_id(text: &str) -> Option<String> {
    if text.starts_with("stash://") {
        return parse_stash_uri(text).ok();
    }
    let id = match text
        .strip_suffix(']')
        .and_then(|rest| rest.rsplit_once('['))
    {
        Some((_, id)) => id,
        None => text,
    };
    parse_stash_uri(&format!("stash://me/files/{id}")).ok()
}

async fn resolve(files: &Files, wanted: &str) -> Result<FileView, ToolError> {
    if let Some(id) = file_id(wanted) {
        return files.service.metadata(&files.principal, &id).await;
    }
    let (folder, name) = split_path(wanted);
    let query = (!name.is_empty()).then_some(name);
    let mut close = files.find(query, folder, MAX_LOOKUP).await?;
    let exactly = |file: &FileView| file.display_name == name;
    let key = name_key(name);
    let loosely = |file: &FileView| name_key(&file.display_name) == key;
    let known = close.iter().any(loosely);
    if close.iter().any(exactly) {
        close.retain(exactly);
    } else if known {
        close.retain(loosely);
    }
    // A name without a folder is the path of a file outside folders.
    let at_root = |file: &FileView| file.owned && file.folder.is_empty();
    if known && folder.is_none() && close.iter().filter(|file| at_root(file)).count() == 1 {
        close.retain(at_root);
    }
    if known && close.len() == 1 {
        return Ok(close.remove(0));
    }
    let message = if known {
        "You have several Stash files named"
    } else {
        "You have no Stash file"
    };
    let close: Vec<String> = close
        .iter()
        .take(5)
        .map(|file| format!("`{} [{}]`", path(file), file.file_id))
        .collect();
    let help = if close.is_empty() {
        "Leave `file` empty to see the newest.".to_owned()
    } else {
        format!("Did you mean {}?", close.join(", "))
    };
    Err(invalid("file", format!("{message} `{wanted}`. {help}")))
}

fn how_to_read(reach: &Reach<'_>, uri: &str) -> String {
    match reach.doors.get("stash") {
        Some(Door::CodeMode) => format!(
            "To read it, call Labby's `codemode` tool with `async () => codemode.readResource(\"{uri}\")`. To look at a picture, use `callTool(\"labby::stash\", {{ action: \"stash.view\", params: {{ file_id }} }})` there."
        ),
        Some(Door::Tool) => {
            let mut params = Map::new();
            params.insert("uri".to_owned(), Value::from(uri));
            format!(
                "To read text: {}\n\nFor another kind of file, read `{uri}` as an MCP resource.",
                reach.call_text("stash", "stash.read_text", &params)
            )
        }
        None => format!("To read it, read `{uri}` as an MCP resource of Labby."),
    }
}

pub(super) async fn get(
    reach: &Reach<'_>,
    arguments: &Arguments,
) -> Result<GetPromptResult, ToolError> {
    let files = Files::open(reach).await?;
    let task = argument(arguments, "task");
    let Some(wanted) = argument(arguments, "file") else {
        let newest = files.find(None, None, RECENT).await?;
        if newest.is_empty() {
            return Ok(user_message(
                "Use a Stash file".to_owned(),
                "I wanted to use a file from my Stash, but it has none that I can open here. Tell me so.".to_owned(),
            ));
        }
        let ask = match task {
            Some(task) => format!(
                "I want to do this with a file from my Stash:\n\n{task}\n\nPick the file that fits. If that isn't clear, ask me."
            ),
            None => "Help me pick a file from my Stash, and ask me what to do with it.".to_owned(),
        };
        let rows = newest
            .iter()
            .map(|file| format!("`{}` ({}, {})", path(file), file.content_type, file.uri));
        return Ok(user_message(
            "Choose a Stash file".to_owned(),
            format!(
                "{ask}\n\nThe newest files, newest first:\n{}\n{}",
                catalog(rows),
                how_to_read(reach, "stash://…")
            ),
        ));
    };
    let file = resolve(&files, wanted).await?;
    let path = path(&file);
    let ask = match task {
        Some(task) => format!("Use the file `{path}` from my Stash to do this:\n\n{task}"),
        None => format!(
            "Use the file `{path}` from my Stash. Apply it to what we are working on. If that isn't clear, ask me what to do with it."
        ),
    };
    Ok(user_message(
        format!("Use the file {path}"),
        format!(
            "{ask}\n\nIt is {}, {} bytes, at {}.\n\n{}",
            file.content_type,
            file.size_bytes,
            file.uri,
            how_to_read(reach, &file.uri)
        ),
    ))
}
