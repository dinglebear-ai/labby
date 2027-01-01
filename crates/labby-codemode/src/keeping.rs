//! Keeping what a run saves in the host's Stash, in the same step.

use std::time::Duration;

use serde_json::{Value, json};

use crate::broker::CodeModeBroker;
use crate::error::ToolError;
use crate::file_handles::RunArtifacts;
use crate::host::CodeModeHost;
use crate::{CodeModeSurface, ToolScope};

/// Longest that keeping a copy may hold up the script that saved the artifact.
const KEEP_TIMEOUT: Duration = Duration::from_secs(10);
const UNASKED_TIMEOUT: Duration = Duration::from_secs(3);

/// What a script said about the Stash when it saved an artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashChoice {
    /// Nothing: the host keeps a copy where it has a place for one.
    Unsaid,
    /// Not in the Stash.
    No,
    /// In the Stash. A failure is then told to the script.
    Yes {
        /// The Stash folder; `None` is the host's own place for what agents make.
        folder: Option<String>,
        /// Delete the copy by itself this long after saving.
        expires_in_seconds: Option<u64>,
    },
}

/// An artifact to copy to the host's Stash.
#[derive(Debug, Clone)]
pub struct ArtifactToKeep {
    /// What [`RunArtifacts::open`] opens it by.
    pub artifact_id: String,
    /// Where the run saved it, such as `reports/week.html`.
    pub path: String,
    pub content_type: String,
    pub choice: StashChoice,
    /// The ID that the chat of a hosted agent keeps it by already. The host then
    /// only says where that copy is.
    pub in_chat: Option<String>,
}

impl StashChoice {
    /// Read `options.stash` of `writeArtifact`.
    ///
    /// # Errors
    ///
    /// `invalid_param` for anything but a boolean or
    /// `{folder?, expires_in_seconds?}`.
    pub(crate) fn parse(raw: Option<&Value>) -> Result<Self, ToolError> {
        let invalid = |message: &str| ToolError::InvalidParam {
            message: format!("writeArtifact options.stash {message}"),
            param: "stash".into(),
        };
        let object = match raw {
            None | Some(Value::Null) => return Ok(Self::Unsaid),
            Some(Value::Bool(false)) => return Ok(Self::No),
            Some(Value::Bool(true)) => {
                return Ok(Self::Yes {
                    folder: None,
                    expires_in_seconds: None,
                });
            }
            Some(Value::Object(object)) => object,
            Some(_) => return Err(invalid("must be true, false, or an object")),
        };
        if let Some(unknown) = object
            .keys()
            .find(|key| !matches!(key.as_str(), "folder" | "expires_in_seconds"))
        {
            return Err(invalid(&format!(
                "has no `{}`; it takes folder and expires_in_seconds",
                crate::display_name(unknown)
            )));
        }
        Ok(Self::Yes {
            folder: object
                .get("folder")
                .map(|folder| folder.as_str().map(str::to_owned))
                .map(|folder| folder.ok_or_else(|| invalid("folder must be a string")))
                .transpose()?,
            expires_in_seconds: object
                .get("expires_in_seconds")
                .map(Value::as_u64)
                .map(|seconds| {
                    seconds.ok_or_else(|| invalid("expires_in_seconds must be a whole number"))
                })
                .transpose()?,
        })
    }
}

/// Why an artifact that should be in the Stash is not. The artifact itself is
/// saved all the same, so this never fails the write.
fn not_kept(error: &ToolError) -> Value {
    json!({"error": {"kind": error.kind(), "message": error.user_message()}})
}

impl<H: CodeModeHost> CodeModeBroker<'_, H> {
    /// Keep a saved artifact in the host's Stash, and say where. `None` when
    /// it was not to be kept, or nobody asked and the host has no place for it.
    pub(crate) async fn keep_artifact(
        &self,
        in_chat: Option<String>,
        artifact_id: Option<&str>,
        path: &str,
        content_type: &str,
        choice: StashChoice,
        surface: CodeModeSurface,
        scope: &ToolScope,
        artifacts: RunArtifacts,
    ) -> Option<Value> {
        if choice == StashChoice::No {
            return None;
        }
        let asked = choice != StashChoice::Unsaid;
        let (Some(host), Some(artifact_id)) = (self.host, artifact_id) else {
            return asked.then(|| {
                not_kept(&ToolError::Sdk {
                    sdk_kind: "not_found".into(),
                    message: "this run has no Stash to keep the artifact in".into(),
                })
            });
        };
        let keep = ArtifactToKeep {
            artifact_id: artifact_id.to_owned(),
            path: path.to_owned(),
            content_type: content_type.to_owned(),
            choice,
            in_chat,
        };
        // Nothing else in the run goes on meanwhile, so what nobody asked for
        // gets less time.
        let longest = if asked { KEEP_TIMEOUT } else { UNASKED_TIMEOUT };
        let kept =
            tokio::time::timeout(longest, host.keep_artifact(keep, surface, scope, artifacts))
                .await
                .unwrap_or_else(|_| {
                    Err(ToolError::Sdk {
                sdk_kind: "timeout".into(),
                message: "the Stash took too long; look for the file there before saving it again"
                    .into(),
            })
                });
        match kept {
            Ok(kept) => kept,
            Err(error) => {
                tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "artifact.keep",
                    kind = error.kind(),
                    asked,
                    "an artifact was not kept in the Stash"
                );
                Some(not_kept(&error))
            }
        }
    }
}

#[cfg(test)]
mod tests;
