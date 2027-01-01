use super::*;
use crate::skills::facade::{SkillRegistryContext, first_party_skill_listing};

fn listing() -> SkillsListResult {
    first_party_skill_listing(&SkillRegistryContext::first_party_only())
}
fn params(uri: &str) -> DirectoryParams {
    DirectoryParams {
        uri: uri.into(),
        cursor: None,
    }
}

#[test]
fn directory_children_are_direct_and_manifest_bound() {
    let listing = listing();
    let page = directory_page(&listing, &params("skill://labby/using-labby"), "owner").unwrap();
    assert!(page.resources.iter().any(|c| c.name == "SKILL.md"));
    let references = page
        .resources
        .iter()
        .find(|c| c.name == "references")
        .unwrap();
    assert_eq!(references.mime_type.as_deref(), Some("inode/directory"));
    assert!(!page.resources.iter().any(|c| c.name.contains('/')));
    let nested = directory_page(&listing, &params(&references.uri), "owner").unwrap();
    assert!(
        nested
            .resources
            .iter()
            .all(|c| c.mime_type.as_deref() != Some("inode/directory"))
    );
    let mut hidden = listing.clone();
    hidden.skills.clear();
    assert!(directory_page(&hidden, &params("skill://labby/using-labby"), "owner").is_err());
}

#[test]
fn directory_rejects_files_traversal_unknown_and_cursor_reuse() {
    let listing = listing();
    for uri in [
        "skill://labby/using-labby/SKILL.md",
        "skill://labby/unknown",
        "skill://labby/using-labby/",
        "skill://labby/using-labby/../using-codemode",
        "skill://labby/using-labby/%2e%2e",
    ] {
        assert_eq!(
            directory_page(&listing, &params(uri), "owner")
                .unwrap_err()
                .kind(),
            "invalid_param",
            "{uri}"
        );
    }
    let mut forged = params("skill://labby/using-labby");
    for cursor in ["forged".to_owned(), "x".repeat(129)] {
        forged.cursor = Some(cursor);
        assert_eq!(
            directory_page(&listing, &forged, "owner")
                .unwrap_err()
                .kind(),
            "invalid_cursor"
        );
    }
}

#[test]
fn directory_cursor_is_bound_to_uri_and_manifest_bytes() {
    let mut listing = listing();
    let entry = &mut listing.skills[0];
    let root = entry.uri.rsplit_once('/').unwrap().0.to_owned();
    let file = entry.resources.as_ref().unwrap()[0].clone();
    for n in 0..140 {
        let mut resource = file.clone();
        resource.uri = format!("{root}/file-{n:03}.md");
        entry.resources.as_mut().unwrap().push(resource);
    }
    let first = directory_page(&listing, &params(&root), "owner").unwrap();
    assert_eq!(first.resources.len(), PAGE_SIZE);
    let mut second = params(&root);
    second.cursor = first.next_cursor;
    assert_ne!(
        directory_page(&listing, &second, "owner")
            .unwrap()
            .resources,
        Vec::<DirectoryChild>::new()
    );
    let issued = second.cursor.clone().unwrap();
    let prefix = issued.rsplit_once(':').unwrap().0;
    for offset in ["0", "1", "+128", "0128", "1280"] {
        second.cursor = Some(format!("{prefix}:{offset}"));
        assert_eq!(
            directory_page(&listing, &second, "owner")
                .unwrap_err()
                .kind(),
            "invalid_cursor",
            "{offset}"
        );
    }
    second.cursor = Some(issued);
    assert_eq!(
        directory_page(&listing, &second, "different-caller")
            .unwrap_err()
            .kind(),
        "invalid_cursor"
    );
    listing.skills[0].resources.as_mut().unwrap()[0]
        .digest
        .push('0');
    assert_eq!(
        directory_page(&listing, &second, "owner")
            .unwrap_err()
            .kind(),
        "invalid_cursor"
    );
    second.uri = "skill://labby".into();
    assert!(directory_page(&listing, &second, "owner").is_err());
}

#[test]
fn a_skill_without_a_file_list_shows_its_skill_md_and_hides_no_other_folder() {
    let mut listing = listing();
    let root = |uri: &str| uri.rsplit_once('/').unwrap().0.to_owned();
    let (bare, other) = (root(&listing.skills[0].uri), root(&listing.skills[1].uri));
    listing.skills[0].resources = None;
    let page = directory_page(&listing, &params(&bare), "owner").unwrap();
    assert_eq!(page.resources.len(), 1);
    assert_eq!(page.resources[0].uri, listing.skills[0].uri);
    assert!(directory_page(&listing, &params(&other), "owner").is_ok());
}
