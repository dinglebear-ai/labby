//! Host-side file handles for the MCP files extension in Code Mode.
//!
//! A Code Mode script passes a file to an upstream tool as a handle: the id of
//! an artifact it owns. The host opens the artifact, builds the `FileInput`
//! and uploads the bytes as the files-extension client, and saves a file a
//! tool returns as a new artifact. Bytes and targets stay on the host; the
//! script and the model see only handles and their metadata.

use std::path::PathBuf;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt as _;

use crate::artifact_access::unavailable;
use crate::artifacts::{CodeModeArtifactWrite, artifact_max_bytes, write_code_mode_artifact};
use crate::error::ToolError;
use crate::{CodeModeCaller, ToolScope};

/// The `x-mcp-file` descriptor of a parameter schema, following local `$ref`s
/// (`#/...` pointers into `root`, the tool's input schema) the way the
/// TypeScript signatures do, so a parameter shown as a file handle is
/// converted as one.
#[must_use]
pub fn file_descriptor<'a>(
    schema: &'a serde_json::Value,
    root: &'a serde_json::Value,
) -> Option<&'a serde_json::Map<String, serde_json::Value>> {
    let mut schema = schema;
    for _ in 0..8 {
        let object = schema.as_object()?;
        if let Some(descriptor) = object
            .get("x-mcp-file")
            .and_then(serde_json::Value::as_object)
        {
            return Some(descriptor);
        }
        let reference = object.get("$ref").and_then(serde_json::Value::as_str)?;
        schema = crate::schema::resolve_local_ref(root, reference)?;
    }
    None
}

/// Whether `text` is spelled as an artifact id. It need not name one that exists.
#[must_use]
pub fn is_artifact_id(text: &str) -> bool {
    crate::artifact_access::parse_id(text).is_some()
}

/// The artifacts of one Code Mode run, as the host sees them for files.
#[derive(Clone)]
pub struct RunArtifacts {
    root: PathBuf,
    caller: CodeModeCaller,
    scope: ToolScope,
    written: Option<Written>,
    unasked: bool,
}

/// What [`RunArtifacts::open`] opens the artifact by that the run just wrote.
/// No artifact has such an ID.
const WRITTEN: &str = "just-written";

/// An artifact that the run just wrote, whether or not its caller can open it
/// by ID later.
#[derive(Clone)]
struct Written {
    path: PathBuf,
    content_type: String,
    sha256_hex: String,
}

impl std::fmt::Debug for RunArtifacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunArtifacts").finish_non_exhaustive()
    }
}

/// An artifact opened as a file argument.
#[derive(Debug, Clone)]
pub struct ArtifactFile {
    pub artifact_id: String,
    /// Where the bytes are, for the host to stream. Never shown to the run.
    pub path: PathBuf,
    /// The artifact's own file name, for `FileInput.name`.
    pub name: String,
    pub content_type: String,
    pub size: u64,
    /// SHA-256 of the bytes, base64url without padding, as the files
    /// extension spells digests.
    pub sha256: String,
}

/// A file a tool returned, saved as an artifact: what the run gets back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedFile {
    pub artifact_id: Option<String>,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    /// Hex SHA-256, as artifact receipts spell it.
    pub sha256: String,
}

impl RunArtifacts {
    /// The artifacts under a run's artifact root, for `caller` within `scope`.
    #[must_use]
    pub fn new(root: PathBuf, caller: CodeModeCaller, scope: ToolScope) -> Self {
        Self {
            root,
            caller,
            scope,
            written: None,
            unasked: false,
        }
    }

    /// The same artifacts for a save that the host makes by itself, in a place
    /// that nobody chose. It must not change a file that somebody decided about.
    #[must_use]
    pub fn unasked(mut self) -> Self {
        self.unasked = true;
        self
    }

    /// Whether this is for a save in a place that nobody chose.
    #[must_use]
    pub fn is_unasked(&self) -> bool {
        self.unasked
    }

