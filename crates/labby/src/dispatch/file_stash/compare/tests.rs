//! Picture headers read by hand, and who may compare what.

use super::*;

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0]);
    bytes
}

fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = b"GIF89a".to_vec();
    bytes.extend(width.to_le_bytes());
    bytes.extend(height.to_le_bytes());
    bytes
}

/// An application segment, a table, padding, and then a progressive frame.
fn jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, b'J', b'F'];
    bytes.extend([0xff, 0xc4, 0, 2, 0xff, 0xff, 0xc2, 0, 11, 8]);
    bytes.extend(height.to_be_bytes());
    bytes.extend(width.to_be_bytes());
    bytes.push(3);
    bytes
}

fn webp(chunk: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    bytes.extend(chunk);
    bytes.extend([0; 4]);
    bytes.extend(body);
    bytes
}

fn lossy(width: u16, height: u16) -> Vec<u8> {
    let mut body = vec![0, 0, 0, 0x9d, 0x01, 0x2a];
    body.extend(width.to_le_bytes());
    body.extend(height.to_le_bytes());
    webp(b"VP8 ", &body)
}

fn lossless(width: u32, height: u32) -> Vec<u8> {
    let mut body = vec![0x2f];
    body.extend(((width - 1) | ((height - 1) << 14)).to_le_bytes());
    webp(b"VP8L", &body)
}

fn extended(width: u32, height: u32) -> Vec<u8> {
    let mut body = vec![0; 4];
    body.extend(&(width - 1).to_le_bytes()[..3]);
    body.extend(&(height - 1).to_le_bytes()[..3]);
    webp(b"VP8X", &body)
}

#[test]
fn width_and_height_are_read_from_each_kind_of_header() {
    for (mime_type, bytes, pixels) in [
        ("image/png", png(640, 480), (640, 480)),
        ("image/png", png(70_000, 1), (70_000, 1)),
        ("image/gif", gif(320, 200), (320, 200)),
        ("image/jpeg", jpeg(1920, 1080), (1920, 1080)),
        ("image/webp", lossy(800, 600), (800, 600)),
        ("image/webp", lossless(16_384, 3), (16_384, 3)),
        ("image/webp", extended(70_000, 9), (70_000, 9)),
    ] {
        assert_eq!(pictures::picture_type(&bytes), Some(mime_type));
        assert_eq!(dimensions(mime_type, &bytes), Some(pixels), "{mime_type}");
        // Cut short anywhere, a header gives nothing rather than a guess.
        for length in 0..bytes.len() {
            let cut = dimensions(mime_type, &bytes[..length]);
            assert!(
                cut.is_none() || (length > 9 && cut == Some(pixels)),
                "{mime_type} cut to {length}: {cut:?}"
            );
        }
        assert_eq!(dimensions(mime_type, &bytes[..9]), None);
    }
}

#[test]
fn odd_headers_give_no_size() {
    let mut renamed = png(4, 4);
    renamed[12..16].copy_from_slice(b"IDAT");
    let mut unstarted = lossy(4, 4);
    unstarted[23] = 0;
    let mut unsigned = lossless(4, 4);
    unsigned[20] = 0;
    // A frame header must come before the picture's data, and its segments
    // must say lengths that make sense and stay inside the file.
    let scan_first = [
        0xff, 0xd8, 0xff, 0xda, 0, 2, 0xff, 0xc0, 0, 11, 8, 0, 4, 0, 4,
    ];
    let no_length = [
        0xff, 0xd8, 0xff, 0xe0, 0, 1, 0xff, 0xc0, 0, 11, 8, 0, 4, 0, 4,
    ];
    let past_the_end = [
        0xff, 0xd8, 0xff, 0xe0, 0xff, 0xff, 0xff, 0xc0, 0, 11, 8, 0, 4, 0, 4,
    ];
    let not_a_marker = [
        0xff, 0xd8, 0xff, 0xe0, 0, 2, 0x00, 0xc0, 0, 11, 8, 0, 4, 0, 4,
    ];
    for (mime_type, bytes) in [
        ("image/png", renamed),
        ("image/png", png(0, 4)),
        ("image/png", b"\x89PNG\r\n\x1a\n".to_vec()),
        ("image/gif", gif(4, 0)),
        ("image/jpeg", jpeg(0, 4)),
        ("image/jpeg", scan_first.to_vec()),
        ("image/jpeg", no_length.to_vec()),
        ("image/jpeg", past_the_end.to_vec()),
        ("image/jpeg", not_a_marker.to_vec()),
        ("image/jpeg", vec![0xff; 4_096]),
        ("image/jpeg", vec![0xff, 0xd8, 0xff, 0xd9]),
        ("image/webp", lossy(0, 4)),
        ("image/webp", unstarted),
        ("image/webp", unsigned),
        ("image/webp", webp(b"ALPH", &[1; 16])),
        ("image/bmp", png(4, 4)),
        ("image/png", Vec::new()),
    ] {
        assert_eq!(dimensions(mime_type, &bytes), None, "{mime_type} {bytes:?}");
    }
}

