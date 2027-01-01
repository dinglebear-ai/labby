use super::*;

/// Artifacts only, as a run without a File Stash has them.
fn only(artifacts: Option<&RunArtifacts>) -> FileSources<'_> {
    FileSources {
        artifacts,
        stash: None,
    }
}

#[test]
fn handles_are_ids_or_objects_with_exactly_the_handle_keys() {
    let handle = |source, id, convert| {
        Some(Handle {
            source,
            id,
            convert,
        })
    };
    assert_eq!(
        parse_handle(&json!("A:B")),
        handle(Source::Artifact, "A:B", None)
    );
    assert_eq!(
        parse_handle(&json!({"artifact": "A:B"})),
        handle(Source::Artifact, "A:B", None)
    );
    assert_eq!(
        parse_handle(&json!({"stash": "S1"})),
        handle(Source::Stash, "S1", None)
    );
    let base64 = json!("base64");
    assert_eq!(
        parse_handle(&json!({"stash": "S1", "as": "base64"})),
        handle(Source::Stash, "S1", Some(&base64))
    );
    for other in [
        json!({"artifact": "A:B", "id": "x"}),
        json!({"stash": "S1", "as": "text", "more": 1}),
        json!({"stash": "S1", "artifact": "A:B"}),
        json!({"stash": 7}),
        json!({"as": "text"}),
        json!({"id": "f", "mimeType": "text/plain", "size": 1}),
        json!(3),
    ] {
        assert_eq!(parse_handle(&other), None, "{other}");
    }
    assert_eq!(object_handle(&json!("A:B")), None, "a bare id is no object");
}

#[test]
fn accept_patterns_follow_media_ranges() {
    let accept = [json!("text/plain"), json!("image/*")];
    assert!(accepts(&accept, "text/plain; charset=utf-8"));
    assert!(accepts(&accept, "IMAGE/PNG"));
    assert!(!accepts(&accept, "application/pdf"));
    assert!(accepts(&[json!("*/*")], "application/pdf"));
}

#[tokio::test]
async fn a_handle_without_artifacts_fails_closed_and_plain_values_pass() {
    let schema = json!({"properties": {
        "file": {"type": "object", "x-mcp-file": {}},
        "note": {"type": "string"}
    }});
    let schema = schema.as_object().unwrap();
    let error = prepare_file_arguments(json!({"file": "A:B"}), schema, only(None))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_param");

    let (params, files) = prepare_file_arguments(json!({"note": "A:B"}), schema, only(None))
        .await
        .unwrap();
    assert_eq!(params, json!({"note": "A:B"}));
    assert!(
        files.is_none(),
        "no file parameter in use, nothing declared"
    );
}

#[tokio::test]
async fn every_file_argument_gets_its_own_id_and_refs_are_followed() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let empty = artifacts
        .save(Some("empty.txt"), "text/plain", b"")
        .await
        .unwrap();
    let full = artifacts
        .save(Some("full.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let schema = json!({
        "properties": {
            "a": {"$ref": "#/$defs/file"},
            "b": {"$ref": "#/$defs/file"},
            "c": {"type": "array", "items": {"$ref": "#/$defs/file"}}
        },
        "$defs": {"file": {"type": "object", "x-mcp-file": {}}}
    });
    let (params, files) = prepare_file_arguments(
        json!({
            "a": empty.artifact_id.clone().unwrap(),
            "b": {"artifact": full.artifact_id.clone().unwrap()},
            "c": [empty.artifact_id.unwrap(), full.artifact_id.unwrap()]
        }),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    let ids = [
        &params["a"]["id"],
        &params["b"]["id"],
        &params["c"][0]["id"],
        &params["c"][1]["id"],
    ];
    let unique: HashSet<_> = ids.iter().map(|id| id.as_str().unwrap()).collect();
    assert_eq!(unique.len(), 4, "ids must not repeat: {params}");
    let files = files.expect("files declared");
    assert_eq!(files.uploads.len(), 2, "only non-empty files are uploaded");
    assert_eq!(params["a"]["size"], 0);
}

