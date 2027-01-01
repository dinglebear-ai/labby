//! Pictures an agent looks at, rather than bytes it handles.

use super::*;
use base64::Engine as _;
use tokio::io::AsyncReadExt as _;

/// Largest picture `stash.view` hands over: 5 MB once encoded, which is as much
/// as models take in one picture.
const MAX_PICTURE_BYTES: u64 = 3_750_000;

#[derive(Serialize)]
pub(crate) struct PictureView {
    pub file: FileView,
    pub mime_type: &'static str,
    /// The picture as base64. The MCP adapter takes it out of the result and
    /// sends it as a picture.
    pub data: String,
}

/// The type of a picture that models can look at, from its first bytes. The
/// stored type is only what the saver said, and a wrong one makes the model's
/// whole request fail.
pub(super) fn picture_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        _ => None,
    }
}

pub(super) fn check_picture_size(size: u64, action: &str) -> Result<(), ToolError> {
    if size <= MAX_PICTURE_BYTES {
        return Ok(());
    }
    Err(service_error(
        "quota_exceeded",
        &format!(
            "{action} shows pictures of at most 3.75 MB; save a smaller copy, or read the file by its URI"
        ),
    ))
}

impl FileStashService {
    pub(super) async fn view(
        &self,
        principal: &PrincipalId,
        file_id: &str,
    ) -> Result<PictureView, ToolError> {
        let (file, mime_type, bytes) = self
            .picture(principal, file_id, "stash.view", "file_id")
            .await?;
        Ok(PictureView {
            file,
            mime_type,
            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
        })
    }

    /// Read a whole picture that `principal` may read, for `action`, which
    /// named it in `param`. The file is closed again before this returns, so
    /// that two pictures are never open at once.
    pub(super) async fn picture(
        &self,
        principal: &PrincipalId,
        file_id: &str,
        action: &str,
        param: &str,
    ) -> Result<(FileView, &'static str, Vec<u8>), ToolError> {
        check_picture_size(self.metadata(principal, file_id).await?.size_bytes, action)?;
        let (file, blob) = self.open_download(principal, file_id, true).await?;
        // A larger version may have been saved since: half of it is no picture.
        check_picture_size(blob.size, action)?;
        let mut bytes = Vec::with_capacity(usize::try_from(blob.size).unwrap_or_default());
        blob.take(MAX_PICTURE_BYTES)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| service_error("service_unavailable", "File Stash operation failed"))?;
        let mime_type = picture_type(&bytes).ok_or_else(|| {
            invalid_because(
                param,
                "is not a PNG, JPEG, GIF, or WebP picture; read the file by its URI instead",
            )
        })?;
        Ok((file, mime_type, bytes))
    }
}

/// Whether `action` answers with pictures for the agent to look at.
pub(crate) fn shows_pictures(action: &str) -> bool {
    matches!(action, "stash.view" | "stash.compare")
}

/// Take the pictures out of a `stash.view` or `stash.compare` result, each as
/// its type and base64, in the order the agent should see them.
pub(crate) fn take_pictures(result: &mut Value) -> Vec<(String, String)> {
    let Some(result) = result.as_object_mut() else {
        return Vec::new();
    };
    if let Some(pictures) = result.remove("pictures") {
        let Value::Array(pictures) = pictures else {
            return Vec::new();
        };
        return pictures
            .into_iter()
            .filter_map(|picture| {
                let Value::Object(mut picture) = picture else {
                    return None;
                };
                match (picture.remove("mime_type"), picture.remove("data")) {
                    (Some(Value::String(mime_type)), Some(Value::String(data))) => {
                        Some((mime_type, data))
                    }
                    _ => None,
                }
            })
            .collect();
    }
    let Some(Value::String(data)) = result.remove("data") else {
        return Vec::new();
    };
    result
        .get("mime_type")
        .and_then(Value::as_str)
        .map(|mime_type| vec![(mime_type.to_owned(), data)])
        .unwrap_or_default()
}
