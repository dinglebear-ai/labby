use std::sync::Arc;

use serde_json::json;

use super::{Catalog, Catalogs};

impl Catalogs {
    /// The official catalogs and `more`.
    pub(crate) fn with(more: Vec<Catalog>) -> Self {
        let mut list = super::OFFICIAL.to_vec();
        list.extend(more.into_iter().map(Arc::new));
        Self {
            list,
            unusable: Vec::new(),
        }
    }
}

fn catalog(id: &str) -> String {
    json!({ "catalogId": id, "protocolVersion": "1.0", "components": {} }).to_string()
}

#[test]
fn the_official_catalogs_are_there_without_a_folder() {
    let home = tempfile::tempdir().unwrap();
    let catalogs = Catalogs::load_from(home.path().join("none"));
    assert_eq!(
        catalogs.ids(),
        [
            "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
            "https://a2ui.org/specification/v1_0/catalogs/mcp/catalog.json",
        ]
    );
    assert_eq!(catalogs.unusable, []);
}

#[test]
fn a_catalog_file_counts_from_the_next_read_on() {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().to_path_buf();
    assert_eq!(Catalogs::load_from(folder.clone()).list.len(), 2);
    std::fs::write(folder.join("parts.json"), catalog("urn:example:parts")).unwrap();
    std::fs::write(folder.join("notes.txt"), "no catalog").unwrap();
    let first = Catalogs::load_from(folder.clone());
    assert_eq!(
        first.get("urn:example:parts").unwrap().file.as_deref(),
        Some("parts.json")
    );
    std::fs::remove_file(folder.join("parts.json")).unwrap();
    assert!(
        Catalogs::load_from(folder)
            .get("urn:example:parts")
            .is_none()
    );
}

#[test]
fn a_file_that_cannot_be_used_is_named_and_the_others_still_work() {
    let home = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(home.path().join(name), text).unwrap();
    write("a.json", "{");
    write("b.json", "{}");
    write(
        "c.json",
        &json!({ "catalogId": "urn:example:old", "components": {} }).to_string(),
    );
    write("d.json", &catalog("urn:example:parts"));
    write("e.json", &catalog("urn:example:parts"));
    write(
        "f.json",
        &json!({ "catalogId": "urn:example:out", "protocolVersion": "1.0",
            "components": { "A": { "$ref": "https://example.com/a.json#/A" } } })
        .to_string(),
    );
    let catalogs = Catalogs::load_from(home.path().to_path_buf());
    assert_eq!(catalogs.list.len(), 3);
    let why: Vec<_> = catalogs
        .unusable
        .iter()
        .map(|found| format!("{} {}", found.file, found.why))
        .collect();
    for (found, expected) in why.iter().zip([
        "a.json is not JSON",
        "b.json has no `catalogId`",
        "c.json is for A2UI 0.9",
        "e.json repeats the catalog",
        "f.json refers to `https://example.com",
    ]) {
        assert!(found.starts_with(expected), "{found}");
    }
    assert_eq!(why.len(), 5);
}

#[cfg(unix)]
#[test]
fn a_file_without_an_end_is_not_opened_and_looked_at_again() {
    let home = tempfile::tempdir().unwrap();
    let endless = home.path().join("endless.json");
    std::os::unix::fs::symlink("/dev/zero", &endless).unwrap();
    let (catalogs, unread) = Catalogs::read(&super::look(home.path()));
    assert!(unread, "the next call reads it again");
    assert_eq!(catalogs.unusable.len(), 1);
    assert!(
        catalogs.unusable[0].why.contains("no regular file"),
        "{:?}",
        catalogs.unusable
    );
}
