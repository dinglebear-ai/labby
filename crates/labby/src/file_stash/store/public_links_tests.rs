//! Public links in the store: who finds them, when they end, and what a
//! visitor's browser can prove.

use super::files::stored;
use super::*;

fn link(slug: &str) -> NewPublicLink {
    NewPublicLink {
        slug: slug.into(),
        password_hash: None,
        email_domains: Vec::new(),
        max_uses: None,
        show_name: false,
        valid_for_seconds: None,
    }
}

async fn create(
    store: &FileStashStore,
    owner: &str,
    file_id: &str,
    reader: Reader,
    link: NewPublicLink,
) -> Result<PublicLink> {
    let mutation = MetadataMutation::CreatePublicLink {
        link: Box::new(link),
    };
    let made = store
        .mutate_metadata_checked(owner.into(), file_id.into(), reader, mutation, || {
            Ok::<_, ()>(())
        })
        .await?
        .unwrap();
    match made {
        MetadataReceipt::PublicLink(link) => Ok(*link),
        _ => panic!("a link was asked for"),
    }
}

async fn run(store: &FileStashStore, sql: &'static str) {
    store
        .with_connection(move |connection| {
            connection
                .execute_batch(sql)
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_address_opens_one_file_until_it_ends_and_is_then_free_again() {
    let (_temp, store) = store().await;
    let file = stored(&store, "owner", "", "a.png", None).await;
    let other = stored(&store, "other", "", "b.png", None).await;
    let person = || Reader::Person;
    assert!(matches!(
        create(&store, "owner", &other, person(), link("plan")).await,
        Err(FileStashStoreError::NotFound)
    ));
    let made = create(&store, "owner", &file, person(), link("plan"))
        .await
        .unwrap();
    assert_eq!(
        store.public_link("plan".into()).await.unwrap().file_id,
        file
    );
    // The address is taken for everyone.
    assert!(matches!(
        create(&store, "other", &other, person(), link("plan")).await,
        Err(FileStashStoreError::Conflict)
    ));
    let revoke = |owner: &str| {
        let mutation = MetadataMutation::RevokePublicLink {
            link_id: made.link_id.clone(),
        };
        store.mutate_metadata(owner.into(), file.clone(), mutation)
    };
    assert!(revoke("other").await.is_err());
    revoke("owner").await.unwrap();
    assert!(store.public_link("plan".into()).await.is_err());

    let short = NewPublicLink {
        valid_for_seconds: Some(60),
        ..link("plan")
    };
    create(&store, "owner", &file, person(), short)
        .await
        .unwrap();
    run(&store, "UPDATE public_links SET expires_at=unixepoch()").await;
    assert!(store.public_link("plan".into()).await.is_err());
    create(&store, "owner", &file, person(), link("plan"))
        .await
        .unwrap();
    // It ends with its file, before the file is reclaimed.
    store.expire_file_now(file).await;
    assert!(store.public_link("plan".into()).await.is_err());
}

#[tokio::test]
async fn uses_are_counted_exactly_also_at_the_same_time() {
    let (_temp, store) = store().await;
    let file = stored(&store, "owner", "", "a.png", None).await;
    let twice = NewPublicLink {
        max_uses: Some(2),
        ..link("twice")
    };
    let made = create(&store, "owner", &file, Reader::Person, twice)
        .await
        .unwrap();
    let take = || store.use_public_link(made.link_id.clone());
    let (one, two, three) = tokio::join!(take(), take(), take());
    let used = [one.is_ok(), two.is_ok(), three.is_ok()];
    let used = used.into_iter().filter(|used| *used).count();
    assert_eq!(used, 2);
    assert_eq!(store.public_link("twice".into()).await.unwrap().uses, 2);
}

#[tokio::test]
async fn an_agent_neither_sees_nor_makes_links_of_a_file_that_is_off() {
    let (_temp, store) = store().await;
    let file = stored(&store, "owner", "", "a.png", None).await;
    create(&store, "owner", &file, Reader::Person, link("mine"))
        .await
        .unwrap();
    // A loadout's list of files holds for their links too.
    for (held, seen) in [(file.clone(), 1), ("another".into(), 0)] {
        let holds = Reader::loadout(&[held].into());
        let links = store.public_links("owner".into(), None, holds.clone());
        assert_eq!(links.await.unwrap().len(), seen);
        let made = create(&store, "owner", &file, holds, link("held")).await;
        assert_eq!(made.is_ok(), seen == 1);
    }
    let off = MetadataMutation::SetAgentAccess { allowed: false };
    store
        .mutate_metadata("owner".into(), file.clone(), off)
        .await
        .unwrap();
    let links = |reader| store.public_links("owner".into(), None, reader);
    assert_eq!(links(Reader::Person).await.unwrap().len(), 2);
    assert_eq!(links(Reader::Agent).await.unwrap().len(), 0);
    assert!(
        create(&store, "owner", &file, Reader::Agent, link("agents"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_unreadable_domain_limit_closes_the_link() {
    let (_temp, store) = store().await;
    let file = stored(&store, "owner", "", "a.png", None).await;
    create(&store, "owner", &file, Reader::Person, link("odd"))
        .await
        .unwrap();
    run(&store, "UPDATE public_links SET email_domains='corp'").await;
    assert!(store.public_link("odd".into()).await.is_err());
}

#[tokio::test]
async fn what_a_browser_proves_fits_one_step_of_one_link_for_a_while() {
    let (_temp, store) = store().await;
    let value = store.sign_visit(Visit::Password, "one", "", 60);
    assert!(store.check_visit(Visit::Password, "one", "", &value));
    assert!(!store.check_visit(Visit::Domain, "one", "", &value));
    assert!(!store.check_visit(Visit::Password, "two", "", &value));
    assert!(!store.check_visit(Visit::Password, "one", "x", &value));
    let (until, tag) = value.split_once('.').unwrap();
    let later = until.parse::<i64>().unwrap() + 1;
    let garbled = format!("{until}.zz");
    for forged in [format!("{later}.{tag}").as_str(), &garbled, "", "1", until] {
        assert!(!store.check_visit(Visit::Password, "one", "", forged));
    }
    let past = store.sign_visit(Visit::Use, "one", "", -1);
    assert!(!store.check_visit(Visit::Use, "one", "", &past));
}
