//! Where what an agent makes in Code Mode goes in the Stash.

use labby_codemode::{ArtifactToKeep, StashChoice};
use rmcp::model::CallToolResponse;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, model::Implementation};
use serde_json::{Map, Value};

use crate::dispatch::error::ToolError;
use crate::dispatch::file_stash::{AGENTS_SECONDS, agents_place};
use crate::mcp::context::verified_identity_from_extensions;
use crate::mcp::server::LabMcpServer;

impl LabMcpServer {
    /// Whose Stash a `stash.save_file` that names no owner saves in.
    async fn saving_principal(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<crate::access::FileStashOwnerAuthorization, ToolError> {
        let identity = verified_identity_from_extensions(&context.extensions)
            .cloned()
            .ok_or_else(super::forbidden)?;
        let (kind, id) = self.route_stash_owner(None, None)?;
        crate::dispatch::file_stash::authorize_owner(
            &self.access_runtime,
            identity,
            self.authority_ceiling(context)?,
            kind,
            id,
            "stash.save_file",
        )
        .await
    }

    /// The file that holds what a hosted chat kept as artifact `id`. The chat
    /// saves beside the run, so this waits a moment for a new one.
    pub(crate) async fn chat_artifact(
        &self,
        id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<Value>, ToolError> {
        for wait in [0, 100, 200, 400, 800] {
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            let params = serde_json::json!({"artifact_id": id, "limit": 1});
            let found = self
                .dispatch_caller_bound_service("stash", "stash.list", params, context)
                .await?;
            if let Some(file) = found.pointer("/files/0") {
                return Ok(Some(told(file)));
            }
        }
        Ok(None)
    }

    /// The `stash.save_file` parameters that keep this artifact, or `None` when
    /// it has no place and nobody asked for one.
    pub(crate) async fn artifact_place(
        &self,
        keep: &ArtifactToKeep,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<Value>, ToolError> {
        let (folder, expires) = match &keep.choice {
            StashChoice::No => return Ok(None),
            // A Team's Stash is for all of its members, so nothing goes there
            // that nobody meant to share. A loadout that lists its files cannot
            // hold a new one.
            StashChoice::Unsaid
                if self.route_scope.bound_team_id().is_some()
                    || self.route_scope.only_files().is_some() =>
            {
                return Ok(None);
            }
            StashChoice::Unsaid => (None, None),
            StashChoice::Yes {
                folder,
                expires_in_seconds,
            } => (folder.clone(), *expires_in_seconds),
        };
        let mut params = Map::from_iter([
            ("artifact".to_owned(), keep.artifact_id.clone().into()),
            ("content_type".to_owned(), keep.content_type.clone().into()),
        ]);
        let (folder, name, expires) = match folder {
            Some(folder) => {
                let name = keep.path.rsplit('/').next().unwrap_or(&keep.path);
                (folder, name.to_owned(), expires)
            }
            None => {
                let app = context
                    .client_info()
                    .filter(|app| *app != Implementation::default())
                    .map(|app| app.name);
                let (folder, name) = agents_place(app.as_deref(), &keep.path);
                let owner = self.saving_principal(context).await?;
                let name = self
                    .file_stash_service()
                    .unasked_name(&owner, &folder, &name)
                    .await?;
                (folder, name, Some(expires.unwrap_or(AGENTS_SECONDS)))
            }
        };
        params.insert("folder".to_owned(), folder.into());
        params.insert("filename".to_owned(), name.into());
        if let Some(seconds) = expires {
            params.insert("expires_in_seconds".to_owned(), seconds.into());
        }
        Ok(Some(Value::Object(params)))
    }
}

/// What a script is told of the kept file, from the answer of `stash.save_file`.
pub(crate) fn kept_answer(answer: CallToolResponse) -> Result<Value, ToolError> {
    let unexpected = || ToolError::internal_message("a Stash save gave no file");
    let CallToolResponse::Complete(result) = answer else {
        return Err(unexpected());
    };
    let answer = result.structured_content.ok_or_else(unexpected)?;
    if result.is_error == Some(true) {
        let error = answer.get("error").unwrap_or(&answer);
        let text = |key: &str| error.get(key).and_then(Value::as_str);
        return Err(ToolError::Sdk {
            sdk_kind: text("kind").unwrap_or("internal_error").to_owned(),
            message: text("message").unwrap_or("the Stash refused it").to_owned(),
        });
    }
    let file = answer.get("data").unwrap_or(&answer);
    if file.get("file_id").is_some() {
        Ok(told(file))
    } else {
        Err(unexpected())
    }
}

/// What a script is told of a file.
fn told(file: &Value) -> Value {
    [
        "file_id",
        "uri",
        "open_url",
        "folder",
        "display_name",
        "expires_at",
    ]
    .into_iter()
    .filter_map(|key| Some((key.to_owned(), file.get(key)?.clone())))
    .collect::<Map<String, Value>>()
    .into()
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
