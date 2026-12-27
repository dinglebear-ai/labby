use super::*;

fn tokens(weight: u64) -> Map<String, Value> {
    json!({"inputTokens": weight, "outputTokens": weight * 2,
        "cachedReadTokens": weight * 3, "cachedWriteTokens": weight * 4})
    .as_object()
    .unwrap()
    .clone()
}

fn entries(meta: &Map<String, Value>) -> &[Value] {
    meta["tokenUsage"].as_array().unwrap()
}

fn assert_total(rows: &[Value], total: u64) {
    for (key, expected) in tokens(total) {
        let sum: u64 = rows
            .iter()
            .map(|row| row["usage"][&key].as_u64().unwrap())
            .sum();
        assert_eq!(json!(sum), expected, "{key}");
    }
}

#[test]
fn distinct_models_past_the_cap_have_an_unnamed_bucket() {
    let mut meta = Map::new();
    for i in 0..=MAX_MODELS {
        add_by_model(&mut meta, Some(&format!("model-{i}")), &tokens(1));
    }
    let rows = entries(&meta);
    assert_eq!(rows.len(), MAX_MODELS);
    for (i, row) in rows[..MAX_MODELS - 1].iter().enumerate() {
        assert_eq!(row["model"], json!(format!("model-{i}")));
        assert_eq!(row["usage"], json!(tokens(1)));
    }
    // The last previously named row is now an unattributed sum, never
    // represented as tokens all belonging to that last named model.
    assert_eq!(rows[MAX_MODELS - 1]["model"], Value::Null);
    assert_eq!(rows[MAX_MODELS - 1]["usage"], json!(tokens(2)));
    assert_total(rows, MAX_MODELS as u64 + 1);

    // Known models still get their own counts; evicted, new and explicitly
    // unknown names all join the one unattributed bucket.
    add_by_model(&mut meta, Some("model-3"), &tokens(5));
    add_by_model(&mut meta, Some("model-15"), &tokens(7));
    add_by_model(&mut meta, Some("another-model"), &tokens(11));
    add_by_model(&mut meta, None, &tokens(13));
    let rows = entries(&meta);
    assert_eq!(rows.len(), MAX_MODELS);
    assert_eq!(rows[3]["model"], json!("model-3"));
    assert_eq!(rows[3]["usage"], json!(tokens(6)));
    assert_eq!(rows[MAX_MODELS - 1]["model"], Value::Null);
    assert_eq!(rows[MAX_MODELS - 1]["usage"], json!(tokens(33)));
    assert_total(rows, MAX_MODELS as u64 + 1 + 5 + 7 + 11 + 13);
}

#[test]
fn an_existing_unnamed_bucket_preserves_all_attributed_models() {
    let mut meta = Map::new();
    add_by_model(&mut meta, None, &tokens(2));
    for i in 0..MAX_MODELS - 1 {
        add_by_model(&mut meta, Some(&format!("model-{i}")), &tokens(1));
    }
    add_by_model(&mut meta, Some("new-model"), &tokens(5));
    add_by_model(&mut meta, Some("model-14"), &tokens(3));
    let rows = entries(&meta);
    assert_eq!(rows.len(), MAX_MODELS);
    assert_eq!(rows[0]["model"], Value::Null);
    assert_eq!(rows[0]["usage"], json!(tokens(7)));
    for (i, row) in rows[1..].iter().enumerate() {
        assert_eq!(row["model"], json!(format!("model-{i}")));
        assert_eq!(
            row["usage"],
            json!(tokens(if i == MAX_MODELS - 2 { 4 } else { 1 }))
        );
    }
    assert_total(rows, 2 + (MAX_MODELS as u64 - 1) + 5 + 3);
}
