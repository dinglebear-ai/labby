//! The part of a Stash that is for what agents make.

use super::*;
use crate::file_stash::AGENTS_FOLDER;

/// How long what an agent made stays there when nobody keeps it.
#[cfg(feature = "gateway")]
pub(crate) const AGENTS_SECONDS: u64 = 30 * 24 * 60 * 60;

pub(super) const SPACE_PARAM: ParamSpec = ParamSpec {
    name: "space",
    ty: "agents|yours",
    required: false,
    description: "agents: only the agents folder, where what agents make goes by itself; yours: everything else",
};

/// Read `space`: whether only the agents' part is asked for, or only the rest.
pub(crate) fn in_agents_space(space: Option<&str>) -> Result<Option<bool>, ToolError> {
    match space {
        None => Ok(None),
        Some("agents") => Ok(Some(true)),
        Some("yours") => Ok(Some(false)),
        Some(_) => Err(invalid_because("space", "must be agents or yours")),
    }
}

/// The folder for what `app` saved at `path` in one of its runs, and the name
/// of the file in it.
#[cfg(feature = "gateway")]
pub(crate) fn agents_place(app: Option<&str>, path: &str) -> (String, String) {
    let app: String = app
        .unwrap_or_default()
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() || ".-_ ".contains(c) => c,
            _ => '-',
        })
        .take(60)
        .collect();
    let app = match app.trim() {
        "" | "." | ".." => "other",
        // The folder of the artifacts that hosted chats keep.
        "artifacts" => "artifacts-app",
        app => app,
    };
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let mut place = format!("{AGENTS_FOLDER}/{app}");
    if !folder.is_empty() {
        place = format!("{place}/{folder}");
    }
    (place, name.to_owned())
}

impl FileStashService {
    /// A page of files, of the agents' part of the Stash or of the rest.
    pub(crate) async fn list_space(
        &self,
        principal: &PrincipalId,
        cursor: Option<&str>,
        limit: Option<usize>,
        folder: Option<&str>,
        in_agents_space: Option<bool>,
    ) -> Result<FilePage, ToolError> {
        self.list_inner(
            principal,
            None,
            cursor,
            limit,
            folder,
            None,
            in_agents_space,
        )
        .await
    }

    /// Whether this folder has a file of this name that stays for good, so that
    /// a new version of it must not start to run out.
    #[cfg(feature = "gateway")]
    pub(crate) async fn stays(
        &self,
        principal: &PrincipalId,
        folder: &str,
        name: &str,
    ) -> Result<bool, ToolError> {
        let key = search_key(name);
        let mut cursor = None;
        loop {
            let page = self
                .list_in_folder(principal, Some(name), cursor.as_deref(), None, Some(folder))
                .await?;
            if let Some(file) = page
                .files
                .iter()
                .find(|file| file.owned && search_key(&file.display_name) == key)
            {
                return Ok(file.expires_at.is_none());
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(false);
            }
        }
    }

    /// Give each file in `answer` the address that opens it in Labby, for a
    /// person who may see it and signs in.
    pub(super) fn with_addresses(&self, principal: &PrincipalId, mut answer: Value) -> Value {
        let Some(origin) = self.runtime.public_url() else {
            return answer;
        };
        let team = principal.as_str().strip_prefix("team:");
        let add = |file: &mut Value| {
            let Some(file) = file.as_object_mut() else {
                return;
            };
            if let (Some(id), true) = (
                file.get("file_id").and_then(Value::as_str),
                file.contains_key("uri"),
            ) {
                let mut query = url::form_urlencoded::Serializer::new(String::new());
                query.append_pair("file", id);
                if let Some(team) = team {
                    query.append_pair("team", team);
                }
                let address = format!("{origin}/stash/?{}", query.finish());
                file.insert("open_url".to_owned(), address.into());
            }
        };
        add(&mut answer);
        if let Some(file) = answer.get_mut("file") {
            add(file);
        }
        if let Some(files) = answer.get_mut("files").and_then(Value::as_array_mut) {
            files.iter_mut().for_each(add);
        }
        answer
    }
}

#[cfg(all(test, target_os = "linux", feature = "gateway"))]
mod tests;