    /// Let the host open what the run just wrote at `path`, by the returned name.
    pub(crate) fn hand_on(
        &mut self,
        path: &str,
        content_type: &str,
        sha256_hex: &str,
    ) -> &'static str {
        self.written = Some(Written {
            path: self.root.join(path),
            content_type: content_type.to_owned(),
            sha256_hex: sha256_hex.to_owned(),
        });
        WRITTEN
    }

    /// Whether this run may save files: read-only runs write no artifacts,
    /// and a caller that can own no artifact could never use the handle.
    #[must_use]
    pub fn can_save(&self) -> bool {
        !self.scope.is_read_only()
            && crate::artifact_access::owner(&self.caller, &self.scope).is_ok()
    }

    /// Largest file the run may save.
    #[must_use]
    pub fn max_bytes(&self) -> u64 {
        artifact_max_bytes() as u64
    }

    /// Open an artifact the caller owns, by id. A missing, foreign or
    /// tampered artifact fails closed, the same way for each.
    ///
    /// # Errors
    ///
    /// `not_found` when the artifact is unavailable to this caller.
    pub async fn open(&self, artifact_id: &str) -> Result<ArtifactFile, ToolError> {
        let (path, content_type, sha256_hex) = match &self.written {
            Some(written) if artifact_id == WRITTEN => {
                let written = written.clone();
                (written.path, written.content_type, written.sha256_hex)
            }
            _ => {
                let store = self.root.parent().ok_or_else(unavailable)?;
                let info = crate::artifact_access::opened_file(
                    store,
                    artifact_id,
                    &self.caller,
                    &self.scope,
                )
                .await?;
                (info.path, info.content_type, info.sha256_hex)
            }
        };
        // Hash the bytes now, so the digest the upstream is told matches the
        // file that will be sent.
        let mut file = tokio::fs::File::open(&path)
            .await
            .map_err(|_| unavailable())?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut total = 0_u64;
        loop {
            let read = file.read(&mut buffer).await.map_err(|_| unavailable())?;
            if read == 0 {
                break;
            }
            total += read as u64;
            hasher.update(&buffer[..read]);
        }
        let digest = hasher.finalize();
        // The digest covers the size too.
        if hex::encode(digest) != sha256_hex {
            return Err(unavailable());
        }
        use base64::Engine as _;
        Ok(ArtifactFile {
            artifact_id: artifact_id.to_owned(),
            name: path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("file")
                .to_owned(),
            path,
            content_type,
            size: total,
            sha256: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest),
        })
    }

    /// Save a downloaded file as a new artifact of this run.
    ///
    /// # Errors
    ///
    /// The artifact store's own errors, or `forbidden` when the run may not
    /// save files.
    pub async fn save(
        &self,
        name: Option<&str>,
        mime_type: &str,
        bytes: &[u8],
    ) -> Result<SavedFile, ToolError> {
        if !self.can_save() {
            return Err(ToolError::Forbidden {
                message: "this Code Mode run cannot save downloaded files".into(),
                required_scopes: vec!["lab".into()],
            });
        }
        use base64::Engine as _;
        let base = safe_base_name(name);
        let path = format!("files/{}-{base}", ulid::Ulid::new());
        // Artifacts store a bare `type/subtype`; keep a parameterized type's
        // essence (`text/plain; charset=utf-8` is `text/plain`) rather than
        // losing it, so the file still matches a later `accept`.
        let essence = mime_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let content_type = crate::artifacts::is_valid_content_type(&essence).then_some(essence);
        let mut receipt = write_code_mode_artifact(
            &self.root,
            &CodeModeArtifactWrite {
                path,
                content: base64::engine::general_purpose::STANDARD.encode(bytes),
                content_type: content_type.or_else(|| Some("application/octet-stream".into())),
                encoding: Some("base64".into()),
            },
            artifact_max_bytes(),
            &crate::artifact_access::retention_owner(&self.caller, &self.scope, &self.root),
        )
        .await?;
        crate::artifact_access::enroll(
            &self.root,
            &mut receipt,
            &self.caller,
            &self.scope,
            crate::artifact_access::Made::Deliberately,
        )
        .await?;
        Ok(SavedFile {
            artifact_id: receipt.artifact_id.clone(),
            name: base,
            mime_type: receipt.content_type.clone(),
            size: receipt.bytes as u64,
            sha256: receipt.sha256.clone(),
        })
    }
}

