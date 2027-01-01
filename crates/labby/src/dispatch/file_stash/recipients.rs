//! Finding the person to share a file with.

use super::*;
use crate::access::FileStashRecipient;

/// Most people one search finds.
const MOST: usize = 20;
const LEAST_CHARS: usize = 3;
const MOST_BYTES: usize = 128;

pub(super) const PARAMS: &[ParamSpec] = &[ParamSpec {
    name: "query",
    ty: "string",
    required: true,
    description: "Part of the person's name, at least 3 characters",
}];

impl FileStashService {
    /// People of the caller's organization whose name has `query` in it.
    pub(crate) async fn recipients(
        &self,
        principal: &PrincipalId,
        query: &str,
    ) -> Result<Vec<FileStashRecipient>, ToolError> {
        let query = query.trim();
        if query.chars().count() < LEAST_CHARS || query.len() > MOST_BYTES {
            return Err(invalid_because(
                "query",
                format!("must be from {LEAST_CHARS} characters to {MOST_BYTES} bytes"),
            ));
        }
        if principal.as_str().starts_with("team:") {
            return Err(invalid_because(
                "owner_kind",
                "people are found from a person's own Stash, not a Team's",
            ));
        }
        let store = self
            .access_runtime
            .store()
            .await
            .map_err(|_| service_error("service_unavailable", "File Stash operation failed"))?;
        store
            .search_file_stash_recipients(
                principal.clone(),
                query.to_owned(),
                MOST,
                self.runtime.database_deadline(),
            )
            .await
            .map_err(|error| {
                let late = error.to_string().contains("deadline exceeded");
                let kind = if late { "busy" } else { "service_unavailable" };
                service_error(kind, "File Stash operation failed")
            })
    }
}
