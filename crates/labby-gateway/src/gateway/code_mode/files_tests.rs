use super::*;

#[test]
fn handles_are_ids_or_single_key_objects() {
    assert_eq!(handle_id(&json!("A:B")), Some("A:B"));
    assert_eq!(handle_id(&json!({"artifact": "A:B"})), Some("A:B"));
    assert_eq!(handle_id(&json!({"artifact": "A:B", "id": "x"})), None);
    assert_eq!(
        handle_id(&json!({"id": "f", "mimeType": "text/plain", "size": 1})),
        None
    );
    assert_eq!(handle_id(&json!(3)), None);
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
    let error = prepare_file_arguments(json!({"file": "A:B"}), schema, None)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_param");

    let (params, files) = prepare_file_arguments(json!({"note": "A:B"}), schema, None)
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
        labby_codemode::ToolScope::default(),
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
        Some(&artifacts),
    )
    .await
    .unwrap();
    let ids = [
        &params["a"]["id"],
        &params["b"]["id"],
        &params["c"][0]["id"],
        &params["c"][1]["id"],
    ];
    let unique: std::collections::HashSet<_> = ids.iter().map(|id| id.as_str().unwrap()).collect();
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
        labby_codemode::ToolScope::default(),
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
        Some(&artifacts),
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
        labby_codemode::ToolScope::default(),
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
        Some(&artifacts),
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
        Some(&artifacts),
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
        labby_codemode::ToolScope::default(),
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
            Some(&artifacts),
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
        labby_codemode::ToolScope::default(),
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
        Some(&artifacts),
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
        labby_codemode::ToolScope::default(),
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
            Some(&artifacts),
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
        labby_codemode::ToolScope::default(),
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
        Some(&artifacts),
    )
    .await
    .unwrap();
    assert_eq!(params["part"]["value"], "hello");
    assert!(files.is_none_or(|files| files.uploads.is_empty()));
    let (params, _) = prepare_file_arguments(
        json!({"part": {"kind": "file", "value": id}}),
        schema.as_object().unwrap(),
        Some(&artifacts),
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
        labby_codemode::ToolScope::default(),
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
                prepare_file_arguments(json!({"source": text}), schema, Some(&artifacts))
                    .await
                    .unwrap();
            assert_eq!(params["source"], text, "{keyword}");
            assert!(files.is_none_or(|files| files.uploads.is_empty()));
        }
        for handle in [json!(id), json!({"artifact": id})] {
            let (params, _) =
                prepare_file_arguments(json!({"source": handle}), schema, Some(&artifacts))
                    .await
                    .unwrap();
            assert_eq!(params["source"]["size"], 3, "{keyword}");
        }
        // An object handle names a file even when its id is malformed.
        prepare_file_arguments(
            json!({"source": {"artifact": "nope"}}),
            schema,
            Some(&artifacts),
        )
        .await
        .unwrap_err();
    }
    // Without a text alternative, a string can only be a handle.
    let schema = json!({"properties": {"source": {"anyOf": [{"type": "null"}, file]}}});
    prepare_file_arguments(
        json!({"source": "https://x"}),
        schema.as_object().unwrap(),
        Some(&artifacts),
    )
    .await
    .unwrap_err();
}

#[tokio::test]
async fn a_file_parameter_may_be_named_like_a_schema_keyword() {
    for name in ["definitions", "$defs"] {
        let schema = json!({"properties": {name: {"type": "object", "x-mcp-file": {}}}});
        let error = prepare_file_arguments(json!({name: "A:B"}), schema.as_object().unwrap(), None)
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
    let error = prepare_file_arguments(json!({"x": "plain"}), schema.as_object().unwrap(), None)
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
        labby_codemode::ToolScope::default(),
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
        Some(&artifacts),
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
    let error = prepare_file_arguments(json!({"files": many}), schema.as_object().unwrap(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, ToolError::InvalidParam { .. }), "{error:?}");
}
