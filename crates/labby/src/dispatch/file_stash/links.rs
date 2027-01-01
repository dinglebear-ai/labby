//! One-time links: a secret address that takes or gives one file, once, without
//! signing in. They let a sandbox with nothing but `curl` move a file as it is.

use super::*;
use crate::file_stash::{LinkTarget, StashLink, UploadMetadata};

/// Where links are served, below Labby's public address.
const LINK_PATH: &str = "/stash-links";
const DEFAULT_LINK_SECONDS: u64 = 600;
const MAX_LINK_SECONDS: u64 = 3_600;
/// How long a small upload may take before it is stored without a look at what
/// it says.
const LOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The start of an upload of `declared` bytes: all of it, unless it takes too
/// long or fails. What is left stays in `reader`.
async fn first_bytes<R: AsyncRead + Unpin>(
    reader: &mut R,
    declared: u64,
    cancel: &CancellationToken,
) -> Vec<u8> {
    use tokio::io::AsyncReadExt as _;
    let mut start = Vec::new();
    let mut chunk = vec![0_u8; 16 * 1024];
    let read_all = async {
        while (start.len() as u64) < declared {
            match reader.read(&mut chunk).await {
                Ok(read) if read > 0 => start.extend_from_slice(&chunk[..read]),
                _ => break,
            }
        }
    };
    tokio::select! {
        () = cancel.cancelled() => {}
        _ = tokio::time::timeout(LOOK_TIMEOUT, read_all) => {}
    }
    start
}

const VALID_FOR_PARAM: ParamSpec = ParamSpec {
    name: "valid_for_seconds",
    ty: "integer",
    required: false,
    description: "How long the link works if unused, from 60 to 3600; defaults to 600",
};
pub(super) const UPLOAD_LINK_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "filename",
        ty: "string",
        required: true,
        description: "Display filename the upload is saved under",
    },
    documents::FOLDER_PARAM,
    files::CONTENT_TYPE_PARAM,
    files::EXPIRES_IN_PARAM,
    files::SAVED_BY_PARAM,
    ParamSpec {
        name: "max_bytes",
        ty: "integer",
        required: false,
        description: "Largest upload the link takes; defaults to the largest file the stash takes",
    },
    VALID_FOR_PARAM,
];
pub(super) const DOWNLOAD_LINK_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Your own file to download",
    },
    VALID_FOR_PARAM,
];

#[derive(Debug, Serialize)]
pub(crate) struct LinkView {
    /// Whoever has this address can use it. Treat it as a password.
    pub url: String,
    pub method: &'static str,
    pub expires_at: i64,
    pub command: String,
}

/// A link that was used up, with what it takes to put it back.
pub(crate) struct TakenLink {
    pub(crate) link: StashLink,
    token: String,
}

impl FileStashService {
    pub(super) async fn upload_link(
        &self,
        owner: &PrincipalId,
        filename: &str,
        content_type: Option<&str>,
        filing: UploadMetadata,
        max_bytes: Option<u64>,
        valid_for: Option<u64>,
    ) -> Result<LinkView, ToolError> {
        let (display_name, _) = normalize_name(filename)?;
        let largest = self.runtime.max_file_bytes();
        let max_bytes = max_bytes.unwrap_or(largest);
        if max_bytes == 0 || max_bytes > largest {
            return Err(invalid_because(
                "max_bytes",
                format!("must be from 1 to {largest}"),
            ));
        }
        self.create_link(
            owner,
            LinkTarget::Upload {
                content_type: content_type
                    .map(|named| stored_type(Some(named), &display_name))
                    .transpose()?,
                display_name,
                folder: normalize_folder(&filing.folder)?,
                retain_seconds: filing.retain_seconds,
                saved_by: filing.saved_by,
                max_bytes,
            },
            valid_for,
        )
        .await
    }

    pub(super) async fn download_link(
        &self,
        owner: &PrincipalId,
        file_id: &str,
        valid_for: Option<u64>,
    ) -> Result<LinkView, ToolError> {
        // A file shared with the caller stays theirs to read, not to pass on.
        if !self.metadata(owner, file_id).await?.owned {
            return Err(invalid_because(
                "file_id",
                "a download link can be made only for your own file",
            ));
        }
        self.create_link(
            owner,
            LinkTarget::Download {
                file_id: file_id.to_owned(),
            },
            valid_for,
        )
        .await
    }

