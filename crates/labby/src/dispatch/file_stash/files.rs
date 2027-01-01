//! Files stored as they are: any type, any bytes, with an optional lifetime.

use super::*;
use crate::file_stash::UploadMetadata;
use base64::Engine as _;

/// Largest file one action call carries. Matches the largest Code Mode
/// artifact, so any artifact can be saved.
pub(crate) const MAX_INLINE_FILE_BYTES: usize = 8 * 1024 * 1024;
const OCTET_STREAM: &str = "application/octet-stream";
const MIN_LIFETIME_SECONDS: u64 = 60;
const MAX_LIFETIME_SECONDS: u64 = 365 * 24 * 60 * 60;

pub(crate) const EXPIRES_IN_PARAM: ParamSpec = ParamSpec {
    name: "expires_in_seconds",
    ty: "integer",
    required: false,
    description: "Delete the file by itself this long after saving, from 60 to 31536000. Omit to keep it, except in a folder named temp or something-temp, where files go after 7 days. Set only when saving",
};
pub(crate) const SAVED_BY_PARAM: ParamSpec = ParamSpec {
    name: "saved_by",
    ty: "string",
    required: false,
    description: "The agent, chat, or task this file is from, so that its owner can tell files apart",
};
/// How long a file stays in a temp folder when its saver did not say.
pub(crate) const TEMP_FOLDER_SECONDS: u32 = 7 * 24 * 60 * 60;
const MAX_SAVER_BYTES: usize = 200;
pub(super) const CONTENT_TYPE_PARAM: ParamSpec = ParamSpec {
    name: "content_type",
    ty: "string",
    required: false,
    description: "Media type, such as image/png; taken from the filename when omitted",
};
pub(super) const SAVE_FILE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "filename",
        ty: "string",
        required: false,
        description: "Display filename; required with data, defaults to the artifact's own name",
    },
    ParamSpec {
        name: "artifact",
        ty: "string",
        required: false,
        description: "ID of a Code Mode artifact to save byte for byte; only inside Code Mode",
    },
    ParamSpec {
        name: "data",
        ty: "string",
        required: false,
        description: "A small file made in a script, as base64, at most 8 MiB decoded; give this or artifact. Use stash.upload_link for a file on a disk",
    },
    CONTENT_TYPE_PARAM,
    documents::FOLDER_PARAM,
    EXPIRES_IN_PARAM,
    SAVED_BY_PARAM,
    versions::REPLACE_PARAM,
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

/// Read `expires_in_seconds`, or any other lifetime with the same bounds.
pub(crate) fn lifetime(seconds: Option<u64>, param: &str) -> Result<Option<u32>, ToolError> {
    seconds
        .map(|seconds| {
            u32::try_from(seconds)
                .ok()
                .filter(|_| (MIN_LIFETIME_SECONDS..=MAX_LIFETIME_SECONDS).contains(&seconds))
                .ok_or_else(|| {
                    invalid_because(
                        param,
                        format!(
                            "must be from {MIN_LIFETIME_SECONDS} to {MAX_LIFETIME_SECONDS} seconds"
                        ),
                    )
                })
        })
        .transpose()
}

/// Who a file is from: what the saver calls itself and the app it saved with,
/// as far as either is known. Only a label; nothing is decided by it.
pub(crate) fn saver(named: Option<&str>, app: Option<&str>) -> Result<Option<String>, ToolError> {
    let named = named.map(str::trim).filter(|named| !named.is_empty());
    if named
        .is_some_and(|named| named.len() > MAX_SAVER_BYTES || named.chars().any(char::is_control))
    {
        return Err(invalid_because(
            "saved_by",
            format!("must be one line of at most {MAX_SAVER_BYTES} bytes"),
        ));
    }
    let app = app.map(str::trim).filter(|app| {
        !app.is_empty() && app.len() <= MAX_SAVER_BYTES && !app.chars().any(char::is_control)
    });
    Ok(match (named, app) {
        (Some(named), Some(app)) => Some(format!("{named} ({app})"))
            .filter(|both| both.len() <= MAX_SAVER_BYTES)
            .or_else(|| Some(named.to_owned())),
        (named, app) => named.or(app).map(str::to_owned),
    })
}

/// `raw` as a bare lowercase `type/subtype`, without parameters.
fn media_type(raw: &str) -> Option<String> {
    let essence = raw.split(';').next()?.trim().to_ascii_lowercase();
    let (kind, subtype) = essence.split_once('/')?;
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
    };
    (essence.len() <= 127 && token(kind) && token(subtype)).then_some(essence)
}