#[test]
fn pictures_are_taken_out_of_a_result_in_order() {
    let mut compared = serde_json::json!({
        "identical": false,
        "pictures": [
            {"mime_type":"image/png","data":"AAAA"},
            {"mime_type":"image/gif","data":"BBBB"},
        ],
    });
    assert_eq!(
        take_pictures(&mut compared),
        vec![
            ("image/png".to_owned(), "AAAA".to_owned()),
            ("image/gif".to_owned(), "BBBB".to_owned()),
        ]
    );
    assert_eq!(compared, serde_json::json!({"identical": false}));
    let mut viewed = serde_json::json!({"mime_type":"image/png","data":"AAAA","file":{}});
    assert_eq!(
        take_pictures(&mut viewed),
        vec![("image/png".to_owned(), "AAAA".to_owned())]
    );
    assert_eq!(
        viewed,
        serde_json::json!({"mime_type":"image/png","file":{}})
    );
    assert_eq!(take_pictures(&mut serde_json::json!({"files":[]})).len(), 0);
    assert_eq!(take_pictures(&mut serde_json::json!(null)).len(), 0);
    assert!(shows_pictures("stash.view") && shows_pictures("stash.compare"));
    assert!(!shows_pictures("stash.metadata"));
}

#[cfg(target_os = "linux")]
mod stored {
    use super::*;

    async fn fixture() -> (FileStashService, Arc<FileStashRuntime>, tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = Arc::new(FileStashRuntime::initialize(temp.path().join("stash")).await);
        runtime.wait_for_recovery().await;
        let service = FileStashService::new(
            runtime.clone(),
            Arc::new(AccessRuntime::blocked_unavailable()),
            50,
            128,
        );
        (service, runtime, temp)
    }

    async fn save(
        service: &FileStashService,
        owner: &PrincipalId,
        name: &str,
        bytes: &[u8],
    ) -> String {
        let filing = crate::file_stash::UploadMetadata::default();
        service
            .save_bytes(owner, name, bytes, None, filing)
            .await
            .unwrap()
            .file_id
    }

    async fn compare(
        service: &FileStashService,
        who: &PrincipalId,
        surface: &'static str,
        before: &str,
        after: &str,
    ) -> Result<Value, ToolError> {
        let params = serde_json::json!({"file_id":before,"other_file_id":after});
        let allow = async { Ok::<(), ToolError>(()) };
        dispatch_with_final_check(service, who, surface, "stash.compare", params, None, allow).await
    }