#[tokio::test]
async fn nested_file_arguments_are_converted_too() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let id = saved.artifact_id.unwrap();
    let schema = json!({
        "properties": {
            "job": {"type": "object", "properties": {
                "input": {"$ref": "#/$defs/file"},
                "extras": {"type": "array", "items": {"type": "object", "properties": {
                    "attachment": {"$ref": "#/$defs/file"}
                }}}
            }}
        },
        "$defs": {"file": {"type": "object", "x-mcp-file": {}}}
    });
    let (params, files) = prepare_file_arguments(
        json!({"job": {"input": id.clone(), "extras": [{"attachment": {"artifact": id}}]}}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    assert_eq!(params["job"]["input"]["mimeType"], "text/plain");
    assert_eq!(params["job"]["extras"][0]["attachment"]["size"], 3);
    assert_eq!(files.expect("declared").uploads.len(), 2);
}

#[tokio::test]
async fn file_arguments_inside_composed_schemas_are_converted_once() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let schema = json!({
        "properties": {
            "maybe": {"anyOf": [{"$ref": "#/$defs/file"}, {"type": "null"}]},
            "both": {"allOf": [{"$ref": "#/$defs/file"}, {"$ref": "#/$defs/file"}]}
        },
        "$defs": {"file": {"type": "object", "x-mcp-file": {}}}
    });
    let id = saved.artifact_id.unwrap();
    let (params, files) = prepare_file_arguments(
        json!({"maybe": {"artifact": id.clone()}, "both": id}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    assert_eq!(params["maybe"]["size"], 3);
    assert_eq!(params["both"]["size"], 3);
    assert_eq!(
        files.expect("declared").uploads.len(),
        2,
        "once per location"
    );

    let (params, _) = prepare_file_arguments(
        json!({"maybe": null}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    assert_eq!(params["maybe"], Value::Null);
}

#[tokio::test]
async fn file_arguments_behind_a_root_ref_or_all_of_are_converted() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let id = saved.artifact_id.unwrap();
    for schema in [
        json!({"$ref": "#/$defs/input", "$defs": {
            "input": {"type": "object", "properties": {"doc": {"$ref": "#/$defs/file"}}},
            "file": {"type": "object", "x-mcp-file": {}}}}),
        json!({"allOf": [{"type": "object", "properties": {"doc": {"$ref": "#/$defs/file"}}}],
            "$defs": {"file": {"type": "object", "x-mcp-file": {}}}}),
    ] {
        let (params, files) = prepare_file_arguments(
            json!({"doc": id.clone()}),
            schema.as_object().unwrap(),
            only(Some(&artifacts)),
        )
        .await
        .unwrap();
        assert_eq!(params["doc"]["size"], 3, "{schema}");
        assert_eq!(files.expect("declared").uploads.len(), 1);
    }
}

#[tokio::test]
async fn a_dictionary_of_files_is_converted() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let id = saved.artifact_id.unwrap();
    let schema = json!({"properties": {"attachments": {
        "type": "object",
        "properties": {"note": {"type": "string"}},
        "additionalProperties": {"type": "object", "x-mcp-file": {}}
    }}});
    let (params, files) = prepare_file_arguments(
        json!({"attachments": {"note": "hi", "a": id.clone(), "b": id}}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    assert_eq!(params["attachments"]["note"], "hi");
    assert_eq!(params["attachments"]["a"]["size"], 3);
    assert_eq!(params["attachments"]["b"]["size"], 3);
    assert_eq!(files.expect("declared").uploads.len(), 2);
}

#[tokio::test]
async fn file_handles_in_tuple_positions_are_converted() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let id = saved.artifact_id.unwrap();
    let file = json!({"type": "object", "x-mcp-file": {}});
    for pair in [
        json!({"type": "array", "prefixItems": [{"type": "string"}, file.clone()], "items": file.clone()}),
        json!({"type": "array", "items": [{"type": "string"}, file.clone()], "additionalItems": file.clone()}),
    ] {
        let schema = json!({"properties": {"pair": pair}});
        let (params, files) = prepare_file_arguments(
            json!({"pair": ["label", id.clone(), id.clone()]}),
            schema.as_object().unwrap(),
            only(Some(&artifacts)),
        )
        .await
        .unwrap();
        assert_eq!(params["pair"][0], "label");
        assert_eq!(params["pair"][1]["size"], 3, "{schema}");
        assert_eq!(params["pair"][2]["size"], 3, "{schema}");
        assert_eq!(files.expect("declared").uploads.len(), 2);
    }
}

#[tokio::test]
async fn only_the_alternative_that_matches_the_value_is_converted() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let id = saved.artifact_id.unwrap();
    let schema = json!({"properties": {"part": {"oneOf": [
        {"type": "object", "properties": {"kind": {"const": "text"}, "value": {"type": "string"}}},
        {"type": "object", "properties": {"kind": {"const": "file"},
            "value": {"type": "object", "x-mcp-file": {}}}}
    ]}}});
    let (params, files) = prepare_file_arguments(
        json!({"part": {"kind": "text", "value": "hello"}}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    assert_eq!(params["part"]["value"], "hello");
    assert!(files.is_none_or(|files| files.uploads.is_empty()));
    let (params, _) = prepare_file_arguments(
        json!({"part": {"kind": "file", "value": id}}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    assert_eq!(params["part"]["value"]["size"], 3);
}

#[tokio::test]
async fn plain_text_goes_to_the_text_alternative_beside_a_file() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let id = saved.artifact_id.unwrap();
    let file = json!({"type": "object", "x-mcp-file": {}});
    for keyword in ["anyOf", "oneOf"] {
        let schema = json!({"properties": {"source": {keyword: [{"type": "string"}, file]}}});
        let schema = schema.as_object().unwrap();
        for text in ["https://x", "note: hello"] {
            let (params, files) =
                prepare_file_arguments(json!({"source": text}), schema, only(Some(&artifacts)))
                    .await
                    .unwrap();
            assert_eq!(params["source"], text, "{keyword}");
            assert!(files.is_none_or(|files| files.uploads.is_empty()));
        }
        for handle in [json!(id), json!({"artifact": id})] {
            let (params, _) =
                prepare_file_arguments(json!({"source": handle}), schema, only(Some(&artifacts)))
                    .await
                    .unwrap();
            assert_eq!(params["source"]["size"], 3, "{keyword}");
        }
        // An object handle names a file even when its id is malformed.
        prepare_file_arguments(
            json!({"source": {"artifact": "nope"}}),
            schema,
            only(Some(&artifacts)),
        )
        .await
        .unwrap_err();
    }
    // Without a text alternative, a string can only be a handle.
    let schema = json!({"properties": {"source": {"anyOf": [{"type": "null"}, file]}}});
    prepare_file_arguments(
        json!({"source": "https://x"}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap_err();
}

#[tokio::test]
async fn a_file_parameter_may_be_named_like_a_schema_keyword() {
    for name in ["definitions", "$defs"] {
        let schema = json!({"properties": {name: {"type": "object", "x-mcp-file": {}}}});
        let error = prepare_file_arguments(
            json!({name: "A:B"}),
            schema.as_object().unwrap(),
            only(None),
        )
        .await
        .expect_err(name);
        assert_eq!(error.kind(), "invalid_param");
    }
}

#[tokio::test]
async fn a_schema_that_branches_on_every_level_is_walked_within_budget() {
    // Each level offers the next one twice, so an unbounded walk would visit
    // 2^14 paths. The file at the end is within the depth limit, so only the
    // budget can stop the walk.
    let mut defs = Map::new();
    for level in 0..14 {
        defs.insert(
            format!("l{level}"),
            json!({"anyOf": [{"$ref": format!("#/$defs/l{}", level + 1)},
                             {"$ref": format!("#/$defs/l{}", level + 1)}]}),
        );
    }
    defs.insert("l14".into(), json!({"type": "object", "x-mcp-file": {}}));
    let schema = json!({"properties": {"x": {"$ref": "#/$defs/l0"}}, "$defs": defs});
    let error = prepare_file_arguments(
        json!({"x": "plain"}),
        schema.as_object().unwrap(),
        only(None),
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("too large to search"),
        "{error:?}"
    );
}

#[test]
fn a_schema_is_searched_for_files_once_however_many_items_use_it() {
    // Ten large properties without a file beside the optional file.
    let mut properties = Map::new();
    let mut item = Map::new();
    for key in 0..10 {
        let choices = (0..300).collect::<Vec<_>>();
        properties.insert(format!("p{key}"), json!({"enum": choices}));
        item.insert(format!("p{key}"), json!(1));
    }
    properties.insert("file".into(), json!({"type": "object", "x-mcp-file": {}}));
    let root = json!({"properties": {"rows": {
        "type": "array",
        "items": {"type": "object", "properties": properties}
    }}});
    let mut search = FileSearch::new(&root);
    let arguments = json!({"rows": vec![json!(item); 4_000]});
    file_locations(&mut search, &root, &arguments, "", 0);
    assert!(search.budget > 0, "the rows fit the budget");
    // `rows`, its `items`, and each of the ten properties.
    assert_eq!(search.walks, 12);
}

#[tokio::test]
async fn a_large_plain_array_does_not_hide_a_later_file_argument() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(Some("a.txt"), "text/plain", b"abc")
        .await
        .unwrap();
    let id = saved.artifact_id.unwrap();
    let schema = json!({"properties": {
        "a": {"type": "array", "items": {"type": "string"}},
        "z": {"type": "object", "x-mcp-file": {}}
    }});
    let many = vec![json!("x"); 10_000];
    let (params, files) = prepare_file_arguments(
        json!({"a": many, "z": {"artifact": id}}),
        schema.as_object().unwrap(),
        only(Some(&artifacts)),
    )
    .await
    .unwrap();
    assert_eq!(params["z"]["size"], 3);
    assert_eq!(files.expect("declared").uploads.len(), 1);
}

#[tokio::test]
async fn too_many_file_capable_values_are_refused_not_half_prepared() {
    let schema = json!({"properties": {
        "files": {"type": "array", "items": {"type": "object", "x-mcp-file": {}}}
    }});
    let many = vec![json!({"id": "f", "mimeType": "text/plain", "size": 1}); 10_000];
    let error = prepare_file_arguments(
        json!({"files": many}),
        schema.as_object().unwrap(),
        only(None),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ToolError::InvalidParam { .. }), "{error:?}");
}

/// A File Stash with fixed files, opened the way the host's is.
#[derive(Default)]
struct StubStash {
    files: HashMap<&'static str, (&'static str, &'static str, Vec<u8>)>,
}

impl StubStash {
    fn with(
        mut self,
        id: &'static str,
        name: &'static str,
        kind: &'static str,
        bytes: &[u8],
    ) -> Self {
        self.files.insert(id, (name, kind, bytes.to_vec()));
        self
    }

    fn sources(&self) -> FileSources<'_> {
        FileSources {
            artifacts: None,
            stash: Some(self),
        }
    }
}

fn refusal(kind: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message: format!("the stash said {kind}"),
    }
}

impl StashOpener for StubStash {
    fn open<'a>(
        &'a self,
        file_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<StashHandover, StashRefusal>> + Send + 'a>> {
        Box::pin(async move {
            use base64::Engine as _;
            use sha2::Digest as _;
            use std::io::Write as _;
            let (name, content_type, bytes) = match file_id {
                "NO-RUN" => return Err(StashRefusal::Run(refusal("forbidden"))),
                "DENIED" => return Err(StashRefusal::File(refusal("forbidden"))),
                "TOO-BIG" => return Err(StashRefusal::File(refusal("quota_exceeded"))),
                id => self
                    .files
                    .get(id)
                    .ok_or_else(|| StashRefusal::File(refusal("not_found")))?,
            };
            let mut spool = tempfile::NamedTempFile::new().unwrap();
            spool.write_all(bytes).unwrap();
            Ok(StashHandover {
                name: (*name).to_owned(),
                content_type: (*content_type).to_owned(),
                size: bytes.len() as u64,
                sha256: base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .encode(sha2::Sha256::digest(bytes)),
                spool: spool.into_temp_path(),
            })
        })
    }
}

fn notes() -> StubStash {
    StubStash::default().with("S1", "Meeting notes.txt", "text/plain", b"hello")
}

#[tokio::test]
async fn stash_handles_become_file_inputs_wherever_artifact_handles_do() {
    let stash = notes();
    let schema = json!({"properties": {
        "file": {"type": "object", "x-mcp-file": {"accept": ["text/*"], "maxSize": 5}},
        "nested": {"type": "object", "properties": {
            "docs": {"type": "array", "items": {"type": "object", "x-mcp-file": {}}}
        }},
        "source": {"anyOf": [
            {"type": "string"},
            {"type": "object", "x-mcp-file": {}}
        ]}
    }});
    let (params, files) = prepare_file_arguments(
        json!({
            "file": {"stash": "S1"},
            "nested": {"docs": [{"stash": "S1"}]},
            "source": {"stash": "S1"}
        }),
        schema.as_object().unwrap(),
        stash.sources(),
    )
    .await
    .unwrap();
    let files = files.expect("files declared");
    assert_eq!(files.uploads.len(), 3);
    assert_eq!(files.spools.len(), 3);
    for input in [
        &params["file"],
        &params["nested"]["docs"][0],
        &params["source"],
    ] {
        assert_eq!(input["name"], "Meeting notes.txt", "{params}");
        assert_eq!(input["mimeType"], "text/plain");
        assert_eq!(input["size"], 5);
        assert_eq!(input["digest"]["algorithm"], "sha-256");
        let upload = files.upload_for(input["id"].as_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(&upload.path).unwrap(), b"hello");
    }
    let copies: Vec<_> = files
        .uploads
        .iter()
        .map(|(_, file)| file.path.clone())
        .collect();
    drop(files);
    assert!(
        copies.iter().all(|copy| !copy.exists()),
        "the copies go with the call"
    );
}

#[tokio::test]
async fn a_stash_file_that_cannot_be_opened_gets_one_answer() {
    let stash = notes();
    let schema = json!({"properties": {
        "file": {"type": "object", "x-mcp-file": {"maxSize": 4}},
        "pdf": {"type": "object", "x-mcp-file": {"accept": ["application/pdf"]}},
        "body": {"type": "string"}
    }});
    let schema = schema.as_object().unwrap();
    let fail = async |params: Value, sources: FileSources<'_>| {
        prepare_file_arguments(params, schema, sources)
            .await
            .unwrap_err()
    };
    let missing = fail(json!({"file": {"stash": "GONE"}}), stash.sources()).await;
    let denied = fail(json!({"file": {"stash": "DENIED"}}), stash.sources()).await;
    assert_eq!(missing.kind(), "invalid_param");
    assert_eq!(missing.to_string(), denied.to_string());
    assert!(!missing.to_string().contains("the stash said"), "{missing}");
    let inline_missing = fail(
        json!({"body": {"stash": "GONE", "as": "text"}}),
        stash.sources(),
    )
    .await;
    let inline_denied = fail(
        json!({"body": {"stash": "DENIED", "as": "text"}}),
        stash.sources(),
    )
    .await;
    assert_eq!(inline_missing.kind(), "invalid_param");
    assert_eq!(inline_missing.to_string(), inline_denied.to_string());

    let too_big = fail(json!({"file": {"stash": "TOO-BIG"}}), stash.sources()).await;
    assert_eq!(too_big.kind(), "invalid_param");
    assert!(too_big.to_string().contains("larger"), "{too_big}");
    let no_run = fail(json!({"file": {"stash": "NO-RUN"}}), stash.sources()).await;
    assert_eq!(no_run.kind(), "forbidden");
    let no_stash = fail(json!({"file": {"stash": "S1"}}), only(None)).await;
    assert_eq!(no_stash.kind(), "invalid_param");

    // The parameter's own limits apply to a Stash file too.
    let oversize = fail(json!({"file": {"stash": "S1"}}), stash.sources()).await;
    assert!(oversize.to_string().contains("up to 4 bytes"), "{oversize}");
    let wrong_type = fail(json!({"pdf": {"stash": "S1"}}), stash.sources()).await;
    assert!(
        wrong_type.to_string().contains("text/plain"),
        "{wrong_type}"
    );
}

#[tokio::test]
async fn a_file_becomes_a_string_where_the_script_asks_for_one() {
    let store = tempfile::tempdir().unwrap();
    let artifacts = RunArtifacts::new(
        store.path().join("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        labby_codemode::CodeModeCaller::TrustedLocal,
        ToolScope::default(),
    );
    let saved = artifacts
        .save(
            Some("raw.bin"),
            "application/octet-stream",
            &[0xff, 0x00, 0x01],
        )
        .await
        .unwrap();
    let artifact = saved.artifact_id.unwrap();
    let stash = notes();
    let sources = FileSources {
        artifacts: Some(&artifacts),
        stash: Some(&stash),
    };
    // Shaped like a mail tool (`format: byte` attachments) and an issue
    // tracker (`contentBase64` as a plain string).
    let schema = json!({"type": "object", "properties": {
        "body": {"type": "string"},
        "contentBase64": {"type": "string"},
        "encoded": {"type": "string", "contentEncoding": "base64"},
        "attachments": {"type": "array", "items": {"type": "object", "properties": {
            "content": {"type": "string", "format": "byte"},
            "filename": {"type": "string"}
        }}},
        "either": {"anyOf": [
            {"type": "object", "x-mcp-file": {}},
            {"type": "string"}
        ]},
        "meta": {"type": "object"}
    }});
    let (params, files) = prepare_file_arguments(
        json!({
            "body": {"stash": "S1", "as": "text"},
            "contentBase64": {"artifact": artifact, "as": "base64"},
            "encoded": {"stash": "S1"},
            "attachments": [
                {"content": {"artifact": artifact}, "filename": "raw.bin"},
                {"content": {"stash": "S1", "as": "base64"}, "filename": "notes.txt"}
            ],
            "either": {"stash": "S1", "as": "text"},
            "meta": {
                "plain": {"stash": "S1", "owner": "me"},
                "bare": {"stash": "S1"},
                "odd": {"stash": "S1", "as": "hex"},
                "three": {"stash": "S1", "as": "text", "more": 1},
                "text": {"artifact": artifact, "as": "base64"}
            }
        }),
        schema.as_object().unwrap(),
        sources,
    )
    .await
    .unwrap();
    assert_eq!(params["body"], "hello");
    assert_eq!(params["contentBase64"], "/wAB");
    assert_eq!(params["encoded"], "aGVsbG8=");
    assert_eq!(params["attachments"][0]["content"], "/wAB");
    assert_eq!(params["attachments"][0]["filename"], "raw.bin");
    assert_eq!(params["attachments"][1]["content"], "aGVsbG8=");
    assert_eq!(params["either"], "hello");
    // Objects that are not exactly a handle, or sit where an object belongs
    // and ask for nothing, are plain data.
    assert_eq!(
        params["meta"]["plain"],
        json!({"stash": "S1", "owner": "me"})
    );
    assert_eq!(params["meta"]["bare"], json!({"stash": "S1"}));
    assert_eq!(params["meta"]["odd"], json!({"stash": "S1", "as": "hex"}));
    assert_eq!(
        params["meta"]["three"],
        json!({"stash": "S1", "as": "text", "more": 1})
    );
    assert_eq!(
        params["meta"]["text"], "/wAB",
        "an open object takes any value"
    );
    let files = files.expect("the schema has a file parameter");
    assert!(files.uploads.is_empty(), "inlined files are not uploaded");
    assert!(files.spools.is_empty());

    // A tool without a schema takes the explicit form and nothing else.
    let (params, files) = prepare_file_arguments(
        json!({"x": {"stash": "S1", "as": "text"}, "y": {"stash": "S1"}}),
        &Map::new(),
        sources,
    )
    .await
    .unwrap();
    assert_eq!(params, json!({"x": "hello", "y": {"stash": "S1"}}));
    assert!(files.is_none_or(|files| files.uploads.is_empty()));
}

#[tokio::test]
async fn a_file_is_not_turned_into_a_string_where_it_cannot_be_one() {
    let stash = notes()
        .with("BIN", "raw.bin", "application/octet-stream", &[0xff, 0xfe])
        .with(
            "LARGE",
            "large.bin",
            "application/octet-stream",
            &vec![7; 3_200_000],
        );
    let schema = json!({"type": "object", "properties": {
        "file": {"type": "object", "x-mcp-file": {}},
        "body": {"type": "string"},
        "more": {"type": "string"},
        "count": {"type": "integer"},
        "meta": {"type": "object", "additionalProperties": {"type": "object"}}
    }});
    let schema = schema.as_object().unwrap();
    let fail = async |params: Value| {
        let error = prepare_file_arguments(params, schema, stash.sources())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{error}");
        error.to_string()
    };
    let not_text = fail(json!({"body": {"stash": "BIN", "as": "text"}})).await;
    assert!(not_text.contains("UTF-8"), "{not_text}");
    let on_file = fail(json!({"file": {"stash": "S1", "as": "base64"}})).await;
    assert!(on_file.contains("without `as`"), "{on_file}");
    let bare = fail(json!({"body": {"stash": "S1"}})).await;
    assert!(
        bare.contains("takes a string, not a file; add `as"),
        "{bare}"
    );
    let odd = fail(json!({"body": {"stash": "S1", "as": "hex"}})).await;
    assert!(odd.contains("must be"), "{odd}");
    let number = fail(json!({"count": {"stash": "S1", "as": "text"}})).await;
    assert!(number.contains("does not take a string"), "{number}");
    let object = fail(json!({"meta": {"k": {"stash": "S1", "as": "text"}}})).await;
    assert!(object.contains("does not take a string"), "{object}");
    // Two files of 3.2 MB are 8.5 MB as base64: over the cap together.
    let one = prepare_file_arguments(
        json!({"body": {"stash": "LARGE", "as": "base64"}}),
        schema,
        stash.sources(),
    )
    .await
    .unwrap();
    assert_eq!(one.0["body"].as_str().unwrap().len(), 4_266_668);
    let both = fail(json!({
        "body": {"stash": "LARGE", "as": "base64"},
        "more": {"stash": "LARGE", "as": "base64"}
    }))
    .await;
    assert!(both.contains("8388608 bytes per call"), "{both}");
}