/// The type to store for a file: what the caller named, else what its name
/// says. `text/plain` and `text/markdown` mark a document that `save_text`
/// checked, so bytes that were not checked are never stored as one.
pub(crate) fn stored_type(named: Option<&str>, filename: &str) -> Result<String, ToolError> {
    let named = named
        .map(|raw| {
            media_type(raw).ok_or_else(|| {
                invalid_because("content_type", "must be a media type such as image/png")
            })
        })
        .transpose()?
        .filter(|named| named != OCTET_STREAM);
    let stored = named
        .or_else(|| {
            mime_guess::from_path(filename)
                .first_raw()
                .and_then(media_type)
        })
        .unwrap_or_else(|| OCTET_STREAM.to_owned());
    Ok(if documents::is_document_type(&stored) {
        OCTET_STREAM.to_owned()
    } else {
        stored
    })
}

/// The document type that `filename` stands for, if a file of this size can be
/// one.
pub(super) fn document_type(filename: &str, size: u64) -> Option<String> {
    mime_guess::from_path(filename)
        .first_raw()
        .and_then(media_type)
        .filter(|named| documents::is_document_type(named) && size <= MAX_DOCUMENT_BYTES as u64)
}

/// The type an HTTP upload declares, if it says anything about the file. The
/// two form types are what clients send when nobody chose a type.
pub(crate) fn uploaded_type(header: Option<&str>) -> Option<String> {
    header.and_then(media_type).filter(|named| {
        !matches!(
            named.as_str(),
            "application/x-www-form-urlencoded" | "multipart/form-data"
        )
    })
}

impl FileStashService {
    /// Store `bytes` as they are. A small UTF-8 file named as plain text or
    /// Markdown becomes a document that `stash.read_text` can page through.
    pub(crate) async fn save_bytes(
        &self,
        principal: &PrincipalId,
        filename: &str,
        bytes: &[u8],
        content_type: Option<&str>,
        filing: UploadMetadata,
    ) -> Result<FileView, ToolError> {
        if bytes.len() > MAX_INLINE_FILE_BYTES {
            return Err(service_error(
                "quota_exceeded",
                "stash.save_file takes at most 8 MiB; use stash.upload_link for a larger file",
            ));
        }
        let document = content_type
            .map_or_else(
                || {
                    mime_guess::from_path(filename)
                        .first_raw()
                        .and_then(media_type)
                },
                media_type,
            )
            .filter(|named| {
                documents::is_document_type(named)
                    && bytes.len() <= MAX_DOCUMENT_BYTES
                    && std::str::from_utf8(bytes).is_ok()
            });
        let content_type = match document {
            Some(document) => document,
            None => stored_type(content_type, filename)?,
        };
        let (reservation, admission) = self
            .reserve_document_upload(
                principal,
                filename,
                bytes.len() as u64,
                UploadMetadata {
                    content_type,
                    ..filing
                },
            )
            .await?;
        let blob_key = reservation.upload_id.clone();
        let file_id = self
            .finalize_upload(reservation, admission, bytes, CancellationToken::new())
            .await?;
        let file = self.metadata(principal, &file_id).await?;
        Ok(FileView {
            saved_content: Some(SavedContent { file_id, blob_key }),
            ..file
        })
    }

    pub(super) async fn save_file(
        &self,
        principal: &PrincipalId,
        filename: &str,
        data: &str,
        content_type: Option<&str>,
        filing: UploadMetadata,
    ) -> Result<FileView, ToolError> {
        // Tools wrap base64 in lines, and browsers put `data:` before it.
        let bytes = encoded::bare(data)
            .and_then(|data| encoded::decode_given(&data))
            .ok_or_else(|| invalid_because("data", "must be whole base64, with its padding"))?;
        self.save_bytes(principal, filename, &bytes, content_type, filing)
            .await
    }
}

/// Fill in `data`, and the filename and type if they were left out, from an
/// opened Code Mode artifact.
pub(crate) fn with_artifact(
    mut params: Value,
    name: &str,
    content_type: &str,
    bytes: &[u8],
) -> Value {
    if let Some(params) = params.as_object_mut() {
        params.remove("artifact");
        params.insert(
            "data".to_owned(),
            base64::engine::general_purpose::STANDARD
                .encode(bytes)
                .into(),
        );
        params
            .entry("filename")
            .or_insert_with(|| Value::from(name));
        params
            .entry("content_type")
            .or_insert_with(|| Value::from(content_type));
    }
    params
}
