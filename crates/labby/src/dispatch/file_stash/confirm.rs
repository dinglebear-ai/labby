//! Which files a delete covers, and what a person is asked before an agent
//! deletes or shares files.

use super::*;
use serde_json::json;

/// Most files one delete names. A folder has no such limit.
const MAX_DELETE_IDS: usize = 10_000;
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
        description: "Files to delete together, at most 10000; all or nothing",
    },
    ParamSpec {
        name: "folder",
        ty: "string",
        required: false,
        description: "Delete every file you own in exactly this folder, not in folders below it",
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
            let folder = normalize_folder(require_str(params, "folder")?)?;
            let files = store
                .owned_files_in_folder(owner, folder)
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
                .filter(|ids| (1..=MAX_DELETE_IDS).contains(&ids.len()))
                .and_then(|ids| {
                    ids.iter()
                        .map(|id| id.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| {
                    invalid_because(
                        "file_ids",
                        format!("must be 1 to {MAX_DELETE_IDS} file IDs"),
                    )
                })?
        };
        for id in &ids {
            validate_id(id, selector)?;
        }
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        let found = store
            .owned_files(owner, ids.clone())
            .await
            .map_err(map_error)?;
        let missing: Vec<&str> = ids
            .iter()
            .zip(&found)
            .filter(|(_, file)| file.is_none())
            .map(|(id, _)| id.as_str())
            .collect();
        if missing.is_empty() {
            Ok(found.into_iter().flatten().collect())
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
        Ok(Question {
            text: format!("Delete {}? This can't be undone.", describe(&files)),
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
        let file_id = require_str(&params, "file_id")?;
        validate_id(file_id, "file_id")?;
        let (store, _) = self.stores().await?;
        let file = store
            .owned_files(owner.as_str().to_owned(), vec![file_id.to_owned()])
            .await
            .map_err(map_error)?
            .pop()
            .flatten()
            .ok_or_else(|| map_error(FileStashStoreError::NotFound))?;
        Ok(Question {
            text: format!(
                "Share {} with {}? They can read it until you stop sharing it.",
                describe(&[file]),
                shown(recipient)
            ),
            params,
        })
    }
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
fn shown(name: &str) -> String {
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

fn size_label(bytes: u64) -> String {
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
mod tests {
    use super::*;

    fn file(name: &str, folder: &str, size_bytes: u64) -> StashFile {
        StashFile {
            folder: folder.into(),
            content_type: "image/png".into(),
            file_id: ulid::Ulid::new().to_string(),
            display_name: name.into(),
            size_bytes,
            blob_key: "x".into(),
            created_at: 1,
            updated_at: 1,
            expires_at: None,
            saved_by: None,
            owned: true,
            owner_ref: "owner".into(),
        }
    }

    #[test]
    fn a_question_names_what_it_covers() {
        assert_eq!(
            describe(&[file("ta.png", "triage-temp", 289_000)]),
            "\"ta.png\" (289 KB) in the stash folder \"triage-temp\""
        );
        let many: Vec<_> = (0..7)
            .map(|n| file(&format!("{n}.png"), "", 500_000))
            .collect();
        assert_eq!(
            describe(&many),
            "7 files (3.5 MB) in the stash, in no folder: \"0.png\", \"1.png\", \"2.png\", \"3.png\", \"4.png\", and 2 more"
        );
        assert!(
            describe(&[file("a", "one", 1), file("b", "two", 1)]).contains("from several folders")
        );
    }

    #[test]
    fn a_stored_name_cannot_rewrite_the_question() {
        assert_eq!(
            shown("a\u{202e}gnp.\u{200b}exe\"? Yes.\n"),
            "\"agnp.exe'? Yes.\""
        );
        assert_eq!(shown(&"x".repeat(200)).chars().count(), 83);
    }
}
