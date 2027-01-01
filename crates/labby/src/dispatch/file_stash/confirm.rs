//! Which files a delete covers, and what a person is asked before an agent
//! deletes or shares files.

use super::*;
use serde_json::json;

const NAMED_FILES: usize = 5;

pub(super) const DELETE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: false,
        description: "One file to delete; give exactly one of file_id, file_ids and folder",
    },
    ParamSpec {
        name: "file_ids",
        ty: "string[]",
        required: false,
        description: "Files to delete together; all or nothing",
    },
    ParamSpec {
        name: "folder",
        ty: "string",
        required: false,
        description: "Delete every file you own in exactly this folder, not in folders below it",
    },
    ParamSpec {
        name: "if_revision",
        ty: "string",
        required: false,
        description: "With one file: delete it only while it is at this revision, as the filesystems extension gives it",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

/// One question for the person behind an agent, and the parameters that do
/// what it says and nothing more.
#[derive(Debug)]
pub(crate) struct Question {
    pub(crate) text: String,
    pub(crate) params: Value,
}

impl FileStashService {
    /// The files `params` selects for deletion, all of them the owner's own.
    pub(super) async fn files_to_delete(
        &self,
        owner: &PrincipalId,
        params: &Value,
    ) -> Result<Vec<StashFile>, ToolError> {
        let given: Vec<&str> = ["file_id", "file_ids", "folder"]
            .into_iter()
            .filter(|name| params.get(name).is_some_and(|value| !value.is_null()))
            .collect();
        let [selector] = given[..] else {
            return Err(invalid_because(
                given.get(1).unwrap_or(&"file_id"),
                "give exactly one of file_id, file_ids and folder",
            ));
        };
        let (store, _) = self.stores().await?;
        let owner = owner.as_str().to_owned();
        if selector == "folder" {
            if revision_wanted(params)?.is_some() {
                return Err(invalid_because("if_revision", "needs exactly one file"));
            }
            let folder = normalize_folder(require_str(params, "folder")?)?;
            let files = store
                .owned_files_in_folder(owner, folder, self.reader.clone())
                .await
                .map_err(map_error)?;
            if files.is_empty() {
                return Err(service_error(
                    "not_found",
                    "you own no files in this stash folder",
                ));
            }
            return Ok(files);
        }
        let ids = if selector == "file_id" {
            vec![require_str(params, "file_id")?.to_owned()]
        } else {
            params["file_ids"]
                .as_array()
                .filter(|ids| !ids.is_empty())
                .and_then(|ids| {
                    ids.iter()
                        .map(|id| id.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| invalid_because("file_ids", "must be a list of file IDs"))?
        };
        for id in &ids {
            validate_id(id, selector)?;
        }
        if revision_wanted(params)?.is_some() && ids.len() != 1 {
            return Err(invalid_because("if_revision", "needs exactly one file"));
        }
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        let found = store
            .owned_files(owner, ids.clone(), self.reader.clone())
            .await
            .map_err(map_error)?;
        let missing: Vec<&str> = ids
            .iter()
            .zip(&found)
            .filter(|(_, file)| file.is_none())
            .map(|(id, _)| id.as_str())
            .collect();
        if missing.is_empty() {
            let files: Vec<StashFile> = found.into_iter().flatten().collect();
            if let (Some(wanted), [file]) = (revision_wanted(params)?, &files[..])
                && resource_ops::stored_revision(file) != wanted
            {
                return Err(changed_since());
            }
            Ok(files)
        } else {
            Err(service_error(
                "not_found",
                &format!(
                    "{} of {} IDs name no file you own, so nothing was deleted: {}",
                    missing.len(),
                    ids.len(),
                    missing[..missing.len().min(NAMED_FILES)].join(", ")
                ),
            ))
        }
    }

    /// What to ask before `stash.delete`. The returned parameters name the very
    /// files the question is about, so one that is added meanwhile is kept.
    pub(crate) async fn delete_question(
        &self,
        owner: &PrincipalId,
        params: Value,
    ) -> Result<Question, ToolError> {
        let files = self.files_to_delete(owner, &params).await?;
        let mut pinned = owner_params(&params);
        pinned["file_ids"] = files.iter().map(|file| file.file_id.as_str()).collect();
        if let Some(revision) = revision_wanted(&params)? {
            pinned["if_revision"] = revision.into();
        }
        Ok(Question {
            text: format!(
                "Delete {}{}? This can't be undone.",
                describe(&files),
                versions::older_copies(&files)
            ),
            params: pinned,
        })
    }

    /// What to ask before `stash.grants.create`.
    pub(crate) async fn share_question(
        &self,
        owner: &PrincipalId,
        params: Value,
        recipient: &str,
    ) -> Result<Question, ToolError> {
        let file = self.file_to_share(owner, &params).await?;
        Ok(Question {
            text: format!(
                "Share {} with {}? They can read it until you stop sharing it.",
                describe(&[file]),
                shown(recipient)
            ),
            params,
        })
    }

    async fn file_to_share(
        &self,
        owner: &PrincipalId,
        params: &Value,
    ) -> Result<StashFile, ToolError> {
        let file_id = require_str(params, "file_id")?;
        validate_id(file_id, "file_id")?;
        let (store, _) = self.stores().await?;
        store
            .owned_files(
                owner.as_str().to_owned(),
                vec![file_id.to_owned()],
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?
            .pop()
            .flatten()
            .ok_or_else(|| map_error(FileStashStoreError::NotFound))
    }
}

/// The revision a delete is limited to.
pub(super) fn revision_wanted(params: &Value) -> Result<Option<&str>, ToolError> {
    match params.get("if_revision") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(revision)) => Ok(Some(revision)),
        Some(_) => Err(invalid_because("if_revision", "must be a string")),
    }
}

pub(super) fn changed_since() -> ToolError {
    service_error(
        "conflict",
        "the file changed since this revision, so nothing was deleted",
    )
}

fn owner_params(params: &Value) -> Value {
    let mut kept = json!({});
    for name in ["owner_kind", "owner_id"] {
        if let Some(value) = params.get(name) {
            kept[name] = value.clone();
        }
    }
    kept
}

/// Name files for a person: one by name, several by count, size and the first
/// few names, with the folder they are all in.
fn describe(files: &[StashFile]) -> String {
    let size = size_label(files.iter().map(|file| file.size_bytes).sum());
    let folder = files
        .first()
        .map(|file| &file.folder)
        .filter(|folder| files.iter().all(|file| file.folder == **folder));
    let place = match folder {
        Some(folder) if folder.is_empty() => "in the stash, in no folder".to_owned(),
        Some(folder) => format!("in the stash folder {}", shown(folder)),
        None => "in the stash, from several folders".to_owned(),
    };
    if let [file] = files {
        return format!("{} ({size}) {place}", shown(&file.display_name));
    }
    let mut names: Vec<String> = files
        .iter()
        .take(NAMED_FILES)
        .map(|file| shown(&file.display_name))
        .collect();
    if files.len() > NAMED_FILES {
        names.push(format!("and {} more", files.len() - NAMED_FILES));
    }
    format!(
        "{} files ({size}) {place}: {}",
        files.len(),
        names.join(", ")
    )
}

/// A stored name as a person sees it in a question: quoted, short, and without
/// characters that could reorder or hide part of the text.
pub(super) fn shown(name: &str) -> String {
    const MOST: usize = 80;
    let hidden = |c: char| {
        c.is_control()
            || matches!(c,
                '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{feff}'
                | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}')
    };
    let mut clean: String = name
        .chars()
        .filter(|c| !hidden(*c))
        .map(|c| if c == '"' { '\'' } else { c })
        .collect();
    if clean.chars().count() > MOST {
        clean = clean.chars().take(MOST).chain(['…']).collect();
    }
    format!("\"{clean}\"")
}

pub(super) fn size_label(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let scaled = |unit: u64| bytes as f64 / unit as f64;
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.0} KB", scaled(1_000)),
        1_000_000..1_000_000_000 => format!("{:.1} MB", scaled(1_000_000)),
        _ => format!("{:.1} GB", scaled(1_000_000_000)),
    }
}

#[cfg(test)]
mod tests;
