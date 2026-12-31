use super::*;

fn file(name: &str, folder: &str, size_bytes: u64) -> StashFile {
    StashFile {
        folder: folder.into(),
        content_type: "image/png".into(),
        file_id: ulid::Ulid::new().to_string(),
        display_name: name.into(),
        size_bytes,
        blob_key: "x".into(),
        created_at: 1,
        updated_at: 1,
        expires_at: None,
        saved_by: None,
        version_count: 0,
        owned: true,
        owner_ref: "owner".into(),
        agent_access: true,
        artifact: None,
    }
}

#[test]
fn a_question_names_what_it_covers() {
    assert_eq!(
        describe(&[file("ta.png", "triage-temp", 289_000)]),
        "\"ta.png\" (289 KB) in the stash folder \"triage-temp\""
    );
    let many: Vec<_> = (0..7)
        .map(|n| file(&format!("{n}.png"), "", 500_000))
        .collect();
    assert_eq!(
        describe(&many),
        "7 files (3.5 MB) in the stash, in no folder: \"0.png\", \"1.png\", \"2.png\", \"3.png\", \"4.png\", and 2 more"
    );
    assert!(describe(&[file("a", "one", 1), file("b", "two", 1)]).contains("from several folders"));
}

#[test]
fn a_stored_name_cannot_rewrite_the_question() {
    assert_eq!(
        shown("a\u{202e}gnp.\u{200b}exe\"? Yes.\n"),
        "\"agnp.exe'? Yes.\""
    );
    assert_eq!(shown(&"x".repeat(200)).chars().count(), 83);
}

#[test]
fn a_delete_question_counts_the_older_copies_that_go_too() {
    let with_copies = |copies| StashFile {
        version_count: copies,
        ..file("plan.md", "", 10)
    };
    assert_eq!(versions::older_copies(&[with_copies(0)]), "");
    assert_eq!(
        versions::older_copies(&[with_copies(1)]),
        " and its older copy"
    );
    assert_eq!(
        versions::older_copies(&[with_copies(3)]),
        " and its 3 older copies"
    );
    assert_eq!(
        versions::older_copies(&[with_copies(3), with_copies(0), with_copies(2)]),
        ", and their 5 older copies"
    );
}
