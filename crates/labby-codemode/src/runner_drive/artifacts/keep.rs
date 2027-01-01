//! A saved artifact on its way to the chat and the host's Stash.

use super::*;

/// What a saved artifact is kept with.
pub(super) struct KeepWith<'a, 'b, H: CodeModeHost> {
    pub(super) broker: &'a CodeModeBroker<'b, H>,
    /// `options.stash` as the script gave it.
    pub(super) stash: Option<Value>,
    pub(super) surface: CodeModeSurface,
}

impl<H: CodeModeHost> KeepWith<'_, '_, H> {
    /// Show the artifact in the chat of a hosted agent, and keep a copy.
    pub(super) async fn keep(
        &self,
        root: &Path,
        receipt: &CodeModeArtifactReceipt,
        choice: crate::StashChoice,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Option<Value> {
        // The chat keeps what it shows, unless the script said where it goes:
        // then that is the one copy, with the end that the script gave it.
        let unsaid = choice == crate::StashChoice::Unsaid;
        let in_chat = self
            .broker
            .artifact_saved
            .as_ref()
            .and_then(|saved| saved(root, &receipt.path, &receipt.content_type, unsaid));
        let (path, kind) = (&receipt.path, &receipt.content_type);
        let mut artifacts =
            crate::file_handles::RunArtifacts::new(root.to_owned(), caller.clone(), scope.clone());
        // Where callers share a subject, nobody can open an artifact by ID. The
        // run that wrote it can still hand it on.
        let written = (receipt.artifact_id.is_none() && (!unsaid || in_chat.is_some()))
            .then(|| artifacts.hand_on(path, kind, &receipt.sha256));
        let id = written.or(receipt.artifact_id.as_deref());
        let kept = self
            .broker
            .keep_artifact(
                in_chat.clone(),
                id,
                path,
                kind,
                choice,
                self.surface,
                scope,
                artifacts,
            )
            .await;
        let Some(id) = in_chat else {
            return kept;
        };
        // The chat saves it beside the run, so it may not be there yet.
        let file = kept.filter(|kept| kept.get("file_id").is_some());
        let mut answer = file.unwrap_or_else(|| {
            json!({"message": "the chat keeps this if it fits the Stash; find the file with stash.list {artifact_id}"})
        });
        answer["artifact_id"] = id.into();
        Some(answer)
    }
}
