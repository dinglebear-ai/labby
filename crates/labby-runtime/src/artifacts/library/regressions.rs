use super::*;

const NOW: &str = "2026-08-26T00:00:00Z";

fn create(store: &ArtifactStore, skill: MaterializedSkill) -> Result<(), ArtifactError> {
    let owner = ownership("org-a", "alice");
    let artifact_id = skill.interchange.descriptor.id.clone();
    let record = SkillLibraryRecord {
        artifact_id,
        name: skill.interchange.descriptor.name.clone(),
        ownership: owner.clone(),
        visibility: SkillVisibility::Private,
        archived: false,
        active_revision_id: None,
        latest_revision_id: skill.interchange.revision.id.clone(),
        latest_revision_files: Vec::new(),
        search_metadata: Vec::new(),
        provenance_provider: None,
        materialized: false,
        created_at: ts(NOW),
        updated_at: ts(NOW),
    };
    store
        .mutate_library_with_materialized_outcome(
            &owner_auth(&owner),
            &owner,
            0,
            idem("create"),
            LibraryMutation::Create { record },
            ts(NOW),
            skill,
            None,
            |_| Ok(()),
        )
        .map(|_| ())
}

/// Save `body` over the skill's newest text, stopping where `fault` says so.
fn save(
    store: &ArtifactStore,
    name: &str,
    body: &str,
    fault: Option<SkillTransactionBoundary>,
) -> Result<(), ArtifactError> {
    let owner = ownership("org-a", "alice");
    let skill = materialized(name, body);
    let artifact_id = skill.interchange.descriptor.id.clone();
    let version = store.library_snapshot()?.version;
    let head = store.get(&artifact_id)?.current_revision_id;
    store
        .mutate_library_with_materialized_outcome(
            &owner_auth(&owner),
            &owner,
            version,
            idem(&format!("save-{version}")),
            LibraryMutation::Save {
                artifact_id,
                revision_id: skill.interchange.revision.id.clone(),
                updated_at: ts(NOW),
            },
            ts(NOW),
            skill,
            Some(&head),
            |boundary| {
                if Some(boundary) == fault {
                    Err(ArtifactError::Conflict("injected_transaction_fault"))
                } else {
                    Ok(())
                }
            },
        )
        .map(|_| ())
}

#[test]
fn a_text_the_skill_already_had_can_be_saved_again() {
    let root = tempdir().unwrap();
    let store = ArtifactStore::new(root.path()).unwrap();
    let first = materialized("demo", "one");
    let (artifact_id, first_revision) = (
        first.interchange.descriptor.id.clone(),
        first.interchange.revision.id.clone(),
    );
    create(&store, first).unwrap();

    for body in ["one", "two", "one"] {
        save(&store, "demo", body, None).expect(body);
    }

    let reopened = ArtifactStore::new(root.path()).unwrap();
    assert_eq!(reopened.library_snapshot().unwrap().version, 4);
    let record = reopened.get(&artifact_id).unwrap();
    assert_eq!(record.current_revision_id, first_revision);
    assert_eq!(record.revision_ids.len(), 2);
}

/// A library that an earlier release left with such a save committed but not
/// finished opens again.
#[test]
fn an_unfinished_save_of_an_earlier_text_is_finished_at_the_next_start() {
    for bodies in [&["one"][..], &["two", "one"]] {
        let root = tempdir().unwrap();
        let store = ArtifactStore::new(root.path()).unwrap();
        create(&store, materialized("demo", "one")).unwrap();
        let (last, before) = bodies.split_last().unwrap();
        for body in before {
            save(&store, "demo", body, None).unwrap();
        }
        assert!(matches!(
            save(
                &store,
                "demo",
                last,
                Some(SkillTransactionBoundary::PromotionWrite)
            ),
            Err(ArtifactError::CommittedPending { .. })
        ));

        let reopened = ArtifactStore::new(root.path()).unwrap();
        let version = reopened.library_snapshot().unwrap().version;
        assert_eq!(version, bodies.len() as u64 + 1);
        save(&reopened, "demo", "three", None).unwrap();
    }
}

#[test]
fn a_file_and_a_folder_cannot_have_the_same_name() {
    for (file, nested) in [
        ("notes", "notes/more.md"),
        ("a/b", "a/b/c/d.md"),
        ("Notes", "notes/more.md"),
    ] {
        let skill_md = "---\nname: demo\ndescription: Test\n---\nBody\n";
        let result = materialize_logical_skill(
            "demo",
            vec![
                LogicalSkillFile::new("SKILL.md", skill_md),
                LogicalSkillFile::new(file, "file"),
                LogicalSkillFile::new(nested, "nested"),
            ],
            ArtifactProvenance::default(),
        )
        .map(|_| "accepted");
        assert!(
            matches!(result, Err(ArtifactError::LogicalSkillFile { .. })),
            "{file} and {nested}: {result:?}"
        );
    }
}

#[test]
fn a_skill_that_cannot_be_stored_leaves_the_library_as_it_was() {
    let root = tempdir().unwrap();
    let store = ArtifactStore::new(root.path()).unwrap();
    let skill = materialized("demo", "one");
    let artifact_id = skill.interchange.descriptor.id.clone();
    // Something else already sits where the skill's revisions go.
    let obstacle = store.artifact_dir(&artifact_id).unwrap().join("revisions");
    std::fs::create_dir_all(obstacle.parent().unwrap()).unwrap();
    std::fs::write(&obstacle, "in the way").unwrap();

    create(&store, skill.clone()).unwrap_err();
    let reopened = ArtifactStore::new(root.path()).unwrap();
    let snapshot = reopened.library_snapshot().unwrap();
    assert_eq!((snapshot.version, snapshot.records.len()), (0, 0));

    std::fs::remove_file(&obstacle).unwrap();
    create(&reopened, skill).unwrap();
    assert_eq!(reopened.library_snapshot().unwrap().version, 1);
}

#[test]
fn an_archived_skill_comes_back_when_it_is_activated() {
    let (root, source) = (tempdir().unwrap(), tempdir().unwrap());
    let store = ArtifactStore::new(root.path().join("store")).unwrap();
    let owner = ownership("org-a", "alice");
    let (artifact_id, revision_id) = add_skill(&store, &source, "team-a", "demo", &owner, 0);
    for (version, mutation) in [
        LibraryMutation::Archive {
            artifact_id: artifact_id.clone(),
            updated_at: ts(NOW),
        },
        LibraryMutation::Activate {
            artifact_id: artifact_id.clone(),
            revision_id: revision_id.clone(),
            updated_at: ts(NOW),
        },
    ]
    .into_iter()
    .enumerate()
    {
        store
            .mutate_library(
                &owner_auth(&owner),
                &owner,
                version as u64 + 1,
                idem("again"),
                mutation,
                ts(NOW),
            )
            .unwrap();
    }
    let record = &store.library_snapshot().unwrap().records[&artifact_id];
    assert!(!record.archived);
    assert_eq!(record.active_revision_id.as_ref(), Some(&revision_id));
}