    #[tokio::test]
    async fn two_pictures_are_compared_and_handed_over_before_first() {
        let (service, runtime, _temp) = fixture().await;
        let owner = PrincipalId::for_test("owner");
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let before = save(&service, &owner, "before.png", &png(640, 480)).await;
        let after = save(&service, &owner, "after.png", &png(800, 480)).await;
        // Named as a PNG, but a GIF by its bytes.
        let moving = save(&service, &owner, "moving.png", &gif(640, 480)).await;
        let headless = save(&service, &owner, "headless.png", b"\x89PNG\r\n\x1a\n").await;

        let compared = compare(&service, &owner, "mcp", &before, &after)
            .await
            .unwrap();
        assert_eq!(
            compared,
            serde_json::json!({
                "identical": false,
                "same_type": true,
                "same_size": false,
                "before": {
                    "file_id": before, "display_name": "before.png",
                    "content_type": "image/png", "size_bytes": 29, "width": 640, "height": 480,
                },
                "after": {
                    "file_id": after, "display_name": "after.png",
                    "content_type": "image/png", "size_bytes": 29, "width": 800, "height": 480,
                },
                "pictures": [
                    {"mime_type": "image/png", "data": encode(&png(640, 480))},
                    {"mime_type": "image/png", "data": encode(&png(800, 480))},
                ],
            })
        );
        // The other way round, the pictures come the other way round.
        let mut reversed = compare(&service, &owner, "mcp", &after, &before)
            .await
            .unwrap();
        assert_eq!(reversed["before"]["file_id"], after.as_str());
        assert_eq!(
            take_pictures(&mut reversed)
                .into_iter()
                .map(|(_, data)| data)
                .collect::<Vec<_>>(),
            vec![encode(&png(800, 480)), encode(&png(640, 480))]
        );
        // HTTP gets the facts, and no picture data.
        let plain = compare(&service, &owner, "api", &before, &after)
            .await
            .unwrap();
        assert!(plain.get("pictures").is_none());
        assert_eq!(plain["before"]["width"], 640);

        let same = compare(&service, &owner, "mcp", &before, &before)
            .await
            .unwrap();
        assert_eq!(
            (&same["identical"], &same["same_type"], &same["same_size"]),
            (&Value::Bool(true), &Value::Bool(true), &Value::Bool(true))
        );
        assert_eq!(same["pictures"].as_array().unwrap().len(), 2);
        let mixed = compare(&service, &owner, "mcp", &before, &moving)
            .await
            .unwrap();
        assert_eq!(
            (
                &mixed["identical"],
                &mixed["same_type"],
                &mixed["same_size"]
            ),
            (&Value::Bool(false), &Value::Bool(false), &Value::Bool(true))
        );
        assert_eq!(mixed["after"]["content_type"], "image/gif");
        // A header that names no pixels leaves them out, and nothing is "same".
        let unknown = compare(&service, &owner, "mcp", &headless, &headless)
            .await
            .unwrap();
        assert_eq!(unknown["identical"], true);
        assert_eq!(unknown["same_size"], false);
        assert!(unknown["before"].get("width").is_none());
        assert!(unknown["after"].get("height").is_none());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn only_readable_pictures_within_the_size_limit_are_compared() {
        let (service, runtime, _temp) = fixture().await;
        let (owner, reader, stranger) = (
            PrincipalId::for_test("owner"),
            PrincipalId::for_test("reader"),
            PrincipalId::for_test("stranger"),
        );
        let before = save(&service, &owner, "before.png", &png(4, 4)).await;
        let after = save(&service, &owner, "after.png", &png(4, 5)).await;
        let notes = save(&service, &owner, "notes.bin", b"not a picture").await;
        let big = [&png(4, 4)[..], &vec![0; 3_750_000]].concat();
        let big = save(&service, &owner, "big.png", &big).await;
        let unknown = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

        // Someone the files are shared with compares them like their owner.
        for file in [&before, &after] {
            service
                .create_grant_validated(&owner, file, &reader)
                .await
                .unwrap();
        }
        let shared = compare(&service, &reader, "mcp", &before, &after)
            .await
            .unwrap();
        assert_eq!(shared["same_size"], false);
        assert_eq!(shared["pictures"].as_array().unwrap().len(), 2);

        // A file the caller cannot read is, to them, a file that is not there.
        let missing = compare(&service, &owner, "mcp", &before, unknown)
            .await
            .unwrap_err();
        assert_eq!(missing.kind(), "not_found");
        for (who, first, second) in [
            (&stranger, &before, &after),
            (&reader, &before, &notes),
            (&reader, &notes, &after),
        ] {
            let refused = compare(&service, who, "mcp", first, second)
                .await
                .unwrap_err();
            assert_eq!(refused.kind(), "not_found");
            assert_eq!(refused.to_string(), missing.to_string());
        }

        for (first, second, param) in [
            (&before, &notes, "other_file_id"),
            (&notes, &before, "file_id"),
        ] {
            let refused = compare(&service, &owner, "mcp", first, second)
                .await
                .unwrap_err();
            assert_eq!(refused.kind(), "invalid_param");
            assert!(
                matches!(&refused, ToolError::InvalidParam { param: named, .. } if named == param),
                "{refused:?}"
            );
        }
        let refused = compare(&service, &owner, "mcp", &before, "not-an-id")
            .await
            .unwrap_err();
        assert_eq!(refused.kind(), "invalid_param");
        let refused = compare(&service, &owner, "mcp", &before, &big)
            .await
            .unwrap_err();
        assert_eq!(refused.kind(), "quota_exceeded");
        assert!(refused.to_string().contains("stash.compare"), "{refused}");
        let refused = dispatch_with_final_check(
            &service,
            &owner,
            "mcp",
            "stash.compare",
            serde_json::json!({"file_id":before}),
            None,
            async { Ok::<(), ToolError>(()) },
        )
        .await
        .unwrap_err();
        assert_eq!(refused.kind(), "missing_param");
        runtime.shutdown().await;
    }
}