/// Reduce a server-chosen file name to a safe base name: never a path, no
/// leading dot, only portable characters.
fn safe_base_name(name: Option<&str>) -> String {
    let base = name
        .and_then(|name| name.rsplit(['/', '\\']).next())
        .unwrap_or_default();
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_owned();
    if cleaned.is_empty() || cleaned.chars().all(|ch| ch == '.' || ch == '_') {
        "file".to_owned()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_parameterized_media_type_is_saved_as_its_essence() {
        let store = tempfile::tempdir().unwrap();
        let artifacts = RunArtifacts::new(
            store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            CodeModeCaller::TrustedLocal,
            ToolScope::default(),
        );
        let saved = artifacts
            .save(Some("a.txt"), "Text/Plain; charset=utf-8", b"hi")
            .await
            .expect("saved");
        assert_eq!(saved.mime_type, "text/plain");
        let opened = artifacts.open(&saved.artifact_id.unwrap()).await.unwrap();
        assert_eq!(opened.content_type, "text/plain");
    }

    #[test]
    fn file_descriptors_follow_local_references() {
        let root = serde_json::json!({
            "properties": {
                "direct": {"x-mcp-file": {"maxSize": 1}},
                "byRef": {"$ref": "#/$defs/file"},
                "chained": {"$ref": "#/$defs/alias"},
                "loop": {"$ref": "#/$defs/loop"},
                "plain": {"type": "string"}
            },
            "$defs": {
                "file": {"type": "object", "x-mcp-file": {"accept": ["text/plain"]}},
                "alias": {"$ref": "#/$defs/file"},
                "loop": {"$ref": "#/$defs/loop"}
            }
        });
        let property = |name: &str| &root["properties"][name];
        assert!(file_descriptor(property("direct"), &root).is_some());
        assert_eq!(
            file_descriptor(property("byRef"), &root).unwrap()["accept"][0],
            "text/plain"
        );
        assert!(file_descriptor(property("chained"), &root).is_some());
        assert!(file_descriptor(property("loop"), &root).is_none());
        assert!(file_descriptor(property("plain"), &root).is_none());
    }

    #[test]
    fn server_names_become_safe_base_names() {
        assert_eq!(safe_base_name(Some("../../etc/passwd")), "passwd");
        assert_eq!(safe_base_name(Some("C:\\x\\report.pdf")), "report.pdf");
        assert_eq!(safe_base_name(Some(".bashrc")), "bashrc");
        assert_eq!(safe_base_name(Some("a b;c.txt")), "a_b_c.txt");
        assert_eq!(safe_base_name(Some("..")), "file");
        assert_eq!(safe_base_name(None), "file");
    }

    #[tokio::test]
    async fn a_saved_binary_file_opens_again_with_its_digest() {
        let store = tempfile::tempdir().unwrap();
        let root = store.path().join(ulid::Ulid::new().to_string());
        let caller = CodeModeCaller::TrustedLocal;
        let artifacts = RunArtifacts::new(root, caller, ToolScope::default());
        let bytes = [0_u8, 159, 146, 150, 255];
        let saved = artifacts
            .save(Some("../x.bin"), "application/octet-stream", &bytes)
            .await
            .expect("saved");
        assert_eq!(saved.size, 5);
        assert_eq!(saved.name, "x.bin");
        assert_eq!(saved.sha256, hex::encode(Sha256::digest(bytes)));
        let id = saved.artifact_id.expect("an id");
        let opened = artifacts.open(&id).await.expect("opens");
        assert_eq!(opened.size, 5);
        assert_eq!(tokio::fs::read(&opened.path).await.unwrap(), bytes);
        use base64::Engine as _;
        assert_eq!(
            opened.sha256,
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
        );
        assert!(
            artifacts
                .open("01ARZ3NDEKTSV4RRFFQ69G5FAV:01ARZ3NDEKTSV4RRFFQ69G5FAV")
                .await
                .is_err()
        );
    }
}
