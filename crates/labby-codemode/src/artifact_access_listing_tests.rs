//! What a listing leaves out, and when it says so.

use super::*;
use crate::artifact_access::listing::scan_listing;

#[tokio::test]
async fn listing_reports_omitted_runs_and_receipts() {
    let store = tempfile::tempdir().unwrap();
    let metadata = store
        .path()
        .join(Ulid::new().to_string())
        .join(METADATA_DIR);
    std::fs::create_dir_all(&metadata).unwrap();
    for index in 0..1001 {
        std::fs::write(metadata.join(format!("{index}.json")), b"{}").unwrap();
    }
    assert!(scan_listing(store.path()).await.unwrap().incomplete);
    let other_store = tempfile::tempdir().unwrap();
    for index in 0..1001 {
        run_with(other_store.path(), index, &["a.json"]);
    }
    assert!(scan_listing(other_store.path()).await.unwrap().incomplete);
}

fn run_with(store: &Path, run: u128, names: &[&str]) {
    let metadata = store.join(Ulid::from(run).to_string()).join(METADATA_DIR);
    std::fs::create_dir_all(&metadata).unwrap();
    for name in names {
        std::fs::write(metadata.join(name), b"{}").unwrap();
    }
}

#[tokio::test]
async fn runs_of_automatic_copies_do_not_push_others_out_of_the_listing() {
    let store = tempfile::tempdir().unwrap();
    let owner = "a".repeat(64);
    let copy = format!("a{AUTOMATIC_ENDING}");
    run_with(store.path(), 0, &["a.json", &owner]);
    run_with(store.path(), 1, &["a.json", &owner, DELIBERATE_MARKER]);
    for run in 2..1003 {
        run_with(store.path(), run, &["a.json", &copy, &owner]);
    }
    let listing = scan_listing(store.path()).await.unwrap();
    assert_eq!(listing.owners[&owner].deliberate.len(), 2);
    assert_eq!(listing.owners[&owner].automatic.len(), 1000);
    assert!(!listing.incomplete && listing.automatic_incomplete);
}

#[tokio::test]
async fn automatic_copies_are_listed_only_when_asked_for() {
    let temp = tempfile::tempdir().expect("tempdir");
    let saved = fixture(temp.path(), "alice").await.artifact_id.unwrap();
    let root = temp.path().join(Ulid::new().to_string());
    let scope = ToolScope::default();
    let copy = crate::response_artifacts::preserve(
        &root,
        "automatic/result.json".into(),
        &json!([1, 2]),
        &caller("alice"),
        &scope,
    )
    .await
    .expect("an automatic copy")
    .artifact_id
    .unwrap();
    let list = async |params: Value| {
        dispatch_at(
            temp.path(),
            "list_artifacts",
            &params,
            &caller("alice"),
            &scope,
        )
        .await
        .expect("a list")
    };
    let listed = list(json!({})).await;
    let rows = listed["artifacts"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["artifact_id"], json!(saved));
    assert!(rows[0].get("automatic").is_none());

    let first = list(json!({"include_automatic": true, "limit": 1})).await;
    let cursor = first["next_cursor"].as_str().expect("a next page");
    let second = list(json!({"include_automatic": true, "cursor": cursor})).await;
    let rows: Vec<&Value> = [&first, &second]
        .iter()
        .flat_map(|page| page["artifacts"].as_array().unwrap())
        .collect();
    let mut found: Vec<(&str, bool)> = rows
        .iter()
        .map(|row| {
            let id = row["artifact_id"].as_str().unwrap();
            (id, row.get("automatic") == Some(&json!(true)))
        })
        .collect();
    found.sort_unstable();
    let mut expected = [(saved.as_str(), false), (copy.as_str(), true)];
    expected.sort_unstable();
    assert_eq!(found, expected);

    // It can be read by its ID all the same.
    let read = dispatch_at(
        temp.path(),
        "read_artifact",
        &json!({"artifact_id": copy}),
        &caller("alice"),
        &scope,
    )
    .await;
    assert_eq!(read.unwrap()["content"], "[1,2]");
}