    async fn create_link(
        &self,
        owner: &PrincipalId,
        target: LinkTarget,
        valid_for: Option<u64>,
    ) -> Result<LinkView, ToolError> {
        let valid_for = valid_for.unwrap_or(DEFAULT_LINK_SECONDS);
        if !(60..=MAX_LINK_SECONDS).contains(&valid_for) {
            return Err(invalid_because(
                "valid_for_seconds",
                format!("must be from 60 to {MAX_LINK_SECONDS}"),
            ));
        }
        let origin = self.runtime.public_url().ok_or_else(|| {
            service_error(
                "service_unavailable",
                "one-time links need Labby's public address; set LABBY_PUBLIC_URL",
            )
        })?;
        // Using a link checks its owner again, and only a person can be checked
        // without someone signed in.
        self.access_runtime
            .resolve_active_file_stash_recipient(owner.as_str().to_owned())
            .await
            .map_err(|_| {
                invalid_because("owner_kind", "one-time links work only in a personal stash")
            })?;
        let expires_at = i64::try_from(unix_millis()? / 1_000 + valid_for).unwrap_or(i64::MAX);
        let upload = matches!(target, LinkTarget::Upload { .. });
        let (store, _) = self.stores().await?;
        let token = store
            .create_link(StashLink {
                owner_principal_id: owner.as_str().to_owned(),
                target,
                expires_at,
            })
            .await
            .map_err(map_error)?;
        let url = format!("{origin}{LINK_PATH}/{token}");
        Ok(LinkView {
            method: if upload { "PUT" } else { "GET" },
            command: if upload {
                format!("curl -fsST FILE '{url}'")
            } else {
                format!("curl -fsSOJ '{url}'")
            },
            url,
            expires_at,
        })
    }

    /// Look at a link without using it.
    pub(crate) async fn find_link(&self, token: &str) -> Result<StashLink, ToolError> {
        let (store, _) = self.stores().await?;
        store.find_link(token).await.map_err(map_error)
    }

    /// Use a link up on behalf of whoever sent `token`, after checking that its
    /// owner may still use the stash.
    pub(crate) async fn take_link(
        &self,
        token: &str,
    ) -> Result<
        (
            TakenLink,
            PrincipalId,
            crate::access::ActiveFileStashPrincipalLease,
        ),
        ToolError,
    > {
        let (store, _) = self.stores().await?;
        let link = store.take_link(token).await.map_err(map_error)?;
        let owner = link.owner_principal_id.clone();
        let taken = TakenLink {
            link,
            token: token.to_owned(),
        };
        match self
            .access_runtime
            .resolve_active_file_stash_recipient(owner)
            .await
        {
            Ok((owner, lease)) => Ok((taken, owner, lease)),
            Err(error) => {
                // Nothing moved. The next use checks the owner again.
                self.return_link(taken).await;
                Err(map_principal_resolution(error))
            }
        }
    }

    /// Give a link back after a transfer that stored or sent nothing, so that
    /// the sender can try again while it lasts.
    pub(crate) async fn return_link(&self, taken: TakenLink) {
        let returned = match self.stores().await {
            Ok((store, _)) => store
                .restore_link(&taken.token, taken.link)
                .await
                .map_err(map_error),
            Err(error) => Err(error),
        };
        if let Err(error) = returned {
            tracing::warn!(
                kind = error.kind(),
                "file stash one-time link was not given back"
            );
        }
    }

    /// Store an upload that came through a link.
    pub(crate) async fn receive_link_upload<R: AsyncRead + Unpin>(
        &self,
        owner: &PrincipalId,
        link: &StashLink,
        header_type: Option<&str>,
        declared: u64,
        mut reader: R,
        cancel: CancellationToken,
    ) -> Result<FileView, ToolError> {
        let LinkTarget::Upload {
            display_name,
            folder,
            content_type,
            retain_seconds,
            saved_by,
            ..
        } = &link.target
        else {
            return Err(map_error(FileStashStoreError::NotFound));
        };
        let content_type = match content_type {
            Some(content_type) => content_type.clone(),
            None => stored_type(uploaded_type(header_type).as_deref(), display_name)?,
        };
        // Only UTF-8 may be stored as the text that `stash.read_text` pages
        // through, and only the bytes can show that.
        let mut start = Vec::new();
        let document = files::document_type(display_name, declared)
            .filter(|_| content_type == "application/octet-stream");
        let content_type = match document {
            Some(document) => {
                start = first_bytes(&mut reader, declared, &cancel).await;
                let whole = start.len() as u64 == declared;
                if whole && std::str::from_utf8(&start).is_ok() {
                    document
                } else {
                    content_type
                }
            }
            None => content_type,
        };
        let reader = tokio::io::AsyncReadExt::chain(std::io::Cursor::new(start), reader);
        let (reservation, admission) = self
            .reserve_document_upload(
                owner,
                display_name,
                declared,
                UploadMetadata {
                    folder: folder.clone(),
                    content_type,
                    retain_seconds: *retain_seconds,
                    saved_by: saved_by.clone(),
                    // Whoever holds a link may add a file, never change one.
                    replace: false,
                },
            )
            .await?;
        let file_id = self
            .finalize_upload(reservation, admission, reader, cancel)
            .await?;
        self.metadata(owner, &file_id).await
    }
}
