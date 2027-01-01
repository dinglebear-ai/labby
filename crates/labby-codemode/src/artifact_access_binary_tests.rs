//! Base64 writes, and paging binary artifacts back.

use crate::artifact_access::Made;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::super::{dispatch_at, enroll, retention_owner};
use crate::artifacts::{CodeModeArtifactReceipt, CodeModeArtifactWrite, write_code_mode_artifact};
use crate::error::ToolError;
use crate::{CodeModeCaller, ToolScope};

const CALLER: CodeModeCaller = CodeModeCaller::TrustedLocal;

async fn write(
    root: &std::path::Path,
    path: &str,
    content: &str,
    encoding: Option<&str>,
) -> Result<CodeModeArtifactReceipt, ToolError> {
    let scope = ToolScope::default();
    let mut receipt = write_code_mode_artifact(
        root,
        &CodeModeArtifactWrite {
            path: path.into(),
            content: content.into(),
            content_type: None,
            encoding: encoding.map(Into::into),
        },
        1024,
        &retention_owner(&CALLER, &scope, root),
    )
    .await?;
    enroll(root, &mut receipt, &CALLER, &scope, Made::Deliberately).await?;
    Ok(receipt)
}

#[tokio::test]
async fn binary_artifacts_page_by_file_bytes_after_one_verification() {
    let store = tempfile::tempdir().unwrap();
    let root = store.path().join(ulid::Ulid::new().to_string());
    let read = async |id: &str, options: Value| {
        let mut params = options;
        params["artifact_id"] = json!(id);
        dispatch_at(
            store.path(),
            "read_artifact",
            &params,
            &CALLER,
            &ToolScope::default(),
        )
        .await
        .unwrap()
    };

    let bytes = [0_u8, 159, 146, 150, 255];
    let binary = write(&root, "blob.bin", &STANDARD.encode(bytes), Some("base64"))
        .await
        .unwrap();
    assert_eq!(binary.bytes, bytes.len());
    let id = binary.artifact_id.unwrap();
    let mut joined = Vec::new();
    let mut offset = json!(0);
    let mut pages = 0;
    while !offset.is_null() {
        let page = read(&id, json!({"offset": offset, "length": 2})).await;
        assert_eq!(page["encoding"], "base64");
        joined.extend(STANDARD.decode(page["content"].as_str().unwrap()).unwrap());
        offset = page["next_offset"].clone();
        assert_eq!(page["done"], offset.is_null());
        pages += 1;
    }
    assert_eq!(joined, bytes);
    assert_eq!(pages, 3);
    #[cfg(unix)]
    assert_eq!(
        super::super::cache::verification_count(&root.join("blob.bin")),
        1,
        "later pages must not read and hash the whole file again"
    );

    let text = write(&root, "note.txt", "h\u{e9}llo", None).await.unwrap();
    // The second page starts inside a character, which only text reads refuse.
    let page = read(
        &text.artifact_id.unwrap(),
        json!({"encoding": "base64", "offset": 2, "length": 2}),
    )
    .await;
    assert_eq!(
        page["content"],
        STANDARD.encode(&"h\u{e9}llo".as_bytes()[2..4])
    );
    assert_eq!(page["next_offset"], 4);
}

#[tokio::test]
async fn an_unknown_encoding_or_invalid_base64_is_refused_on_write() {
    let store = tempfile::tempdir().unwrap();
    let root = store.path().join(ulid::Ulid::new().to_string());
    for (content, encoding, param) in [
        ("AA==", "hex", "encoding"),
        ("not base64!", "base64", "content"),
    ] {
        let refused = write(&root, "blob.bin", content, Some(encoding)).await;
        assert!(
            matches!(&refused, Err(ToolError::InvalidParam { param: named, .. }) if named == param),
            "{encoding}: {refused:?}"
        );
    }
    assert!(!root.join("blob.bin").exists());
}
