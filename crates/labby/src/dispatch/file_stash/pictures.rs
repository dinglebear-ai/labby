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
fn picture_type(bytes: &[u8]) -> Option<&'static str> {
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

impl FileStashService {
    pub(super) async fn view(
        &self,
        principal: &PrincipalId,
        file_id: &str,
    ) -> Result<PictureView, ToolError> {
        let size = self.metadata(principal, file_id).await?.size_bytes;
        if size > MAX_PICTURE_BYTES {
            return Err(service_error(
                "quota_exceeded",
                "stash.view shows pictures of at most 3.75 MB; save a smaller copy, or read the file by its URI",
            ));
        }
        let (file, blob) = self.open_download(principal, file_id, true).await?;
        let mut bytes = Vec::with_capacity(usize::try_from(blob.size).unwrap_or_default());
        blob.take(MAX_PICTURE_BYTES)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| service_error("service_unavailable", "File Stash operation failed"))?;
        let mime_type = picture_type(&bytes).ok_or_else(|| {
            invalid_because(
                "file_id",
                "is not a PNG, JPEG, GIF, or WebP picture; read the file by its URI instead",
            )
        })?;
        Ok(PictureView {
            file,
            mime_type,
            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
        })
    }
}

/// Take the picture out of a `stash.view` result, as its type and base64.
pub(crate) fn take_picture(result: &mut Value) -> Option<(String, String)> {
    let result = result.as_object_mut()?;
    let Value::String(data) = result.remove("data")? else {
        return None;
    };
    let mime_type = result.get("mime_type")?.as_str()?.to_owned();
    Some((mime_type, data))
}
